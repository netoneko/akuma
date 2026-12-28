//! `box run` — start a container from a pulled OCI image.
//!
//! The image's layers stay read-only and shared; the container gets a private
//! writable directory stacked on top of them by the kernel's overlay
//! filesystem. Nothing a container does can reach the image.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;
use libakuma::{close, exit, mkdir_p, open, open_flags, print, println, read_fd, waitpid_status};

use boxlib::spec::{self, ImageProcess, RunArgsError};
use boxlib::sys::{self, SpawnOptions, spawn_ext_env};

use crate::images;

const USAGE: &str =
    "Usage: box run [--rm] [-d] [-i] [--name X] [-w dir] [-u user[:group]] [-e K=V] [--uname akuma|linux|host] <image> [cmd [args...]]\n";

/// What a pulled image says to run. An image with no readable config yields an
/// empty process, which `cmd_run` reports rather than spawning.
pub fn image_process(store: &str) -> ImageProcess {
    images::load_config(store)
        .map(|json| spec::image_process_from_config(&json))
        .unwrap_or_default()
}

/// Resolve a bare program name against the container's `PATH`, the way a shell
/// would. An image's Entrypoint is usually just `curl`, and the kernel's spawn
/// takes a path, not a name.
pub(crate) fn resolve_in_container(upper: &str, lowerdirs: &[String], program: &str) -> String {
    if program.contains('/') {
        return String::from(program);
    }
    for dir in ["/usr/local/sbin", "/usr/local/bin", "/usr/sbin", "/usr/bin", "/sbin", "/bin"] {
        let candidate = format!("{}{}/{}", upper, dir, program);
        if images::path_exists(&candidate) {
            return format!("{}/{}", dir, program);
        }
        for lower in lowerdirs {
            let candidate = format!("{}{}/{}", lower, dir, program);
            if images::path_exists(&candidate) {
                return format!("{}/{}", dir, program);
            }
        }
    }
    String::from(program)
}

/// A file's contents as the container will see it: the upper directory first,
/// then the layers topmost-first. Whiteouts are not consulted — a deleted
/// `/etc/passwd` in an upper layer is not a case worth the complexity here.
/// `""` if no layer has it, which `resolve_user` treats as an empty table.
pub(crate) fn read_in_container(upper: &str, lowerdirs: &[String], path: &str) -> String {
    let candidates = core::iter::once(upper).chain(lowerdirs.iter().map(String::as_str));
    for dir in candidates {
        let full = format!("{}{}", dir, path);
        let fd = open(&full, open_flags::O_RDONLY);
        if fd < 0 {
            continue;
        }
        let mut out = Vec::new();
        let mut buf = [0u8; 4096];
        loop {
            let n = read_fd(fd, &mut buf);
            if n <= 0 {
                break;
            }
            out.extend_from_slice(&buf[..n as usize]);
        }
        close(fd);
        return String::from_utf8(out).unwrap_or_default();
    }
    String::new()
}

/// Give the container the two files an OCI image never ships but every
/// networked program expects. Docker injects these the same way.
///
/// They go in the container's **runtime layer** (`paths::container_runtime`),
/// stacked as the topmost lower directory — not into the writable upper, where
/// every `box commit` of the container would capture them.
pub(crate) fn inject_runtime_files(runtime: &str, hostname: &str) {
    let etc = format!("{}/etc", runtime);
    mkdir_p(&etc);

    // Derived from the host's file, not copied: a loopback nameserver (systemd-
    // resolved's 127.0.0.53) does not exist inside the container.
    let host_resolv = crate::fsx::read_text("/etc/resolv.conf").unwrap_or_default();
    let resolv = format!("{}/resolv.conf", etc);
    let _ = crate::fsx::write_file(&resolv, spec::container_resolv_conf(&host_resolv).as_bytes());

    let hosts = format!("{}/hosts", etc);
    let _ = crate::fsx::write_file(&hosts, format!("127.0.0.1 localhost {}\n", hostname).as_bytes());
}

