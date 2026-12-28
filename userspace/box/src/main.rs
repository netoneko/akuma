//! box - Container management utility
//!
//! Usage:
//!   box open <name> [--root <dir>] [-i/--image <name>] [-I] [-d] [cmd] [args...]
//!   box pull <image>
//!   box images
//!   box cp <source> <destination>
//!   box ps
//!   box use <name|id> [-i] [-d] <cmd> [args...]
//!   box grab <name|id> [pid]
//!   box close <name|id>
//!   box stop <name|id>
//!   box show <name|id>
//!   box inspect <name|id>
//!   box test

#![no_std]
#![no_main]

extern crate alloc;

mod build;
mod commit;
mod fsx;
mod oci;
mod push;
mod images;
mod imgcmd;
mod run;
mod tests;

use boxlib::{boxes, spec};
use boxlib::sys::{self, SpawnOptions, spawn_ext};
use libakuma::{exit, print, args, waitpid_status, println, mkdir, mkdir_p, get_cpu_stats, ThreadCpuStat};
use alloc::vec::Vec;
use alloc::string::String;
use alloc::format;

#[no_mangle]
pub extern "C" fn main() {
    let mut args_iter = args();
    let _prog = args_iter.next();

    let command = match args_iter.next() {
        Some(cmd) => cmd,
        None => { print_usage(); exit(0); }
    };

    match command {
        "open" => cmd_open(args_iter),
        "run" => run::cmd_run(args_iter),
        "commit" => commit::cmd_commit(args_iter),
        "build" => build::cmd_build(args_iter),
        "save" => imgcmd::cmd_save(args_iter),
        "tag" => imgcmd::cmd_tag(args_iter),
        "rmi" => imgcmd::cmd_rmi(args_iter),
        "prune" => imgcmd::cmd_prune(),
        "pull" => cmd_pull(args_iter),
        "push" => push::cmd_push(args_iter),
        "login" => push::cmd_login(args_iter),
        "logout" => push::cmd_logout(args_iter),
        "images" => cmd_images(),
        "cp" => cmd_cp(args_iter),
        "ps" => cmd_ps(),
        "use" | "exec" => cmd_use(args_iter),
        "grab" | "attach" => cmd_grab(args_iter),
        "close" | "stop" | "rm" => cmd_close(args_iter),
        "show" | "inspect" => cmd_show(args_iter),
        "test" => cmd_test(args_iter),
        "help" | "--help" | "-h" => { print_usage(); exit(0); }
        _ => {
            print("box: unknown command '"); print(command); print("'\n");
            print_usage(); exit(1);
        }
    }
}

fn print_usage() {
    print("box - Container management utility\n\n");
    print("Usage:\n");
    print("  box run [--rm] [-d] [-i] [--name X] [-e K=V] [--uname M] <image> [cmd ...]  Run a container\n");
    print("  box open <name> [-i <img>] [-d] [--root <dir>] [cmd] [args...]             Start a box\n");
    print("  box build -t <name> [-f Dockerfile] [--build-arg K=V] <context>  Build an image\n");
    print("  box save [-o file.tar] <image>                            Export (docker load format)\n");
    print("  box tag <source> <target>                                 Name an image again\n");
    print("  box rmi <image>...                                        Remove images, collect layers\n");
    print("  box prune                                                 Collect unused layers/cache\n");
    print("  box commit <container> <image>                           Save a container as an image\n");
    print("  box pull [--insecure] <image>                             Pull an OCI image\n");
    print("  box push [--insecure] <registry/name:tag>                 Upload an image to a registry\n");
    print("  box login -u <user> --password-stdin <registry>           Store registry credentials\n");
    print("  box logout <registry>                                     Forget them\n");
    print("  box images                                                List pulled images\n");
    print("  box use <name|id> [-i] [-d] <cmd> [args...]               Run in box\n");
    print("  box grab <name|id> [pid]                                  Reattach to process\n");
    print("  box cp <source> <dest>                                    Copy directory\n");
    print("  box ps                                                    List active boxes\n");
    print("  box close <name|id>                                       Stop a box\n");
    print("  box show <name|id>                                        Display details\n");
    print("  box test [--net]                                           Run tests (--net for network)\n");
}

/// `/proc/boxes` in full, or an empty string if it cannot be read — which is
/// the normal answer inside a box, where the file does not exist.
pub(crate) fn read_proc_boxes() -> String {
    // Read to EOF: one 2 KiB read used to cut the table off after a couple of
    // dozen boxes, and every box past the cut was "not found" to `use`,
    // `grab`, `close` and `show`, and missing from `ps`.
    fsx::read_text("/proc/boxes").unwrap_or_default()
}

