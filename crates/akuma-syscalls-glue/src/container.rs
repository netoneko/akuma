use super::*;
use akuma_exec::process::box_access::{BoxId, CallerBox};

pub(super) fn sys_register_box(id: u64, name_ptr: UserAddr, name_len: usize, root_ptr: UserAddr, root_len: usize, primary_pid: u32) -> u64 {
    let name_ptr = name_ptr.get();
    let root_ptr = root_ptr.get();
    // Both lengths size a kernel buffer below.
    if name_len > 256 || root_len > 4096 { return EINVAL; }
    if !validate_user_ptr(name_ptr, name_len) { return EFAULT; }
    if !validate_user_ptr(root_ptr, root_len) { return EFAULT; }

    let Ok(name_buf) = read_user_vec(name_ptr, name_len, 256) else { return EFAULT };
    let Ok(root_buf) = read_user_vec(root_ptr, root_len, 4096) else { return EFAULT };

    let name = core::str::from_utf8(&name_buf).unwrap_or("unknown");
    let root = core::str::from_utf8(&root_buf).unwrap_or("/");
    let (caller_box, caller_pid) = caller_box_and_pid();

    // Normalize before deciding anything: `root` becomes the box's `SubdirFs`
    // jail, and an unresolved `..` would sail through the containment check
    // below and then resolve on disk to somewhere else entirely.
    let root = akuma_vfs_glue::canonicalize_path(root);

    // Registration is a privilege boundary — the caller is naming a filesystem
    // subtree that anything spawned into the box will see as `/`. Without this
    // a boxed process mints a box rooted at `/` and spawns into it.
    let registry = akuma_exec::process::registry_snapshot();
    let parent_box_id = match akuma_exec::process::box_access::can_register_box(
        &registry, caller_box, caller_pid, id, &root,
    ) {
        Ok(parent) => parent,
        Err(reason) => {
            if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
                akuma_primitives::safe_print!(192, "[register_box] denied box={} root={} caller_box={}: {}\n",
                    id, root, caller_box, reason);
            }
            return EPERM;
        }
    };

    akuma_exec::process::register_box(akuma_exec::process::BoxInfo {
        id,
        name: String::from(name),
        root_dir: root.clone(),
        creator_pid: caller_pid,
        primary_pid,
        parent_box_id,
        // `box run` registers twice (pid 0, then the child's): the second must not reset what `SET_BOX_OPTION` chose.
        uname_release: akuma_exec::process::get_box_info(id)
            .map_or(akuma_exec::process::UnameRelease::Inherit, |b| b.uname_release),
    });

    akuma_vfs_glue::create_box_namespace(id, &root);

    0
}

pub(super) fn sys_kill_box(box_id: u64) -> u64 {
    let (caller_box, caller_pid) = caller_box_and_pid();
    let registry = akuma_exec::process::registry_snapshot();
    if !akuma_exec::process::box_access::can_kill_box(&registry, CallerBox(BoxId(caller_box)), BoxId(box_id), caller_pid) {
        return EPERM;
    }

    // kill_box only fails when the box id is unknown (or is box 0, which is
    // never killable). Drop the namespace only once the kill has taken, so a
    // rejected call cannot strand a live box without its mounts.
    if akuma_exec::process::kill_box(box_id).is_err() {
        return ESRCH;
    }
    akuma_vfs_glue::remove_box_namespace(box_id);
    // The box's SysV message queues go with it. The table is keyed
    // `(box_id, msqid)` and herd derives a box id from the box's name, so a
    // restarted box would otherwise inherit the previous generation's queues
    // and their undelivered messages. Every thread that could be parked on one
    // was in the box and has just been killed, so no waiter is stranded.
    #[cfg(feature = "sc-sysv-ipc")]
    akuma_syscalls_ipc::cleanup_box_queues(box_id);
    0
}