pub fn cmd_run(args: libakuma::Args) -> ! {
    let argv: Vec<&str> = args.collect();
    let parsed = match spec::parse_run_args(&argv) {
        Ok(p) => p,
        Err(RunArgsError::MissingValue(flag)) => {
            print("box run: ");
            print(flag);
            print(" requires a value\n");
            exit(1);
        }
        Err(RunArgsError::BadValue(flag)) => {
            print("box run: ");
            print(flag);
            print(" takes akuma, linux or host\n");
            exit(1);
        }
        Err(RunArgsError::NoImage) => {
            print(USAGE);
            exit(1);
        }
    };

    let image_ref = parsed.image;
    let rm = parsed.rm;
    let detached = parsed.detached;
    let interactive = parsed.interactive;
    let cmd_argv = parsed.argv;

    let store = images::sanitize_name(&image_ref);
    if !images::image_exists(&store) {
        print("box run: image '");
        print(&image_ref);
        print("' not found. Run 'box pull ");
        print(&image_ref);
        print("' first.\n");
        exit(1);
    }

    let lowerdirs = images::overlay_lowerdirs(&store);
    if lowerdirs.is_empty() {
        print("box run: image '");
        print(&store);
        print("' has no layer list — re-pull it to rebuild the layer store.\n");
        exit(1);
    }
    for dir in &lowerdirs {
        if !images::dir_exists(dir) {
            print("box run: missing layer ");
            println(dir);
            print("Re-pull the image.\n");
            exit(1);
        }
    }

    // Before anything is created: a label we cannot honour refuses the run.
    let label = images::load_config(&store)
        .and_then(|json| boxlib::imgconfig::ImageConfig::parse(&json).labels.remove(spec::UNAME_LABEL));
    let uname = match spec::uname_for(parsed.uname, label.as_deref()) {
        Ok(mode) => mode,
        Err(value) => {
            print("box run: the image's label ");
            print(spec::UNAME_LABEL);
            print("=");
            print(value);
            print(" is not akuma, linux or host (--uname overrides it)\n");
            exit(1);
        }
    };

    // A container id that is stable when named and unique when not.
    let container = parsed
        .name
        .clone()
        .unwrap_or_else(|| boxlib::paths::default_container_name(&store, libakuma::uptime()));
    // It becomes a directory that `--rm` deletes: never a path.
    if !boxlib::paths::valid_container_name(&container) {
        print("box run: invalid container name '");
        print(&container);
        print("' (letters, digits, '_', '.', '-'; starting with a letter or digit)\n");
        exit(1);
    }
    let box_id = spec::box_id_for(&container);

    // A second `run` under a live name used to register over the first box, fail
    // at the overlay mount (a box with processes cannot be re-rooted), and then
    // `kill_box` the id on its way out — which is the *first* container's. Refuse
    // before touching anything, as `docker run --name` does.
    if boxlib::boxes::find(&crate::read_proc_boxes(), box_id).is_some() {
        print("box run: the name '");
        print(&container);
        print("' is already in use by a running box. Close it first (box close ");
        print(&container);
        print(") or choose another --name.\n");
        exit(1);
    }

    let croot = images::container_dir(&container);
    let upper = images::container_upper(&container);
    images::ensure_base_dir();
    if !mkdir_p(&upper) {
        print("box run: failed to create ");
        println(&upper);
        exit(1);
    }
    let runtime = images::container_runtime(&container);
    if !mkdir_p(&runtime) {
        print("box run: failed to create ");
        println(&runtime);
        exit(1);
    }
    inject_runtime_files(&runtime, &container);
    // So `box commit <container>` knows which image to extend.
    let _ = crate::fsx::write_file(&images::container_image_file(&container), store.as_bytes());

    // The box's root is the container directory, which is what the kernel
    // validates and jails to; the overlay then replaces that jail with the
    // union of the image layers over the container's upper directory.
    sys::register_box(box_id, &container, &croot, 0);
    // Before anything runs in it: `uname -r` inside the box.
    sys::set_box_uname(box_id, uname);

    // Topmost-first: the runtime layer, then the image's layers.
    let mut mount_lowers = Vec::with_capacity(lowerdirs.len() + 1);
    mount_lowers.push(runtime.clone());
    mount_lowers.extend(lowerdirs.iter().cloned());
    let rc = libakuma::mount_overlay_root(box_id, &mount_lowers, &upper);
    if rc != 0 {
        print("box run: overlay mount failed: errno ");
        println(&format!("{}", -rc));
        sys::kill_box(box_id);
        exit(1);
    }

    // Every image ships an empty /proc and expects something mounted there —
    // without it `ps` fails and even `ls /` complains about the entry. Mounting
    // is host-only, so it happens here, from box 0, before the container starts.
    if libakuma::mount_in_ns(box_id, "/proc", "proc", None) != 0 {
        print("box run: warning: could not mount /proc in the container\n");
    }

    let mut image_proc = image_process(&store);
    if let Some(ep) = &parsed.entrypoint {
        image_proc.override_entrypoint(ep);
    }
    let argv = image_proc.argv_with(&cmd_argv);
    if argv.is_empty() {
        print("box run: image has no Entrypoint or Cmd, and no command was given\n");
        sys::kill_box(box_id);
        exit(1);
    }
    let working_dir = parsed.workdir.clone().unwrap_or(image_proc.working_dir);

    // Docker's `-e KEY` (no `=`) passes the variable through from the caller's
    // own environment. A name that is not set here is dropped rather than passed
    // as an empty string, which is what Docker does and what a shell's `${VAR:-}`
    // test expects.
    let overrides: Vec<String> = parsed
        .env
        .iter()
        .filter_map(|entry| {
            if entry.contains('=') {
                return Some(entry.clone());
            }
            libakuma::env(entry).map(|v| format!("{}={}", entry, v))
        })
        .collect();
    let env = spec::compose_env(&image_proc.env, &overrides);

    let path = resolve_in_container(&upper, &lowerdirs, &argv[0]);
    let rest: Vec<&str> = argv[1..].iter().map(String::as_str).collect();

    // `-u`, else the image's `config.User`, resolved against the image's own
    // passwd/group files. Refuse to start rather than fall back to root: an
    // image that says `USER app` expects never to have run as root.
    let user = parsed.user.clone().unwrap_or_else(|| image_proc.user.clone());
    let run_as = match spec::resolve_user(
        &user,
        &read_in_container(&upper, &lowerdirs, "/etc/passwd"),
        &read_in_container(&upper, &lowerdirs, "/etc/group"),
    ) {
        Ok(r) => r,
        Err(e) => {
            print("box run: ");
            println(&e);
            sys::kill_box(box_id);
            exit(1);
        }
    };

    let mut options = SpawnOptions {
        cwd_ptr: working_dir.as_ptr() as u64,
        cwd_len: working_dir.len(),
        root_dir_ptr: 0,
        root_dir_len: 0,
        args_ptr: 0,
        args_len: 0,
        stdin_ptr: 0,
        stdin_len: 0,
        box_id,
        env_ptr: 0,
        env_len: 0,
        ..Default::default()
    };
    // Borrowed by `options` until the spawn below returns.
    let groups: Vec<u32> = run_as.as_ref().map(|r| r.groups.clone()).unwrap_or_default();
    if let Some(r) = &run_as {
        options.set_creds(r.uid, r.gid, &groups);
    }

    print("box: running '");
    print(&path);
    print("' in ");
    print(&container);
    print(" (");
    libakuma::print_dec(lowerdirs.len());
    print(" layers, ID=");
    libakuma::print_hex(box_id as usize);
    print(")\n");

    let rest_opt = if rest.is_empty() { None } else { Some(rest.as_slice()) };
    let Some(res) = spawn_ext_env(&path, rest_opt, Some(&env), None, &mut options) else {
        print("box run: failed to spawn ");
        println(&path);
        if rm {
            sys::kill_box(box_id);
            crate::fsx::remove_tree(&croot);
        }
        exit(1);
    };

    sys::register_box(box_id, &container, &croot, res.pid);

    if detached {
        println(&format!("Started PID {} in {} (detached)", res.pid, container));
        exit(0);
    }

    // Attaching is what pumps the child's stdout to this terminal, so a
    // foreground run always does it — `-i` only matters for keeping stdin
    // hooked up. Without this the container runs to completion in silence.
    let _ = interactive;
    // Freshly spawned by this call — nobody else can already hold it, so
    // there's nothing to force past.
    if libakuma::reattach(res.pid, false) != 0 {
        print("box run: reattach failed\n");
        exit(1);
    }

    let code = loop {
        // `waitpid_status`, not `waitpid`: a container killed by a signal
        // reported exit 0, so `box run img cmd && next` carried on after a crash.
        if let Some(st) = waitpid_status(res.pid) {
            break st.shell_code();
        }
        libakuma::sleep_ms(50);
    };

    if rm {
        sys::kill_box(box_id);
        crate::fsx::remove_tree(&croot);
    }
    exit(code);
}