/// Every thread slot the kernel will report, not the first 64 of them.
///
/// `get_cpu_stats` fills `min(slice length, the kernel's thread table)` entries
/// in slot order, so a 64-entry buffer saw slots 0-63 only. AArch64's table is
/// that size; amd64's is 512, and a process in slot 64+ — anything started after
/// a few sessions' worth of children — was invisible to `box grab` ("no
/// processes found in box") and `box show` ("(none)") while `box ps` and
/// `/proc` listed it. The kernel clamps to its own table, so oversizing is free.
fn thread_stats() -> Vec<ThreadCpuStat> {
    const SLOTS: usize = 1024;
    let mut stats: Vec<ThreadCpuStat> = alloc::vec![ThreadCpuStat::default(); SLOTS];
    let count = get_cpu_stats(&mut stats);
    stats.truncate(count.min(SLOTS));
    stats
}

fn resolve_target_id(target: &str) -> Option<u64> {
    boxes::resolve(target, &read_proc_boxes())
}

fn cmd_open(args: libakuma::Args) -> ! {
    let mut args = args.peekable();
    let name = match args.next() {
        Some(n) => n,
        None => { print("Usage: box open <name> [-i <img>] [-d] [--root <dir>] [cmd] [args...]\n"); exit(1); }
    };

    let mut directory = String::from("/");
    let mut interactive = false;
    let mut detached = false;
    let mut image_name: Option<String> = None;
    let mut cmd_path = None;
    let mut cmd_args = Vec::new();
    let mut working_dir = String::from("/");

    while let Some(arg) = args.next() {
        if arg == "--root" || arg == "-r" {
            directory = String::from(args.next().unwrap_or("/"));
        } else if arg == "--image" || arg == "-i" {
            image_name = Some(String::from(args.next().unwrap_or_else(|| {
                print("box open: --image requires a value\n"); exit(1);
            })));
        } else if arg == "-I" || arg == "--interactive" {
            interactive = true;
        } else if arg == "-d" || arg == "--detached" {
            detached = true;
        } else {
            cmd_path = Some(arg);
            for a in args { cmd_args.push(a); }
            break;
        }
    }

    if let Some(ref img) = image_name {
        let store = images::sanitize_name(img);
        if !images::image_exists(&store) {
            print("box open: image '"); print(img); print("' not found. Run 'box pull "); print(img); print("' first.\n");
            exit(1);
        }
        directory = images::rootfs_dir(&store);

        if cmd_path.is_none() {
            // No command given: run what the image says to. The argv has to
            // outlive this scope to be passed to spawn, and `box open` exits
            // straight after spawning, so leaking it is the whole lifetime.
            let image_proc = run::image_process(&store);
            working_dir = image_proc.working_dir.clone();
            let full_cmd = image_proc.argv_with(&[]);
            let leaked: Vec<&'static str> = full_cmd
                .iter()
                .map(|s| &*alloc::boxed::Box::leak(s.clone().into_boxed_str()))
                .collect();
            if let Some((first, rest)) = leaked.split_first() {
                cmd_path = Some(*first);
                cmd_args.extend_from_slice(rest);
            }
        }
    }

    let box_id = spec::box_id_for(name);

    sys::register_box(box_id, name, &directory, 0);

    if cmd_path.is_some() && !detached {
        interactive = true;
    }

    if let Some(path) = cmd_path {
        let mut options = SpawnOptions {
            cwd_ptr: working_dir.as_ptr() as u64, cwd_len: working_dir.len(),
            root_dir_ptr: 0, root_dir_len: 0,
            args_ptr: 0, args_len: 0, stdin_ptr: 0, stdin_len: 0, box_id,
            env_ptr: 0, env_len: 0,
            ..Default::default()
        };

        print("box: starting '"); print(name); print("' in "); print(&directory); print(" (ID="); libakuma::print_hex(box_id as usize); print(")\n");

        let args_opt = if cmd_args.is_empty() { None } else { Some(cmd_args.as_slice()) };

        match spawn_ext(path, args_opt, None, &mut options) {
            Some(res) => {
                // Update registry with real primary PID
                sys::register_box(box_id, name, &directory, res.pid);

                if detached {
                    println(&format!("Started PID {} in detached mode. (Log persistence TBD)", res.pid));
                    exit(0);
                }

                if interactive {
                    // Freshly spawned by this call — nobody else can already
                    // hold it, so there's nothing to force past.
                    if libakuma::reattach(res.pid, false) != 0 {
                        print("box: reattach failed\n");
                        exit(1);
                    }
                }

                loop {
                    if let Some(st) = waitpid_status(res.pid) { exit(st.shell_code()); }
                    libakuma::sleep_ms(100);
                }
            }
            None => { print("box open: failed to spawn\n"); exit(1); }
        }
    } else {
        print("box: created empty box '"); print(name); print("' (ID="); libakuma::print_hex(box_id as usize); print(")\n");
        exit(0);
    }
}