/// Soft terminal reset, written to a displaced holder's own channel right
/// before it's killed: exit alternate screen (`?1049l`), show the cursor
/// (`?25h`), clear character attributes (`0m`), DECSTR soft reset (`!p`), then
/// a fresh line. Same idea as `tput reset` / what `screen`/`tmux` send a
/// terminal on a forced detach — without it, whatever the grabbed app left
/// the terminal in (raw mode, alt-screen, hidden cursor) survives the
/// connection closing, because that state lives in the *client's* terminal
/// emulator, not anywhere this kernel can reach after the fact.
const TERM_RESET_SEQUENCE: &[u8] = b"\r\n\x1b[?1049l\x1b[?25h\x1b[0m\x1b[!p";

pub(super) fn sys_reattach(pid: u32, force: u32) -> u64 {
    match akuma_exec::process::reattach_process(pid, force != 0) {
        Ok(displaced) => {
            if let Some(previous_holder) = displaced {
                // Give the human on the other end a sane-looking terminal
                // before their connection disappears out from under them,
                // then let them go through the real signal-delivery path —
                // a disposition-aware SIGTERM and a full `exit_group` cleanup,
                // not the crate-level hard-stop used for actual force-kills
                // elsewhere — so their own wait loop exits the way a normal
                // process exit would, not as if it had been yanked.
                if let Some(proc) = akuma_exec::process::lookup_process_shared(previous_holder)
                    && let Some(channel) = proc.channel.get() {
                        channel.write(TERM_RESET_SEQUENCE);
                    }
                // Best effort: a holder that already exited is the outcome wanted.
                let _ = super::signal::sys_kill(u64::from(previous_holder), 15 /* SIGTERM */);
            }
            // Mirror what `screen`/`tmux` do on attach: hand the target the
            // caller's real terminal size and nudge it to repaint. Neither
            // step is required for correctness (a full-screen app that never
            // redraws just looks stale until its next natural refresh), but
            // without them every ncurses-style app looks frozen/misdrawn
            // after a `box grab` until something else prompts it to redraw.
            if let Some(caller) = akuma_exec::process::current_process_shared() {
                let (width, height) = {
                    let ts = caller.terminal_state.lock();
                    (ts.term_width, ts.term_height)
                };
                if let Some(target) = akuma_exec::process::lookup_process_shared(pid) {
                    let mut ts = target.terminal_state.lock();
                    ts.term_width = width;
                    ts.term_height = height;
                }
            }
            // SIGWINCH (28): the standard "your window changed, requery and
            // redraw" signal. Its POSIX default action is Ignore (confirmed
            // absent from `signal_is_fatal_default`), so a target with no
            // handler installed just drops it — this can never kill a plain
            // `cat`. Goes through the same disposition-aware path `kill(2)`
            // uses, not a raw pend, so SA_RESTART and everything else already
            // hardened there applies here too.
            // Best effort: the resize already happened; a lost SIGWINCH only skips a repaint.
            let _ = super::signal::sys_kill(u64::from(pid), 28);
            0
        }
        // `box grab` (screen -d-style) distinguishes "already attached" —
        // pass `force` to detach the previous holder — from every other
        // failure (unknown pid, permission denied), which the syscall
        // boundary has never distinguished from each other.
        Err("Already attached") => EBUSY,
        Err(_) => ESRCH,
    }
}

/// A box's mount namespace is composed **entirely from outside**, by box 0,
/// before anything runs in it (`MOUNT_IN_NS`). A boxed process may not change
/// it: not add a mount, not remove one, not re-root itself.
///
/// The reason is that a mount table is the box's whole view of the filesystem.
/// Anything a box can mount, it can mount *over* — its own `/proc`, a directory
/// its supervisor is watching, the path another process resolves against — and
/// a box that can shadow paths inside itself is a box whose isolation is
/// described by whatever it did last, not by what its creator set up. Composing
/// the namespace once, from the outside, keeps that description fixed.
///
/// It also means a container cannot build a container: assembling an OCI root
/// needs an overlay mount, and no box can mount at all. Nested **boxes** still
/// exist — they are process/network grouping — but nested OCI images do not.
#[cfg(feature = "sc-containers")]
fn mount_permit() -> Option<akuma_primitives::HostRoot> {
    // Host box and uid 0: a host process that dropped privileges cannot
    // rearrange the mount table either. The token is what the mount effects take.
    akuma_exec::process::host_root()
}