fn cmd_use(args: libakuma::Args) -> ! {
    let mut args = args.peekable();
    let target = match args.next() {
        Some(t) => t,
        None => { print("Usage: box use <name|id> [-i] [-d] <cmd> [args...]\n"); exit(1); }
    };

    let target_id = resolve_target_id(target).unwrap_or_else(|| {
        print("box use: target not found\n"); exit(1);
    });

    let mut interactive = false;
    let mut detached = false;
    let mut cmd_path = None;
    let mut cmd_args = Vec::new();

    while let Some(arg) = args.next() {
        if arg == "-i" || arg == "--interactive" {
            interactive = true;
        } else if arg == "-d" || arg == "--detached" {
            detached = true;
        } else {
            cmd_path = Some(arg);
            for a in args { cmd_args.push(a); }
            break;
        }
    }

    let path = cmd_path.unwrap_or_else(|| {
        print("box use: missing command\n"); exit(1);
    });

    let mut options = SpawnOptions {
        cwd_ptr: "/".as_ptr() as u64, cwd_len: 1,
        root_dir_ptr: 0, root_dir_len: 0,
        args_ptr: 0, args_len: 0, stdin_ptr: 0, stdin_len: 0, box_id: target_id,
        env_ptr: 0, env_len: 0,
        ..Default::default()
    };

    let args_opt = if cmd_args.is_empty() { None } else { Some(cmd_args.as_slice()) };

    match spawn_ext(path, args_opt, None, &mut options) {
        Some(res) => {
            if detached {
                println(&format!("Injected PID {} (detached)", res.pid));
                exit(0);
            }

            if interactive {
                // Freshly spawned by this call — nobody else can already
                // hold it, so there's nothing to force past.
                if libakuma::reattach(res.pid, false) != 0 {
                    print("box use: reattach failed\n");
                    exit(1);
                }
                loop {
                    if let Some(st) = waitpid_status(res.pid) { exit(st.shell_code()); }
                    libakuma::sleep_ms(100);
                }
            } else {
                println(&format!("Injected PID {}", res.pid));
                exit(0);
            }
        }
        None => { print("box use: failed\n"); exit(1); }
    }
}

/// The kernel's negated-errno encoding (`x0 = -errno`) for `EBUSY` — the one
/// `sys_reattach` returns for "already attached", distinguishing it from every
/// other failure (which collapses to `ESRCH`, matching `docs/reference/subsystems/
/// syscalls/container.md`). See `crates/akuma-primitives/src/errno.rs`.
const EBUSY: i32 = -16;

fn cmd_grab(mut args: libakuma::Args) -> ! {
    // `-d`/`--detach` (screen -d-style): if the target is already grabbed by
    // a live previous `box grab`, detach it (SIGTERM) and take over instead
    // of refusing. Scan for it anywhere among the args rather than requiring
    // a fixed position, matching `box use`'s flag handling.
    let mut positional: Vec<&str> = Vec::new();
    let mut detach = false;
    for a in args.by_ref() {
        if a == "-d" || a == "--detach" {
            detach = true;
        } else {
            positional.push(a);
        }
    }
    let mut positional = positional.into_iter();

    let target = match positional.next() {
        Some(t) => t,
        None => { print("Usage: box grab [-d] <name|id> [pid]\n"); exit(1); }
    };

    let target_id = resolve_target_id(target).unwrap_or_else(|| {
        print("box grab: target box not found\n"); exit(1);
    });

    // A pid is digits and nothing else: `12a3` used to read as 123, a
    // different process, and an overlong one overflowed.
    let specific_pid = positional.next().map(|s| match s.parse::<u32>() {
        Ok(p) if p > 0 => p,
        _ => {
            print("box grab: not a pid: '"); print(s); print("'\n");
            exit(1);
        }
    });

    let pid_to_grab = if let Some(p) = specific_pid {
        p
    } else {
        // Find first process in this box from top stats
        let stats = thread_stats();
        let mut found = None;
        // The box's recorded primary process first: it is what `box open`/`run`
        // started. "Lowest slot in the box" alone grabs whichever short-lived
        // child of that shell happens to sit in a lower slot (`sleep`, `ls`), and
        // the grab ends as soon as it exits.
        let primary = boxes::find(&read_proc_boxes(), target_id)
            .map_or(0, |e| e.primary.parse::<u32>().unwrap_or(0));
        if primary > 1
            && stats.iter().any(|st| st.state != 0 && st.box_id == target_id && st.pid == primary)
        {
            found = Some(primary);
        }
        if found.is_none() {
            for st in &stats {
                if st.state != 0 && st.box_id == target_id && st.pid > 1 {
                    found = Some(st.pid);
                    break;
                }
            }
        }
        found.unwrap_or_else(|| {
            // Say what was seen. "No processes" is the same words whether the box
            // is empty, the primary's slot reports another box id, or the primary
            // is gone and only a dead row remains — three different bugs.
            let live = stats.iter().filter(|st| st.state != 0).count();
            let in_box = stats.iter().filter(|st| st.state != 0 && st.box_id == target_id).count();
            print("box grab: no processes found in box (id=");
            libakuma::print_hex(target_id as usize);
            print(" primary=");
            libakuma::print_dec(primary as usize);
            print(" live-slots=");
            libakuma::print_dec(live);
            print(" in-box=");
            libakuma::print_dec(in_box);
            if let Some(st) = stats.iter().find(|st| st.pid == primary && primary > 1) {
                print(" primary-slot: state=");
                libakuma::print_dec(st.state as usize);
                print(" box=");
                libakuma::print_hex(st.box_id as usize);
            } else {
                print(" primary-slot: none");
            }
            print(")\n");
            exit(1);
        })
    };

    print("box: grabbing PID "); libakuma::print_dec(pid_to_grab as usize); print("\n");
    let rc = libakuma::reattach(pid_to_grab, detach);
    if rc == 0 {
        loop {
            if let Some(st) = waitpid_status(pid_to_grab) { exit(st.shell_code()); }
            // `waitpid_status` only ever reports a real child's exit — the grabbed
            // process usually isn't one, so it always returns `None` here
            // regardless of whether the target is still alive. Fall back to
            // a plain existence probe (`kill(pid, 0)`) so this loop actually
            // notices the target exiting instead of spinning forever after
            // it's gone. See docs/archive/REATTACH_STALE_CHANNEL_HANG.md.
            if libakuma::kill_signal(pid_to_grab, 0) != 0 {
                println("box grab: process exited");
                exit(0);
            }
            libakuma::sleep_ms(100);
        }
    } else if rc == EBUSY {
        println(&format!(
            "box grab: PID {} is already attached. Use -d to detach it and take over.",
            pid_to_grab
        ));
        exit(1);
    } else {
        print("box grab: failed to reattach\n");
        exit(1);
    }
}

/// Copy the tree under `src` into `dst`, returning how many entries failed.
///
/// Types come from `lstat`, so a symlink is recreated as a symlink rather than
/// followed (a link to `/` used to be descended into, copying the host into the
/// target until something gave out), and permission bits are carried over (a
/// copied binary used to land `0644` and could not be run). Files stream
/// through `fsx::copy_file` rather than being read whole into memory.
fn copy_recursive(src: &str, dst: &str) -> usize {
    let mut failed = 0;
    for (name, _) in fsx::list_sorted(src) {
        let src_path = format!("{}/{}", src, name);
        let dst_path = format!("{}/{}", dst, name);
        let Ok(st) = fsx::lstat(&src_path) else {
            print("box cp: cannot stat "); print(&src_path); print("\n");
            failed += 1;
            continue;
        };
        let mode = st.st_mode & 0o7777;
        match st.st_mode & fsx::S_IFMT {
            fsx::S_IFDIR => {
                let _ = mkdir(&dst_path);
                failed += copy_recursive(&src_path, &dst_path);
                libakuma::chmod(&dst_path, mode);
            }
            fsx::S_IFLNK => match libakuma::readlink(&src_path) {
                Some(target) if libakuma::symlink(&target, &dst_path) >= 0 => {}
                _ => {
                    print("box cp: cannot copy symlink "); print(&src_path); print("\n");
                    failed += 1;
                }
            },
            fsx::S_IFREG => match fsx::copy_file(&src_path, &dst_path) {
                Ok(_) => {
                    libakuma::chmod(&dst_path, mode);
                }
                Err(e) => {
                    print("box cp: "); print(&e); print("\n");
                    failed += 1;
                }
            },
            // Devices, fifos, sockets: not something a rootfs copy can recreate here.
            _ => {
                print("box cp: skipping special file "); print(&src_path); print("\n");
            }
        }
    }
    failed
}