/// Map a mount-table error to its Linux errno. The arms used to fold
/// everything into `EINVAL`, which made `mount` report nonsense for the two
/// cases scripts actually branch on: table full (`ENOMEM`) and target already
/// mounted (`EBUSY`) — `docs/archive/MOUNT_MISSING_SYSCALLS.md` §3.11.
fn mount_errno(e: akuma_vfs_glue::FsError) -> Errno {
    match e {
        akuma_vfs_glue::FsError::NoSpace => Errno::ENOMEM,
        akuma_vfs_glue::FsError::AlreadyExists => Errno::EBUSY,
        akuma_vfs_glue::FsError::NotFound => Errno::ENOENT,
        akuma_vfs_glue::FsError::NotADirectory => Errno::ENOTDIR,
        akuma_vfs_glue::FsError::ReadOnly => Errno::EROFS,
        _ => Errno::EINVAL,
    }
}

/// `mount_setattr(dirfd, path, flags, attr, size)`.
///
/// The read-only bit is the one attribute this VFS stores, and it goes where `mount(MS_REMOUNT)` puts it: the
/// caller's private namespace for its builder, the global table for the host, `EPERM` for anyone else. With
/// `AT_RECURSIVE` it applies to every mount below the target too. `NOSUID`, `NODEV`, `NOEXEC`, the access-time
/// bits and `NOSYMFOLLOW` are accepted and not stored (no mount here records them; devices are served by path).
/// `MOUNT_ATTR_IDMAP` is `EINVAL`. A propagation type is accepted (a private namespace shares no subtree).
/// bubblewrap 0.13 sets its bind mounts' flags this way, with no fallback (`docs/archive/BWRAP_013_OPENAT2.md`).
pub(super) fn sys_mount_setattr(dirfd: i32, path_ptr: UserAddr, flags: u32, attr_ptr: UserAddr, size: usize) -> SysResult {
    use akuma_syscalls_linux::flags::mount_attr::{MOUNT_ATTR_ALL, MOUNT_ATTR_IDMAP, MOUNT_ATTR_RDONLY, MountAttr};
    const AT_SYMLINK_NOFOLLOW: u32 = 0x100;
    const AT_NO_AUTOMOUNT: u32 = 0x800;
    const AT_EMPTY_PATH: u32 = 0x1000;
    const AT_RECURSIVE: u32 = 0x8000;
    const PROPAGATION: [u64; 5] = [0, 1 << 17, 1 << 18, 1 << 19, 1 << 20];
    if flags & !(AT_SYMLINK_NOFOLLOW | AT_NO_AUTOMOUNT | AT_EMPTY_PATH | AT_RECURSIVE) != 0 {
        return Err(Errno::EINVAL);
    }
    let attr: MountAttr = super::fs::read_extensible(attr_ptr, size)?;
    if (attr.attr_set | attr.attr_clr) & !MOUNT_ATTR_ALL != 0
        || attr.attr_set & MOUNT_ATTR_IDMAP != 0
        || !PROPAGATION.contains(&attr.propagation)
    {
        return Err(Errno::EINVAL);
    }
    let raw = copy_from_user_str(path_ptr.get(), 4096)?;
    if raw.is_empty() && flags & AT_EMPTY_PATH == 0 {
        return Err(Errno::ENOENT);
    }
    let mut target = super::fs::resolve_path_at(dirfd, &raw)?;
    if flags & AT_SYMLINK_NOFOLLOW == 0 {
        target = akuma_vfs_glue::resolve_symlinks(&target);
    }
    let rdonly = if attr.attr_set & MOUNT_ATTR_RDONLY != 0 {
        Some(true)
    } else if attr.attr_clr & MOUNT_ATTR_RDONLY != 0 {
        Some(false)
    } else {
        None
    };
    let recursive = flags & AT_RECURSIVE != 0;
    let result = if mount_permit().is_some() {
        akuma_vfs_glue::set_readonly(&target, rdonly, recursive)
    } else {
        #[cfg(feature = "sc-private-ns")]
        let ns = akuma_exec::process::ns_creator()
            .map(|tok| akuma_vfs_glue::private_ns_set_readonly(tok, &target, rdonly, recursive));
        #[cfg(not(feature = "sc-private-ns"))]
        let ns = None;
        match ns {
            Some(r) => r,
            None => return Err(Errno::EPERM),
        }
    };
    match result {
        Ok(_) => Ok(0),
        // Linux: the target is not a mount point.
        Err(akuma_vfs_glue::FsError::NotFound) => Err(Errno::EINVAL),
        Err(e) => Err(mount_errno(e)),
    }
}

pub(super) fn sys_mount(
    source_ptr: UserAddr,
    target_ptr: UserAddr,
    fstype_ptr: UserAddr,
    flags: u64,
    _data_ptr: UserAddr,
) -> SysResult {
    let source_ptr = source_ptr.get();
    let target_ptr = target_ptr.get();
    let fstype_ptr = fstype_ptr.get();
    let Some(root) = mount_permit() else {
        // The one boxed process that may mount: the builder of a private namespace, into that namespace only.
        #[cfg(feature = "sc-private-ns")]
        if let Some(tok) = akuma_exec::process::ns_creator() {
            return super::private_ns::mount(tok, UserAddr::new(source_ptr), UserAddr::new(target_ptr), UserAddr::new(fstype_ptr), flags);
        }
        // A mount refused inside a private namespace is worth a line: it is a locked namespace (after `pivot_root`)
        // and the caller is a program that expected to be able to mount.
        #[cfg(feature = "sc-private-ns")]
        if akuma_exec::box_registry::is_private_ns(caller_box_and_pid().0) {
            let target = copy_from_user_str(target_ptr, 256).unwrap_or_default();
            let fstype = if fstype_ptr != 0 { copy_from_user_str(fstype_ptr, 64).unwrap_or_default() } else { String::new() };
            let source = if source_ptr != 0 { copy_from_user_str(source_ptr, 256).unwrap_or_default() } else { String::new() };
            akuma_primitives::safe_print!(320, "[mount] denied in locked namespace: source={} target={} fstype={} flags=0x{:x}\n", source, target, fstype, flags);
        }
        if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
            akuma_primitives::safe_print!(128, "[mount] denied: boxed processes may not mount\n");
        }
        return Err(Errno::EPERM);
    };

    let target = copy_from_user_str(target_ptr, 256)?;
    let fstype = copy_from_user_str(fstype_ptr, 64)?;
    let source = if source_ptr != 0 {
        copy_from_user_str(source_ptr, 64)?
    } else {
        String::new()
    };

    // `MountNamespace::resolve` compares mount points literally, so an
    // un-normalized target ("/proc/", "/a/../proc") would register a mount point
    // no lookup can ever match — and would slip past the duplicate check that
    // keeps a box from shadowing its own root.
    let target = akuma_vfs_glue::canonicalize_path(&target);

    // Only box 0 reaches here, so this is always the global mount table.
    if flags & akuma_vfs::MS_REMOUNT != 0 {
        // Remount only flips stored flags; `fs`/`source` args are advisory.
        // Linux requires the target to already be a mount point.
        return match akuma_vfs_glue::remount(&target, flags) {
            Ok(()) => Ok(0),
            Err(e) => Err(mount_errno(e)),
        };
    }

    // A mount needs a directory to land on (Linux: `ENOTDIR`). Boot mounts
    // bypass this arm entirely, so this never gates `/` or `/proc` at boot.
    match akuma_vfs_glue::metadata(&target) {
        Ok(m) if m.is_dir => {}
        Ok(_) => return Err(Errno::ENOTDIR),
        Err(e) => return Err(mount_errno(e)),
    }

    let fs: alloc::sync::Arc<dyn akuma_vfs_glue::Filesystem> = match fstype.as_str() {
        "proc" => alloc::sync::Arc::new(akuma_vfs_glue::proc::ProcFilesystem::new()),
        "tmpfs" => alloc::sync::Arc::new(akuma_vfs::MemoryFilesystem::new()),
        #[cfg(feature = "ext3-qemu-write-test")]
        "ext3test" => {
            let Some(idx) = akuma_virtio::block::device_index_by_name(&source) else { return Err(Errno::ENODEV); };
            if flags & akuma_vfs::MS_RDONLY != 0 { return Err(Errno::EINVAL); }
            match akuma_vfs_glue::ext2::mount_qemu_write_test(idx, Some(16 * 1024 * 1024)) {
                Ok(fs) => fs,
                Err(_) => return Err(Errno::ENODEV),
            }
        }
        "ext2" | "ext3" | "ext4" => {
            // The source must name a registered block device (vdb, /dev/vdb, …).
            // The boot disk (vda) is deliberately mountable here too — it is
            // already mounted at `/`, so the duplicate check is the guard.
            let Some(idx) = akuma_virtio::block::device_index_by_name(&source) else {
                if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
                    akuma_primitives::safe_print!(128, "[mount] no such device: {}\n", source);
                }
                return Err(Errno::ENODEV);
            };
            // Runtime data disks get a small, fixed cache budget: the global
            // cap belongs to the root filesystem, and the cache never shrinks
            // (`docs/archive/MOUNT_MISSING_SYSCALLS.md` §5 Tier B).
            const DATA_DISK_CACHE_BYTES: usize = 16 * 1024 * 1024;
            let mode = if flags & akuma_vfs::MS_RDONLY != 0 {
                akuma_vfs_glue::ext2::MountMode::ReadOnly
            } else {
                akuma_vfs_glue::ext2::MountMode::ReadWrite
            };
            match akuma_vfs_glue::ext2::mount_device(idx, Some(DATA_DISK_CACHE_BYTES), mode) {
                Ok(fs) => fs,
                Err(_) => return Err(Errno::ENODEV), // no ext2 magic on that device
            }
        }
        _ => {
            if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
                akuma_primitives::safe_print!(128, "[mount] unsupported fstype: {}\n", fstype);
            }
            return Err(Errno::ENODEV);
        }
    };

    let recorded_source = if source.is_empty() {
        fstype.as_str()
    } else {
        source.as_str()
    };
    match akuma_vfs_glue::mount_with(root, &target, Some(recorded_source), flags, fs) {
        Ok(()) => Ok(0),
        Err(e) => Err(mount_errno(e)),
    }
}