fn cmd_cp(mut args: libakuma::Args) -> ! {
    let src = match args.next() { Some(s) => s, None => { print("Usage: box cp <src> <dest>\n"); exit(1); } };
    let dst = match args.next() { Some(d) => d, None => { print("Usage: box cp <src> <dest>\n"); exit(1); } };
    if !images::dir_exists(src) {
        print("box cp: "); print(src); print(" is not a directory\n");
        exit(1);
    }
    print("box: copying "); print(src); print(" to "); print(dst); print("...\n");
    if !mkdir_p(dst) {
        print("box cp: cannot create "); print(dst); print("\n");
        exit(1);
    }
    let failed = copy_recursive(src, dst);
    if failed > 0 {
        print("box cp: "); libakuma::print_dec(failed); print(" entries could not be copied\n");
        exit(1);
    }
    exit(0);
}

fn cmd_ps() -> ! {
    let entries = boxes::parse(&read_proc_boxes());
    if entries.is_empty() {
        println("No active boxes found.");
        exit(0);
    }

    println("  ID            NAME        ROOT        CREATOR     PRIMARY");
    println("  ---------------------------------------------------------");
    for e in &entries {
        let id_hex = if e.id == 0 { String::from("0") } else { format!("{:08x}", e.id) };
        println(&format!(
            "  {:<12}  {:<10}  {:<10}  {:<10}  {}",
            id_hex, e.name, e.root, e.creator, e.primary
        ));
    }
    exit(0);
}

fn cmd_close(mut args: libakuma::Args) -> ! {
    let target = match args.next() { Some(t) => t, None => { print("Usage: box close <name|id>\n"); exit(1); } };
    let box_id = resolve_target_id(target).unwrap_or_else(|| {
        print("box close: box not found\n"); exit(1);
    });

    if box_id == 0 { print("box close: cannot kill Box 0 (Host)\n"); exit(1); }
    if sys::kill_box(box_id) {
        print("Closed box "); libakuma::print_hex(box_id as usize); print("\n");
        exit(0);
    } else {
        print("box close: failed\n"); exit(1);
    }
}

fn cmd_show(mut args: libakuma::Args) -> ! {
    let target = match args.next() { Some(t) => t, None => { print("Usage: box show <name|id>\n"); exit(1); } };
    let target_id = resolve_target_id(target).unwrap_or_else(|| {
        print("box show: box not found\n"); exit(1);
    });

    let entry = boxes::find(&read_proc_boxes(), target_id).unwrap_or_default();

    println(&format!("Box ID: {:08x}", target_id));
    println(&format!("Name:   {}", entry.name));
    println(&format!("Root:   {}", entry.root));
    println(&format!("Creator PID: {}", entry.creator));
    println("\nMembers:");
    
    let stats = thread_stats();
    let mut found = false;
    for st in &stats {
        if st.state != 0 && st.box_id == target_id {
            let mut name_len = 0;
            while name_len < 16 && st.name[name_len] >= 32 && st.name[name_len] < 127 { name_len += 1; }
            let name = core::str::from_utf8(&st.name[..name_len]).unwrap_or("?");
            println(&format!("  PID {:>3}  {}", st.pid, name));
            found = true;
        }
    }
    if !found { println("  (none)"); }
    exit(0);
}

fn cmd_test(args: libakuma::Args) -> ! {
    let mut network = false;
    for arg in args {
        if arg == "--net" || arg == "--network" {
            network = true;
        }
    }

    println("=== box test suite ===\n");
    let ok = tests::run_all(network);
    if ok {
        println("\nAll tests passed.");
        exit(0);
    } else {
        println("\nSome tests failed.");
        exit(1);
    }
}

fn cmd_pull(args: libakuma::Args) -> ! {
    let argv: Vec<&str> = args.collect();
    let insecure = argv.contains(&"--insecure");
    let image = match argv.iter().find(|a| !a.starts_with("--")) {
        Some(i) => *i,
        None => { print("Usage: box pull [--insecure] <image>\n"); exit(1); }
    };

    match oci::pull_image(image, insecure) {
        Ok(()) => {
            println("Done.");
            exit(0);
        }
        Err(e) => {
            print("box pull: ");
            println(&e);
            exit(1);
        }
    }
}

fn cmd_images() -> ! {
    let imgs = images::list_images();
    if imgs.is_empty() {
        println("No images pulled. Use 'box pull <image>' to pull one.");
        exit(0);
    }

    println("IMAGES");
    println("------");
    for name in &imgs {
        let rootfs = images::rootfs_dir(name);
        print("  ");
        print(name);
        print("  (");
        print(&rootfs);
        println(")");
    }
    exit(0);
}