/// Unmount a global mount. Real since 2026-08-24 (before, every caller got
/// `EPERM`, host included).
///
/// Box policy is unchanged — see [`mount_permit`]: a box may not take
/// mounts away any more than it may add them; the specific hazard for `/` is
/// that emptying a box's namespace makes `with_fs` fall back to the GLOBAL
/// mount table, handing the box the whole host filesystem. Two guards keep
/// that invariant intact here:
///
/// - the **global** `/` is never unmountable (`EBUSY`, like Linux);
/// - this arm only ever touches the global table — a box's namespace mounts
///   are composed from outside via `MOUNT_IN_NS` and torn down with the box.
pub(super) fn sys_umount2(target_ptr: UserAddr, _flags: i32) -> SysResult {
    let target_ptr = target_ptr.get();
    let Some(root) = mount_permit() else {
        #[cfg(feature = "sc-private-ns")]
        {
            let target = copy_from_user_str(target_ptr, 4096)?;
            if let Some(result) = super::private_ns::umount(&target) {
                return result;
            }
        }
        if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
            akuma_primitives::safe_print!(128, "[umount2] denied: boxed processes may not unmount\n");
        }
        return Err(Errno::EPERM);
    };
    let target = copy_from_user_str(target_ptr, 256)?;
    let target = akuma_vfs_glue::canonicalize_path(&target);
    if target == "/" {
        return Err(Errno::EBUSY);
    }
    match akuma_vfs_glue::unmount(root, &target) {
        Ok(()) => Ok(0),
        Err(e) => Err(mount_errno(e)),
    }
}

/// Build an `OverlayFs` from a `lowerdir=…,upperdir=…` option string.
///
/// Every layer becomes a `SubdirFs` over the **global** root filesystem, not the
/// box's — the layer store lives outside any container, and the box is only ever
/// handed the union. Each directory has to exist and be a directory: a typo that
/// silently produced an empty layer would surface much later as a missing file
/// inside the container, with nothing pointing back here.
#[cfg(feature = "sc-containers")]
fn build_overlay(data_ptr: UserAddr) -> Result<alloc::sync::Arc<dyn akuma_vfs_glue::Filesystem>, Errno> {
    let data_ptr = data_ptr.get();
    use akuma_isolation::overlay_fs::{OverlayFs, parse_options};

    if data_ptr == 0 {
        return Err(Errno::EINVAL);
    }
    let data = copy_from_user_str(data_ptr, 4096)?;

    let opts = parse_options(&data).map_err(|reason| {
        if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
            akuma_primitives::safe_print!(192, "[mount] overlay options rejected: {}\n", reason);
        }
        Errno::EINVAL
    })?;

    let root_fs = akuma_vfs_glue::get_root_fs().ok_or(Errno::ENODEV)?;

    let mut dirs = alloc::vec::Vec::with_capacity(opts.lowerdirs.len() + 1);
    dirs.push(akuma_vfs_glue::canonicalize_path(&opts.upperdir));
    for lower in &opts.lowerdirs {
        dirs.push(akuma_vfs_glue::canonicalize_path(lower));
    }

    let mut layers = alloc::vec::Vec::with_capacity(dirs.len());
    for dir in &dirs {
        if !akuma_vfs_glue::metadata(dir).is_ok_and(|m| m.is_dir) {
            if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
                akuma_primitives::safe_print!(192, "[mount] overlay layer missing: {}\n", dir);
            }
            return Err(Errno::ENOENT);
        }
        layers.push(alloc::sync::Arc::new(
            akuma_isolation::subdir_fs::SubdirFs::new(root_fs.clone(), dir),
        ) as alloc::sync::Arc<dyn akuma_vfs_glue::Filesystem>);
    }

    let upper = layers.remove(0);
    Ok(alloc::sync::Arc::new(OverlayFs::new(upper, layers)))
}

/// A bind mount for a box's namespace: the host directory named by the data
/// string, seen under the mount point. `bind-ro` refuses every mutation
/// (`EROFS`). It is a `SubdirFs` over the **global** root, like an overlay
/// layer, so `..` clamps at the bound directory and the box never sees outside it.
///
/// This is what a sandbox's `--bind`/`--ro-bind` maps onto. Directories only: a
/// mount needs a directory on both ends.
#[cfg(feature = "sc-containers")]
fn build_bind(data_ptr: UserAddr, read_only: bool) -> Result<alloc::sync::Arc<dyn akuma_vfs_glue::Filesystem>, Errno> {
    let data_ptr = data_ptr.get();
    if data_ptr == 0 {
        return Err(Errno::EINVAL);
    }
    let source = copy_from_user_str(data_ptr, 4096)?;
    let source = akuma_vfs_glue::canonicalize_path(&source);
    if !akuma_vfs_glue::metadata(&source).is_ok_and(|m| m.is_dir) {
        return Err(Errno::ENOTDIR);
    }
    let root_fs = akuma_vfs_glue::get_root_fs().ok_or(Errno::ENODEV)?;
    Ok(alloc::sync::Arc::new(if read_only {
        akuma_isolation::subdir_fs::SubdirFs::new_read_only(root_fs, &source)
    } else {
        akuma_isolation::subdir_fs::SubdirFs::new(root_fs, &source)
    }))
}

/// `pivot_root(new_root, put_old)` — see `private_ns`. Refused for everyone but the builder of a private namespace.
#[cfg(feature = "sc-private-ns")]
pub(super) fn sys_pivot_root(new_ptr: UserAddr, old_ptr: UserAddr) -> SysResult {
    super::private_ns::pivot_root(new_ptr, old_ptr)
}

pub(super) fn sys_mount_in_ns(box_id: u64, target_ptr: UserAddr, target_len: usize, fstype_ptr: UserAddr, fstype_len: usize, data_ptr: UserAddr) -> SysResult {
    let target_ptr = target_ptr.get();
    let fstype_ptr = fstype_ptr.get();
    let data_ptr = data_ptr.get();
    let Some(root) = akuma_exec::process::host_root() else {
        return Err(Errno::EPERM);
    };

    if target_len > 4096 || fstype_len > 64 { return Err(Errno::EINVAL); }
    if !validate_user_ptr(target_ptr, target_len) { return Err(Errno::EFAULT); }
    if !validate_user_ptr(fstype_ptr, fstype_len) { return Err(Errno::EFAULT); }

    let Ok(target_buf) = read_user_vec(target_ptr, target_len, 4096) else { return Err(Errno::EFAULT) };
    let Ok(fstype_buf) = read_user_vec(fstype_ptr, fstype_len, 64) else { return Err(Errno::EFAULT) };

    // Same reason as sys_mount: mount points are matched literally.
    let target = akuma_vfs_glue::canonicalize_path(core::str::from_utf8(&target_buf).unwrap_or(""));
    let fstype = core::str::from_utf8(&fstype_buf).unwrap_or("");

    // One of the machine's devices, at its own path: the mount is what lets the box open it.
    if fstype == "device" {
        return match akuma_vfs_glue::mount_device(root, box_id, &target) {
            Ok(()) => Ok(0),
            Err(akuma_vfs_glue::FsError::NotSupported) => Err(Errno::ENODEV),
            Err(_) => Err(Errno::EINVAL),
        };
    }

    let fs: alloc::sync::Arc<dyn akuma_vfs_glue::Filesystem> = match fstype {
        "proc" => alloc::sync::Arc::new(akuma_vfs_glue::proc::ProcFilesystem::new()),
        "tmpfs" => alloc::sync::Arc::new(akuma_vfs::MemoryFilesystem::new()),
        "overlay" => build_overlay(UserAddr::new(data_ptr))?,
        "bind" => build_bind(UserAddr::new(data_ptr), false)?,
        "bind-ro" => build_bind(UserAddr::new(data_ptr), true)?,
        _ => return Err(Errno::ENODEV),
    };

    // A box's namespace already has its `SubdirFs` jail at "/", and an overlay
    // root replaces that jail rather than stacking on it — `mount` would reject
    // the duplicate. Anywhere else, a duplicate really is a caller error.
    if target == "/" {
        // (A zombie does not count: a closed box's processes stay in the table
        // until their parent reaps them, which for an orphan is init — and a
        // name could otherwise never be reused.)
        // Re-rooting a box that is already running would move the filesystem
        // under processes that have paths and cwds resolved against the old one.
        // The legitimate caller does this between REGISTER_BOX and its first
        // spawn, so requiring the box to be empty costs nothing and takes the
        // whole class of live-swap games off the table. `replace_box_root` then
        // enforces that the root is still the pristine jail.
        if akuma_exec::process::list_processes().iter().any(|p| p.box_id == box_id && p.state != "zombie") {
            if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
                akuma_primitives::safe_print!(160, "[mount] refusing to re-root live box {}\n", box_id);
            }
            return Err(Errno::EPERM);
        }
        return match akuma_vfs_glue::replace_box_root(box_id, fs) {
            Ok(()) => Ok(0),
            Err(akuma_vfs_glue::FsError::PermissionDenied) => Err(Errno::EPERM),
            Err(e) => {
                // Worth naming rather than folding silently into `EINVAL`:
                // `FsError::NotFound` here means `register_box` never actually
                // ran for this `box_id` (its namespace was never created), a
                // real amd64 incident this print caught
                // (`docs/archive/AKUMA_AMD64_BOX_SPAWN_EXT.md`) — the caller
                // had sent `register_box`'s *AArch64* syscall number
                // unmodified and gotten a silent `ENOSYS` nothing checked.
                if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
                    akuma_primitives::safe_print!(128, "[mount] replace_box_root box={} err={:?}\n", box_id, e);
                }
                Err(Errno::EINVAL)
            }
        };
    }

    match akuma_vfs_glue::mount_in_namespace(root, box_id, &target, fs) {
        Ok(()) => Ok(0),
        Err(_) => Err(Errno::EINVAL),
    }
}
