use super::*;
use akuma_primitives::{GuardToggle, ToggledGuard};
// Both of these are only used by the smoltcp socket read/write arms: the module
// alias, and `libc_errno` for the positive-form error a socket call returns. The
// negated forms this file returns to userspace come from `super::*`
// (`akuma_primitives::errno::negated`).
#[cfg(feature = "smoltcp")]
use akuma_net::socket::{self, libc_errno};

/// The `no-bkl-vfs` carve-out (Phase 4 of
/// docs/archive/BKL_FINE_GRAINED_LOCKING_PLAN.md), as a [`GuardToggle`] marker.
///
/// Correctness rests on the state these syscalls mutate already carrying its own
/// fine-grained locks — the per-process fd table (`SharedFdTable`'s `Spinlock`, every
/// access already wrapped in `with_irqs_disabled`), the mount table (`MOUNT_TABLE`,
/// released before any I/O in `with_fs`), the ext2 superblock/BGD
/// (`Ext2Filesystem::state` RwSpinlock), the block cache
/// (`Ext2Filesystem::block_cache` Spinlock), and the block device (`BLOCK_DEVICE`
/// Spinlock) — so the BKL is redundant for them; dropping it lets non-fs work on
/// other cores proceed in parallel.
///
/// The runtime toggle lets a boot image with the feature compiled in still A/B
/// against the BKL-held path without a rebuild; [`ToggledGuard`] states the latching
/// discipline that makes such a flip safe mid-syscall.
pub(super) struct VfsBkl;

impl GuardToggle for VfsBkl {
    const COMPILED_IN: bool = cfg!(kernel_bkl_smp);
    #[inline]
    fn enabled() -> bool {
        #[cfg(kernel_bkl_smp)]
        {
            akuma_bkl::policy::vfs_bkl_drop_enabled()
        }
        #[cfg(not(kernel_bkl_smp))]
        {
            false
        }
    }
    #[inline]
    fn enter() {
        akuma_exec::bkl::dropped_window_open();
    }
    #[inline]
    fn exit() {
        akuma_exec::bkl::dropped_window_close();
    }
}

/// RAII guard that runs a VFS syscall **without** the Big Kernel Lock.
///
/// Constructed at the top of each fs syscall: `new()` DROPS the BKL so this core
/// runs the syscall concurrently with peer cores, and `drop()` RE-ACQUIRES it on
/// every return path, keeping the syscall wrapper's single `leave_kernel`
/// (`rust_sync_el0_handler` in exceptions.rs) balanced.
///
/// `new_if(on_disk)` takes the guard only where the on-disk work spans a whole
/// function rather than sitting in one `match` arm (`sys_write`'s per-chunk loop,
/// `sys_lseek`'s `update_fd` closure). It mirrors how `sys_sendto` routes pipe-backed
/// fds *before* taking `NetBklGuard`: an fd that isn't a real file (tty, pipe, socket,
/// eventfd, `/dev/null`) must keep the BKL, since its path touches terminal/pipe state
/// this carve-out has not audited.
pub(super) type VfsBklGuard = ToggledGuard<VfsBkl>;

/// The `no-bkl-drivers` carve-out (Phase 6 of
/// docs/archive/BKL_FINE_GRAINED_LOCKING_PLAN.md), as a [`GuardToggle`] marker.
///
/// Covers the device-driver syscall paths — `sys_getrandom`, the `DevUrandom` arm of
/// `sys_read`/`sys_pread64`, and the `DevDsp` arm of `sys_write`. (The `sys_fb_*`
/// framebuffer syscalls were the fourth until 2026-08-31 —
/// `docs/archive/FRAMEBUFFER_REMOVED.md`.) Correctness rests on each driver's state
/// already carrying its own fine-grained Spinlock — `RNG_DEVICE` (virtio-rng,
/// `src/rng.rs`) and `SOUND_DEVICE` (virtio-sound, `src/audio.rs`) — so the BKL
/// is redundant for them. The block device
/// (`BLOCK_DEVICE`) and network device (`NETWORK`) are already BKL-free via
/// `no-bkl-vfs` / `no-bkl-network`; this window covers the remaining drivers.
///
/// All virtio devices in this kernel are **polling-based** (no virtio IRQ handlers are
/// registered — only the timer IRQ 27), so device I/O is a synchronous busy-wait under
/// the driver's Spinlock, not an interrupt-driven completion. The BKL-drop lets peer
/// cores run while this core polls. Like [`MmBkl`](super::mem::MmBkl), none of the
/// driver Spinlocks need to know a BKL-free window is calling them — their acquisition
/// is already unconditional.
pub(super) struct DriverBkl;

impl GuardToggle for DriverBkl {
    const COMPILED_IN: bool = cfg!(kernel_bkl_smp);
    #[inline]
    fn enabled() -> bool {
        #[cfg(kernel_bkl_smp)]
        {
            akuma_bkl::policy::drivers_bkl_drop_enabled()
        }
        #[cfg(not(kernel_bkl_smp))]
        {
            false
        }
    }
    #[inline]
    fn enter() {
        akuma_exec::bkl::dropped_window_open();
    }
    #[inline]
    fn exit() {
        akuma_exec::bkl::dropped_window_close();
    }
}

/// RAII guard that runs a device-driver syscall **without** the Big Kernel Lock.
/// See [`DriverBkl`] for what makes that safe.
pub(super) type DriverBklGuard = ToggledGuard<DriverBkl>;

/// Bounded, always-on diagnostic counter for `read()` returning EBADF.
///
/// A process calling `read()` on a descriptor that is *absent* from its fd
/// table is abnormal and is the exact symptom of a fork/CLOEXEC-handshake
/// fd-table bug — e.g. rustc's libstd `fork`+exec child-spawn, where the parent
/// reads its O_CLOEXEC error pipe and panics with
/// `the CLOEXEC pipe failed: ... Bad file descriptor`. Logging the first few
/// occurrences (with pid/tid/fd and the precise reason) localizes which fd
/// disappeared from which process without flooding the console on programs that
/// legitimately probe closed fds. See `docs/RUST_TOOLCHAIN.md`.
static READ_EBADF_TRACE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

fn trace_read_ebadf(reason: &str, fd: u64, buf_ptr: UserAddr) {
    let buf_ptr = buf_ptr.get();
    use core::sync::atomic::Ordering;
    if READ_EBADF_TRACE.fetch_add(1, Ordering::Relaxed) < 32 {
        let pid = akuma_exec::process::read_current_pid().unwrap_or(0);
        let tid = akuma_exec::threading::current_thread_id();
        akuma_primitives::safe_print!(
            192,
            "[read-ebadf] {} pid={} tid={} fd={} buf={:#x}\n",
            reason, pid, tid, fd, buf_ptr,
        );
    }
}

/// Hand out a descriptor on a raw block device. A raw read sees every file on the disk whatever its mode bits, so the effect
/// takes the proof that the caller is the host root.
fn install_block_device(
    _root: akuma_primitives::HostRoot,
    proc: &akuma_exec::process::Process,
    idx: u32,
    writable: bool,
    flags: u32,
) -> u32 {
    let fd = proc.alloc_fd(akuma_exec::process::FileDescriptor::BlockDev { idx, pos: 0, writable });
    if flags & akuma_exec::process::open_flags::O_CLOEXEC != 0 {
        proc.set_cloexec(fd);
    }
    fd
}

pub fn fs_error_to_errno(e: akuma_vfs_glue::FsError) -> Errno {
    use akuma_vfs_glue::FsError;
    match e {
        FsError::NotFound => Errno::ENOENT,
        // Linux uses EACCES for filesystem permission errors on open/access/etc.;
        // EPERM is reserved for capability-style "operation not permitted".
        FsError::PermissionDenied => Errno::EACCES,
        FsError::AlreadyExists => Errno::EEXIST,
        FsError::NotADirectory => Errno::ENOTDIR,
        FsError::NotAFile => Errno::EISDIR,
        FsError::DirectoryNotEmpty => Errno::ENOTEMPTY,
        FsError::NoSpace => Errno::ENOSPC,
        FsError::ReadOnly => Errno::EROFS,
        FsError::InvalidPath => Errno::EINVAL,
        FsError::IoError => Errno::EIO,
        FsError::Internal => Errno::EIO,
        FsError::TooManyOpenFiles => Errno::EMFILE,
        FsError::CrossDevice => Errno::EXDEV,
        FsError::TooManyLinks => Errno::EMLINK,
        FsError::TextBusy => Errno::ETXTBSY,
        _ => Errno::EIO,
    }
}

/// Why `path`, which an existence probe did not find, is not there.
///
/// `ENOTDIR` when it leads through something that is not a directory, `ENOENT` otherwise. Asked only after a miss, so a
/// path that is there pays nothing for it.
pub(super) fn missing(path: &str) -> Errno {
    match akuma_vfs_glue::metadata(path) {
        Err(akuma_vfs_glue::FsError::NotADirectory) => Errno::ENOTDIR,
        _ => Errno::ENOENT,
    }
}

/// The `*at(2)` base directory `raw_path` should be resolved against.
///
/// `Ok(None)` means `raw_path` is absolute and there is nothing to resolve it
/// against — the shape `sys_unlinkat`/`sys_mkdirat`/`sys_fchmodat` want, because
/// they hand the raw path straight on in that case.
///
/// Only fd-table and `cwd` reads happen here — no disk I/O — which is what lets
/// every caller build its base *before* entering the VFS BKL window and take the
/// `EBADF` early-outs without paying a BKL drop/reacquire
/// (`docs/archive/BKL_VFS_CARVE_OUT.md` §11.6).
///
/// # This is one answer where there used to be four
///
/// Eight sites open-coded the `AT_FDCWD` / `dirfd >= 0` / else ladder before
/// 2026-08-28, and they did not agree. For a **negative `dirfd` that is not
/// `AT_FDCWD`** they returned, variously:
///
/// | site | answer |
/// |---|---|
/// | `resolve_path_at` (the old helper), `sys_openat` | resolve against `/` — no error at all |
/// | `sys_newfstatat`, `sys_faccessat2`, `sys_fchmodat`, `sys_mkdirat`, `sys_unlinkat` | `EBADF` |
/// | `sys_statx` | `EINVAL` |
///
/// and for **no current process** they split three ways again: `/`, `ESRCH`
/// (`newfstatat`, `faccessat2`) and `EBADF` (`statx`, `fchmodat`, `mkdirat`,
/// `unlinkat`). So `openat(-5, "rel")` and `newfstatat(-5, "rel")` disagreed
/// about whether that is even an error — a real ABI divergence, not noise.
///
/// The answers here, and why:
///
/// * **A bad fd is `EBADF`** — 5 of the 8 already said so and it is what Linux
///   returns. `statx`'s `EINVAL` was the outlier; `openat`'s silent fallback to
///   `/` was the dangerous one, since it turned a bogus `dirfd` into a
///   *successful open of a different file*.
/// * **`AT_FDCWD` with no current process resolves against `/`**, and is not an
///   error. `EBADF` would be a lie: `AT_FDCWD` supplies no file descriptor to be
///   bad. This is the old helper's behaviour and the boot path depends on it —
///   a kernel thread has no `Process` and still opens relative paths.
/// * **A real `dirfd` with no current process is `EBADF`**, because there *is* an
///   fd and it cannot be resolved.
pub(super) fn dirfd_base(dirfd: i32, raw_path: &str) -> Result<Option<String>, Errno> {
    use akuma_syscalls_linux::flags::at::AT_FDCWD;

    if raw_path.starts_with('/') {
        return Ok(None);
    }
    if dirfd == AT_FDCWD {
        return Ok(Some(
            akuma_exec::process::current_process_shared()
                .map_or_else(|| String::from("/"), |proc| proc.cwd.get()),
        ));
    }
    if dirfd < 0 {
        return Err(Errno::EBADF);
    }
    let Some(proc) = akuma_exec::process::current_process_shared() else {
        return Err(Errno::EBADF);
    };
    match proc.get_fd(dirfd as u32) {
        Some(akuma_exec::process::FileDescriptor::File(f)) => Ok(Some(f.path)),
        _ => Err(Errno::EBADF),
    }
}

/// `/proc/self/fd/N/<rest>` (or `/proc/<own pid>/fd/N/<rest>`) rewritten to
/// `<path of fd N>/<rest>`; `None` when `path` is not of that shape or fd `N`
/// is not an open file/directory.
///
/// On Linux `/proc/self/fd/N` is a *magic link*: the walk continues from the
/// object fd `N` names, so `mkdir("/proc/self/fd/11/-root")` creates `-root`
/// inside the directory open as fd 11. Bun's recursive `mkdir` is built on
/// exactly that. Here the path fell through to procfs, which cannot create
/// entries and answered `EIO` — Claude Code's Bash tool died on
/// `EIO: i/o error, mkdir '/tmp/claude-0/-root'` before running anything
/// (`docs/archive/PROC_SELF_FD_PATH_PREFIX.md`). A bare `/proc/self/fd/N` (no
/// trailing component) is not rewritten: `openat` reopens those itself.
fn expand_own_proc_fd_prefix(path: &str) -> Option<String> {
    let rest = path.strip_prefix("/proc/")?;
    let (who, tail) = rest.split_once("/fd/")?;
    if who != "self" {
        let pid: u32 = who.parse().ok()?;
        if akuma_exec::process::read_current_pid() != Some(pid) {
            return None;
        }
    }
    let (n, sub) = tail.split_once('/')?;
    let n: u32 = n.parse().ok()?;
    let proc = akuma_exec::process::current_process_shared()?;
    match proc.get_fd(n) {
        Some(akuma_exec::process::FileDescriptor::File(f)) => {
            let mut out = String::from(f.path.trim_end_matches('/'));
            out.push('/');
            out.push_str(sub);
            Some(out)
        }
        _ => None,
    }
}

/// `raw_path` resolved against `dirfd` — [`dirfd_base`] plus the join.
///
/// An absolute path is canonicalized (`.`/`..` folded), which is what the old
/// helper did; the sites that used to spell this inline passed an absolute path
/// through raw, so `newfstatat("/a/../b")` now stats `/b` rather than the
/// literal string. `akuma_vfs_glue::resolve_mount` canonicalizes on the next line
/// either way, so this only changes what the *tracing* shows.
///
/// `pub` since the amd64 `openat` preamble resolves with it (4b batch 2d): its
/// own refusals have to be asked of the path [`openat_path`] will open, and a
/// second `AT_FDCWD` ladder in another kernel is exactly the drift this
/// function was written to end.
pub fn resolve_path_at(dirfd: i32, raw_path: &str) -> Result<String, Errno> {
    if let Some(expanded) = expand_own_proc_fd_prefix(raw_path) {
        return Ok(akuma_vfs_glue::canonicalize_path(&expanded));
    }
    let Some(base) = dirfd_base(dirfd, raw_path)? else {
        return Ok(akuma_vfs_glue::canonicalize_path(raw_path));
    };
    Ok(if raw_path == "." || raw_path.is_empty() {
        base
    } else {
        akuma_vfs_glue::resolve_path(&base, raw_path)
    })
}

/// [`resolve_path_at`] for a call that acts on the directory entry itself: links are followed up to the last
/// component, which is left alone. Looks at the disk, so call it inside the VFS window.
fn resolve_entry_at(dirfd: i32, raw_path: &str) -> Result<String, Errno> {
    resolve_path_at(dirfd, raw_path).map(akuma_vfs_glue::resolve_parent)
}

// `struct iovec`, `struct stat`, `struct statx_timestamp`, `struct statx` and
// `makedev` moved to `akuma-syscalls-linux` on 2026-08-27, along with the
// offset assertions that used to sit right here — they are the same
// assertions, checked by `cargo test` on the host instead of only by whatever
// build happened to compile this file. Re-exported so
// `crate::fs::Stat` (boot tests) and `super::fs::IoVec` (net.rs)
// keep their spelling.
pub use super::{IoVec, Stat, Statx, StatxTimestamp, makedev};


/// Fill `buf` from the machine's entropy source, for the `/dev/urandom` and
/// `/dev/random` read arms.
///
/// **The same seam `sys_getrandom` has, and for the same reason.** Naming
/// `akuma_virtio::rng` outright makes this `EIO` on every machine with no
/// virtio-rng device — which is every amd64 rig, whose entropy is `RDRAND`
/// (`akuma_primitives::rng`, registered from that kernel's boot). Reading
/// `/dev/urandom` is how a great deal of userspace seeds itself, so an `EIO`
/// there is not a missing feature, it is a program that exits.
///
/// `None` from the hook is "no source registered, use the device"; `Some(false)`
/// is "the registered source failed" and must **not** fall through to a device
/// that is not there — see `akuma_primitives::rng::fill_bytes`. Handing the
/// caller its zeroed buffer instead would be an entropy source that is not one.
fn dev_urandom_fill(buf: &mut [u8]) -> bool {
    match akuma_primitives::rng::fill_bytes(buf) {
        Some(ok) => ok,
        None => akuma_virtio::rng::fill_bytes(buf).is_ok(),
    }
}

/// The largest kernel buffer one `read`/`write`-family call bounces through.
///
/// A count above it is served short (pipes, ttys, sockets: a short read is
/// what they do anyway) or in chunks (files, `/dev/zero`, `/dev/urandom`).
const USER_BOUNCE_MAX: usize = 64 * 1024;

/// A zeroed kernel buffer of exactly `len` bytes, or `None` if the heap cannot
/// supply it.
///
/// **Never `alloc::vec![0u8; n]` with a length userspace chose.** That
/// allocation is infallible: a failure is `handle_alloc_error`, which under
/// `panic = "abort"` halts the kernel, and above `isize::MAX` it is a
/// "capacity overflow" panic before the allocator is even asked. Either way
/// one unprivileged `read(fd, buf, huge)` took the machine down. The caller
/// caps `len` first (`USER_BOUNCE_MAX`) and answers `ENOMEM` on `None`.
/// `net::alloc_net_bounce` is the same rule with a one-page fallback.
fn user_bounce(len: usize) -> Option<Vec<u8>> {
    let mut v = Vec::new();
    v.try_reserve_exact(len).ok()?;
    v.resize(len, 0);
    Some(v)
}

/// Fill `count` bytes at `buf_ptr` from `source`, one page at a time, and
/// return `count`: `/dev/zero` and `/dev/urandom`, which answer in full however
/// much is asked (`dd bs=1M` depends on it) without a kernel buffer that size.
fn fill_user(buf_ptr: UserAddr, count: usize, mut source: impl FnMut(&mut [u8]) -> bool) -> u64 {
    let buf_ptr = buf_ptr.get();
    let Some(mut page) = user_bounce(count.min(4096)) else { return ENOMEM };
    let mut done = 0usize;
    while done < count {
        let n = (count - done).min(page.len());
        if !source(&mut page[..n]) {
            return if done > 0 { done as u64 } else { EIO };
        }
        if copy_to_user(buf_ptr + done as u64, &page[..n]).is_err() {
            return if done > 0 { done as u64 } else { EFAULT };
        }
        done += n;
    }
    count as u64
}

/// `read` on `/dev/dsp`. The output tap (`akuma_oss::TAP`) reads the mixed
/// output, in whole 48 kHz S16_LE stereo frames; any other open reads the
/// microphone (`akuma_virtio_sound::capture`), and is `EINVAL` if there is none
/// or another open is recording. Waits like an HCI socket waits for a packet,
/// polling each millisecond.
#[cfg(feature = "sound")]
fn dsp_read(channel: u64, buf: UserAddr, count: usize, nonblock: bool) -> u64 {
    let mut chunk = [0u8; 1024];
    let want = count.min(chunk.len());
    let tap = akuma_virtio_sound::oss::is_tap(channel);
    loop {
        let got = if tap {
            akuma_virtio_sound::oss::tap_read(channel, &mut chunk[..want])
        } else {
            akuma_virtio_sound::capture::read(channel, &mut chunk[..want])
        };
        match got {
            None => return EINVAL,
            Some(0) => {}
            Some(n) => {
                return if copy_to_user(buf.get(), &chunk[..n]).is_err() { EFAULT } else { n as u64 };
            }
        }
        if nonblock {
            return EAGAIN;
        }
        if akuma_exec::process::should_interrupt_blocking_syscall() {
            return EINTR;
        }
        let now = akuma_primitives::clock::uptime_us();
        akuma_exec::threading::schedule_blocking(now + 1_000);
    }
}

pub fn sys_read(fd_num: u64, buf_ptr: UserAddr, count: usize) -> u64 {
    let buf_ptr = buf_ptr.get();
    // Per-stage fixed-cost attribution (`read-profile`; ZST otherwise). Created
    // before the first line of real work and committed only on the `File` arm —
    // see `crate::utils::read_profile`.
    let mut rec = crate::utils::read_profile::Rec::new();
    if !validate_user_ptr(buf_ptr, count) {
        if akuma_config::SYSCALL_DEBUG_PIPE_READ {
            let pid = akuma_exec::process::read_current_pid().unwrap_or(0);
            akuma_primitives::tprint!(
                192,
                "[pipe-read] EFAULT validate ptr pid={} fd={} buf={:#x} cnt={}\n",
                pid,
                fd_num,
                buf_ptr,
                count,
            );
        }
        return EFAULT;
    }
    rec.lap(crate::utils::read_profile::S_VALIDATE);
    // Deliberately scoped: `current_process_shared()` hands out `&'static Process`, but
    // that lifetime is not one the process table can honour across a blocking park. The
    // RETIRED + `PROCESS_RECLAIM_COOLDOWN_US` scheme bounds a *lookup-then-use* span of
    // microseconds; several arms below park in `schedule_blocking(u64::MAX)` for as long
    // as a pipe stays empty, and a peer core can retire and free the slot in between. So
    // bind the reference only long enough to clone the fd entry out of the table, keep
    // the pid as a scalar for the trace paths, and re-resolve at the few derefs that can
    // be reached after a park. See BKL_PHASE7F_OPTOUT_LIST.md §4.2.
    let (pid, fd) = {
        let Some(proc) = akuma_exec::process::current_process_shared() else {
            trace_read_ebadf("no-current-process", fd_num, UserAddr::new(buf_ptr));
            return EBADF;
        };
        let Some(fd) = proc.get_fd(fd_num as u32) else {
            trace_read_ebadf("fd-not-in-table", fd_num, UserAddr::new(buf_ptr));
            return EBADF;
        };
        (proc.pid, fd)
    };
    rec.lap(crate::utils::read_profile::S_FD);
    // A file not opened for reading (`O_WRONLY`, `O_PATH`) is `EBADF`, as on Linux
    // (`userspace/probes/forktest/c_stress/fdrefuse.c`).
    if let akuma_exec::process::FileDescriptor::File(ref f) = fd
        && !akuma_syscalls_linux::flags::open::may_read(f.flags)
    {
        return EBADF;
    }

    if akuma_config::SYSCALL_DEBUG_INFO_ENABLED && fd_num == 0 {
        akuma_primitives::safe_print!(128, "[syscall] read(stdin, count={})\n", count);
    }

    // Pseudo-terminals read through their own module: fixed buffers, no heap
    // copy of `count` (the arms below allocate one), and the pty's own
    // `VMIN`/`VTIME`, `O_NONBLOCK` and hangup answers.
    // A device its kernel serves itself (`chardev`).
    if let Some(r) = super::chardev::read(fd_num as u32, &fd, buf_ptr, count) {
        return r;
    }
    if let akuma_exec::process::FileDescriptor::BtHci { handle, .. } = fd {
        return super::bt::read(handle, UserAddr::new(buf_ptr), count, super::net::fd_is_nonblock(fd_num as u32));
    }
    #[cfg(feature = "sound")]
    if let akuma_exec::process::FileDescriptor::DevVmix { channel, .. } = fd {
        return dsp_read(channel, UserAddr::new(buf_ptr), count, super::net::fd_is_nonblock(fd_num as u32));
    }
    #[cfg(feature = "sound")]
    if let akuma_exec::process::FileDescriptor::DevDsp { capture } = fd {
        if !capture {
            return EINVAL; // a playback open; only the recording open reads
        }
        let id = akuma_virtio_sound::capture::DSP_ID;
        return dsp_read(id, UserAddr::new(buf_ptr), count, super::net::fd_is_nonblock(fd_num as u32));
    }
    match fd {
        akuma_exec::process::FileDescriptor::PtyMaster(n) => return super::pty::read(fd_num as u32, n, true, UserAddr::new(buf_ptr), count),
        akuma_exec::process::FileDescriptor::PtySlave(n) => return super::pty::read(fd_num as u32, n, false, UserAddr::new(buf_ptr), count),
        _ => {}
    }

    match fd {
        // `/dev/tty` reads take the exact Stdin path: same channel, same line
        // discipline, same canonical/echo handling. A pager holding both fd 0
        // (the content pipe) and a /dev/tty fd gets keyboard bytes here and
        // only here.
        akuma_exec::process::FileDescriptor::Stdin
        | akuma_exec::process::FileDescriptor::DevTty => {
            if akuma_exec::process::current_channel().is_none() {
                let count = count.min(USER_BOUNCE_MAX);
                let Some(mut temp) = user_bounce(count) else { return ENOMEM };
                let Some(proc) = akuma_exec::process::current_process_shared() else { return EBADF };
                let n = proc.read_stdin(&mut temp);
                if n > 0
                    && copy_to_user(buf_ptr, &temp[..n]).is_err() {
                        return EFAULT;
                    }
                if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
                    akuma_primitives::safe_print!(128, "[syscall] read(stdin) fallback returned {}\n", n);
                }
                return n as u64;
            }

            let count = count.min(USER_BOUNCE_MAX);
            let Some(mut kernel_buf) = user_bounce(count) else { return ENOMEM };
            // The `VTIME` timer of a non-canonical `VMIN == 0` read, armed on
            // the first pass that finds nothing.
            let mut vtime_deadline: Option<u64> = None;

            loop {
                // Re-resolve the channel every iteration rather than reusing the
                // `ch` captured before the loop: `box grab`/`sys_reattach` can
                // repoint this process's channel to a new one (e.g. a different
                // SSH session's) while a read is already parked here. Reusing the
                // stale `Arc` meant the wake fired correctly (the waker lives on
                // `terminal_state`, unaffected by reattach) but this loop kept
                // reading the abandoned old channel, which never receives the
                // reattached session's input — the reattached process looked
                // permanently hung despite `write_to_process_stdin` reporting
                // bytes accepted. See docs/archive/KNOWN_ISSUES.md #4.
                let ch = match akuma_exec::process::current_channel() {
                    Some(c) => c,
                    None => return 0,
                };

                // `is_pipe` selects raw pass-through (no canonical line
                // discipline, no echo) over cooked terminal input. A spawned
                // child whose stdin is a pipe (non-terminal channel — e.g. the
                // SSH-into-box bridge feeding commands to busybox) must NOT have
                // its input echoed/line-buffered as if it were a tty; that
                // corrupts the command stream. Treat non-terminal channels (and
                // closed stdin) as a raw pipe; only a real terminal is cooked.
                let is_pipe = ch.is_stdin_closed() || !ch.is_terminal();

                // A canonical terminal first hands out what the line discipline
                // already completed (one line per read, as on Linux) before it
                // touches the channel again — and caps what it reads from the
                // channel to what the discipline's queue is sized for.
                let mut want = count;
                if !is_pipe
                    && let Some(ref ts_lock) = akuma_exec::process::current_terminal_state()
                {
                    let mut ts = ts_lock.lock();
                    if ts.is_canonical() {
                        match ts.read_line(&mut kernel_buf[..count]) {
                            akuma_tty::CanonRead::Data(to_read) => {
                                drop(ts);
                                if copy_to_user(buf_ptr, &kernel_buf[..to_read]).is_err() {
                                    return EFAULT;
                                }
                                if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
                                    akuma_primitives::safe_print!(128, "[syscall] read(stdin) returned {} bytes from a ready line\n", to_read);
                                }
                                return to_read as u64;
                            }
                            akuma_tty::CanonRead::Eof => return 0,
                            akuma_tty::CanonRead::Empty => {}
                        }
                        want = count.min(akuma_tty::TerminalState::INGEST_CHUNK);
                    }
                }

                let n = ch.read_stdin(&mut kernel_buf[..want]);
                if n > 0 {
                    // Re-arm the `EPOLLET` `EPOLLIN` edge on every successful
                    // read, exactly like the `PipeRead`/`UnixSocket`/`Socket`
                    // arms above (see `epoll_on_fd_drained`'s doc comment and
                    // `docs/archive/TOKIO_PIPE_EPOLL_HANG.md`). This arm never
                    // called it before — an edge-triggered reader (mio, which
                    // is what crossterm's default backend uses to watch this
                    // exact fd for keyboard input) that drains this read and
                    // goes back to `epoll_wait` would see `new_bits == 0` for
                    // the *next* keystroke's edge and never wake for it.
                    super::poll::epoll_on_fd_drained(fd_num as u32);
                    if !is_pipe {
                        let term_state_lock = akuma_exec::process::current_terminal_state();
                        if let Some(ref ts_lock) = term_state_lock {
                            let mut ts = ts_lock.lock();

                            if ts.is_canonical() {
                                // `ingest` maps CR/NL, edits, echoes (through `ch`, no
                                // allocation) and reports the signals an `ISIG` key raised.
                                let ingest = match ts.ingest(&kernel_buf[..n], |e| ch.write(e)) {
                                    Ok(i) => i,
                                    Err(akuma_tty::NoMemory) => return ENOMEM,
                                };
                                let pgid = ts.foreground_pgid;
                                let session_pgid = ts.session_pgid;
                                let line = ts.read_line(&mut kernel_buf[..count]);
                                drop(ts);
                                // Delivered with the guard dropped: delivery can run a
                                // default terminate action, which closes descriptors.
                                for sig in ingest.signals.iter() {
                                    akuma_exec::process::kill_foreground_group(pgid, session_pgid, sig);
                                }
                                match line {
                                    akuma_tty::CanonRead::Data(to_read) => {
                                        if copy_to_user(buf_ptr, &kernel_buf[..to_read]).is_err() {
                                            return EFAULT;
                                        }
                                        if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
                                            akuma_primitives::safe_print!(128, "[syscall] read(stdin) returned {} bytes (canonical)\n", to_read);
                                        }
                                        return to_read as u64;
                                    }
                                    akuma_tty::CanonRead::Eof => return 0,
                                    akuma_tty::CanonRead::Empty => continue,
                                }
                            }
                            ts.map_cr_to_nl(&mut kernel_buf[..n]);
                            if let Some(echo_buf) = ts.echo_noncanon(&kernel_buf[..n]) {
                                if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
                                    akuma_primitives::safe_print!(128, "[syscall] read: echoing {} bytes\n", echo_buf.len());
                                }
                                ch.write(&echo_buf);
                            }
                        }
                    }

                    if copy_to_user(buf_ptr, &kernel_buf[..n]).is_err() {
                        return EFAULT;
                    }
                    if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
                        let mut snippet = [0u8; 32];
                        let sn_len = n.min(32);
                        snippet[..sn_len].copy_from_slice(&kernel_buf[..sn_len]);
                        for byte in &mut snippet[..sn_len] {
                            if *byte < 32 || *byte > 126 { *byte = b'.'; }
                        }
                        let snippet_str = core::str::from_utf8(&snippet[..sn_len]).unwrap_or("...");
                        akuma_primitives::safe_print!(128, "[syscall] read(stdin) returned {} bytes \"{}\"\n", n, snippet_str);
                    }
                    return n as u64;
                }

                if ch.is_stdin_closed() {
                    if !is_pipe {
                        let term_state_lock = akuma_exec::process::current_terminal_state();
                        if let Some(ref ts_lock) = term_state_lock {
                            let mut ts = ts_lock.lock();
                            if ts.is_canonical() && ts.has_partial_line() {
                                ts.flush_partial_line();
                                if let akuma_tty::CanonRead::Data(to_read) = ts.read_line(&mut kernel_buf[..count]) {
                                    drop(ts);
                                    if copy_to_user(buf_ptr, &kernel_buf[..to_read]).is_err() {
                                        return EFAULT;
                                    }
                                    return to_read as u64;
                                }
                            }
                        }
                    }
                    if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
                        akuma_primitives::safe_print!(128, "[syscall] read(stdin) returned 0 (EOF)\n");
                    }
                    return 0;
                }

                // Non-canonical `VMIN == 0`: Linux's "return what there is" read.
                // With `VTIME == 0` it is a poll and returns 0 at once — before
                // the `O_NONBLOCK` check, because that is Linux's order too (an
                // empty `VMIN=0,VTIME=0` read is 0, never `EAGAIN`). With
                // `VTIME > 0` it waits at most that many tenths of a second.
                // This read used to block for the first byte regardless, so a
                // terminal program that set `VMIN=0` froze inside the kernel
                // (rio's fb platform, `AKUMA_AMD64_RIO_FBDEV_BUILD.md` finding
                // 2). `VMIN > 1` still returns at the first byte.
                if !is_pipe
                    && let Some(ts_lock) = akuma_exec::process::current_terminal_state()
                {
                    let vmin0 = akuma_exec::sync::lock_bounded(&ts_lock).raw_vmin0();
                    if let Some(vtime) = vmin0 {
                        if vtime == 0 {
                            return 0;
                        }
                        let now = akuma_primitives::clock::uptime_us();
                        let deadline = *vtime_deadline.get_or_insert_with(|| now + u64::from(vtime) * 100_000);
                        if now >= deadline {
                            return 0;
                        }
                    }
                }

                if akuma_exec::process::should_interrupt_blocking_syscall() {
                    return EINTR;
                }

                // Every other read arm (`PipeRead`, `UnixSocket`, `Socket`)
                // honours `O_NONBLOCK` here; this one never did — a caller
                // that set it (mio, for the same reason crossterm needs
                // `EPOLLET` semantics to work at all: an edge-triggered
                // reader must be able to drain to `EAGAIN`) got parked in
                // `schedule_blocking(u64::MAX)` regardless, indistinguishable
                // from a real hang. Re-arm the edge before handing back
                // `EAGAIN`, exactly as `PipeRead` does.
                if super::net::fd_is_nonblock(fd_num as u32) {
                    super::poll::epoll_on_fd_drained(fd_num as u32);
                    return EAGAIN;
                }

                let term_state_lock = if let Some(state) = akuma_exec::process::current_terminal_state() { state } else {
                    if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
                        akuma_primitives::safe_print!(128, "[syscall] read(stdin) no terminal state, EOF\n");
                    }
                    return 0;
                };

                // `lock_bounded` disables preemption only for a single `try_lock`
                // attempt, not across the whole (possibly contended, possibly
                // unbounded) wait — see docs/archive/TERM_POLL_INPUT_PREEMPTION_FIX.md
                // §9-§10.
                {
                    let thread_id = akuma_exec::threading::current_thread_id();
                    akuma_exec::sync::lock_bounded(&term_state_lock)
                        .set_input_waker(akuma_exec::threading::get_waker_for_thread(thread_id));
                }

                // Re-check AFTER registering the waker to close a lost-wakeup race:
                // stdin may have been closed (or data delivered) between the checks
                // above and registering the waker, in which case the wake already
                // fired to a not-yet-registered waker. Without this, a reader that
                // races `close_process_stdin` (e.g. `cat` over `ssh host cmd` when
                // the client closes stdin) parks forever. Re-loop instead of parking.
                if ch.is_stdin_closed() || ch.has_stdin_data() {
                    akuma_exec::sync::lock_bounded(&term_state_lock).take_input_waker();
                    continue;
                }

                match vtime_deadline {
                    Some(d) => akuma_exec::threading::schedule_blocking(d),
                    None => akuma_exec::threading::park_indefinitely(),
                }

                akuma_exec::sync::lock_bounded(&term_state_lock).take_input_waker();
            }
        }
        akuma_exec::process::FileDescriptor::File(ref f) => {
            // read(2) on a real file is the hot on-disk path — run it BKL-free, exactly
            // like the Socket arm below runs BKL-free under `no-bkl-network`. Scoped to
            // THIS arm on purpose: the Stdin arm parks in `schedule_blocking` while taking
            // non-IRQ-masked terminal-state locks, which this carve-out has not audited.
            let _vfs_bkl = VfsBklGuard::new();
            rec.lap(crate::utils::read_profile::S_BKL);
            // A regular-file read returns everything asked for, up to EOF, as on Linux: callers (the
            // JDK's jimage reader among them) take one `read` as the whole answer. The bounce buffer
            // is 64 KiB, so a larger request is served in chunks.
            let limit = 64 * 1024;
            let to_read = count.min(limit);
            let mut temp = alloc::vec![0u8; to_read];
            rec.lap(crate::utils::read_profile::S_ALLOC);

            let mut total = 0usize;
            let mut failure = None;
            while total < count {
                let want = (count - total).min(limit);
                match akuma_vfs_glue::fs::read_at_open_file(&f.path, f.file_key(), f.pos() + total, &mut temp[..want]) {
                    Ok(n) => {
                        if n > 0 {
                            if copy_to_user(buf_ptr + total as u64, &temp[..n]).is_err() {
                                if total == 0 { return EFAULT; }
                                break;
                            }
                            total += n;
                        }
                        if n < want { break; }
                    }
                    Err(e) => { failure = Some(e); break; }
                }
            }
            rec.lap(crate::utils::read_profile::S_FS);
            if total == 0 && let Some(e) = failure {
                return fs_error_to_errno(e).ret();
            }
            if total > 0 {
                rec.lap(crate::utils::read_profile::S_COPY);
                if let Some(proc) = akuma_exec::process::current_process_shared() {
                    proc.update_fd(fd_num as u32, |entry| if let akuma_exec::process::FileDescriptor::File(file) = entry { file.advance(total); });
                }
                rec.lap(crate::utils::read_profile::S_POS);
            }
            if akuma_config::SYSCALL_DEBUG_IO_ENABLED {
                akuma_primitives::safe_print!(256, "[syscall] read(fd={}, file={}, pos={}, req={}) = {}\n", fd_num, &f.path, f.pos(), count, total);
            }
            rec.commit(to_read);
            total as u64
        }
        akuma_exec::process::FileDescriptor::BlockDev { idx, pos, .. } => {
            // Raw block read (`docs/archive/RAW_BLOCK_DEVICE_FD.md`) — same BKL
            // discipline as the `File` arm above, since it's the same
            // underlying disk I/O `akuma_vfs_glue::ext2` drives.
            let _vfs_bkl = VfsBklGuard::new();
            match blockdev_read_at(idx, pos, UserAddr::new(buf_ptr), count) {
                Ok(n) => {
                    if n > 0
                        && let Some(proc) = akuma_exec::process::current_process_shared()
                    {
                        proc.update_fd(fd_num as u32, |entry| if let akuma_exec::process::FileDescriptor::BlockDev { pos, .. } = entry { *pos += n as u64; });
                    }
                    n as u64
                }
                Err(e) => e.ret(),
            }
        }
        #[cfg(feature = "smoltcp")]
        akuma_exec::process::FileDescriptor::Socket(idx) => {
            // read(2) on a TCP socket is sshd's hot recv path — run it BKL-free
            // like recvfrom (no-op guard unless no-bkl-network). `temp` is a
            // kernel bounce buffer; the copy_to_user below runs after the socket
            // ops, outside the socket locks.
            let _net_bkl = super::net::NetBklGuard::new();
            let limit = 64 * 1024;
            let to_read = count.min(limit);
            let mut temp = alloc::vec![0u8; to_read];
            let nonblock = super::net::fd_is_nonblock(fd_num as u32);
            let result = if socket::is_message_socket(idx) {
                super::net::recv_message(idx, &mut temp, nonblock).map(|(n, _)| n)
            } else {
                socket::socket_recv(idx, &mut temp, nonblock)
            };
            if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
                match &result {
                    Ok(n) => akuma_primitives::tprint!(128, "[sock] read fd={} req={} got={}\n", fd_num, count, n),
                    Err(e) if *e == akuma_net::socket::libc_errno::EAGAIN => {
                        akuma_primitives::tprint!(64, "[sock] read fd={} EAGAIN (drained)\n", fd_num);
                    }
                    Err(e) => akuma_primitives::tprint!(128, "[sock] read fd={} err={}\n", fd_num, i64::from(*e)),
                }
            }
            match result {
                Ok(n) => {
                    if n > 0
                        && copy_to_user(buf_ptr, &temp[..n]).is_err() {
                            return EFAULT;
                        }
                    // Reset EPOLLET edge after every successful TCP read. Go (and other callers
                    // using read() rather than recvfrom/recvmsg) do not always drain to EAGAIN
                    // before going back to epoll. Without this reset the EPOLLET "last_ready"
                    // stays set to EPOLLIN so the next poll sees new_bits=0 and fires no event,
                    // leaving the socket unread even though more data is buffered.
                    if !socket::is_message_socket(idx) {
                        super::poll::epoll_on_fd_drained(fd_num as u32);
                    }
                    n as u64
                }
                Err(e) => {
                    if e == akuma_net::socket::libc_errno::EAGAIN {
                        // Socket was drained — reset EPOLLET edge so next data arrival fires EPOLLIN.
                        super::poll::epoll_on_fd_drained(fd_num as u32);
                    }
                    (-i64::from(e)) as u64
                }
            }
        }
        akuma_exec::process::FileDescriptor::ChildStdout(child_pid) => {
            if let Some(ch) = akuma_exec::process::get_child_channel(child_pid) {
                let count = count.min(USER_BOUNCE_MAX);
                let Some(mut temp) = user_bounce(count) else { return ENOMEM };
                let nonblock = super::net::fd_is_nonblock(fd_num as u32);
                loop {
                    let n = ch.read(&mut temp);
                    if n > 0 {
                        if copy_to_user(buf_ptr, &temp[..n]).is_err() {
                            return EFAULT;
                        }
                        return n as u64;
                    }
                    if ch.has_exited() {
                        return 0; // EOF
                    }
                    if nonblock {
                        return EAGAIN;
                    }
                    if akuma_exec::process::should_interrupt_blocking_syscall() {
                        return EINTR;
                    }

                    // Block until data arrives or process exits
                    akuma_exec::threading::park_indefinitely();
                }
            }
            EBADF
        }
        // PipeRead: forktest_parent drains child stdout; correlate **`[pipe-read]`** / EFAULT with
        // **`[sigsegv-syscall] x8=63`** (`read`) — **`GO_FORKTEST_DEBUG.md`** Pattern 2.
        akuma_exec::process::FileDescriptor::PipeRead(pipe_id) => {
            let count = count.min(USER_BOUNCE_MAX);
            let Some(mut temp) = user_bounce(count) else { return ENOMEM };
            if akuma_config::SYSCALL_DEBUG_PIPE_READ {
                use core::sync::atomic::{AtomicU64, Ordering};
                static PIPE_READ_TRACE_SEQ: AtomicU64 = AtomicU64::new(0);
                let sample = akuma_config::SYSCALL_DEBUG_PIPE_READ_SAMPLE.max(1);
                let seq = PIPE_READ_TRACE_SEQ.fetch_add(1, Ordering::Relaxed);
                if seq.is_multiple_of(sample) {
                    let tid = akuma_exec::threading::current_thread_id();
                    akuma_primitives::tprint!(
                        224,
                        "[pipe-read] enter pid={} tid={} fd={} pipe={} buf={:#x} cnt={}\n",
                        pid,
                        tid,
                        fd_num,
                        pipe_id,
                        buf_ptr,
                        count,
                    );
                }
            }
            // O_NONBLOCK was ignored on this arm until 2026-08-17 — the sibling
            // `ChildStdout` and `UnixSocket` arms both honoured it, this one
            // parked in `schedule_blocking(u64::MAX)` instead. A reactor thread
            // that read a drained-but-still-open pipe therefore blocked *inside
            // the kernel* until the writer closed, stalling the whole runtime.
            // See `docs/archive/TOKIO_PIPE_EPOLL_HANG.md`.
            let nonblock = super::net::fd_is_nonblock(fd_num as u32);
            loop {
                let (n, eof) = super::pipe::pipe_read(pipe_id, &mut temp);
                if n > 0 {
                    if copy_to_user(buf_ptr, &temp[..n]).is_err() {
                        if akuma_config::SYSCALL_DEBUG_PIPE_READ {
                            akuma_primitives::tprint!(
                                224,
                                "[pipe-read] EFAULT copy_to_user pid={} fd={} pipe={} buf={:#x} copy_len={}\n",
                                pid,
                                fd_num,
                                pipe_id,
                                buf_ptr,
                                n,
                            );
                        }
                        return EFAULT;
                    }
                    // Re-arm the `EPOLLET` `EPOLLIN` edge, exactly as the socket
                    // read paths do (`epoll_on_fd_drained`'s own doc comment
                    // describes this hang for `EPOLLOUT`). Callers that do not
                    // drain to EAGAIN before returning to `epoll_pwait` — which
                    // is every `read_to_end` — would otherwise leave `last_ready`
                    // holding `EPOLLIN` and never see another edge.
                    super::poll::epoll_on_fd_drained(fd_num as u32);
                    return n as u64;
                }
                if eof {
                    return 0;
                }
                if nonblock {
                    // Drained with the writer still open: re-arm before handing
                    // back EAGAIN, or the arrival that follows fires no edge.
                    super::poll::epoll_on_fd_drained(fd_num as u32);
                    return EAGAIN;
                }
                if akuma_exec::process::should_interrupt_blocking_syscall() {
                    return EINTR;
                }
                let tid = akuma_exec::threading::current_thread_id();
                if !super::pipe::pipe_check_set_reader(pipe_id, tid) {
                    akuma_exec::threading::park_indefinitely();
                }
            }
        }
        // AF_UNIX endpoint. With a table entry, `read(2)` is `recv(fd, buf,
        // len, 0)`: the same record queue `recv` keys a `SOCK_SEQPACKET`/
        // `SOCK_DGRAM` socket off. Raw pipe bytes here desynced it from a
        // `send`, and a raw `write` left bytes no `recv` could see — std's
        // spawn reads its exec-error channel (a SEQPACKET pair) with `recv`,
        // which then spun with the BKL held or read the child's exit as EOF
        // (`docs/archive/UNIX_SOCKET_READ_WRITE_BYPASSED_RECORDS.md`).
        akuma_exec::process::FileDescriptor::UnixSocket { sock, .. } if sock != 0 => {
            if count == 0 {
                return 0; // recv with no buffer would consume a whole record
            }
            let count = count.min(1 << 20);
            let Some(mut temp) = user_bounce(count) else { return ENOMEM };
            let (n, _truncated) = super::unixsock::unix_recv(fd_num as u32, &mut temp, false, false);
            if (n as i64) > 0 && copy_to_user(buf_ptr, &temp[..n as usize]).is_err() {
                return EFAULT;
            }
            n
        }
        // A pre-table pipe pair (`sock == 0`): raw bytes from the `rx` pipe.
        akuma_exec::process::FileDescriptor::UnixSocket { rx, .. } => {
            let nonblock = super::net::fd_is_nonblock(fd_num as u32);
            let count = count.min(USER_BOUNCE_MAX);
            let Some(mut temp) = user_bounce(count) else { return ENOMEM };
            loop {
                let (n, eof) = super::pipe::pipe_read(rx, &mut temp);
                if n > 0 {
                    if copy_to_user(buf_ptr, &temp[..n]).is_err() {
                        return EFAULT;
                    }
                    // Same edge re-arm as the `PipeRead` arm — a socketpair is
                    // two pipes, and tokio's signal driver watches one of them
                    // edge-triggered.
                    super::poll::epoll_on_fd_drained(fd_num as u32);
                    return n as u64;
                }
                if eof {
                    return 0;
                }
                if nonblock {
                    super::poll::epoll_on_fd_drained(fd_num as u32);
                    return EAGAIN;
                }
                if akuma_exec::process::should_interrupt_blocking_syscall() {
                    return EINTR;
                }
                let tid = akuma_exec::threading::current_thread_id();
                if !super::pipe::pipe_check_set_reader(rx, tid) {
                    akuma_exec::threading::park_indefinitely();
                }
            }
        }
        #[cfg(feature = "sc-eventfd")]
        akuma_exec::process::FileDescriptor::SignalFd { mask } => {
            super::signalfd::signalfd_read(mask, UserAddr::new(buf_ptr), count, super::net::fd_is_nonblock(fd_num as u32))
        }
        #[cfg(feature = "sc-eventfd")]
        akuma_exec::process::FileDescriptor::EventFd(efd_id) => {
            if count < 8 { return EINVAL; }
            let nonblock = super::eventfd::eventfd_is_nonblock(efd_id) || super::net::fd_is_nonblock(fd_num as u32);
            loop {
                if let Ok(val) = super::eventfd::eventfd_read(efd_id) {
                    let temp = val.to_ne_bytes();
                    if copy_to_user(buf_ptr, &temp).is_err() {
                        return EFAULT;
                    }
                    // The counter is zero again (or one lower): the next write is a new
                    // edge, as with every other drained read.
                    super::poll::epoll_on_fd_drained(fd_num as u32);
                    return 8;
                }
                if nonblock { return EAGAIN; }
                if akuma_exec::process::should_interrupt_blocking_syscall() { return EINTR; }
                let tid = akuma_exec::threading::current_thread_id();
                super::eventfd::eventfd_add_poller(efd_id, tid);
                akuma_exec::threading::park_indefinitely();
            }
        }
        akuma_exec::process::FileDescriptor::DevNull => 0,
        akuma_exec::process::FileDescriptor::DevZero => {
            // /dev/zero: fill the user buffer with zero bytes and return count.
            fill_user(UserAddr::new(buf_ptr), count, |_| true)
        }
        akuma_exec::process::FileDescriptor::DevUrandom => {
            let _drv_bkl = DriverBklGuard::new();
            fill_user(UserAddr::new(buf_ptr), count, dev_urandom_fill)
        }
        #[cfg(feature = "rump")]
        akuma_exec::process::FileDescriptor::Tap { nonblock } => {
            // Pull one L2 frame. O_NONBLOCK → EAGAIN when none ready; otherwise
            // BLOCK cooperatively (yield to the scheduler, re-poll the tap) until a
            // frame arrives — so the rump virtif RX thread does a plain blocking
            // read() with no busy-wait. Akuma's net is poll-based (no RX IRQ), so
            // this mirrors how socket recv blocks (akuma-net wait_until).
            let count = count.min(USER_BOUNCE_MAX);
            let Some(mut temp) = user_bounce(count) else { return ENOMEM };
            let got = if nonblock {
                akuma_net::rump_tap::read_frame(&mut temp)
            } else {
                // Block until a frame (None timeout); None only on interrupt → EAGAIN.
                akuma_net::rump_tap::read_frame_blocking(&mut temp, None)
            };
            match got {
                Some(n) => {
                    if n > 0
                        && copy_to_user(buf_ptr, &temp[..n]).is_err() {
                            return EFAULT;
                        }
                    n as u64
                }
                None => EAGAIN,
            }
        }
        #[cfg(feature = "sc-timerfd")]
        akuma_exec::process::FileDescriptor::TimerFd(timer_id) => {
            let result = super::timerfd::timerfd_read(timer_id);
            if result == EAGAIN { return EAGAIN; }
            if count >= 8 && validate_user_ptr(buf_ptr, 8) {
                let temp = result.to_ne_bytes();
                if copy_to_user(buf_ptr, &temp).is_err() {
                    return EFAULT;
                }
                8
            } else { EINVAL }
        }
        #[cfg(feature = "sc-epoll")]
        akuma_exec::process::FileDescriptor::EpollFd(_) => EINVAL,
        // Catch-all for fd types that don't support read(2) — Linux returns EBADF.
        // This fires when an fd *exists* in the table but its type can't be read
        // (e.g. a PipeWrite end, a raw Socket, Stderr). A libstd spawn parent
        // reading its CLOEXEC handshake pipe should never land here; if it does,
        // it points at a wrong-direction/wrong-type fd (see RUST_TOOLCHAIN.md §4).
        other => {
            trace_read_ebadf("fd-type-not-readable", fd_num, UserAddr::new(buf_ptr));
            let _ = other;
            EBADF
        }
    }
}

/// `pread64(fd, buf, count, offset)`.
///
/// A descriptor with no file position (a pipe, socket, terminal, eventfd, a
/// kernel's own character device) is `ESPIPE`, and a file not opened for
/// reading is `EBADF`, as on Linux (`userspace/probes/forktest/c_stress/fdrefuse.c`).
/// `pub` since amd64's `pread64` delegates to it, behind the one answer that
/// kernel keeps: its unbound console descriptors, which are not in the table.
pub fn sys_pread64(fd_num: u32, buf_ptr: UserAddr, count: usize, offset: i64) -> u64 {
    let buf_ptr = buf_ptr.get();
    if offset < 0 { return EINVAL; }
    if !validate_user_ptr(buf_ptr, count) { return EFAULT; }
    let proc = match akuma_exec::process::current_process_shared() { Some(p) => p, None => return EBADF };
    let fd = match proc.get_fd(fd_num) { Some(e) => e, None => return EBADF };
    if let akuma_exec::process::FileDescriptor::File(ref f) = fd
        && !akuma_syscalls_linux::flags::open::may_read(f.flags)
    {
        return EBADF;
    }

    match fd {
        akuma_exec::process::FileDescriptor::File(ref f) => {
            let _vfs_bkl = VfsBklGuard::new();
            // Full count up to EOF, like `read` above (64 KiB bounce buffer, served in chunks).
            let limit = 64 * 1024;
            let mut temp = alloc::vec![0u8; count.min(limit)];
            let mut total = 0usize;
            let mut failure = None;
            while total < count {
                let want = (count - total).min(limit);
                match akuma_vfs_glue::fs::read_at_open_file(&f.path, f.file_key(), offset as usize + total, &mut temp[..want]) {
                    Ok(n) => {
                        if n > 0 {
                            if copy_to_user(buf_ptr + total as u64, &temp[..n]).is_err() {
                                if total == 0 { return EFAULT; }
                                break;
                            }
                            total += n;
                        }
                        if n < want { break; }
                    }
                    Err(e) => { failure = Some(e); break; }
                }
            }
            if total == 0 && let Some(e) = failure {
                return fs_error_to_errno(e).ret();
            }
            if akuma_config::SYSCALL_DEBUG_IO_ENABLED {
                akuma_primitives::safe_print!(256, "[syscall] pread64(fd={}, file={}, off={}, req={}) = {}\n", fd_num, &f.path, offset, count, total);
            }
            total as u64
        }
        akuma_exec::process::FileDescriptor::DevNull => 0,
        akuma_exec::process::FileDescriptor::DevZero => {
            fill_user(UserAddr::new(buf_ptr), count, |_| true)
        }
        akuma_exec::process::FileDescriptor::DevUrandom => {
            let _drv_bkl = DriverBklGuard::new();
            fill_user(UserAddr::new(buf_ptr), count, dev_urandom_fill)
        }
        akuma_exec::process::FileDescriptor::TimerFd(_) => EAGAIN,
        akuma_exec::process::FileDescriptor::EpollFd(_) => EINVAL,
        // At `offset`, leaving the descriptor's position alone, as `read` would
        // read at it.
        akuma_exec::process::FileDescriptor::BlockDev { idx, .. } => {
            let _vfs_bkl = VfsBklGuard::new();
            blockdev_read_at(idx, offset as u64, UserAddr::new(buf_ptr), count).map_or_else(akuma_primitives::errno::Errno::ret, |n| n as u64)
        }
        _ => ESPIPE
    }
}

/// Up to 64 KiB of block device `idx` from byte `pos` into user memory; `Ok(0)` at
/// or past its end (`dd` reading off the end). The caller holds the VFS BKL: this
/// is the disk I/O `akuma_vfs_glue::ext2` drives (`docs/archive/RAW_BLOCK_DEVICE_FD.md`).
/// The bounce buffer is allocated fallibly (`ENOMEM`).
fn blockdev_read_at(idx: u32, pos: u64, buf_ptr: UserAddr, count: usize) -> Result<usize, Errno> {
    let buf_ptr = buf_ptr.get();
    let capacity = akuma_virtio::block::with_device_at(idx as usize, |d| d.capacity_bytes()).unwrap_or(0);
    if pos >= capacity {
        return Ok(0);
    }
    let to_read = count.min(usize::try_from(capacity - pos).unwrap_or(usize::MAX)).min(64 * 1024);
    let mut temp = alloc::vec::Vec::new();
    temp.try_reserve_exact(to_read).map_err(|_| Errno::ENOMEM)?;
    temp.resize(to_read, 0u8);
    akuma_virtio::block::read_bytes_at(idx as usize, pos, &mut temp).map_err(|_| Errno::EIO)?;
    copy_to_user(buf_ptr, &temp).map_err(|_| Errno::EFAULT)?;
    Ok(to_read)
}

/// `data` onto block device `idx` at byte `pos`, cut short at its end; `ENOSPC` at
/// or past it. The caller holds the VFS BKL, as for [`blockdev_read_at`].
fn blockdev_write_at(idx: u32, pos: u64, data: &[u8]) -> Result<usize, Errno> {
    let capacity = akuma_virtio::block::with_device_at(idx as usize, |d| d.capacity_bytes()).unwrap_or(0);
    if pos >= capacity {
        return Err(Errno::ENOSPC);
    }
    let clamped = data.len().min(usize::try_from(capacity - pos).unwrap_or(usize::MAX));
    akuma_virtio::block::write_bytes_at(idx as usize, pos, &data[..clamped]).map_err(|_| Errno::EIO)?;
    Ok(clamped)
}

/// `pwrite64(fd, buf, count, offset)`: the refusals of [`sys_pread64`], for writing.
/// Ask `f`'s seals (`akuma_syscalls_mem::seals`) whether a change may proceed, handing the decision the file's
/// current size. `Ok` without a size lookup for a file that has no seals (anything but a memfd) or none set.
///
/// # Errors
/// The decision's errno, in syscall-return form; or the size lookup's.
pub(super) fn seal_check(
    f: &akuma_exec::process::KernelFile,
    decide: impl FnOnce(u32, u64) -> Result<(), u64>,
) -> Result<(), u64> {
    match f.seals() {
        None | Some(0) => Ok(()),
        Some(seals) => {
            let size = match akuma_vfs_glue::metadata_open_file(&f.path, f.file_key()) {
                Ok(m) => m.size,
                Err(e) => return Err(fs_error_to_errno(e).ret()),
            };
            decide(seals, size)
        }
    }
}

pub(super) fn sys_pwrite64(fd_num: u32, buf_ptr: UserAddr, count: usize, offset: i64) -> u64 {
    let buf_ptr = buf_ptr.get();
    if offset < 0 { return EINVAL; }
    if !validate_user_ptr(buf_ptr, count) { return EFAULT; }
    let proc = match akuma_exec::process::current_process_shared() { Some(p) => p, None => return EBADF };
    let fd = match proc.get_fd(fd_num) { Some(e) => e, None => return EBADF };
    if let akuma_exec::process::FileDescriptor::File(ref f) = fd
        && !akuma_syscalls_linux::flags::open::may_write(f.flags)
    {
        return EBADF;
    }
    if let akuma_exec::process::FileDescriptor::File(ref f) = fd
        && let Err(e) = seal_check(f, |seals, size| {
            akuma_syscalls_mem::seals::write(seals, (offset as u64).saturating_add(count as u64), size)
        })
    {
        return e;
    }

    match fd {
        akuma_exec::process::FileDescriptor::File(ref f) => {
            let _vfs_bkl = VfsBklGuard::new();
            // 64 KiB at a time: `count` is the caller's number, and one kernel
            // buffer of that size is an allocation the kernel cannot survive failing.
            let mut done = 0usize;
            while done < count {
                let Some(mut buf) = user_bounce((count - done).min(USER_BOUNCE_MAX)) else {
                    return if done > 0 { done as u64 } else { ENOMEM };
                };
                if copy_from_user(&mut buf, buf_ptr + done as u64).is_err() {
                    return if done > 0 { done as u64 } else { EFAULT };
                }
                // By inode, like `sys_pread64`: a file unlinked after `open` has no
                // path to write through.
                match akuma_vfs_glue::fs::write_at_open_file_or_path(&f.path, f.file_key(), offset as usize + done, &buf) {
                    Ok(0) => break,
                    Ok(n) => done += n,
                    Err(e) => return if done > 0 { done as u64 } else { fs_error_to_errno(e).ret() },
                }
            }
            done as u64
        }
        akuma_exec::process::FileDescriptor::DevNull | akuma_exec::process::FileDescriptor::DevUrandom | akuma_exec::process::FileDescriptor::DevZero => count as u64,
        // At `offset`, position untouched; at most 64 KiB, a short write like `read`'s.
        akuma_exec::process::FileDescriptor::BlockDev { idx, writable, .. } => {
            if !writable {
                return EBADF;
            }
            let _vfs_bkl = VfsBklGuard::new();
            let len = count.min(64 * 1024);
            let mut buf = alloc::vec::Vec::new();
            if buf.try_reserve_exact(len).is_err() {
                return ENOMEM;
            }
            buf.resize(len, 0u8);
            if copy_from_user(&mut buf, buf_ptr).is_err() {
                return EFAULT;
            }
            blockdev_write_at(idx, offset as u64, &buf).map_or_else(akuma_primitives::errno::Errno::ret, |n| n as u64)
        }
        _ => ESPIPE
    }
}

/// `sendfile(out_fd, in_fd, offset, count)`: copy up to `count` bytes from the regular file `in_fd` to `out_fd`.
///
/// Read through the same open-file path as `pread64`, 64 KiB at a time, and written with [`write_from`], so
/// `out_fd` may be anything `write` serves (a socket, pipe, terminal, pty or file). With `offset` non-null the copy
/// starts at `*offset`, `*offset` is advanced and `in_fd`'s position is not; with it null the copy starts at, and
/// advances, `in_fd`'s position. A short write ends the call. `in_fd` not a regular file, or `out_fd` opened
/// `O_APPEND`, is `EINVAL`; `in_fd` not readable is `EBADF`; a negative `*offset` is `EINVAL`.
pub fn sys_sendfile(out_fd: u32, in_fd: u32, offset_ptr: UserAddr, count: usize) -> u64 {
    use akuma_exec::process::FileDescriptor;
    const MAX_RW_COUNT: usize = 0x7fff_f000;
    let offset_ptr = offset_ptr.get();
    let count = count.min(MAX_RW_COUNT);
    let (f, out_append) = {
        let Some(proc) = akuma_exec::process::current_process_shared() else { return EBADF };
        let f = match proc.get_fd(in_fd) {
            Some(FileDescriptor::File(f)) => f,
            Some(_) => return EINVAL,
            None => return EBADF,
        };
        let out_append = match proc.get_fd(out_fd) {
            Some(FileDescriptor::File(o)) => o.flags & akuma_exec::process::open_flags::O_APPEND != 0,
            Some(_) => false,
            None => return EBADF,
        };
        (f, out_append)
    };
    if !akuma_syscalls_linux::flags::open::may_read(f.flags) {
        return EBADF;
    }
    if out_append {
        return EINVAL;
    }
    let mut pos = if offset_ptr != 0 {
        let mut off = 0i64;
        if copy_from_user(as_user_bytes_mut(core::slice::from_mut(&mut off)), offset_ptr).is_err() {
            return EFAULT;
        }
        if off < 0 {
            return EINVAL;
        }
        off as usize
    } else {
        f.pos()
    };
    let mut buf = alloc::vec::Vec::new();
    if buf.try_reserve_exact(count.min(64 * 1024)).is_err() {
        return ENOMEM;
    }
    buf.resize(count.min(64 * 1024), 0);
    let mut total = 0usize;
    let mut failure = 0u64;
    while total < count {
        let want = (count - total).min(buf.len());
        let read = {
            let _vfs_bkl = VfsBklGuard::new();
            akuma_vfs_glue::fs::read_at_open_file(&f.path, f.file_key(), pos, &mut buf[..want])
        };
        let n = match read {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) => {
                failure = fs_error_to_errno(e).ret();
                break;
            }
        };
        let w = write_from(u64::from(out_fd), WriteSrc::Kernel(&buf[..n]), n);
        if (w as i64) < 0 {
            failure = w;
            break;
        }
        let w = w as usize;
        total += w;
        pos += w;
        if w < n {
            break;
        }
    }
    if total == 0 && failure != 0 {
        return failure;
    }
    if offset_ptr != 0 {
        let off = pos as i64;
        if copy_to_user(offset_ptr, as_user_bytes(core::slice::from_ref(&off))).is_err() {
            return EFAULT;
        }
    } else if let Some(proc) = akuma_exec::process::current_process_shared() {
        proc.update_fd(in_fd, |entry| {
            if let FileDescriptor::File(file) = entry {
                file.advance(total);
            }
        });
    }
    total as u64
}

/// `write(fd, buf, count)`.
///
/// `pub` since the amd64 `write` preamble delegates to it (4b batch 3a), behind
/// two answers that kernel keeps: the serial console (this function's
/// `Stdout`/`Stderr` arm writes through a `ProcessChannel`, and no process on
/// that target has one) and the `O_ACCMODE` refusal the `File` arm below does
/// **not** make.
pub fn sys_write(fd_num: u64, buf_ptr: UserAddr, count: usize) -> u64 {
    let buf_ptr = buf_ptr.get();
    if !validate_user_ptr(buf_ptr, count) { return EFAULT; }
    write_from(fd_num, WriteSrc::User(buf_ptr), count)
}

/// Where a `write`'s bytes come from: the caller's memory, or a kernel buffer (`sendfile`'s, read from its `in_fd`).
#[derive(Clone, Copy)]
pub(crate) enum WriteSrc<'a> {
    /// A user address already validated for the whole count.
    User(u64),
    /// Kernel bytes, at least as many as the count.
    Kernel(&'a [u8]),
}

impl WriteSrc<'_> {
    /// Fill `dst` from `off` bytes into the source; `false` if a user copy faulted.
    pub(crate) fn copy_into(self, off: usize, dst: &mut [u8]) -> bool {
        match self {
            Self::User(p) => copy_from_user(dst, p + off as u64).is_ok(),
            Self::Kernel(b) => {
                dst.copy_from_slice(&b[off..off + dst.len()]);
                true
            }
        }
    }
}

/// `write(2)` on `fd_num` from `src`: every descriptor kind `write` serves, for `write` itself and for `sendfile`.
///
/// A kernel-served character device takes only user memory: from a kernel source it is `EINVAL`, Linux's answer
/// for an `out_fd` that cannot take the transfer.
pub(crate) fn write_from(fd_num: u64, src: WriteSrc<'_>, count: usize) -> u64 {
    // Scoped for the same reason as `sys_read`'s: the Stdout/pipe/unix arms below park in
    // `schedule_blocking(u64::MAX)` inside the per-chunk loop, and a `&'static Process`
    // may not outlive a park (BKL_PHASE7F_OPTOUT_LIST.md §4.2). Keep the pid as a scalar
    // for the trace paths; re-resolve at the derefs that can follow a park.
    let (pid, fd) = {
        let Some(proc) = akuma_exec::process::current_process_shared() else { return EBADF };
        match proc.get_fd(fd_num as u32) { Some(e) => (proc.pid, e), None => return EBADF }
    };
    // A file not opened for writing (`O_RDONLY`, `O_PATH`) is `EBADF`, as on Linux.
    if let akuma_exec::process::FileDescriptor::File(ref f) = fd
        && !akuma_syscalls_linux::flags::open::may_write(f.flags)
    {
        return EBADF;
    }
    // A sealed memfd: checked against the offset the write would start at. Under `O_APPEND` that is the end.
    if let akuma_exec::process::FileDescriptor::File(ref f) = fd
        && let Err(e) = seal_check(f, |seals, size| {
            let start = if f.flags & akuma_exec::process::open_flags::O_APPEND != 0 { size } else { f.pos() as u64 };
            akuma_syscalls_mem::seals::write(seals, start.saturating_add(count as u64), size)
        })
    {
        return e;
    }

    // Pseudo-terminals: see the matching arm in `sys_read`.
    // A device its kernel serves itself (`chardev`).
    match src {
        WriteSrc::User(buf_ptr) => {
            if let Some(r) = super::chardev::write(fd_num as u32, &fd, buf_ptr, count) {
                return r;
            }
            if let akuma_exec::process::FileDescriptor::BtHci { handle, .. } = fd {
                return super::bt::write(handle, UserAddr::new(buf_ptr), count);
            }
        }
        WriteSrc::Kernel(_) if super::chardev::is_chardev(&fd) => return EINVAL,
        WriteSrc::Kernel(_) => {}
    }
    match fd {
        akuma_exec::process::FileDescriptor::PtyMaster(n) => return super::pty::write(fd_num as u32, n, true, src, count),
        akuma_exec::process::FileDescriptor::PtySlave(n) => return super::pty::write(fd_num as u32, n, false, src, count),
        _ => {}
    }

    // HDA OSS uses a fixed stack buffer before the generic allocating path.
    // Keep virtio-snd's existing write chunking and blocking behavior intact.
    #[cfg(feature = "sound")]
    if let akuma_exec::process::FileDescriptor::DevVmix { channel, .. } = fd
        && let Some(b) = akuma_virtio_sound::hda_backend::ops()
    {
        let _drv_bkl = DriverBklGuard::new();
        let mut buf = [0u8; 4096];
        let mut done = 0;
        let nonblock = super::net::fd_is_nonblock(fd_num as u32);
        while done < count {
            let n = (count - done).min(buf.len());
            if !src.copy_into(done, &mut buf[..n]) {
                return if done != 0 { done as u64 } else { EFAULT };
            }
            let (written, blocked) = match akuma_virtio_sound::oss::write_step_with_state(channel, &buf[..n]) {
                Ok(step) => step,
                Err(_) => return if done != 0 { done as u64 } else { EIO },
            };
            // Record a full queue before a fresh DMA observation can hide
            // the transition from epoll's edge-triggered bookkeeping.
            if written < n || blocked {
                super::poll::epoll_on_fd_write_blocked(fd_num as u32);
            }
            if written == 0 {
                if nonblock { return if done != 0 { done as u64 } else { EAGAIN }; }
                if akuma_exec::process::is_current_interrupted() {
                    return if done != 0 { done as u64 } else { EINTR };
                }
                (b.pause)();
                continue;
            }
            done += written;
            if nonblock && written < n { break; }
        }
        return done as u64;
    }

    // write(2) to a real file runs BKL-free. Unlike `sys_read`, the on-disk work here
    // isn't confined to one `match` arm — the match is *inside* the per-chunk loop, and
    // the O_APPEND `file_size` probe below already hits the VFS — so the guard spans the
    // function and is armed only for `File` fds (`new_if`). Every other fd kind (tty,
    // pipe, socket, /dev/*) keeps the BKL.
    let _vfs_bkl = VfsBklGuard::new_if(matches!(fd, akuma_exec::process::FileDescriptor::File(_) | akuma_exec::process::FileDescriptor::BlockDev { .. }));

    // For File descriptors, reserve the initial position now (before the loop) —
    // atomically read-and-advance, not a clone-then-write-back-later. `fd` is a
    // clone (`proc.get_fd()` above), so its own `.position` is only a snapshot;
    // two threads racing `write()` on the same fd (`CLONE_FILES` — any pair of
    // `clone_thread` siblings) could both read that same stale position and
    // corrupt each other's writes on disk. `reserve_write_pos` closes the gap by
    // reading and advancing the shared position in one lock hold, before any I/O
    // — see its doc comment for the reproduction. O_APPEND does not use it: the
    // `File` arm below asks the filesystem to append, which picks the offset
    // inside its own write lock (that race was real and lost writes; fixed
    // 2026-10-05). The size read here only seeds the published position.
    let mut write_pos = if let akuma_exec::process::FileDescriptor::File(ref f) = fd {
        if f.flags & akuma_exec::process::open_flags::O_APPEND != 0 {
            akuma_vfs_glue::fs::file_size(&f.path).unwrap_or(0) as usize
        } else {
            match akuma_exec::process::current_process_shared() {
                Some(p) => p.reserve_write_pos(fd_num as u32, count).unwrap_or_else(|| f.pos()),
                None => f.pos(),
            }
        }
    } else if let akuma_exec::process::FileDescriptor::BlockDev { pos, .. } = fd {
        // No `reserve_write_pos`-style upfront reservation — the one intended
        // consumer (`dd` onto the drop-off drive, `docs/archive/RAW_BLOCK_DEVICE_FD.md`)
        // is a single sequential writer; two processes racing writable fds on
        // the same unmounted device is unguarded, same as Linux raw block I/O.
        pos as usize
    } else {
        0
    };

    let chunk_size = count.min(64 * 1024);
    let mut kernel_buf = alloc::vec![0u8; chunk_size];
    let mut total_written = 0;
    
    while total_written < count {
        let remaining = count - total_written;
        let this_chunk = remaining.min(chunk_size);
        
        if !src.copy_into(total_written, &mut kernel_buf[..this_chunk]) {
            if total_written > 0 { return total_written as u64; }
            return EFAULT;
        }
        
        let buf_slice = &kernel_buf[..this_chunk];
        
        let written = match fd {
            akuma_exec::process::FileDescriptor::Stdout | akuma_exec::process::FileDescriptor::Stderr
            | akuma_exec::process::FileDescriptor::DevTty => {
                if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
                    if total_written == 0 {
                      akuma_primitives::safe_print!(96, "[OUT] pid={} fd={} len={}\n", pid, fd_num, count);
                    } else {
                    let display_len = this_chunk.min(64);
                    let mut snippet = [0u8; 64];
                    let n = display_len.min(snippet.len());
                    snippet[..n].copy_from_slice(&buf_slice[..n]);
                    for byte in &mut snippet[..n] {
                        if *byte < 32 || *byte > 126 { *byte = b'.'; }
                    }
                    let snippet_str = core::str::from_utf8(&snippet[..n]).unwrap_or("...");
                    akuma_primitives::tprint!(192, "[OUT] pid={} fd={} len={} \"{}\"\n", pid, fd_num, count, snippet_str);
                    }
                }

                if let Some(ch) = akuma_exec::process::current_channel() {
                    let translated_buf;
                    // ONLCR is a property of a terminal, so only a terminal
                    // channel translates (2026-10-09). This read only
                    // `is_stdin_closed`, which for an ssh *exec* session (no
                    // pty) is a race against the client's stdin EOF: every
                    // `write` before sshd processed it had `\n` -> `\r\n`
                    // applied, every one after did not. `dd bs=1M count=2`
                    // over `ssh host cmd` came back 1373 bytes long in 2 of 3
                    // runs — each newline of the first 1 MiB write doubled,
                    // none of the second — which is the "sshd corrupts a large
                    // stdout stream" open item in
                    // `docs/archive/AKUMA_AMD64_CHROMIUM_KERNEL_WORK.md`.
                    let data_to_write: &[u8] = if !ch.is_terminal() || ch.is_stdin_closed() {
                        buf_slice
                    } else if let Some(ts_lock) = akuma_exec::process::current_terminal_state() {
                        translated_buf = ts_lock.lock().translate_output(buf_slice);
                        &translated_buf
                    } else {
                        buf_slice
                    };

                    if ch.is_terminal() {
                        ch.write(data_to_write);
                    } else {
                        // Exec-channel (non-PTY) child: real backpressure instead of
                        // ProcessChannel::write's drop-oldest scrollback semantics — a
                        // producer that outruns the SSH bridge must block, not silently
                        // lose the middle of its output (see
                        // EXEC_CHANNEL_LARGE_OUTPUT_TRUNCATION.md). Write everything
                        // before returning rather than reporting a short write, since
                        // `data_to_write` may be a translated (expanded) copy that no
                        // longer lines up 1:1 with `this_chunk`, the raw byte count
                        // write(2) needs back — mirrors `pipe_write_all_blocking`.
                        let mut off = 0usize;
                        while off < data_to_write.len() {
                            let n = ch.write_bounded(&data_to_write[off..]);
                            if n > 0 {
                                off += n;
                                continue;
                            }
                            if akuma_exec::process::should_interrupt_blocking_syscall() {
                                if total_written > 0 { return total_written as u64; }
                                return EINTR;
                            }
                            let tid = akuma_exec::threading::current_thread_id();
                            if !ch.check_set_writer(tid) {
                                akuma_exec::threading::park_indefinitely();
                            }
                        }
                    }
                }
                
                if akuma_config::STDOUT_TO_KERNEL_LOG_COPY_ENABLED {
                    // Re-resolved: the backpressure loop just above can have parked.
                    if let Some(proc) = akuma_exec::process::current_process_shared() {
                        proc.write_stdout(buf_slice);
                    }
                }

                this_chunk as u64
            }
            akuma_exec::process::FileDescriptor::File(ref f) => {
                let is_append = f.flags & akuma_exec::process::open_flags::O_APPEND != 0;
                // `O_APPEND` asks the filesystem for "the end" inside its own
                // write lock, chunk by chunk, and learns where the chunk landed.
                // `write_pos` (the size read before this loop) is only a guess
                // for it: another appender can extend the file in between, and
                // writing at the guess overwrote that appender's bytes — two
                // `>>` loops of 150 lines left 298
                // (`docs/archive/AKUMA_AMD64_EXT2_CROSS_FILE_CORRUPTION.md` §5).
                let result = if is_append {
                    akuma_vfs_glue::fs::append_open_file(&f.path, f.file_key(), buf_slice).map(|(at, n)| {
                        write_pos = at;
                        n
                    })
                } else {
                    // By inode, like `sys_pread64`: a file unlinked after `open`
                    // (Chromium's temp and shared-memory files) has no path.
                    akuma_vfs_glue::fs::write_at_open_file_or_path(&f.path, f.file_key(), write_pos, buf_slice)
                };
                match result {
                    Ok(0) => {
                        // The chunk was non-empty, so zero accepted means a bounded
                        // sink that is currently full. On-disk files never land
                        // here (they report `NoSpace` as an error instead); the one
                        // producer is `/proc/<pid>/fd/0`, whose stdin buffer stopped
                        // dropping bytes to make room. Report progress if there is
                        // any, else EAGAIN — never fall through, because `written`
                        // of 0 leaves `total_written < count` and spins this loop
                        // forever inside the kernel.
                        //
                        // EAGAIN rather than blocking even on a blocking fd: the
                        // only in-tree writer is sshd's `bridge_process`, one loop
                        // that must keep draining the child's stdout in the same
                        // iteration to make the space it is waiting for. Parking it
                        // here is precisely the deadlock its own "make BOTH ends
                        // non-blocking" comment was written to avoid.
                        if total_written > 0 { return total_written as u64; }
                        return EAGAIN;
                    }
                    Ok(n) => {
                        write_pos += n;
                        // O_APPEND still needs `.position` published per chunk (its
                        // start point is re-derived from the live file size on the
                        // *next* write, not from this field, but readers like
                        // `lseek(SEEK_CUR)`/`fstat` expect it current). The plain
                        // case does NOT write `.position` here: `reserve_write_pos`
                        // already advanced it by the FULL `count` up front, before
                        // this chunk loop started, so doing it again here would
                        // double-advance and skip bytes. A short chunk write (n <
                        // this_chunk) simply leaves the unused tail of the
                        // reservation as a sparse hole rather than rewinding the
                        // shared position — see `reserve_write_pos`'s doc comment
                        // for why rewinding it would reopen the race this closes.
                        if is_append {
                            let new_pos = write_pos;
                            if let Some(proc) = akuma_exec::process::current_process_shared() {
                                proc.update_fd(fd_num as u32, |entry| if let akuma_exec::process::FileDescriptor::File(file) = entry {
                                    file.set_pos(new_pos);
                                });
                            }
                        }
                        n as u64
                    }
                    Err(e) => {
                        if total_written > 0 { return total_written as u64; }
                        return fs_error_to_errno(e).ret();
                    }
                }
            }
            akuma_exec::process::FileDescriptor::BlockDev { idx, writable, .. } => {
                if !writable {
                    if total_written > 0 { return total_written as u64; }
                    return EBADF;
                }
                let clamped = match blockdev_write_at(idx, write_pos as u64, &buf_slice[..this_chunk]) {
                    Ok(n) => n,
                    Err(e) => {
                        if total_written > 0 { return total_written as u64; }
                        return e.ret();
                    }
                };
                write_pos += clamped;
                let new_pos = write_pos as u64;
                if let Some(proc) = akuma_exec::process::current_process_shared() {
                    proc.update_fd(fd_num as u32, |entry| if let akuma_exec::process::FileDescriptor::BlockDev { pos, .. } = entry { *pos = new_pos; });
                }
                clamped as u64
            }
            #[cfg(feature = "smoltcp")]
            akuma_exec::process::FileDescriptor::Socket(idx) => {
                // write(2) on a TCP socket is sshd's hot send path — run it
                // BKL-free like sendto (no-op guard unless no-bkl-network).
                // `buf_slice` is a kernel bounce buffer, so no user-memory
                // fault can occur inside the socket locks.
                let _net_bkl = super::net::NetBklGuard::new();
                let nonblock = super::net::fd_is_nonblock(fd_num as u32);
                let result = if socket::is_message_socket(idx) {
                    match socket::udp_default_peer(idx) {
                        Some(peer) => socket::socket_send_udp(idx, buf_slice, peer),
                        None => Err(libc_errno::EDESTADDRREQ),
                    }
                } else {
                    socket::socket_send(idx, buf_slice, nonblock)
                };
                
                if akuma_config::SYSCALL_DEBUG_NET_ENABLED && total_written == 0 {
                    match &result {
                        Ok(n) => akuma_primitives::tprint!(96, "[TCP] write fd={} len={} sent={}\n", fd_num, count, n),
                        Err(e) => akuma_primitives::tprint!(96, "[TCP] write fd={} len={} err={}\n", fd_num, count, i64::from(*e)),
                    }
                }
                
                match result {
                    Ok(n) => {
                        // Short write == transmit buffer filled. Re-arm the
                        // EPOLLET edge so the drain counts as a fresh EPOLLOUT
                        // (see `epoll_on_fd_write_blocked`). write(2) is the
                        // send path Go and hyper take, not just sendto/sendmsg.
                        if n < buf_slice.len() {
                            super::poll::epoll_on_fd_write_blocked(fd_num as u32);
                        }
                        n as u64
                    }
                    Err(e) => {
                        if e == libc_errno::EAGAIN {
                            super::poll::epoll_on_fd_write_blocked(fd_num as u32);
                        }
                        if total_written > 0 { return total_written as u64; }
                        return (-i64::from(e)) as u64;
                    }
                }
            }
            akuma_exec::process::FileDescriptor::PipeWrite(pipe_id) => {
                // Pipes are capped at `PIPE_CAPACITY`, so a write can now come up short
                // or accept nothing at all — block and retry like write(2), rather than
                // reporting a 0-byte "success" that userspace reads as EOF-on-write.
                let nonblock = super::net::fd_is_nonblock(fd_num as u32);
                loop {
                    match super::pipe::pipe_write(pipe_id, buf_slice) {
                        Ok(0) => {
                            // Pipe buffer full. If we already wrote data in
                            // previous chunks, return that rather than blocking.
                            //
                            // Either way the caller is about to wait for room, so re-arm
                            // the `EPOLLET` `EPOLLOUT` edge first, as the socket send paths
                            // do (`epoll_on_fd_write_blocked`); the short-write half of the
                            // same rule is in the `Ok(n)` arm below
                            // (`docs/archive/PIPE_EPOLLOUT_EDGE_NEVER_REARMED.md`).
                            if total_written > 0 || nonblock {
                                super::poll::epoll_on_fd_write_blocked(fd_num as u32);
                            }
                            if total_written > 0 { return total_written as u64; }
                            if nonblock { return EAGAIN; }
                            if akuma_exec::process::should_interrupt_blocking_syscall() {
                                return EINTR;
                            }
                            let tid = akuma_exec::threading::current_thread_id();
                            if !super::pipe::pipe_check_set_writer(pipe_id, tid) {
                                akuma_exec::threading::park_indefinitely();
                            }
                            // After waking, retry pipe_write
                        }
                        Ok(n) => {
                            // A **short** write is the pipe filling up. tokio reads it as
                            // "buffer full", clears its write readiness and waits for the
                            // next `EPOLLOUT` edge without ever trying again to see
                            // `EAGAIN` — so the edge must be re-armed here, as the TCP
                            // arm does. Without it codex's write of a cell request into
                            // its code-mode host's stdin stopped mid-frame with the pipe
                            // empty, and codex's keepalive killed the host 40 s later.
                            if n < buf_slice.len() {
                                super::poll::epoll_on_fd_write_blocked(fd_num as u32);
                            }
                            break n as u64;
                        }
                        Err(e) => {
                            if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
                                akuma_primitives::safe_print!(128, "[syscall] write: PipeWrite fd={} pipe_id={} EPIPE ({} bytes)\n", fd_num, pipe_id, buf_slice.len());
                            }
                            if total_written > 0 { return total_written as u64; }
                            return (-i64::from(e)) as u64;
                        }
                    }
                }
            }
            // AF_UNIX endpoint with a table entry: `write(2)` is `send(fd, buf,
            // len, 0)`, so a framed socket's write is a record (see the read arm).
            akuma_exec::process::FileDescriptor::UnixSocket { sock, .. } if sock != 0 => {
                super::unixsock::unix_send(fd_num as u32, buf_slice, false)
            }
            // A pre-table pipe pair (`sock == 0`): raw bytes into the `tx` pipe.
            akuma_exec::process::FileDescriptor::UnixSocket { tx, .. } => {
                let nonblock = super::net::fd_is_nonblock(fd_num as u32);
                loop {
                    match super::pipe::pipe_write(tx, buf_slice) {
                        Ok(0) => {
                            // Re-arm `EPOLLOUT` before a short write or EAGAIN: the pipe arm above.
                            if total_written > 0 || nonblock {
                                super::poll::epoll_on_fd_write_blocked(fd_num as u32);
                            }
                            if total_written > 0 { return total_written as u64; }
                            if nonblock { return EAGAIN; }
                            if akuma_exec::process::should_interrupt_blocking_syscall() {
                                return EINTR;
                            }
                            let tid = akuma_exec::threading::current_thread_id();
                            if !super::pipe::pipe_check_set_writer(tx, tid) {
                                akuma_exec::threading::park_indefinitely();
                            }
                        }
                        Ok(n) => {
                            if n < buf_slice.len() {
                                super::poll::epoll_on_fd_write_blocked(fd_num as u32);
                            }
                            break n as u64;
                        }
                        Err(e) => {
                            if total_written > 0 { return total_written as u64; }
                            return (-i64::from(e)) as u64;
                        }
                    }
                }
            }
            #[cfg(feature = "sc-eventfd")]
            akuma_exec::process::FileDescriptor::EventFd(efd_id) => {
                if this_chunk < 8 { return EINVAL; } // Should enforce 8 byte writes
                // `buf_slice` is a `&[u8]` into a heap buffer, so it carries no u64
                // alignment; the old `ptr::read` of a `cast::<u64>()` was an aligned
                // read of a 1-aligned pointer. eventfd's ABI is native-endian.
                let mut val_bytes = [0u8; 8];
                val_bytes.copy_from_slice(&buf_slice[..8]);
                let val = u64::from_ne_bytes(val_bytes);
                if val == u64::MAX { return EINVAL; }
                if akuma_config::SYSCALL_DEBUG_NET_ENABLED {
                    akuma_primitives::tprint!(96, "[eventfd] write via fd={} id={} val={}\n", fd_num, efd_id, val);
                }
                // Every write to an eventfd is a fresh `EPOLLIN` EDGE on Linux (each one
                // does `wake_up_locked_poll(EPOLLIN)`). This kernel derives edges from
                // readiness *transitions*, and an eventfd nobody reads stays readable, so
                // without this only the first write ever counted: mio's `Waker` — the
                // cross-thread wake tokio uses to get a parked reactor thread to run a
                // task another thread just made runnable — writes and never reads, so
                // every wake after the first was SUPPRESSED. A multi-threaded tokio
                // client whose main thread consumes a body the worker reads stalled
                // after ~0.3 s with its socket buffer full (2026-10-02,
                // `nettest-reqwest stream …/drip`; nca's model streams hung the same way).
                // Re-armed BEFORE the write so the scan the write's wake triggers sees a
                // fresh edge rather than racing the reset.
                super::poll::epoll_on_fd_drained(fd_num as u32);
                match super::eventfd::eventfd_write(efd_id, val) {
                    Ok(()) => 8,
                    Err(e) => (-i64::from(e)) as u64,
                }
            }
            akuma_exec::process::FileDescriptor::DevNull | akuma_exec::process::FileDescriptor::DevUrandom | akuma_exec::process::FileDescriptor::DevZero => this_chunk as u64,
            #[cfg(feature = "rump")]
            akuma_exec::process::FileDescriptor::Tap { .. } => {
                // One write() == one L2 frame. Ethernet frames are <2 KB, so a
                // frame never exceeds the 64 KB chunk (single iteration).
                if let Ok(n) = akuma_net::rump_tap::write_frame(buf_slice) {
                    n as u64
                } else {
                    if total_written > 0 { return total_written as u64; }
                    return EIO;
                }
            }
            #[cfg(feature = "sound")]
            akuma_exec::process::FileDescriptor::DevDsp { .. } => {
                // Preserve the legacy virtio-snd blocking PCM path.
                let _drv_bkl = DriverBklGuard::new();
                if let Ok(n) = akuma_virtio_sound::play(buf_slice) { n as u64 } else {
                    if total_written > 0 { return total_written as u64; }
                    return EIO;
                }
            }
            _ => EBADF
        };

        // If write failed or returned error code (large positive u64)
        if (written as i64) < 0 {
            if total_written > 0 { return total_written as u64; }
            return written;
        }
        
        let written_usize = written as usize;
        total_written += written_usize;
        
        // If partial write, stop (short write)
        if written_usize < this_chunk {
            break;
        }
        
        // Special case: some FDs don't support chunking or offsets (like EventFd)
        // If we wrote something, checking FDs type to break might be complex.
        // Assuming file-like behavior.
    }
    
    total_written as u64
}

pub(super) fn sys_readv(fd_num: u64, iov_ptr: UserAddr, iov_cnt: usize) -> u64 {
    let iov_ptr = iov_ptr.get();
    let iov_size = iov_cnt * core::mem::size_of::<IoVec>();
    if !validate_user_ptr(iov_ptr, iov_size) { return EFAULT; }
    
    let mut kernel_iovs = alloc::vec![IoVec { iov_base: 0, iov_len: 0 }; iov_cnt];
    if copy_from_user(as_user_bytes_mut(&mut kernel_iovs), iov_ptr).is_err() {
        return EFAULT;
    }

    let mut total_read: u64 = 0;
    for iov in kernel_iovs.iter().take(iov_cnt) {
        if iov.iov_len == 0 { continue; }
        let n = sys_read(fd_num, UserAddr::new(iov.iov_base), iov.iov_len);
        if (n as i64) < 0 {
            if total_read == 0 { return n; }
            break;
        }
        total_read += n;
        if (n as usize) < iov.iov_len { break; }
    }
    if akuma_config::SYSCALL_DEBUG_IO_ENABLED {
        akuma_primitives::safe_print!(128, "[syscall] readv(fd={}, cnt={}) = {}\n", fd_num, iov_cnt, total_read);
    }
    total_read
}

/// Whether `writev` must stop after an iovec that wrote `written` of `want`.
///
/// **A short write ends the whole `writev`.** The tail of that iovec did not go
/// out; moving on to the next one splices it in directly after the truncated
/// bytes, and the caller — which learns only the total — resumes from there. The
/// result is a byte stream with a hole in the middle. On a socket that is silent
/// corruption of somebody else's protocol.
///
/// Short writes are routine on this kernel, not exceptional: `socket_send`
/// returns whatever fit in smoltcp's 16 KB TX buffer, and the net bounce buffer
/// degrades to a single page under memory pressure. Worse, `socket_send` ends
/// with a `poll()` that pushes the queued bytes onto the wire and frees TX
/// space — so the *next* iovec usually succeeds, which is what turns a dropped
/// tail into a splice rather than a harmless stall.
///
/// Redis writes replies through `writev` over many iovecs, so any reply larger
/// than the free TX window came out spliced; `redis-cli` reported it as
/// `Protocol error, got "\n" as reply type byte` — the byte it found where the
/// next reply should have started. `sys_readv` has always had the mirror guard;
/// `writev` was simply missed.
///
/// Pure so the rule is testable without an fd (`run_writev_short_write_tests`).
#[must_use]
pub const fn writev_stops_after(written: u64, want: usize) -> bool {
    written < want as u64
}

/// Boot-suite check for [`writev_stops_after`], in the same
/// pure-function-plus-boot-assert shape as `run_net_bounce_tests`.
///
/// It covers the decision, not the splice: staging a *real* short write that is
/// followed by an accepting one needs a peer draining the far end concurrently,
/// which the boot suite (single-threaded, no network) cannot do. The end-to-end
/// check is `scripts/redis_stream_integrity.py` against a live VM.
#[cfg(kernel_tests)]
pub fn run_writev_short_write_tests() {
    assert!(!writev_stops_after(4096, 4096), "a fully-written iovec must continue");
    assert!(writev_stops_after(10, 4096), "a short write must end the writev");
    assert!(writev_stops_after(0, 1), "writing nothing is short — do not skip ahead");
    assert!(!writev_stops_after(0, 0), "an empty iovec is complete, not short");
    // The exact shape that corrupted Redis replies: smoltcp's 16 KB TX window
    // truncating a larger iovec.
    assert!(writev_stops_after(16384, 65536), "a TX-window-bounded write must stop");
    akuma_primitives::console::print_str("[Test] writev_stops_at_short_write PASSED\n");
}

pub(super) fn sys_writev(fd_num: u64, iov_ptr: UserAddr, iov_cnt: usize) -> u64 {
    let iov_ptr = iov_ptr.get();
    let iov_size = iov_cnt * core::mem::size_of::<IoVec>();
    if !validate_user_ptr(iov_ptr, iov_size) { return EFAULT; }
    
    let mut kernel_iovs = alloc::vec![IoVec { iov_base: 0, iov_len: 0 }; iov_cnt];
    if copy_from_user(as_user_bytes_mut(&mut kernel_iovs), iov_ptr).is_err() {
        return EFAULT;
    }

    let mut total_written: u64 = 0;
    for iov in kernel_iovs.iter().take(iov_cnt) {
        if iov.iov_len == 0 { continue; }
        let written = sys_write(fd_num, UserAddr::new(iov.iov_base), iov.iov_len);
        if (written as i64) < 0 {
            if total_written == 0 { return written; }
            break;
        }
        total_written += written;
        if writev_stops_after(written, iov.iov_len) {
            break;
        }
    }
    if akuma_config::SYSCALL_DEBUG_IO_ENABLED {
        akuma_primitives::safe_print!(128, "[syscall] writev(fd={}, cnt={}) = {}\n", fd_num, iov_cnt, total_written);
    }
    total_written
}

/// The one iovec walk behind `preadv`/`pwritev`/`preadv2`/`pwritev2`.
///
/// The same short-transfer rule as `sys_readv`/`sys_writev` applies — a partial
/// transfer ends the whole call, because continuing would splice the next
/// iovec's bytes in where the truncated tail belonged (see
/// [`writev_stops_after`]). The difference here is that the offset advances by
/// what was actually transferred rather than by the file position, so each
/// chunk lands where the caller asked.
fn pvec_at(fd_num: u64, iov_ptr: UserAddr, iov_cnt: usize, offset: i64, write: bool) -> u64 {
    let iov_ptr = iov_ptr.get();
    if offset < 0 {
        return EINVAL;
    }
    let Some(iov_size) = iov_cnt.checked_mul(core::mem::size_of::<IoVec>()) else {
        return EINVAL;
    };
    if !validate_user_ptr(iov_ptr, iov_size) {
        return EFAULT;
    }

    let mut kernel_iovs = alloc::vec![IoVec { iov_base: 0, iov_len: 0 }; iov_cnt];
    if copy_from_user(as_user_bytes_mut(&mut kernel_iovs), iov_ptr).is_err() {
        return EFAULT;
    }

    let mut total: u64 = 0;
    let mut at = offset;
    for iov in kernel_iovs.iter().take(iov_cnt) {
        if iov.iov_len == 0 {
            continue;
        }
        let n = if write {
            sys_pwrite64(fd_num as u32, UserAddr::new(iov.iov_base), iov.iov_len, at)
        } else {
            sys_pread64(fd_num as u32, UserAddr::new(iov.iov_base), iov.iov_len, at)
        };
        if (n as i64) < 0 {
            // Report the error only if nothing has moved yet; otherwise the
            // caller must learn how far the transfer got.
            if total == 0 {
                return n;
            }
            break;
        }
        total += n;
        // An offset past i64::MAX is not reachable through any file this kernel
        // serves, but wrapping here would silently rewrite the start of the file.
        let Some(next) = at.checked_add(n as i64) else {
            break;
        };
        at = next;
        if writev_stops_after(n, iov.iov_len) {
            break;
        }
    }
    total
}

/// `RWF_NOAPPEND` (Linux 6.9+): do not honour `O_APPEND` for this write.
const RWF_NOAPPEND: u32 = 0x20;

/// `preadv`/`pwritev` (nr 69/70) and their `2` variants (nr 286/287).
///
/// musl only reaches `p{read,write}v2` when `flags` is nonzero — with no flags
/// it rewrites the call to `p{read,write}v`, or to plain `{read,write}v` when
/// the offset is -1 — so a build that lacked all four saw callers fall all the
/// way through to the dispatcher's `-ENOSYS` catch-all, which prints a line per
/// attempt. That is the `[ENOSYS] nr=287` console flood
/// (docs/archive/DEVBOX_ISSUES.md Issue 13): the write itself still succeeded
/// via a fallback, but every one of them paid a wasted syscall and a console
/// print, and console output is the expensive half under load.
///
/// `pos_h` is deliberately not a parameter. Linux reassembles the offset with
/// `pos_from_hilo(pos_h, pos_l)`, whose two 32-bit shifts of a 64-bit value make
/// `pos_h` contribute nothing on a 64-bit kernel; `pos_l` already carries the
/// whole offset. Naming it would invite someone to fold it in and break every
/// offset above 4 GB.
///
/// `flags` are the `RWF_*` set (`HIPRI`, `DSYNC`, `SYNC`, `NOWAIT`, `APPEND`,
/// `NOAPPEND`). Only `NOAPPEND` is accepted, and as a no-op: `pwrite64` here
/// never appends, so "honour the offset" is already what every positional
/// write does. Newer musl (Alpine 3.24) implements `pwrite(2)` as
/// `pwritev2(..., RWF_NOAPPEND)`, so refusing it failed 990 writes per
/// headless Chromium run — among them the browser's copy of font data, which
/// left every system-font glyph blank (2026-10-08, `pwv2probe.c`).
/// None of the others are implemented, and Linux's own answer for an unsupported
/// `RWF_*` bit is `EOPNOTSUPP` — not `EINVAL`, which would read as "bad
/// argument" and stop a caller from retrying without the flag.
pub(super) fn sys_pvec2(
    fd_num: u64,
    iov_ptr: UserAddr,
    iov_cnt: usize,
    pos_l: u64,
    flags: u32,
    write: bool,
) -> u64 {
    let iov_ptr = iov_ptr.get();
    if flags & !RWF_NOAPPEND != 0 {
        return EOPNOTSUPP;
    }
    // -1 means "use the file position", which is exactly readv/writev.
    if pos_l as i64 == -1 {
        return if write {
            sys_writev(fd_num, UserAddr::new(iov_ptr), iov_cnt)
        } else {
            sys_readv(fd_num, UserAddr::new(iov_ptr), iov_cnt)
        };
    }
    pvec_at(fd_num, UserAddr::new(iov_ptr), iov_cnt, pos_l as i64, write)
}

pub fn sys_fstatfs(fd: u32, buf_ptr: UserAddr) -> u64 {
    let buf_ptr = buf_ptr.get();
    // Resolve the fd's path to the mount it sits on and report that mount's
    // real statistics. Before 2026-08-24 this returned hardcoded fiction
    // (f_type=0xEF53, 65536 blocks) for every fd, so `df`-style tools sized
    // every filesystem identically (`docs/archive/MOUNT_MISSING_SYSCALLS.md`
    // §3.2). Non-file fds (pipes, sockets) have no path to resolve; Linux
    // reports their own pseudo-filesystem there, we report the root mount —
    // nothing in-tree branches on those.
    let Some(proc) = akuma_exec::process::current_process_shared() else { return ENOSYS; };
    let fd_path = match proc.get_fd(fd) {
        Some(akuma_exec::process::FileDescriptor::File(f)) => Some(f.path),
        Some(_) => None, // non-file fd: report the root mount (see doc comment)
        None => return EBADF,
    };
    let path = fd_path.unwrap_or_else(|| String::from("/"));
    match akuma_vfs_glue::stats_for_path(&path) {
        Ok(view) => statfs_into(&view, UserAddr::new(buf_ptr)),
        Err(e) => fs_error_to_errno(e).ret(),
    }
}

/// `statfs` magic numbers, keyed by `Filesystem::name()`. `memfs` is the
/// implementation behind every `tmpfs` mount, so it reports `TMPFS_MAGIC`
/// like Linux does.
fn fs_magic(name: &str) -> i64 {
    match name {
        "ext2" => 0xEF53,
        "proc" => 0x9FA0,
        "memfs" | "tmpfs" => 0x0102_1994,
        "overlay" => 0x794C_7630,
        "subdirfs" => 0x794C_7630, // jail under an overlay: report overlay
        _ => 0xADF5,
    }
}

/// Shared `statfs`/`fstatfs` writer: resolve a path to its mount's real
/// statistics (the old `fstatfs` returned hardcoded fiction for every fd —
/// `docs/archive/MOUNT_MISSING_SYSCALLS.md` §3.2).
pub(super) fn statfs_into(view: &akuma_vfs_glue::FsView, buf_ptr: UserAddr) -> u64 {
    let buf_ptr = buf_ptr.get();
    // The `120` was a literal beside a function-local struct nothing could
    // check it against; it is `size_of::<Statfs>()` now, asserted in
    // `akuma-syscalls-linux`.
    if !validate_user_ptr(buf_ptr, core::mem::size_of::<Statfs>()) {
        return EFAULT;
    }
    let bs = i64::from(view.stats.block_size);
    let st = Statfs {
        f_type: fs_magic(&view.fs_name),
        f_bsize: bs,
        f_blocks: view.stats.total_blocks as i64,
        f_bfree: view.stats.free_blocks as i64,
        f_bavail: view.stats.free_blocks as i64,
        f_files: 0,
        f_ffree: 0,
        f_fsid: [0, 0],
        f_namelen: 255,
        f_frsize: bs,
        f_flags: view.flags as i64,
        f_spare: [0; 4],
    };
    if write_user_val(buf_ptr, &st).is_err() {
        return EFAULT;
    }
    0
}

/// `statfs(2)` (nr 43) — resolve `path` the way file operations do and report
/// the mount it lands on.
///
/// A path that is not there is refused: the mount it would have been on is no answer to a question about the path.
pub fn sys_statfs(path_ptr: UserAddr, buf_ptr: UserAddr) -> SysResult {
    let path_ptr = path_ptr.get();
    let buf_ptr = buf_ptr.get();
    let raw_path = copy_from_user_str(path_ptr, 256)?;
    if raw_path.is_empty() {
        return Err(Errno::ENOENT);
    }
    let path = akuma_vfs_glue::resolve_symlinks(&resolve_path_at(akuma_syscalls_linux::flags::at::AT_FDCWD, &raw_path)?);
    if !akuma_vfs_glue::exists(&path) {
        return Err(missing(&path));
    }
    match akuma_vfs_glue::stats_for_path(&path) {
        Ok(view) => Ok(statfs_into(&view, UserAddr::new(buf_ptr))),
        Err(e) => Err(fs_error_to_errno(e)),
    }
}

/// `RLIMIT_NOFILE`, as both kernels report and enforce it.
const NOFILE: u64 = akuma_syscalls_linux::proc::rlimit::NOFILE_LIMIT;

/// Is `proc`'s table full, so a fresh descriptor would land at or past
/// [`NOFILE`]? A count, not "is the lowest free number `>= NOFILE`": the two
/// agree while no descriptor sits at or past the limit, and nothing here can
/// put one there (every `dup` target and `F_DUPFD` floor is bounded below).
fn fd_table_full(proc: &akuma_exec::process::Process) -> bool {
    proc.fds.table.lock().len() as u64 >= NOFILE
}

pub fn sys_dup(oldfd: u32) -> u64 {
    let proc = match akuma_exec::process::current_process_shared() { Some(p) => p, None => return ENOSYS };
    let entry = match proc.get_fd(oldfd) {
        Some(e) => e,
        None => return EBADF,
    };
    if fd_table_full(proc) {
        return EMFILE;
    }
    // One list, in `akuma_exec::process::clone_fd_refs`. This was a local
    // four-arm copy that had drifted: `EventFd` and `RumpSocket` are
    // refcounted but were handled only on the fork path, so a dup of
    // either produced an unreferenced alias and the first close
    // destroyed the object under the surviving fd.
    akuma_exec::process::clone_fd_refs(&entry);
    let newfd = proc.alloc_fd(entry);
    proc.clear_cloexec(newfd);
    // `O_NONBLOCK` belongs to the open file description on Linux, so the dup shares it. Here
    // it is keyed by fd number, so the dup gets a copy: without it tokio's signal driver, which
    // drains a `try_clone()` (a dup) of its non-blocking socketpair until `EAGAIN`, parked
    // forever on the second read (`docs/archive/DUP_LOST_O_NONBLOCK.md`).
    if proc.is_nonblock(oldfd) {
        proc.set_nonblock(newfd);
    }
    if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
        akuma_primitives::safe_print!(128, "[syscall] dup(oldfd={}) = {}\n", oldfd, newfd);
    }
    u64::from(newfd)
}

pub fn sys_dup3(oldfd: u32, newfd: u32, flags: u32) -> u64 {
    if oldfd == newfd { return EINVAL; }
    if u64::from(newfd) >= NOFILE { return EBADF; }
    let proc = match akuma_exec::process::current_process_shared() { Some(p) => p, None => return ENOSYS };
    let entry = match proc.get_fd(oldfd) {
        Some(e) => e,
        None => return EBADF,
    };

    if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
        let pid = proc.pid;
        akuma_primitives::safe_print!(128, "[syscall] dup3(oldfd={}, newfd={}, flags=0x{:x}) PID {}\n", oldfd, newfd, flags, pid);
    }

    // Increment refcount for the new entry BEFORE atomically swapping it in.
    // This must happen before swap_fd so the pipe isn't prematurely destroyed
    // if another thread closes oldfd between these two steps.
    // One list, in `akuma_exec::process::clone_fd_refs`. This was a local
    // four-arm copy that had drifted: `EventFd` and `RumpSocket` are
    // refcounted but were handled only on the fork path, so a dup of
    // either produced an unreferenced alias and the first close
    // destroyed the object under the surviving fd.
    akuma_exec::process::clone_fd_refs(&entry);

    // Atomically replace newfd and retrieve the old entry in one operation.
    // This prevents a TOCTOU race on shared fd tables (CLONE_FILES goroutines).
    let old_entry = proc.swap_fd(newfd, entry);

    if flags & akuma_exec::process::open_flags::O_CLOEXEC != 0 {
        proc.set_cloexec(newfd);
    } else {
        proc.clear_cloexec(newfd);
    }
    // `nonblock`, unlike `cloexec`, is a property of the open file description
    // dup2/dup3 shares between oldfd and newfd (real Linux: both fds report
    // the same O_NONBLOCK status afterward), but this table tracks it per raw
    // fd *number* — copy it explicitly or `newfd` keeps whatever its own,
    // unrelated previous occupant left behind.
    if proc.is_nonblock(oldfd) {
        proc.set_nonblock(newfd);
    } else {
        proc.clear_nonblock(newfd);
    }

    // Close the old entry AFTER inserting the new one.
    if let Some(old) = old_entry {
        match old {
            akuma_exec::process::FileDescriptor::PipeWrite(id) => super::pipe::pipe_close_write(id),
            akuma_exec::process::FileDescriptor::PipeRead(id) => super::pipe::pipe_close_read(id),
            akuma_exec::process::FileDescriptor::UnixSocket { rx, tx, sock } => {
                super::pipe::pipe_close_read(rx);
                super::pipe::pipe_close_write(tx);
                super::unixsock::unix_sock_close(sock);
            }
            akuma_exec::process::FileDescriptor::Socket(idx) => { akuma_net::socket::remove_socket(idx); }
            #[cfg(feature = "sc-eventfd")]
            akuma_exec::process::FileDescriptor::EventFd(efd_id) => {
                super::eventfd::eventfd_close(efd_id);
            }
            // `dup2(slave, 0)` over a pty descriptor is the commonest thing a
            // `login_tty` does; a missed release here leaks the pair.
            akuma_exec::process::FileDescriptor::PtyMaster(n) => super::pty::pty_close(n, true),
            akuma_exec::process::FileDescriptor::PtySlave(n) => super::pty::pty_close(n, false),
            _ => {}
        }
    }

    u64::from(newfd)
}

/// `openat(2)`, from a user pointer: copy the path, then [`openat_path`].
///
/// The split is what lets a second kernel put a **preamble** in front of this
/// arm without copying the user string twice. amd64's `fd::sys_openat` is that
/// preamble — the x86_64 -> asm-generic flag hop, the refusals this arm does
/// not make, and one path it answers for itself — and it calls
/// [`openat_path`] with the path it already holds. `pub` for the same reason
/// [`sys_close`] and [`sys_read`] are.
/// `N` of `/proc/self/fd/N` or `/proc/<this process's pid>/fd/N`, or of the
/// `/dev` spellings of the same link — `/dev/fd/N` and `/dev/std{in,out,err}`.
/// The `/dev` ones are symlinks into `/proc/self/fd` on a real system, but
/// they are named *before* any symlink is followed here: once followed, a pipe
/// end's link reads `pipe:[id]`, which is no longer a number to reopen.
fn own_proc_fd_number(path: &str) -> Option<u32> {
    match path {
        "/dev/stdin" => return Some(0),
        "/dev/stdout" => return Some(1),
        "/dev/stderr" => return Some(2),
        _ => {}
    }
    if let Some(n) = path.strip_prefix("/dev/fd/") {
        return n.parse().ok();
    }
    let rest = path.strip_prefix("/proc/")?;
    let (who, tail) = rest.split_once("/fd/")?;
    if who != "self" {
        let pid: u32 = who.parse().ok()?;
        if akuma_exec::process::read_current_pid() != Some(pid) {
            return None;
        }
    }
    tail.parse().ok()
}

/// Copy `openat2`'s `struct open_how` (`size` bytes at `how_ptr`) in.
///
/// `size` below the first version is `EINVAL`, above a page `E2BIG`, and a byte this kernel does not know (past the three fields) that is not zero is `E2BIG`, as
/// on Linux, so a caller asking for a feature this kernel lacks is refused rather than silently ignored. The flag
/// word is returned as the caller wrote it: the x86_64 entry re-encodes it before [`openat2_how`].
pub fn read_open_how(how_ptr: UserAddr, size: usize) -> Result<akuma_syscalls_linux::flags::openat2::OpenHow, Errno> {
    read_extensible(how_ptr, size)
}

/// Copy in a size-versioned argument struct (`open_how`, `mount_attr`): `size` below `T`'s is `EINVAL`, above a page
/// `E2BIG`, and a non-zero byte past `T` is `E2BIG`.
pub(crate) fn read_extensible<T: akuma_pod::Pod + Default>(ptr: UserAddr, size: usize) -> Result<T, Errno> {
    let known = core::mem::size_of::<T>();
    if size < known {
        return Err(Errno::EINVAL);
    }
    if size > akuma_syscalls_linux::flags::openat2::OPEN_HOW_SIZE_MAX {
        return Err(Errno::E2BIG);
    }
    let mut v = T::default();
    copy_from_user(as_user_bytes_mut(core::slice::from_mut(&mut v)), ptr.get()).map_err(|_| Errno::EFAULT)?;
    let mut off = known;
    let mut chunk = [0u8; 64];
    while off < size {
        let n = (size - off).min(chunk.len());
        copy_from_user(&mut chunk[..n], ptr.get() + off as u64).map_err(|_| Errno::EFAULT)?;
        if chunk[..n].iter().any(|&b| b != 0) {
            return Err(Errno::E2BIG);
        }
        off += n;
    }
    Ok(v)
}

/// `openat2(dirfd, path, how, size)`, `how.flags` in the asm-generic encoding.
pub fn sys_openat2(dirfd: i32, path_ptr: UserAddr, how_ptr: UserAddr, size: usize) -> SysResult {
    let how = read_open_how(how_ptr, size)?;
    openat2_how(dirfd, path_ptr, how)
}

/// `openat2` once `struct open_how` is in kernel memory with its flags in the asm-generic encoding.
///
///
/// No `resolve` flag is `openat` itself. Otherwise the path is walked by `akuma_vfs::resolve_scoped` (symlinks
/// followed physically, each lookup at or under the scope's root) and the absolute path it names is opened like
/// `openat`. `RESOLVE_IN_ROOT` and `RESOLVE_BENEATH` scope the walk to `dirfd`'s directory; without them the root is
/// `/` and the walk only enforces `RESOLVE_NO_SYMLINKS`/`RESOLVE_NO_MAGICLINKS`. Two divergences, both answers Linux
/// itself may give: `RESOLVE_CACHED` is always `EAGAIN` (nothing is cached; the caller retries without it), and
/// `RESOLVE_NO_XDEV` is `EINVAL` (not implemented; bwrap and similar fall back on `EINVAL`).
pub fn openat2_how(dirfd: i32, path_ptr: UserAddr, how: akuma_syscalls_linux::flags::openat2::OpenHow) -> SysResult {
    use akuma_exec::process::open_flags::{O_CREAT, O_EXCL, O_NOFOLLOW, O_TMPFILE};
    use akuma_syscalls_linux::flags::openat2::{
        RESOLVE_ALL, RESOLVE_BENEATH, RESOLVE_CACHED, RESOLVE_IN_ROOT, RESOLVE_NO_MAGICLINKS, RESOLVE_NO_SYMLINKS,
        RESOLVE_NO_XDEV,
    };
    if how.flags >> 32 != 0 {
        return Err(Errno::EINVAL);
    }
    let flags = how.flags as u32;
    let creating = flags & O_CREAT != 0 || flags & O_TMPFILE == O_TMPFILE;
    if how.mode & !0o7777 != 0 || (how.mode != 0 && !creating) {
        return Err(Errno::EINVAL);
    }
    let resolve = how.resolve;
    if resolve & !RESOLVE_ALL != 0 || resolve & (RESOLVE_BENEATH | RESOLVE_IN_ROOT) == RESOLVE_BENEATH | RESOLVE_IN_ROOT {
        return Err(Errno::EINVAL);
    }
    if resolve & RESOLVE_CACHED != 0 {
        return Err(Errno::EAGAIN);
    }
    if resolve & RESOLVE_NO_XDEV != 0 {
        return Err(Errno::EINVAL);
    }
    let raw_path = copy_from_user_str(path_ptr.get(), 4096)?;
    if resolve == 0 {
        return openat_path(dirfd, &raw_path, flags, how.mode as u32);
    }
    if raw_path.is_empty() {
        return Err(Errno::ENOENT);
    }
    let scope = if resolve & RESOLVE_BENEATH != 0 { akuma_vfs::Scope::Beneath } else { akuma_vfs::Scope::InRoot };
    let (root, path) = if resolve & (RESOLVE_BENEATH | RESOLVE_IN_ROOT) != 0 {
        (resolve_path_at(dirfd, ".")?, raw_path)
    } else {
        (String::from("/"), resolve_path_at(dirfd, &raw_path)?)
    };
    let follow_last = flags & O_NOFOLLOW == 0 && flags & (O_CREAT | O_EXCL) != O_CREAT | O_EXCL;
    let rules = akuma_vfs::ScopedRules {
        scope,
        follow_last,
        no_symlinks: resolve & RESOLVE_NO_SYMLINKS != 0,
        no_magiclinks: resolve & RESOLVE_NO_MAGICLINKS != 0,
        max_hops: 40,
    };
    let abs = {
        let _vfs_bkl = VfsBklGuard::new();
        akuma_vfs::resolve_scoped(&root, &path, rules, akuma_vfs_glue::read_symlink).map_err(|e| match e {
            akuma_vfs::ScopedError::Xdev => Errno::EXDEV,
            akuma_vfs::ScopedError::Loop => Errno::ELOOP,
        })?
    };
    // `/proc/self/fd/N` is not a symlink in this VFS, so the walk cannot see it; it is still a magic link.
    if rules.no_magiclinks && abs.starts_with("/proc/") && (abs.contains("/fd/") || abs.ends_with("/exe")) {
        return Err(Errno::ELOOP);
    }
    // `O_CREAT|O_EXCL` on a symlink the walk did not follow: `openat_path` would follow it, perhaps out of the
    // scope, so answer as Linux does for that open.
    if !follow_last && flags & O_NOFOLLOW == 0 && akuma_vfs_glue::is_symlink(&abs) {
        return Err(Errno::EEXIST);
    }
    openat_path(akuma_syscalls_linux::flags::at::AT_FDCWD, &abs, flags, how.mode as u32)
}

pub fn sys_openat(dirfd: i32, path_ptr: UserAddr, flags: u32, mode: u32) -> SysResult {
    let path_ptr = path_ptr.get();
    let raw_path = copy_from_user_str(path_ptr, 1024)?;
    openat_path(dirfd, &raw_path, flags, mode)
}

/// The four refusals `openat` makes from what is at `path` (resolved, its last
/// component not followed), in Linux's order (`userspace/probes/forktest/c_stress/fdrefuse.c`):
///
/// - `O_NOFOLLOW` on a symlink is `ELOOP` (unless `O_PATH`, which opens the link);
/// - `O_CREAT | O_EXCL` on anything present is `EEXIST`;
/// - `O_CREAT` on a directory is `EISDIR`;
/// - `O_DIRECTORY` on anything but a directory is `ENOTDIR`.
///
/// The last two look through a final symlink unless `O_NOFOLLOW` is set.
/// No lookup at all unless one of those flags is set.
fn open_refusal(path: &str, flags: u32) -> Result<(), Errno> {
    use akuma_exec::process::open_flags::{O_CREAT, O_DIRECTORY, O_EXCL, O_NOFOLLOW, O_PATH};
    let nofollow = flags & (O_NOFOLLOW | O_PATH) == O_NOFOLLOW;
    let creating = flags & O_CREAT != 0;
    let wants_dir = flags & O_DIRECTORY != 0;
    if !(nofollow || creating || wants_dir) {
        return Ok(());
    }
    let _vfs_bkl = VfsBklGuard::new();
    let path = &akuma_vfs_glue::resolve_parent(String::from(path));
    if nofollow && akuma_vfs_glue::is_symlink(path) {
        return Err(Errno::ELOOP);
    }
    if !(creating || wants_dir) {
        return Ok(());
    }
    let Ok(mut md) = akuma_vfs_glue::metadata(path) else { return Ok(()) };
    if creating && flags & O_EXCL != 0 {
        return Err(Errno::EEXIST);
    }
    // Past `O_EXCL` a final symlink is followed, so what counts is its target
    // (absent: the open itself answers). Only a link pays for the walk.
    if flags & O_NOFOLLOW == 0 && !md.is_dir && akuma_vfs_glue::is_symlink(path) {
        match akuma_vfs_glue::metadata(&akuma_vfs_glue::resolve_symlinks(path)) {
            Ok(target) => md = target,
            Err(_) => return Ok(()),
        }
    }
    if creating && md.is_dir {
        return Err(Errno::EISDIR);
    }
    if wants_dir && !md.is_dir {
        return Err(Errno::ENOTDIR);
    }
    Ok(())
}

/// `openat(2)` on a path already in kernel memory — the whole of the arm
/// except the user copy.
///
/// `raw_path` is resolved against `dirfd` here, so an absolute path (what a
/// caller that has already resolved one hands over) costs a `canonicalize`
/// and no lookup, and a relative one behaves exactly as it does through
/// [`sys_openat`]. `flags` is the **asm-generic** encoding, like every other
/// flag word in this crate.
pub fn openat_path(dirfd: i32, raw_path: &str, flags: u32, mode: u32) -> SysResult {
    if akuma_config::SYSCALL_DEBUG_IO_ENABLED {
        akuma_primitives::tprint!(128, "[syscall] openat(dirfd={}, path={:?}, flags=0x{:x}, mode=0x{:x})\n", dirfd, raw_path, flags, mode);
    }

    // O_TMPFILE (an unnamed file linked in later via `linkat(/proc/self/fd/N)`)
    // is not implemented, and Linux kernels that predate it answer EINVAL —
    // portable callers (apk-tools 3 `__apk_ostream_to_file`) treat any failure
    // as "no tmpfiles here" and fall back to a named `.tmp` + `renameat`. What
    // this used to do instead was far worse: the flag was silently ignored, the
    // O_DIRECTORY bit it carries resolved to the directory itself, and the
    // write-mode-on-directory check below did not exist — so apk's
    // `openat(dirfd, ".", O_RDWR|O_TMPFILE)` "succeeded" with a writable fd ON
    // THE DIRECTORY, and every later write() failed EISDIR (apk: "failed to
    // write database: Is a directory" after a successful install).
    //
    // The errno is Linux's for a filesystem with no `tmpfile` operation,
    // `EOPNOTSUPP`; `EINVAL` is only for `O_TMPFILE` without write access. Rust's
    // `tempfile` falls back to a named file on `EOPNOTSUPP`/`EISDIR`/`ENOENT` and
    // gives up on anything else, which is how smithay failed to send Firefox a
    // keymap (FIREFOX_KIOSK_PIPE_LEAKS.md).
    if flags & akuma_exec::process::open_flags::O_TMPFILE
        == akuma_exec::process::open_flags::O_TMPFILE
    {
        let writable = flags
            & (akuma_exec::process::open_flags::O_WRONLY | akuma_exec::process::open_flags::O_RDWR)
            != 0;
        if akuma_config::SYSCALL_DEBUG_IO_ENABLED {
            akuma_primitives::safe_print!(128, "[syscall] openat({:?}): O_TMPFILE unsupported\n", raw_path);
        }
        return Err(if writable { Errno::EOPNOTSUPP } else { Errno::EINVAL });
    }

    // An empty path names nothing (`openat` has no `AT_EMPTY_PATH`). Resolved,
    // `""` is the dirfd itself, so `open("")` used to open the cwd. Linux
    // checks this when it copies the name in: after the flag checks above,
    // before the descriptor is allocated.
    if raw_path.is_empty() {
        return Err(Errno::ENOENT);
    }

    // `RLIMIT_NOFILE`: Linux allocates the descriptor before it looks the path
    // up, so a full table is `EMFILE` whatever the path. amd64 enforced this
    // alone (`MAX_FDS`) until 2026-11-12; the AArch64 kernel reported the limit
    // through `getrlimit` and never applied it.
    if let Some(proc) = akuma_exec::process::current_process_shared()
        && fd_table_full(proc)
    {
        return Err(Errno::EMFILE);
    }

    // Was an eighth copy of the `AT_FDCWD` ladder, and one of the two that
    // resolved a bogus negative `dirfd` against `/` instead of failing — which
    // turned `openat(-5, "rel")` into a successful open of a *different file*.
    // It is `EBADF` now; see `dirfd_base`.
    let path = match resolve_path_at(dirfd, raw_path) {
        Ok(p) => p,
        Err(e) => {
            if akuma_config::SYSCALL_DEBUG_IO_ENABLED && e == Errno::EBADF {
                akuma_primitives::safe_print!(128, "[syscall] openat: bad dirfd={}\n", dirfd);
            }
            return Err(e);
        }
    };

    open_refusal(&path, flags)?;

    // A device its kernel serves itself (`chardev`): the resolved path names it.
    if let Some(r) = super::chardev::open(&path, flags) {
        return if (r as i64) < 0 { Err(errno_of(r)) } else { Ok(r) };
    }

    // `open("/proc/self/fd/N")` is a *magic* link on Linux: it reopens the file
    // the descriptor holds, whatever its name is now. Here `/proc/<pid>/fd/N`
    // is an ordinary symlink to the fd's recorded path, so a file unlinked after
    // it was opened (Chromium's shared-memory regions are created and unlinked
    // at once, and the read-only handle for another process is made by
    // reopening `/proc/self/fd/N` O_RDONLY) answered ENOENT, and the font
    // service never got a region the renderer could map — every system font
    // measured width 0 (`shmregionprobe.c`, ryzen 2026-10-08). When the fd has
    // an inode and its path no longer finds a file, bind the new fd to that
    // inode, as `open(2)` would have.
    if let Some(n) = own_proc_fd_number(&path)
        && let Some(proc) = akuma_exec::process::current_process_shared()
        && let Some(akuma_exec::process::FileDescriptor::File(mut f)) = proc.get_fd(n)
        && let Some(key) = f.file_key()
        && akuma_vfs_glue::metadata(&f.path).is_err()
    {
        // A memfd reopened read-only (Firefox's read-only shared-memory handle) keeps the file's seal set.
        let path = core::mem::take(&mut f.path);
        let file = akuma_exec::process::KernelFile::new(path, flags).with_inode(key).with_seals_of(&f);
        let nfd = proc.alloc_fd(akuma_exec::process::FileDescriptor::File(file));
        if flags & akuma_exec::process::open_flags::O_CLOEXEC != 0 {
            proc.set_cloexec(nfd);
        }
        return Ok(u64::from(nfd));
    }

    // The same magic link, for a **pipe** end. A pipe has no path, so the fd's
    // `/proc/<pid>/fd/N` symlink reads `pipe:[id]` and used to be opened as if
    // that were a file — `cat <(cmd)` printed the literal text `pipe:[467]`
    // and `echo x > >(cmd)` failed ENOENT, which is bash process substitution
    // and what portage's `/dev` sanity check runs first
    // (`docs/archive/AKUMA_GENTOO_PORTAGE_CRASH.md`). Linux gives the opener a
    // new descriptor on the same pipe; that is `dup`, refcount included.
    if let Some(n) = own_proc_fd_number(&path)
        && let Some(proc) = akuma_exec::process::current_process_shared()
        && let Some(entry) = proc.get_fd(n)
        && matches!(
            entry,
            akuma_exec::process::FileDescriptor::PipeRead(_)
                | akuma_exec::process::FileDescriptor::PipeWrite(_)
        )
    {
        akuma_exec::process::clone_fd_refs(&entry);
        let nfd = proc.alloc_fd(entry);
        proc.clear_cloexec(nfd);
        if flags & akuma_exec::process::open_flags::O_CLOEXEC != 0 {
            proc.set_cloexec(nfd);
        }
        return Ok(u64::from(nfd));
    }

    // Phase 7c (docs/archive/BKL_PHASE7C_OPENAT_RESIDUAL.md): opened HERE, before
    // `resolve_symlinks`, not after it. `resolve_symlinks` calls `read_symlink` ->
    // `with_fs`, a real on-disk ext2 lookup for any path that names a symlink — the
    // exact same class of I/O `sys_fchmodat` (fs.rs, `VfsBklGuard` before its own
    // `resolve_symlinks` call) and `sys_newfstatat` (guard before its conditional
    // `resolve_symlinks`) already run BKL-free. Moving the guard here brings `openat`
    // in line with those two and removes the prologue's ext2 work from the BKL-held
    // measurement window the audit flagged (`BKL_PHASE7_AUDIT.md` §5, 7c: "10.5% for
    // a converted syscall's prologue/epilogue is high enough that either the window
    // starts too late or the re-acquire costs more than expected"). This guard's only
    // live cfg is `kernel_bkl_smp`; without it it's a no-op.
    let _vfs_bkl = VfsBklGuard::new();

    let path = akuma_vfs_glue::resolve_symlinks(&path);

    // Pseudo-terminals (`super::pty`). `/dev/tty` is answered here too when the
    // caller's session has a pty for a controlling terminal — that pty's slave,
    // which is what `vi`, `less` and `ssh` open for the keyboard — and falls
    // through to the console arm below when it does not.
    if path == "/dev/ptmx" {
        return super::pty::open_ptmx(flags);
    }
    if let Some(n) = super::pty::pts_index(&path) {
        return super::pty::open_pts(n, flags);
    }
    if path == "/dev/tty"
        && let Some(r) = super::pty::open_ctty(flags)
    {
        return r;
    }

    if path == "/dev/null" {
        if let Some(proc) = akuma_exec::process::current_process_shared() {
            let fd = proc.alloc_fd(akuma_exec::process::FileDescriptor::DevNull);
            if flags & akuma_exec::process::open_flags::O_CLOEXEC != 0 {
                proc.set_cloexec(fd);
            }
            if akuma_config::SYSCALL_DEBUG_IO_ENABLED {
                akuma_primitives::safe_print!(256, "[syscall] openat(/dev/null) = fd {} flags=0x{:x}\n", fd, flags);
            }
            return Ok(u64::from(fd));
        }
        return Err(Errno::ESRCH);
    }

    if path == "/dev/urandom" || path == "/dev/random" {
        if let Some(proc) = akuma_exec::process::current_process_shared() {
            let fd = proc.alloc_fd(akuma_exec::process::FileDescriptor::DevUrandom);
            if flags & akuma_exec::process::open_flags::O_CLOEXEC != 0 {
                proc.set_cloexec(fd);
            }
            if akuma_config::SYSCALL_DEBUG_IO_ENABLED {
                akuma_primitives::safe_print!(256, "[syscall] openat({}) = fd {} flags=0x{:x}\n", &path, fd, flags);
            }
            return Ok(u64::from(fd));
        }
        return Err(Errno::ESRCH);
    }

    if path == "/dev/zero" {
        if let Some(proc) = akuma_exec::process::current_process_shared() {
            let fd = proc.alloc_fd(akuma_exec::process::FileDescriptor::DevZero);
            if flags & akuma_exec::process::open_flags::O_CLOEXEC != 0 {
                proc.set_cloexec(fd);
            }
            if akuma_config::SYSCALL_DEBUG_IO_ENABLED {
                akuma_primitives::safe_print!(256, "[syscall] openat(/dev/zero) = fd {} flags=0x{:x}\n", fd, flags);
            }
            return Ok(u64::from(fd));
        }
        return Err(Errno::ESRCH);
    }

    // /dev/tty — the calling process's controlling terminal. Pagers (`less`,
    // `more`) read keyboard input from here, NEVER from stdin: stdin is the
    // pipe carrying the content being paged (`git log | less`). Handing less a
    // real fd here is what lets it see keys at all; before this node existed
    // the open failed and less fell back to reading stdin — the pipe — for
    // keystrokes, hanging forever while the typed bytes drained into the pipe.
    //
    // ENXIO when the process's channel is not a terminal (Linux's answer for
    // "no controlling terminal"): a non-terminal channel is the exec bridge's
    // command stream, and letting a pager read it would corrupt the stream.
    if path == "/dev/tty" {
        let Some(proc) = akuma_exec::process::current_process_shared() else { return Err(Errno::ESRCH) };
        if !akuma_exec::process::current_channel().is_some_and(|ch| ch.is_terminal()) {
            // Linux says ENXIO for "no controlling terminal"; this errno set
            // has no ENXIO (see akuma-primitives/src/errno.rs header note), and
            // ENODEV is the nearest "device not attached" answer.
            return Err(Errno::ENODEV);
        }
        let fd = proc.alloc_fd(akuma_exec::process::FileDescriptor::DevTty);
        if flags & akuma_exec::process::open_flags::O_CLOEXEC != 0 {
            proc.set_cloexec(fd);
        }
        if akuma_config::SYSCALL_DEBUG_IO_ENABLED {
            akuma_primitives::safe_print!(256, "[syscall] openat(/dev/tty) = fd {} flags=0x{:x}\n", fd, flags);
        }
        return Ok(u64::from(fd));
    }

    #[cfg(feature = "sound")]
    if path == "/dev/mixer" && akuma_virtio_sound::hda_backend::up() {
        let proc = akuma_exec::process::current_process_shared().ok_or(Errno::ESRCH)?;
        let fd = proc.alloc_fd(akuma_exec::process::FileDescriptor::DevMixer);
        if flags & akuma_exec::process::open_flags::O_CLOEXEC != 0 { proc.set_cloexec(fd); }
        return Ok(u64::from(fd));
    }

    // /dev/dsp — virtio-sound output. Only opens when a sound device was found at
    // boot (audio::is_available()); otherwise falls through to the normal path
    // (→ ENOENT), so the node simply doesn't exist when the feature is off.
    #[cfg(feature = "sound")]
    if (path == "/dev/dsp" || path == "/dev/audio") && akuma_virtio_sound::is_available() {
        if let Some(proc) = akuma_exec::process::current_process_shared() {
            // An `O_RDONLY` open is a recording: it claims the microphone now,
            // and a second one is EBUSY (`akuma_virtio_sound::capture`).
            let open_mode = akuma_syscalls_linux::flags::open::O_ACCMODE;
            let reads = akuma_syscalls_linux::flags::open::may_read(flags);
            let read_only = reads && flags & open_mode == akuma_syscalls_linux::flags::open::O_RDONLY;
            let entry = if akuma_virtio_sound::hda_backend::up() {
                let channel = akuma_virtio_sound::oss::open().ok_or(Errno::EBUSY)?;
                if reads && !akuma_virtio_sound::capture::open(channel, read_only) {
                    akuma_virtio_sound::oss::release(channel);
                    return Err(Errno::EBUSY);
                }
                akuma_exec::process::FileDescriptor::DevVmix {
                    channel, retain: akuma_virtio_sound::oss::retain,
                    release: akuma_virtio_sound::oss::release,
                }
            } else {
                // One stream, one id: any open that may read claims the
                // microphone here, so a second reader is refused.
                if reads && !akuma_virtio_sound::capture::open(akuma_virtio_sound::capture::DSP_ID, true) {
                    return Err(Errno::EBUSY);
                }
                akuma_exec::process::FileDescriptor::DevDsp { capture: reads && akuma_virtio_sound::capture::up() }
            };
            let fd = proc.alloc_fd(entry);
            if flags & akuma_exec::process::open_flags::O_NONBLOCK != 0 { proc.set_nonblock(fd); }
            if flags & akuma_exec::process::open_flags::O_CLOEXEC != 0 {
                proc.set_cloexec(fd);
            }
            if akuma_config::SYSCALL_DEBUG_IO_ENABLED {
                akuma_primitives::safe_print!(256, "[syscall] openat({}) = fd {} flags=0x{:x}\n", &path, fd, flags);
            }
            return Ok(u64::from(fd));
        }
        return Err(Errno::ESRCH);
    }

    // /dev/net/tap0 — raw L2 packet device for the rump kernel feature. Only
    // opens when a second virtio-net NIC was bound at boot (rump_tap::is_ready);
    // otherwise returns ENODEV. Frame-granular read()/write() and a no-op
    // TUN/TAP ioctl let a userspace rump virtif drive the NetBSD stack over it.
    #[cfg(feature = "rump")]
    if path == "/dev/net/tap0" {
        if !akuma_net::rump_tap::is_ready() {
            return Err(Errno::ENODEV);
        }
        if let Some(proc) = akuma_exec::process::current_process_shared() {
            let fd = proc.alloc_fd(akuma_exec::process::FileDescriptor::Tap {
                nonblock: flags & akuma_exec::process::open_flags::O_NONBLOCK != 0,
            });
            if flags & akuma_exec::process::open_flags::O_CLOEXEC != 0 {
                proc.set_cloexec(fd);
            }
            if akuma_config::SYSCALL_DEBUG_IO_ENABLED {
                akuma_primitives::safe_print!(256, "[syscall] openat(/dev/net/tap0) = fd {} flags=0x{:x}\n", fd, flags);
            }
            return Ok(u64::from(fd));
        }
        return Err(Errno::ESRCH);
    }

    // Raw block device open (`/dev/vdX`) — `docs/archive/RAW_BLOCK_DEVICE_FD.md`.
    // `dev_node` only reports a block node here for the host (box_id == 0);
    // boxes get no synthetic /dev, so this never fires for a box process.
    if let Some(node) = akuma_vfs_glue::dev_node(&path)
        && node.is_block
    {
        // A raw device read sees every file on the disk whatever its mode bits,
        // so it is uid 0's alone (Linux: the node is `0660 root:disk`).
        let Some(root) = akuma_exec::process::host_root() else {
            return Err(Errno::EACCES);
        };
        let Some(idx) = akuma_virtio::block::device_index_by_name(node.name) else {
            return Err(Errno::ENODEV);
        };
        let accmode = flags & 0x3; // O_RDONLY=0, O_WRONLY=1, O_RDWR=2
        let wants_write = accmode != akuma_exec::process::open_flags::O_RDONLY;
        // A raw write to a *mounted* device would bypass `Ext2Filesystem`'s
        // cache and corrupt it silently — refuse write-open, not write() itself,
        // so the failure lands at the syscall the caller can actually see
        // (§3's "Refuse write-open of a mounted device" option).
        if wants_write && akuma_vfs_glue::device_is_mounted(node.name) {
            if akuma_config::SYSCALL_DEBUG_IO_ENABLED {
                akuma_primitives::safe_print!(128, "[syscall] openat({}) EBUSY (mounted, write requested)\n", &path);
            }
            return Err(Errno::EBUSY);
        }
        if let Some(proc) = akuma_exec::process::current_process_shared() {
            let fd = install_block_device(root, proc, idx as u32, wants_write, flags);
            if akuma_config::SYSCALL_DEBUG_IO_ENABLED {
                akuma_primitives::safe_print!(256, "[syscall] openat({}) = fd {} flags=0x{:x}\n", &path, fd, flags);
            }
            return Ok(u64::from(fd));
        }
        return Err(Errno::ESRCH);
    }

    // Every device with `open()` behavior has returned by now. Anything still in
    // the table is a node this kernel can list and `stat` but not open — chardevs
    // with no fd behavior of their own. Refuse here: now that `akuma_vfs_glue::fs::exists`
    // knows about them, the generic path below would otherwise hand out a `File`
    // fd whose first `read()` fails against ext2 — a failure at the wrong
    // syscall. `ENODEV` matches `/dev/net/tap0` above.
    if akuma_vfs_glue::dev_node(&path).is_some() {
        if akuma_config::SYSCALL_DEBUG_IO_ENABLED {
            akuma_primitives::safe_print!(256, "[syscall] openat({}) ENODEV (no fd behavior)\n", &path);
        }
        return Err(Errno::ENODEV);
    }

    // `/proc/self/exe` used to be intercepted here, mapping the path to
    // `image_name()` before the on-disk work below. It is a **symlink in
    // procfs** now (`akuma_vfs_glue::proc`, `<pid>/exe`), so the
    // `resolve_symlinks` call at the top of this function has already chased it
    // to the binary's path by the time control reaches here — and it works for
    // any pid the caller can see, where the interception only ever knew
    // `self`. A kernel thread with no current process still gets `ENOENT`: the
    // `self` rewrite has no pid to use, `<self>/exe` parses as no pid, and the
    // existence check below refuses it.

    // From here on is the on-disk open work — existence probes, O_CREAT create /
    // O_TRUNC truncate (both `write_file`; truncating a large file frees its blocks
    // under the ext2 write guard, the same long hold §7.2 measured at ~40 s for an
    // unlink), and `chmod`. Already BKL-free: the guard opened above, before
    // `resolve_symlinks` (Phase 7c). `openat` (syscall 56) surfaced as 36.6% of all
    // cross-core BKL wait once §12 converted `unlinkat` —
    // docs/archive/BKL_VFS_CARVE_OUT.md §12.2 — making it Phase 2b's first target.
    if !akuma_vfs_glue::fs::exists(&path) {
        let is_creat = flags & akuma_exec::process::open_flags::O_CREAT != 0;
        if !is_creat {
            if akuma_config::SYSCALL_DEBUG_IO_ENABLED {
                akuma_primitives::safe_print!(256, "[syscall] openat({}) ENOENT flags=0x{:x}\n", &path, flags);
            }
            return Err(missing(&path));
        }

        let (parent_raw, _) = akuma_vfs_glue::split_path(&path);
        if !parent_raw.is_empty() {
            let parent_path = if parent_raw.starts_with('/') {
                String::from(parent_raw)
            } else {
                format!("/{parent_raw}")
            };
            if parent_path != "/" && !akuma_vfs_glue::fs::exists(&parent_path) {
                if akuma_config::SYSCALL_DEBUG_IO_ENABLED {
                    akuma_primitives::safe_print!(256, "[syscall] openat({}) parent {} not found flags=0x{:x}\n", &path, &parent_path, flags);
                }
                return Err(missing(&parent_path));
            }
            // A parent that exists and is not a directory: Linux refuses the
            // open with `ENOTDIR`. This used to hand out a descriptor for
            // `open("file/x", O_CREAT)` and fail at the first `write`, the wrong
            // call, which is how a tar extraction through a file-typed path
            // component reported a write error instead of a create error.
            if parent_path != "/" && akuma_vfs_glue::metadata(&parent_path).is_ok_and(|m| !m.is_dir) {
                return Err(Errno::ENOTDIR);
            }
        }
        super::perm::check_create(&path)?;
    } else {
        super::perm::check_open(&path, flags)?;
        // A FIFO node: its descriptor is a pipe end, not a `File`, and
        // `O_TRUNC` must not reach it. One more lookup per open of an existing
        // path; a filesystem without FIFOs answers it without touching disk.
        if let Ok((mount, pin)) = akuma_vfs_glue::lookup_fifo_node(&path) {
            return super::fifo::open(mount, &pin, flags);
        }
    }

    if let Some(proc) = akuma_exec::process::current_process_shared() {
        let file_existed = akuma_vfs_glue::fs::exists(&path);

        // Linux (fs/namei.c `may_open`): write access to an existing directory
        // is EISDIR *at open()*. Handing out the fd anyway just moves the same
        // error to the first write() — a failure at the wrong syscall, which is
        // exactly how apk-tools 3's O_TMPFILE probe "succeeded" and then died
        // writing its database. Read-only directory opens (getdents/`ls`) are
        // unaffected.
        if file_existed
            && flags & (akuma_exec::process::open_flags::O_WRONLY
                | akuma_exec::process::open_flags::O_RDWR)
                != 0
            && akuma_vfs_glue::metadata(&path).is_ok_and(|m| m.is_dir)
        {
            if akuma_config::SYSCALL_DEBUG_IO_ENABLED {
                akuma_primitives::safe_print!(128, "[syscall] openat({:?}): write open of directory -> EISDIR\n", path);
            }
            return Err(Errno::EISDIR);
        }

        // Linux (`deny_write_access`): a file some process is executing cannot be opened for writing or truncated. The filesystem refuses
        // the data change itself (`akuma_primitives::text_busy`, which also stops a descriptor opened BEFORE the exec); this is the
        // `open(2)` half, so the error comes from the call Linux gives it at, and `O_TRUNC` does not report success having done nothing.
        // Keyed on `(filesystem identity, inode)`, so a second mount's file with the same inode number is not affected.
        if file_existed
            && flags
                & (akuma_exec::process::open_flags::O_WRONLY
                    | akuma_exec::process::open_flags::O_RDWR
                    | akuma_exec::process::open_flags::O_TRUNC)
                != 0
            && akuma_vfs_glue::file_identity(&path).is_some_and(|(fs, inode)| akuma_primitives::text_busy::is_busy(fs, inode))
        {
            return Err(Errno::ETXTBSY);
        }

        if !file_existed && (flags & akuma_exec::process::open_flags::O_CREAT != 0) {
            // A create that fails is the open failing. The result was dropped,
            // so the caller got a descriptor naming a file that was never made.
            if let Err(e) = akuma_vfs_glue::fs::write_file(&path, &[]) {
                return Err(fs_error_to_errno(e));
            }
            // `mode & ~umask`, as Linux applies it. The umask was not applied
            // here before credentials existed (only `mkdirat` used it), so a
            // `creat(f, 0666)` came out world-writable.
            let mode = mode & 0o7777 & !super::cred::current_umask();
            if mode != 0 {
                let _ = akuma_vfs_glue::chmod(&path, mode);
            }
            super::perm::own_new(&path);
        } else if file_existed && (flags & akuma_exec::process::open_flags::O_TRUNC != 0) {
            // Diagnostic (2026-08-15 hunt §14): O_TRUNC here zeroes the file IN
            // PLACE (write_file → truncate_inode, same inode, blocks freed,
            // size 0) — while other processes may still hold lazy
            // `LazySource::File` regions naming it (Linux pins the inode via
            // the mmap's fd; this kernel drops all references at mmap time).
            // Their later faults then fill `Ok(0)` → zero pages ([FILL-SHORT]),
            // or, after inode reuse, a different file's bytes → decode
            // garbage. Gated like the other syscall traces — flip
            // SYSCALL_DEBUG_IO_ENABLED to hunt the actor again.
            if akuma_config::SYSCALL_DEBUG_IO_ENABLED
                && let Ok(sz) = akuma_vfs_glue::file_size(&path)
                && sz > 0
            {
                akuma_primitives::safe_print!(224,
                    "[O_TRUNC-ZAP] pid={} path={} size={}\n",
                    akuma_exec::process::read_current_pid().unwrap_or(0), &path, sz);
            }
            let _ = akuma_vfs_glue::fs::write_file(&path, &[]);
        }
        // One path walk here replaces one per `read(2)` for the life of the fd
        // (`akuma_vfs_glue::open_file_inode` says which opens qualify), and the pin
        // it takes gives the descriptor "unlinked but still open" semantics —
        // without which reading by a number the filesystem may reissue would be
        // the `SELFHOST_ZERO_PAGE_HUNT` defect with an fd in place of an mmap.
        let file = akuma_exec::process::KernelFile::new(path.clone(), flags);
        let file = match akuma_vfs_glue::open_file_ids(&path).and_then(|(m, i)| akuma_primitives::FileKey::try_from_raw(m, i)) {
            Some(key) => file.with_inode(key),
            None => file,
        };
        let fd = proc.alloc_fd(akuma_exec::process::FileDescriptor::File(file));
        if flags & akuma_exec::process::open_flags::O_CLOEXEC != 0 {
            proc.set_cloexec(fd);
        }
        if akuma_config::SYSCALL_DEBUG_IO_ENABLED {
            akuma_primitives::safe_print!(256, "[syscall] openat({}) = fd {} flags=0x{:x}\n", &path, fd, flags);
        }
        Ok(u64::from(fd))
    } else { Err(Errno::ESRCH) }
}

pub fn sys_close(fd: u32) -> u64 {
    if let Some(proc) = akuma_exec::process::current_process_shared() {
        if let Some(entry) = proc.remove_fd(fd) {
            // Both flag-clears must happen here, immediately after `remove_fd`
            // frees this fd number for reuse — not after the resource-cleanup
            // match below, which can run real syscalls (`pipe_close_*`,
            // `remove_socket`, ...) that give a concurrent thread on a shared
            // fd table (CLONE_THREAD/CLONE_FILES) time to `alloc_fd` the same
            // number for something new. `clear_cloexec` already lived here;
            // `clear_nonblock` didn't — it ran last, after that window, so a
            // fresh pipe reusing this fd number could transiently read this
            // fd's stale `nonblock` bit as its own (spurious `EAGAIN` on what
            // should be a blocking read — e.g. std's child CLOEXEC-pipe
            // handshake, "the CLOEXEC pipe failed: ... WouldBlock"), and this
            // call's late `clear_nonblock` could then wipe out whatever the
            // new owner had legitimately set in the meantime. See
            // docs/archive/NCA_MISSING_SYSCALLS.md §1 update — reproduced via
            // concurrent `cargo build` spawns from nca's multi-threaded runtime.
            proc.clear_cloexec(fd);
            proc.clear_nonblock(fd);
            super::chardev::close(fd, &entry);
            match entry {
                akuma_exec::process::FileDescriptor::BtHci { handle, release, .. } => release(u64::from(handle)),
                akuma_exec::process::FileDescriptor::Socket(idx) => { akuma_net::socket::remove_socket(idx); }
                akuma_exec::process::FileDescriptor::ChildStdout(child_pid) => {
                    akuma_exec::process::close_child_stdout(child_pid);
                }
                akuma_exec::process::FileDescriptor::PipeWrite(pipe_id) => {
                    super::pipe::pipe_close_write(pipe_id);
                }
                akuma_exec::process::FileDescriptor::PipeRead(pipe_id) => {
                    super::pipe::pipe_close_read(pipe_id);
                }
                akuma_exec::process::FileDescriptor::UnixSocket { rx, tx, sock } => {
                    super::pipe::pipe_close_read(rx);
                    super::pipe::pipe_close_write(tx);
                    super::unixsock::unix_sock_close(sock);
                }
                #[cfg(feature = "sc-eventfd")]
                akuma_exec::process::FileDescriptor::EventFd(efd_id) => {
                    super::eventfd::eventfd_close(efd_id);
                }
                #[cfg(feature = "sc-epoll")]
                akuma_exec::process::FileDescriptor::EpollFd(epoll_id) => {
                    super::poll::epoll_destroy(epoll_id);
                }
                #[cfg(feature = "sc-pidfd")]
                akuma_exec::process::FileDescriptor::PidFd(pidfd_id) => {
                    super::pidfd::pidfd_close(pidfd_id);
                }
                #[cfg(feature = "sound")]
                akuma_exec::process::FileDescriptor::DevVmix { channel, .. } => {
                    let _drv_bkl = DriverBklGuard::new();
                    akuma_virtio_sound::oss::close(channel);
                }
                #[cfg(feature = "sound")]
                akuma_exec::process::FileDescriptor::DevDsp { capture } => {
                    akuma_virtio_sound::close(capture);
                }
                akuma_exec::process::FileDescriptor::PtyMaster(n) => super::pty::pty_close(n, true),
                akuma_exec::process::FileDescriptor::PtySlave(n) => super::pty::pty_close(n, false),
                akuma_exec::process::FileDescriptor::File(f) => {
                    let holder = alloc::sync::Arc::as_ptr(&proc.fds) as usize;
                    super::flock::flock_release(&f.path, holder, fd);
                }
                _ => {}
            }
            0
        } else { EBADF }
    } else { ESRCH }
}

pub fn sys_close_range(first: u32, last: u32, flags: u32) -> u64 {
    const CLOSE_RANGE_CLOEXEC: u32 = 4;
    let proc = match akuma_exec::process::current_process_shared() {
        Some(p) => p,
        None => return EBADF,
    };

    let fds: Vec<u32> = akuma_primitives::irq::with_irqs_disabled(|| {
        proc.fds.table.lock().range(first..=last).map(|(&fd, _)| fd).collect()
    });

    for fd in fds {
        if flags & CLOSE_RANGE_CLOEXEC != 0 {
            proc.set_cloexec(fd);
        } else if let Some(entry) = proc.remove_fd(fd) {
            // Same ordering fix as `sys_close`: clear both flags right after
            // `remove_fd`, before the resource-cleanup match can hand a
            // concurrent `alloc_fd` on this shared fd table time to reuse the
            // number while this fd's `nonblock` bit is still stale.
            proc.clear_cloexec(fd);
            proc.clear_nonblock(fd);
            super::chardev::close(fd, &entry);
            match entry {
                akuma_exec::process::FileDescriptor::BtHci { handle, release, .. } => release(u64::from(handle)),
                akuma_exec::process::FileDescriptor::Socket(idx) => { akuma_net::socket::remove_socket(idx); }
                akuma_exec::process::FileDescriptor::ChildStdout(child_pid) => {
                    akuma_exec::process::close_child_stdout(child_pid);
                }
                akuma_exec::process::FileDescriptor::PipeWrite(pipe_id) => {
                    super::pipe::pipe_close_write(pipe_id);
                }
                akuma_exec::process::FileDescriptor::PipeRead(pipe_id) => {
                    super::pipe::pipe_close_read(pipe_id);
                }
                akuma_exec::process::FileDescriptor::UnixSocket { rx, tx, sock } => {
                    super::pipe::pipe_close_read(rx);
                    super::pipe::pipe_close_write(tx);
                    super::unixsock::unix_sock_close(sock);
                }
                #[cfg(feature = "sc-eventfd")]
                akuma_exec::process::FileDescriptor::EventFd(efd_id) => {
                    super::eventfd::eventfd_close(efd_id);
                }
                akuma_exec::process::FileDescriptor::PtyMaster(n) => super::pty::pty_close(n, true),
                akuma_exec::process::FileDescriptor::PtySlave(n) => super::pty::pty_close(n, false),
                _ => {}
            }
        }
    }
    0
}

/// `lseek(fd, offset, whence)`.
///
/// As on Linux (`userspace/probes/forktest/c_stress/fdrefuse.c`): a missing
/// descriptor is `EBADF` before a `whence` past `SEEK_HOLE` is `EINVAL`, and
/// `/dev/null`, `/dev/zero` and `/dev/urandom` answer `0` whatever the offset.
pub fn sys_lseek(fd: u32, offset: i64, whence: i32) -> u64 {
    /// `SEEK_MAX` (`SEEK_HOLE`).
    const SEEK_MAX: u32 = 4;
    if let Some(proc) = akuma_exec::process::current_process_shared() {
        let Some(entry) = proc.get_fd(fd) else { return EBADF };
        // `whence` is an `unsigned int` on Linux: a negative one is past the end too.
        if whence as u32 > SEEK_MAX {
            return EINVAL;
        }
        if matches!(
            entry,
            akuma_exec::process::FileDescriptor::DevNull
                | akuma_exec::process::FileDescriptor::DevZero
                | akuma_exec::process::FileDescriptor::DevUrandom
        ) {
            return 0;
        }
        // SEEK_END needs the on-disk size, so lseek on a real file is a VFS call. It
        // happens *inside* the `update_fd` closure (i.e. under the fd table's
        // `with_irqs_disabled`), so the ext2 work below is already IRQ-masked — no nested
        // exception can wait on the BKL from inside it, which is what makes the drop safe.
        let _vfs_bkl = VfsBklGuard::new_if(matches!(
            entry,
            akuma_exec::process::FileDescriptor::File(_) | akuma_exec::process::FileDescriptor::BlockDev { .. }
        ));

        let mut new_pos = 0i64;
        let mut success = false;
        let mut bad_fd = true;
        let mut is_seekable = false;
        proc.update_fd(fd, |entry| {
            bad_fd = false;
            match entry {
                akuma_exec::process::FileDescriptor::File(f) => {
                    is_seekable = true;
                    // By inode, like `read` — so `SEEK_END` still knows how big
                    // the file is after its name is gone, instead of silently
                    // treating an unlinked-but-open fd as a zero-length file and
                    // seeking to `offset`.
                    let size = akuma_vfs_glue::fs::metadata_open_file(&f.path, f.file_key())
                        .map_or(0, |m| m.size) as i64;
                    new_pos = match whence { 0 => offset, 1 => f.pos() as i64 + offset, 2 => size + offset, _ => -1 };
                    if new_pos >= 0 {
                        f.set_pos(new_pos as usize);
                        if new_pos == 0 { f.dir_cache = None; }
                        success = true;
                    }
                }
                akuma_exec::process::FileDescriptor::BlockDev { idx, pos, .. } => {
                    is_seekable = true;
                    // SEEK_END needs the device's byte capacity — what `dd
                    // seek=`/`skip=` (past the drop-off drive's known size)
                    // and a plain size probe both need.
                    let size = akuma_virtio::block::with_device_at(*idx as usize, |d| d.capacity_bytes()).unwrap_or(0) as i64;
                    new_pos = match whence { 0 => offset, 1 => *pos as i64 + offset, 2 => size + offset, _ => -1 };
                    if new_pos >= 0 {
                        *pos = new_pos as u64;
                        success = true;
                    }
                }
                _ => {}
            }
        });
        if success {
            new_pos as u64
        } else if bad_fd {
            EBADF
        } else if is_seekable {
            // The fd is a real, seekable file/block device but the requested
            // offset/whence is invalid (negative result or unknown `whence`) → EINVAL.
            EINVAL
        } else {
            // The fd exists but refers to a pipe, socket, terminal, eventfd, etc.
            // POSIX requires `lseek` on a non-seekable object to return ESPIPE,
            // not EINVAL. Rust/musl probe stderr with `lseek(fd, 0, SEEK_CUR)` to
            // test seekability and expect ESPIPE on a pipe/tty.
            ESPIPE
        }
    } else { ESRCH }
}

/// `fstat(2)` without the user copy — the `struct stat` (asm-generic layout) an
/// open descriptor describes, or a negated errno.
///
/// Split out (4b batch 3b) so the amd64 kernel can re-lay the result in the
/// x86_64 layout before writing it — the same seam batch 2d drew for
/// `sys_openat`/`openat_path`. `pub`, and the caller does the `validate_user_ptr`
/// + `write_user_val` its own layout needs.
pub fn fstat_fill(fd: u32) -> Result<Stat, Errno> {
    let proc = akuma_exec::process::current_process_shared().ok_or(Errno::ESRCH)?;

    let mut stat = Stat::default();
    let entry = proc.get_fd(fd);
    // A device its kernel serves itself (`chardev`).
    if let Some(r) = entry.as_ref().and_then(super::chardev::fstat) {
        return r;
    }
    let res = match entry {
        Some(akuma_exec::process::FileDescriptor::File(f)) => {
            // Only this arm reaches the on-disk VFS; every other arm below synthesizes a
            // Stat from constants (or forwards cross-core, which must keep the BKL).
            let _vfs_bkl = VfsBklGuard::new();
            if let Ok(meta) = akuma_vfs_glue::metadata_open_file(&f.path, f.file_key()) {
                let dev = f.file_key().map_or_else(|| akuma_vfs_glue::mount_id_of(&f.path).unwrap_or(0), |k| k.parts().0);
                stat = Stat { st_dev: st_dev_of_mount(dev), st_ino: meta.inode, st_size: meta.size as i64, st_mode: meta.mode, st_nlink: meta.nlink(), st_uid: meta.uid, st_gid: meta.gid, st_blksize: 4096, st_blocks: ((meta.size as i64) + 511) / 512, st_atime: meta.accessed.unwrap_or(0) as i64, st_mtime: meta.modified.unwrap_or(0) as i64, st_ctime: meta.created.unwrap_or(0) as i64, ..Default::default() };
                if akuma_config::SYSCALL_DEBUG_IO_ENABLED {
                    akuma_primitives::safe_print!(256, "[syscall] fstat(fd={}, file={}) size={} mode=0o{:o}\n", fd, &f.path, meta.size, meta.mode);
                }
                0
            } else { ENOENT }
        }
        Some(akuma_exec::process::FileDescriptor::DevNull) => {
            stat = Stat { st_dev: 0, st_ino: 1, st_size: 0, st_mode: 0o20666, st_nlink: 1, st_rdev: makedev(1, 3), st_blksize: 4096, ..Default::default() };
            0
        }
        Some(akuma_exec::process::FileDescriptor::DevUrandom) => {
            stat = Stat { st_dev: 0, st_ino: 9, st_size: 0, st_mode: 0o20666, st_nlink: 1, st_rdev: makedev(1, 9), st_blksize: 4096, ..Default::default() };
            0
        }
        Some(akuma_exec::process::FileDescriptor::DevZero) => {
            stat = Stat { st_dev: 0, st_ino: 5, st_size: 0, st_mode: 0o20666, st_nlink: 1, st_rdev: makedev(1, 5), st_blksize: 4096, ..Default::default() };
            0
        }
        Some(akuma_exec::process::FileDescriptor::BlockDev { idx, .. }) => {
            // Mirrors `sys_newfstatat`'s `dev_node` lookup for mode/major/minor/ino;
            // `st_size` here is the one thing that lookup can't give (`DevNode` has
            // no size field) — the raw fd knows its device index, so ask the block
            // driver directly.
            let node = akuma_virtio::block::device_name(idx as usize).and_then(akuma_vfs_glue::dev_node_named);
            let capacity = akuma_virtio::block::with_device_at(idx as usize, |d| d.capacity_bytes()).unwrap_or(0);
            if let Some(node) = node {
                stat = Stat {
                    st_dev: 0,
                    st_ino: node.ino,
                    st_size: capacity as i64,
                    st_mode: node.mode(),
                    st_nlink: 1,
                    st_rdev: makedev(u64::from(node.major), u64::from(node.minor)),
                    st_blksize: 512,
                    st_blocks: (capacity as i64) / 512,
                    ..Default::default()
                };
                0
            } else {
                ENODEV
            }
        }
        Some(akuma_exec::process::FileDescriptor::DevMixer) => {
            stat = Stat { st_dev: 0, st_ino: 22, st_mode: 0o20666, st_nlink: 1,
                st_rdev: makedev(14, 0), st_blksize: 4096, ..Default::default() };
            0
        }
        Some(akuma_exec::process::FileDescriptor::DevDsp { .. } |
            akuma_exec::process::FileDescriptor::DevVmix { .. }) => {
            stat = Stat { st_dev: 0, st_ino: 14, st_mode: 0o20666, st_nlink: 1,
                st_rdev: makedev(14, 3), st_blksize: 4096, ..Default::default() };
            0
        }
        Some(akuma_exec::process::FileDescriptor::Tap { .. }) => {
            // /dev/net/tap0: char device. Linux's TUN/TAP is misc major 10, minor 200.
            stat = Stat { st_dev: 0, st_ino: 0, st_size: 0, st_mode: 0o20666, st_nlink: 1, st_rdev: makedev(10, 200), st_blksize: 4096, ..Default::default() };
            0
        }
        Some(akuma_exec::process::FileDescriptor::TimerFd(_) |
akuma_exec::process::FileDescriptor::EpollFd(_)) => {
            stat = Stat { st_dev: 0, st_ino: 0, st_size: 0, st_mode: 0o100600, st_nlink: 1, st_blksize: 4096, ..Default::default() };
            0
        }
        Some(akuma_exec::process::FileDescriptor::Stdin |
akuma_exec::process::FileDescriptor::Stdout |
akuma_exec::process::FileDescriptor::Stderr |
akuma_exec::process::FileDescriptor::DevTty) => {
            stat = Stat { st_dev: 0, st_ino: 0, st_size: 0, st_mode: 0o20620, st_nlink: 1, st_rdev: makedev(136, 0), st_blksize: 1024, ..Default::default() };
            0
        }
        Some(akuma_exec::process::FileDescriptor::PtyMaster(n)) => {
            stat = super::pty::stat_of(true, n);
            0
        }
        Some(akuma_exec::process::FileDescriptor::PtySlave(n)) => {
            stat = super::pty::stat_of(false, n);
            0
        }
        Some(akuma_exec::process::FileDescriptor::PipeRead(_) |
akuma_exec::process::FileDescriptor::PipeWrite(_)) => {
            stat = Stat { st_dev: 0, st_ino: 0, st_size: 0, st_mode: 0o10600, st_nlink: 1, st_blksize: 4096, ..Default::default() };
            0
        }
        // Sockets had no arm here and fell to `_ => EBADF` — so `fstat` of a
        // socket fd told the caller its descriptor was closed. Linux answers
        // `S_IFSOCK | 0777`. Found while folding the amd64 `fstat` arm, which
        // had always answered this; the fix is here so both kernels get it
        // (`docs/archive/AKUMA_AMD64_4B_FOLD_BATCH3B.md` §4).
        Some(akuma_exec::process::FileDescriptor::Socket(_) |
akuma_exec::process::FileDescriptor::UnixSocket { .. } |
akuma_exec::process::FileDescriptor::RumpSocket { .. } |
akuma_exec::process::FileDescriptor::BtHci { .. }) => {
            stat = Stat { st_dev: 0, st_ino: 0, st_size: 0, st_mode: 0o140777, st_nlink: 1, st_blksize: 4096, ..Default::default() };
            0
        }
        _ => EBADF,
    };

    if res == 0 { Ok(stat) } else { Err(errno_of(res)) }
}

/// The `st_dev` a file on mount `mount` reports: `makedev(0, mount)` in Linux's encoding, which is the `0:<id>` that
/// `/proc/<pid>/mountinfo` prints for the same mount (codex matches the two). `0` — a synthetic node — keeps
/// reporting device 1, as every file did before there was a per-mount number.
fn st_dev_of_mount(mount: u32) -> u64 {
    if mount == 0 {
        return 1;
    }
    let m = u64::from(mount);
    (m & 0xff) | ((m & !0xff) << 12)
}

pub(super) fn sys_fstat(fd: u32, stat_ptr: UserAddr) -> u64 {
    let stat_ptr = stat_ptr.get();
    if !validate_user_ptr(stat_ptr, core::mem::size_of::<Stat>()) { return EFAULT; }
    match fstat_fill(fd) {
        Ok(stat) => {
            if write_user_val(stat_ptr, &stat).is_err() { EFAULT } else { 0 }
        }
        Err(e) => e.ret(),
    }
}

/// `newfstatat(2)` without the user copy — see [`fstat_fill`] for the seam.
///
/// `path` is already in kernel memory and is resolved against `dirfd` here;
/// `AT_EMPTY_PATH` is the caller's to handle (it redirects to [`fstat_fill`]).
pub fn newfstatat_fill(dirfd: i32, path: &str, flags: u32) -> Result<Stat, Errno> {
    let _flags = flags;
    let resolved_path = resolve_path_at(dirfd, path)?;

    // Path resolution + `metadata` below are pure VFS work — run them BKL-free.
    let _vfs_bkl = VfsBklGuard::new();

    let mut stat = Stat::default();
    let res = (|| {
        // One table lookup where `/dev/null` and `/dev/zero` used to be two
        // hand-copied arms — which is why `/dev/random`, `/dev/urandom` and
        // `/dev/dsp` all `open()`ed fine and then `stat()`ed `ENOENT`
        // (`DEVFS_MISSING.md` §1.2). `Metadata` has no `rdev` field, so this
        // calls `dev_node` rather than going through `akuma_vfs_glue::metadata`.
        if let Some(node) = akuma_vfs_glue::dev_node(&resolved_path) {
            stat = Stat {
                st_dev: 0,
                st_ino: node.ino,
                st_size: 0,
                st_mode: node.mode(),
                st_nlink: 1,
                st_rdev: makedev(u64::from(node.major), u64::from(node.minor)),
                st_blksize: 4096,
                ..Default::default()
            };
            return 0;
        }
        // The pty nodes. `ttyname(3)` compares this against `fstat` of the
        // descriptor, so both come from `pty::stat_of`.
        if resolved_path == "/dev/ptmx" {
            stat = super::pty::stat_of(true, 0);
            return 0;
        }
        if let Some(n) = super::pty::pts_index(&resolved_path)
            && super::pty::pts_exists(n)
        {
            stat = super::pty::stat_of(false, n);
            return 0;
        }

        let follow = _flags & akuma_syscalls_linux::flags::at::AT_SYMLINK_NOFOLLOW == 0;

        let resolved_path = if follow { resolved_path } else { akuma_vfs_glue::resolve_parent(resolved_path) };
        if !follow && akuma_vfs_glue::is_symlink(&resolved_path) {
            let target = akuma_vfs_glue::read_symlink(&resolved_path).unwrap_or_default();
            stat = Stat {
                st_dev: 1,
                st_ino: 1,
                st_size: target.len() as i64,
                st_mode: 0o120777,
                st_nlink: 1,
                st_blksize: 4096,
                ..Default::default()
            };
            return 0;
        }

        let final_path = if follow { akuma_vfs_glue::resolve_symlinks(&resolved_path) } else { resolved_path };

        if let Ok((meta, mount)) = akuma_vfs_glue::metadata_with_mount(&final_path) {
            if akuma_config::SYSCALL_DEBUG_IO_ENABLED {
                akuma_primitives::safe_print!(128, "[syscall] newfstatat({}) mode=0o{:o} size={}\n", final_path, meta.mode, meta.size);
            }
            stat = Stat { 
                st_dev: st_dev_of_mount(mount),
                st_ino: meta.inode,
                st_size: meta.size as i64, 
                st_mode: meta.mode, 
                st_nlink: meta.nlink(),
                st_uid: meta.uid,
                st_gid: meta.gid,
                st_blksize: 4096,
                st_blocks: ((meta.size as i64) + 511) / 512,
                st_atime: meta.accessed.unwrap_or(0) as i64,
                st_mtime: meta.modified.unwrap_or(0) as i64,
                st_ctime: meta.created.unwrap_or(0) as i64,
                ..Default::default() 
            };
            return 0;
        }

        if akuma_vfs_glue::is_symlink(&final_path) {
            let target = akuma_vfs_glue::read_symlink(&final_path).unwrap_or_default();
            stat = Stat {
                st_dev: 1,
                st_ino: 1,
                st_size: target.len() as i64,
                st_mode: 0o120777,
                st_nlink: 1,
                st_blksize: 4096,
                ..Default::default()
            };
            return 0;
        }
        
        if akuma_config::SYSCALL_DEBUG_IO_ENABLED {
            akuma_primitives::safe_print!(128, "[syscall] newfstatat: ENOENT {}\n", final_path);
        }
        missing(&final_path).ret()
    })();

    if res == 0 { Ok(stat) } else { Err(errno_of(res)) }
}

pub(super) fn sys_newfstatat(dirfd: i32, path_ptr: UserAddr, stat_ptr: UserAddr, flags: u32) -> SysResult {
    let path_ptr = path_ptr.get();
    let stat_ptr = stat_ptr.get();
    const AT_EMPTY_PATH: u32 = 0x1000;
    let path = copy_from_user_str(path_ptr, 512)?;
    if !validate_user_ptr(stat_ptr, core::mem::size_of::<Stat>()) { return Err(Errno::EFAULT); }

    let stat = if path.is_empty() {
        if flags & AT_EMPTY_PATH != 0 && dirfd >= 0 {
            fstat_fill(dirfd as u32)?
        } else {
            return Err(Errno::ENOENT);
        }
    } else {
        newfstatat_fill(dirfd, &path, flags)?
    };

    if write_user_val(stat_ptr, &stat).is_err() { return Err(Errno::EFAULT); }
    Ok(0)
}

pub(super) fn sys_fchmod(fd: u32, mode: u32) -> u64 {
    let proc = match akuma_exec::process::current_process_shared() { Some(p) => p, None => return EBADF };
    match proc.get_fd(fd) {
        Some(akuma_exec::process::FileDescriptor::File(f)) => {
            let mode = match super::perm::check_chmod(&f.path, mode) {
                Ok(m) => m,
                Err(e) => return e.ret(),
            };
            match akuma_vfs_glue::chmod(&f.path, mode) {
                Ok(()) => 0,
                Err(e) => fs_error_to_errno(e).ret(),
            }
        }
        Some(akuma_exec::process::FileDescriptor::DevNull) => 0,
        _ => 0,
    }
}

/// `chown` on a resolved path: the permission rule, then the record. A device
/// node accepts and ignores it, as `chmod` does. A filesystem that stores no
/// owner refuses with `EPERM` — what Linux answers from one — rather than the
/// old silent 0, which told `tar` an ownership was recorded when nothing was.
fn chown_path(path: &str, uid: Option<u32>, gid: Option<u32>) -> Result<u64, Errno> {
    if akuma_vfs_glue::dev_node(path).is_some() || akuma_vfs_glue::is_pty_slave(path) {
        return Ok(0);
    }
    super::perm::check_chown(path, uid, gid)?;
    match akuma_vfs_glue::chown(path, uid, gid) {
        Ok(()) => Ok(0),
        Err(akuma_vfs_glue::FsError::NotSupported) => Err(Errno::EPERM),
        Err(e) => Err(fs_error_to_errno(e)),
    }
}

/// `-1` (as the `u32` the ABI passes) means "leave this id alone".
fn chown_id(raw: u64) -> Option<u32> {
    let id = raw as u32;
    (id != u32::MAX).then_some(id)
}

/// `fchownat(dirfd, path, uid, gid, flags)`. `AT_SYMLINK_NOFOLLOW` changes the
/// link itself (`lchown`); `AT_EMPTY_PATH` with an empty path is `fchown`.
pub(super) fn sys_fchownat(dirfd: i32, path_ptr: UserAddr, uid: u64, gid: u64, flags: u32) -> SysResult {
    let path_ptr = path_ptr.get();
    use akuma_syscalls_linux::flags::at::{AT_EMPTY_PATH, AT_SYMLINK_NOFOLLOW};
    if flags & !(AT_EMPTY_PATH | AT_SYMLINK_NOFOLLOW) != 0 {
        return Err(Errno::EINVAL);
    }
    let raw_path = copy_from_user_str(path_ptr, 512)?;
    if raw_path.is_empty() {
        if flags & AT_EMPTY_PATH != 0 && dirfd >= 0 {
            return Ok(sys_fchown(dirfd as u32, uid, gid));
        }
        return Err(Errno::ENOENT);
    }
    let base: Option<String> = dirfd_base(dirfd, &raw_path)?;
    let _vfs_bkl = VfsBklGuard::new();
    let path = match base {
        Some(b) => akuma_vfs_glue::resolve_path(&b, &raw_path),
        None => akuma_vfs_glue::canonicalize_path(&raw_path),
    };
    let path = if flags & AT_SYMLINK_NOFOLLOW == 0 {
        akuma_vfs_glue::resolve_symlinks(&path)
    } else {
        akuma_vfs_glue::resolve_parent(path)
    };
    if akuma_vfs_glue::is_pty_slave(&path) {
        return Ok(0);
    }
    if !akuma_vfs_glue::exists(&path) && !akuma_vfs_glue::is_symlink(&path) {
        return Err(missing(&path));
    }
    chown_path(&path, chown_id(uid), chown_id(gid))
}

/// `fchown(fd, uid, gid)` — on the file the descriptor names. Anything that
/// is not a file (a pipe, a socket, a device) accepts and ignores it, as before.
pub(super) fn sys_fchown(fd: u32, uid: u64, gid: u64) -> u64 {
    let proc = match akuma_exec::process::current_process_shared() { Some(p) => p, None => return EBADF };
    match proc.get_fd(fd) {
        Some(akuma_exec::process::FileDescriptor::File(f)) => {
            chown_path(&f.path, chown_id(uid), chown_id(gid)).unwrap_or_else(akuma_primitives::errno::Errno::ret)
        }
        Some(_) => 0,
        None => EBADF,
    }
}

pub(super) fn sys_fchmodat(dirfd: i32, path_ptr: UserAddr, mode: u32) -> SysResult {
    let path_ptr = path_ptr.get();
    let raw_path = copy_from_user_str(path_ptr, 512)?;

    // Build the dirfd-relative base path (fd-table lookup only, no disk I/O) before
    // entering the VFS BKL window — mirrors sys_unlinkat/sys_mkdirat/sys_renameat.
    let base: Option<String> = dirfd_base(dirfd, &raw_path)?;

    // `resolve_symlinks` does a real on-disk symlink-target lookup (same class of
    // real lookup as renameat2's RENAME_NOREPLACE `exists` probe, §14.2), and
    // `akuma_vfs_glue::chmod` takes the ext2 write guard for the on-disk mode-bits
    // update — attribution named `fchmodat` (syscall 53) alongside `mkdirat` as the
    // next-largest untouched Phase 2c holders: docs/archive/BKL_VFS_CARVE_OUT.md
    // §14.6.
    let _vfs_bkl = VfsBklGuard::new();

    let path = match base {
        Some(b) => akuma_vfs_glue::resolve_path(&b, &raw_path),
        None => akuma_vfs_glue::canonicalize_path(&raw_path),
    };
    let path = akuma_vfs_glue::resolve_symlinks(&path);

    // chmod on a device node is a no-op that succeeds. Was `/dev/null` and
    // `/dev/zero` only; through the table it covers every node, so
    // `chmod /dev/urandom` stops returning `ENOENT` for a path that exists.
    if akuma_vfs_glue::dev_node(&path).is_some() || akuma_vfs_glue::is_pty_slave(&path) {
        return Ok(0);
    }

    let mode = super::perm::check_chmod(&path, mode)?;
    match akuma_vfs_glue::chmod(&path, mode) {
        Ok(()) => Ok(0),
        Err(e) => Err(fs_error_to_errno(e)),
    }
}

pub(super) fn sys_fallocate(fd: u32, mode: i32, offset: i64, len: i64) -> u64 {
    if offset < 0 || len <= 0 {
        return super::EINVAL;
    }
    let proc = match akuma_exec::process::current_process_shared() { Some(p) => p, None => return EBADF };
    match proc.get_fd(fd) {
        Some(akuma_exec::process::FileDescriptor::File(f)) => {
            if let Err(e) = seal_check(&f, |seals, size| {
                akuma_syscalls_mem::seals::fallocate(seals, mode, (offset as u64).saturating_add(len as u64), size)
            }) {
                return e;
            }
            // By inode once the name is gone — see `sys_ftruncate`.
            match akuma_vfs_glue::fallocate_open_file(&f.path, f.file_key(), mode, offset as u64, len as u64) {
                Ok(()) => 0,
                Err(e) => fs_error_to_errno(e).ret(),
            }
        }
        Some(akuma_exec::process::FileDescriptor::DevNull | akuma_exec::process::FileDescriptor::DevZero) => 0,
        _ => EBADF,
    }
}

pub(super) fn sys_ftruncate(fd: u32, length: i64) -> u64 {
    let proc = match akuma_exec::process::current_process_shared() { Some(p) => p, None => return EBADF };
    match proc.get_fd(fd) {
        Some(akuma_exec::process::FileDescriptor::File(f)) => {
            // Diagnostic (2026-08-15 hunt §14), gated: truncation of a live
            // artifact while dependents map it — see sys_openat's
            // [O_TRUNC-ZAP]. Never fired on this workload (the actor is
            // open(O_TRUNC)+unlink, not ftruncate).
            if akuma_config::SYSCALL_DEBUG_IO_ENABLED
                && length == 0
                && f.path.contains("target")
            {
                akuma_primitives::safe_print!(192, "[FTRUNC-0] pid={} path={}\n",
                    akuma_exec::process::read_current_pid().unwrap_or(0), &f.path);
            }
            if length < 0 {
                return EINVAL;
            }
            if let Err(e) = seal_check(&f, |seals, size| akuma_syscalls_mem::seals::truncate(seals, size, length as u64)) {
                return e;
            }
            // By inode once the name is gone: Chromium sizes its shared
            // memory after unlinking it, and by path that was `ENOENT`.
            match akuma_vfs_glue::truncate_open_file(&f.path, f.file_key(), length as u64) {
                Ok(()) => 0,
                Err(e) => fs_error_to_errno(e).ret(),
            }
        }
        Some(akuma_exec::process::FileDescriptor::DevNull | akuma_exec::process::FileDescriptor::DevZero) => 0,
        _ => EBADF,
    }
}

/// `sync(2)` — flush every mounted filesystem, device write caches included.
///
/// This arm did not exist on x86_64 until 2026-10-05 (musl's `sync()` issues
/// syscall 162 and got `ENOSYS` silently), and the shared AArch64 dispatch
/// answered it with `Ok` **without doing anything**. Neither kernel had a
/// durability barrier at all: ext2's write-back cache sat in front of an
/// adapter whose own acknowledgement meant "in the drive's volatile cache",
/// and nothing below it ever flushed
/// (`docs/archive/AKUMA_AMD64_EXT2_CROSS_FILE_CORRUPTION.md` §11).
///
/// Linux returns 0 unconditionally — a `sync` failure is not something
/// userspace can act on — so per-mount failures go to the console and the
/// syscall succeeds.
pub fn sys_sync() -> u64 {
    // Per-mount failures are unactionable for `sync` (Linux returns 0
    // unconditionally), so they go to the console and the syscall succeeds.
    if akuma_vfs_glue::sync_all_filesystems().is_err() {
        akuma_primitives::safe_print!(128, "[sync] a filesystem failed to flush\n");
    }
    0
}

/// `fsync(2)` — flush the filesystem holding `fd` to media.
///
/// Until 2026-10-05 this answered **0 without flushing anything** — a lie
/// SQLite's `SQLITE_IOERR_FSYNC`-free runs were built on. It is ext2's
/// `Filesystem::sync` now: the write-back cache out, then the device's own
/// barrier. `EINVAL` for descriptors with no filesystem behind them (pipes,
/// sockets — what Linux answers), `EBADF` for unknown fds.
pub fn sys_fsync(fd: u32) -> u64 {
    fsync_fd(fd)
}

/// `syncfs(2)` — the same flush scoped to `fd`'s filesystem.
///
/// That is the whole of what `fsync` has ever done here (the flush is filesystem-granular,
/// not per-file); a separate arm so the ABI distinction is real rather than
/// aliased.
pub fn sys_syncfs(fd: u32) -> u64 {
    fsync_fd(fd)
}

fn fsync_fd(fd: u32) -> u64 {
    let proc = match akuma_exec::process::current_process_shared() { Some(p) => p, None => return EBADF };
    match proc.get_fd(fd) {
        // By inode and mount id, like `read` — an unlinked-but-open fd's
        // filesystem must stay flushable after the name is gone.
        Some(akuma_exec::process::FileDescriptor::File(f)) => {
            match akuma_vfs_glue::sync_open_file(&f.path, f.file_key()) {
                Ok(()) => 0,
                Err(e) => fs_error_to_errno(e).ret(),
            }
        }
        // Nothing of the descriptor's reaches media; success is the honest
        // answer (Linux: fsync on a pipe is EINVAL, on /dev/null it is 0 —
        // this target's device fds are all memory-backed).
        Some(
            akuma_exec::process::FileDescriptor::DevNull
            | akuma_exec::process::FileDescriptor::DevZero,
        ) => 0,
        Some(_) => EINVAL,
        None => EBADF,
    }
}

pub(super) fn sys_truncate(path_ptr: UserAddr, length: i64) -> SysResult {
    let path_ptr = path_ptr.get();
    let path = copy_from_user_str(path_ptr, 512)?;
    let resolved = if path.starts_with('/') {
        path
    } else if let Some(proc) = akuma_exec::process::current_process_shared() {
        akuma_vfs_glue::resolve_path(&proc.cwd.get(), &path)
    } else {
        return Err(Errno::EBADF);
    };
    super::perm::check(&resolved, akuma_isolation::dac::MAY_WRITE)?;
    match akuma_vfs_glue::truncate(&resolved, length as u64) {
        Ok(()) => Ok(0),
        Err(e) => Err(fs_error_to_errno(e)),
    }
}

pub fn sys_statx(dirfd: i32, path_ptr: UserAddr, flags: u32, _mask: u32, buf_ptr: UserAddr) -> SysResult {
    let path_ptr = path_ptr.get();
    let buf_ptr = buf_ptr.get();
    // Early-out before any fs work; the copy at the end validates again for real. Sized
    // from the struct so the two can no longer disagree.
    if !validate_user_ptr(buf_ptr, core::mem::size_of::<Statx>()) { return Err(Errno::EFAULT); }

    let path = copy_from_user_str(path_ptr, 512)?;

    // `fd_inode` is non-zero only for the `AT_EMPTY_PATH` form — "stat the open
    // file description itself", i.e. `fstat` spelled as `statx`. That form gets
    // the same inode-first treatment `sys_fstat` does, so it too keeps answering
    // once the fd's name is gone. Every other form takes a *path* (the dirfd
    // below is only a base to join onto), which no inode number can stand in for.
    let mut fd_inode: u32 = 0;
    let mut fd_mount: u32 = 0;
    let resolved_path = if path.is_empty() {
        if flags & akuma_syscalls_linux::flags::at::AT_EMPTY_PATH != 0 && dirfd >= 0 {
            if let Some(proc) = akuma_exec::process::current_process_shared() {
                if let Some(akuma_exec::process::FileDescriptor::File(f)) = proc.get_fd(dirfd as u32) {
                    fd_inode = f.inode();
                    fd_mount = f.mount_id();
                    f.path
                } else {
                    return Err(Errno::EBADF);
                }
            } else {
                return Err(Errno::EBADF);
            }
        } else {
            return Err(Errno::ENOENT);
        }
    } else {
        resolve_path_at(dirfd, &path)?
    };

    // Everything from here on is symlink resolution + `metadata` — pure VFS, BKL-free.
    // The user copies happen after, from `buf` (a kernel stack buffer), so no user access
    // is interleaved with the fs work.
    let _vfs_bkl = VfsBklGuard::new();

    let follow = flags & akuma_syscalls_linux::flags::at::AT_SYMLINK_NOFOLLOW == 0;
    let resolved_path = if follow { resolved_path } else { akuma_vfs_glue::resolve_parent(resolved_path) };

    // The mount the answer came from, for `stx_dev`/`stx_mnt_id` (the `0:<id>` `mountinfo` prints). `0` for a
    // synthetic node, which reports device 1 as before.
    let mut mount_of_answer: u32 = fd_mount;
    let (mode, ino, size, nlink, atime, mtime, ctime, rdev_major, rdev_minor, uid, gid) =
        // The second copy of `sys_newfstatat`'s device arms, now the same
        // single lookup — see the comment there.
        if let Some(node) = akuma_vfs_glue::dev_node(&resolved_path) {
            (node.mode() as u16, node.ino, 0u64, 1u32, 0i64, 0i64, 0i64, node.major, node.minor, 0u32, 0u32)
        } else if !follow && akuma_vfs_glue::is_symlink(&resolved_path) {
            let target = akuma_vfs_glue::read_symlink(&resolved_path).unwrap_or_default();
            (0o120777u16, 1, target.len() as u64, 1, 0, 0, 0, 0, 0, 0, 0)
        } else {
            let final_path = if follow { akuma_vfs_glue::resolve_symlinks(&resolved_path) } else { resolved_path };
            let found = if fd_inode == 0 {
                akuma_vfs_glue::metadata_with_mount(&final_path).map(|(m, id)| { mount_of_answer = id; m })
            } else {
                akuma_vfs_glue::metadata_open_file(&final_path, akuma_primitives::FileKey::try_from_raw(fd_mount, fd_inode))
            };
            if let Ok(meta) = found {
                (meta.mode as u16, meta.inode, meta.size,
                 meta.nlink(),
                 meta.accessed.unwrap_or(0) as i64,
                 meta.modified.unwrap_or(0) as i64,
                 meta.created.unwrap_or(0) as i64,
                 0, 0, meta.uid, meta.gid)
            } else if akuma_vfs_glue::is_symlink(&final_path) {
                let target = akuma_vfs_glue::read_symlink(&final_path).unwrap_or_default();
                (0o120777u16, 1, target.len() as u64, 1, 0, 0, 0, 0, 0, 0, 0)
            } else {
                return Err(missing(&final_path));
            }
        };

    let blksize: u32 = 4096;
    let blocks: u64 = size.div_ceil(512);

    // STATX_BASIC_STATS covers type/mode/nlink/uid/gid/ino/size/blocks/times
    const STATX_BASIC_STATS: u32 = 0x07ff;

    // Only the fields STATX_BASIC_STATS advertises are filled; the rest stay zero, as
    // they did when this was a zeroed byte buffer. `stx_attributes`/`stx_attributes_mask`
    // are unsupported, so both stay zero too.
    let statx = Statx {
        stx_mask: STATX_BASIC_STATS,
        stx_blksize: blksize,
        stx_nlink: nlink,
        stx_mode: mode,
        stx_uid: uid,
        stx_gid: gid,
        stx_ino: ino,
        stx_size: size,
        stx_blocks: blocks,
        stx_atime: StatxTimestamp { tv_sec: atime, ..Default::default() },
        stx_ctime: StatxTimestamp { tv_sec: ctime, ..Default::default() },
        stx_mtime: StatxTimestamp { tv_sec: mtime, ..Default::default() },
        stx_rdev_major: rdev_major,
        stx_rdev_minor: rdev_minor,
        // The device the file lives on: `0:<mount id>`, matching `sys_newfstatat`'s `st_dev` and `mountinfo`.
        stx_dev_major: 0,
        stx_dev_minor: if mount_of_answer == 0 { 1 } else { mount_of_answer },
        stx_mnt_id: u64::from(if mount_of_answer == 0 { 1 } else { mount_of_answer }),
        ..Default::default()
    };

    if write_user_val(buf_ptr, &statx).is_err() {
        return Err(Errno::EFAULT);
    }
    Ok(0)
}

/// `utimensat(2)` — set a file's timestamps.
///
/// **This was `nr::UTIMENSAT => 0` in the dispatch table until 2026-08-28: a
/// bare stub that answered "success" to everything, including a path that does
/// not exist.** That is not a harmless approximation, because of how the
/// canonical caller is written. busybox `touch` does:
///
/// ```c
/// if (utimensat(AT_FDCWD, path, ts, 0) != 0) {
///     if (errno == ENOENT) { fd = open(path, O_RDWR | O_CREAT, 0666); ... }
/// }
/// ```
///
/// — it tries to stamp the file first and treats `ENOENT` as "so create it".
/// Against a stub that always returns 0, the `if` never fires, so `touch newfile`
/// **exits 0 and creates nothing**. Silent, and it looks like the filesystem lost
/// the write rather than like a missing syscall
/// (`docs/archive/UTIMENSAT_STUB_TOUCH.md`).
///
/// # What is real here and what is not
///
/// The *errors* are real: `ENOENT` for a missing path, `EBADF` for a bad `dirfd`
/// or `fd`, `EFAULT` for an unreadable `times`, `EINVAL` for a malformed one.
/// Those are what callers branch on, and they are the whole reason this exists.
///
/// The *timestamps are still discarded*, and that is a genuine limitation rather
/// than an oversight: `akuma_vfs::Filesystem` has no set-times operation at all
/// and `Metadata`'s `modified`/`accessed` are read-only, so there is nowhere to
/// put them. So `touch file` now works and `touch -d '2001-01-01' file` silently
/// does not change the date. Fixing that means adding a write path to the VFS
/// trait and ext2 inode writeback — out of scope here, and noted in the write-up.
///
/// Reporting `ENOSYS` instead would be the honest alternative, and it is worse:
/// it puts `touch` back to failing outright, which is the state this replaces.
pub fn sys_utimensat(dirfd: i32, path_ptr: UserAddr, times_ptr: UserAddr, flags: u32) -> SysResult {
    let path_ptr = path_ptr.get();
    let times_ptr = times_ptr.get();
    use akuma_syscalls_linux::flags::at::{AT_EMPTY_PATH, AT_SYMLINK_NOFOLLOW};
    use akuma_syscalls_linux::flags::utimensat::{UTIME_NOW, UTIME_OMIT};

    if flags & !(AT_SYMLINK_NOFOLLOW | AT_EMPTY_PATH) != 0 {
        return Err(Errno::EINVAL);
    }

    // A NULL `times` means "both to now" and needs no read. Otherwise it is two
    // `struct timespec`, and a malformed one is EINVAL *before* any lookup —
    // Linux validates the argument regardless of whether the path resolves.
    // Wall-clock seconds, for a NULL `times` and for `UTIME_NOW`. `None` means the
    // clock has never been set (no RTC and no SNTP yet), in which case there is no
    // meaningful "now" to store — the stamps are left alone rather than set to 0,
    // which would date every touched file to 1970.
    let now_secs = crate::hooks::utc_time_us().map(|us| us / 1_000_000);

    // A NULL `times` means "both to now". Otherwise it is two `struct timespec`,
    // and a malformed one is EINVAL *before* any lookup — Linux validates the
    // argument regardless of whether the path resolves.
    // Whether every stamp being set is "now" — the case Linux lets anyone with
    // write access do, where an explicit time needs ownership.
    let mut to_now = true;
    let (atime, mtime) = if times_ptr == 0 {
        (now_secs, now_secs)
    } else {
        let mut times = [Timespec::default(); 2];
        // `read_user_into` reports a POSITIVE errno; `?` here would hand
        // userspace a success-looking 14. See `flat` in mod.rs.
        if read_user_into(&mut times, times_ptr).is_err() {
            return Err(Errno::EFAULT);
        }
        for t in &times {
            let ns = t.tv_nsec;
            if ns != UTIME_NOW && ns != UTIME_OMIT && !(0..1_000_000_000).contains(&ns) {
                return Err(Errno::EINVAL);
            }
        }
        // `times[0]` is atime, `times[1]` mtime. `UTIME_OMIT` -> leave alone
        // (`None`); `UTIME_NOW` -> the clock; otherwise the supplied `tv_sec`.
        // Sub-second precision is dropped: ext2 stores whole seconds.
        to_now = times.iter().all(|t| t.tv_nsec == UTIME_NOW || t.tv_nsec == UTIME_OMIT);
        let pick = |t: &Timespec| -> Option<u64> {
            match t.tv_nsec {
                UTIME_OMIT => None,
                UTIME_NOW => now_secs,
                _ => Some(t.tv_sec.cast_unsigned()),
            }
        };
        (pick(&times[0]), pick(&times[1]))
    };

    // `path == NULL` is glibc/musl's `futimens(fd)`: the target is `dirfd`
    // itself, so there is no path to resolve and `AT_FDCWD` is not meaningful.
    if path_ptr == 0 {
        if dirfd < 0 {
            return Err(Errno::EBADF);
        }
        let Some(proc) = akuma_exec::process::current_process_shared() else {
            return Err(Errno::EBADF);
        };
        return if proc.get_fd(dirfd as u32).is_some() { Ok(0) } else { Err(Errno::EBADF) };
    }

    let raw_path = copy_from_user_str(path_ptr, 512)?;
    let resolved = resolve_path_at(dirfd, &raw_path)?;
    // `AT_SYMLINK_NOFOLLOW` stamps the link itself; without it we follow, so the
    // existence test must be of the target — a dangling symlink is ENOENT.
    let target = if flags & AT_SYMLINK_NOFOLLOW == 0 {
        akuma_vfs_glue::resolve_symlinks(&resolved)
    } else {
        akuma_vfs_glue::resolve_parent(resolved)
    };
    // `vfs::exists` already covers the device table, `/dev` itself and mtab, so
    // `touch /dev/null` succeeds the way it does on Linux.
    if !akuma_vfs_glue::exists(&target) {
        return Err(missing(&target));
    }
    super::perm::check_set_times(&target, to_now)?;
    // Existence is already established above, so the two "there is no inode to
    // stamp" answers are success, not failure:
    //
    //   * `NotSupported` — the filesystem has no `set_times` (the trait default).
    //   * `NotFound`     — the path resolves to no filesystem at all. Every
    //     synthetic path `vfs::exists` knows about lands here: device nodes,
    //     `/dev` itself, `/proc/mounts`. `with_fs_write` has no mount to hand
    //     them to.
    //
    // Reporting either as an error would put `touch /dev/null` back to failing,
    // which is what the boot test caught when this arm only accepted
    // `NotSupported`. The one thing it costs: if a peer unlinks the file between
    // the `exists` check and here, Linux would say `ENOENT` and this says 0 — a
    // benign divergence under a race, against a real regression for every device
    // node on every run.
    match akuma_vfs_glue::set_times(&target, atime, mtime) {
        Ok(()) | Err(akuma_vfs_glue::FsError::NotSupported | akuma_vfs_glue::FsError::NotFound) => Ok(0),
        Err(e) => Err(fs_error_to_errno(e)),
    }
}

/// `access`/`faccessat`/`faccessat2`.
///
/// `F_OK` (0) is existence; `R_OK`/`W_OK`/`X_OK` (4/2/1 — the same bits as `dac::MAY_*`) are the permission check
/// `open`/`execve` would make. Real ids and effective ids are one value here,
/// so `AT_EACCESS` changes nothing. Until 2026-10-14 `mode` was ignored and
/// every existing path was "accessible".
pub fn sys_faccessat2(dirfd: i32, path_ptr: UserAddr, mode: u32, _flags: u32) -> SysResult {
    let path_ptr = path_ptr.get();
    let path = copy_from_user_str(path_ptr, 512)?;
    
    let resolved_path = resolve_path_at(dirfd, &path)?;
    
    let final_path = akuma_vfs_glue::resolve_symlinks(&resolved_path);
    if akuma_vfs_glue::fs::exists(&final_path) {
        super::perm::check(&final_path, mode & 7)?;
        Ok(0)
    } else if akuma_vfs_glue::is_symlink(&resolved_path) {
        Ok(0)
    } else {
        if akuma_config::SYSCALL_DEBUG_IO_ENABLED {
            akuma_primitives::safe_print!(128, "[syscall] faccessat: ENOENT {}\n", final_path);
        }
        Err(missing(&final_path))
    }
}

pub(super) fn sys_getcwd(buf_ptr: UserAddr, size: usize) -> u64 {
    let buf_ptr = buf_ptr.get();
    if !validate_user_ptr(buf_ptr, size) { return EFAULT; }
    if let Some(proc) = akuma_exec::process::current_process_shared() {
        let cwd = proc.cwd.get();
        let cwd_bytes = cwd.as_bytes();
        if cwd_bytes.len() + 1 > size {
            return ERANGE;
        }
        let mut temp = alloc::vec![0u8; cwd_bytes.len() + 1];
        temp[..cwd_bytes.len()].copy_from_slice(cwd_bytes);
        temp[cwd_bytes.len()] = 0;
        
        if copy_to_user(buf_ptr, &temp).is_err() {
            return EFAULT;
        }
        return temp.len() as u64;
    }
    ENOENT
}

pub fn sys_fcntl(fd: u32, cmd: u32, arg: u64) -> u64 {
    // The command table, and the two flag bits `fcntl` moves, from
    // `akuma-syscalls-linux`. `F_SETLK`/`F_SETLKW`/`F_GETLK` are advisory
    // record locking — no-op stubs, we have no lock state. `F_SETOWN`/
    // `F_GETOWN` set the SIGIO owner for an fd, paired with `ioctl(FIOASYNC)`
    // (src/syscall/term.rs); also a no-op, because Akuma delivers no SIGIO —
    // but nginx's `ngx_spawn_process` treats a failing `F_SETOWN` as fatal
    // before it ever calls fork(), so accepting it is what lets the worker
    // process actually spawn.
    use akuma_syscalls_linux::flags::fcntl::{
        F_ADD_SEALS, F_DUPFD, F_DUPFD_CLOEXEC, F_GETFD, F_GETFL, F_GETLK, F_GETOWN, F_GET_SEALS, F_SETFD,
        F_GETPIPE_SZ, F_SETFL, F_SETLK, F_SETLKW, F_SETOWN, F_SETPIPE_SZ,
    };
    // `arg` and this function's return are the raw 64-bit syscall registers, so
    // the two bits tested against them are widened once, here.
    const FD_CLOEXEC: u64 = akuma_syscalls_linux::flags::fcntl::FD_CLOEXEC as u64;
    const O_NONBLOCK: u64 = akuma_syscalls_linux::flags::open::O_NONBLOCK as u64;

    let proc = match akuma_exec::process::current_process_shared() { Some(p) => p, None => return EBADF };

    if proc.get_fd(fd).is_none() {
        return EBADF;
    }

    match cmd {
        F_DUPFD | F_DUPFD_CLOEXEC => {
            let entry = match proc.get_fd(fd) { Some(e) => e, None => return EBADF };
            if arg >= NOFILE {
                return EINVAL;
            }
            if fd_table_full(proc) {
                return EMFILE;
            }
            // Bump refcounts before inserting the duplicate entry. One list, in
            // `akuma_exec::process::clone_fd_refs`. This was a local four-arm
            // copy that had drifted: `EventFd` and `RumpSocket` are refcounted
            // but were handled only on the fork path, so a dup of either
            // produced an unreferenced alias and the first close destroyed the
            // object under the surviving fd.
            akuma_exec::process::clone_fd_refs(&entry);
            let new_fd = proc.alloc_fd_from(arg as u32, entry);
            if cmd == F_DUPFD_CLOEXEC {
                proc.set_cloexec(new_fd);
            }
            // The dup carries `O_NONBLOCK`, as `sys_dup` (the description's flag on Linux).
            if proc.is_nonblock(fd) {
                proc.set_nonblock(new_fd);
            }
            u64::from(new_fd)
        }
        F_GETFD => {
            if proc.is_cloexec(fd) { FD_CLOEXEC } else { 0 }
        }
        F_SETFD => {
            if arg & FD_CLOEXEC != 0 {
                proc.set_cloexec(fd);
            } else {
                proc.clear_cloexec(fd);
            }
            0
        }
        F_GETFL => {
            // A regular file reports the access mode and O_APPEND it was opened
            // with (see `getfl_status`); every other kind of fd keeps reporting
            // only O_NONBLOCK, as before.
            let nonblock = proc.is_nonblock(fd);
            match proc.get_fd(fd) {
                Some(akuma_exec::process::FileDescriptor::File(f)) => {
                    u64::from(akuma_syscalls_linux::flags::fcntl::getfl_status(f.flags, nonblock))
                }
                _ => if nonblock { O_NONBLOCK } else { 0 },
            }
        }
        F_SETFL => {
            if arg & O_NONBLOCK != 0 {
                proc.set_nonblock(fd);
            } else {
                proc.clear_nonblock(fd);
            }
            0
        }
        // Advisory locks: we keep no lock state, so nothing ever conflicts.
        //
        // `F_GETLK` must SAY so: Linux rewrites `l_type` to `F_UNLCK` when the
        // queried range could be locked, and leaves the caller's own request type
        // there when it could not. Returning 0 with the buffer untouched told every
        // caller "someone holds this" — SQLite's `unixLockSharedMemory` asks exactly
        // this of its WAL `-shm` file, took `SQLITE_BUSY`, and surfaced it as
        // `SQLITE_PROTOCOL` ("locking protocol", code 15): goose could not open its
        // session database at all. Only `l_type` (offset 0 on both ABIs) is written,
        // as POSIX specifies for the unlocked case.
        // Real POSIX record locks now — `recordlock` (table: `akuma-reclock`).
        F_GETLK | F_SETLK | F_SETLKW => super::recordlock::sys_fcntl_lock(fd, cmd, arg),
        F_SETOWN | F_GETOWN => 0,
        // Pipe capacity, either end; a named pipe's descriptors are pipe ends too. Anything
        // else is `EBADF`, as on Linux. `F_SETPIPE_SZ` returns the size granted (whole pages).
        F_GETPIPE_SZ | F_SETPIPE_SZ => {
            let id = match proc.get_fd(fd) {
                Some(akuma_exec::process::FileDescriptor::PipeRead(id) | akuma_exec::process::FileDescriptor::PipeWrite(id)) => id,
                _ => return EBADF,
            };
            if cmd == F_GETPIPE_SZ {
                return super::pipe::pipe_capacity(id).map_or(EBADF, |n| n as u64);
            }
            let Some(size) = akuma_syscalls_linux::flags::fcntl::pipe_size(arg) else { return EPERM };
            match super::pipe::pipe_set_capacity(id, size) {
                Ok(()) => size as u64,
                Err(akuma_pipes::SetCapacityError::Busy) => EBUSY,
                Err(akuma_pipes::SetCapacityError::NoSuchPipe) => EBADF,
            }
        }
        // memfd seals: the set is the file's, shared by every copy of the descriptor
        // (`KernelFile::seals`); any other file has none and answers `EINVAL`.
        F_GET_SEALS => match proc.get_fd(fd) {
            Some(akuma_exec::process::FileDescriptor::File(f)) => f.seals().map_or(EINVAL, u64::from),
            _ => EINVAL,
        },
        F_ADD_SEALS => match proc.get_fd(fd) {
            // Linux refuses a descriptor not open for writing with `EPERM`.
            Some(akuma_exec::process::FileDescriptor::File(f)) if f.seals().is_some()
                && !akuma_syscalls_linux::flags::open::may_write(f.flags) => EPERM,
            Some(akuma_exec::process::FileDescriptor::File(f)) => {
                match f.update_seals(|cur| akuma_syscalls_mem::seals::add(cur, arg)) {
                    Some(Ok(_)) => 0,
                    Some(Err(e)) => e,
                    None => EINVAL,
                }
            }
            _ => EINVAL,
        },
        _ => {
            if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
                akuma_primitives::safe_print!(192, "[fcntl] UNSUPPORTED: pid={} fd={} cmd={} arg={:#x}\n",
                proc.pid, fd, cmd, arg);
            }
            EINVAL
        },
    }
}

pub(super) fn sys_mkdirat(dirfd: i32, path_ptr: UserAddr, mode: u32) -> SysResult {
    let path_ptr = path_ptr.get();
    let raw_path = copy_from_user_str(path_ptr, 512)?;
    let raw_path = expand_own_proc_fd_prefix(&raw_path).unwrap_or(raw_path);

    // Build the dirfd-relative base path (fd-table lookup only, no disk I/O) before
    // entering the VFS BKL window — mirrors sys_unlinkat/sys_renameat: early-return
    // EBADF paths must not pay for a BKL drop/reacquire when no on-disk work will
    // happen.
    let base: Option<String> = dirfd_base(dirfd, &raw_path)?;

    // `akuma_vfs_glue::fs::create_dir` takes the ext2 write guard for the on-disk inode
    // allocation + directory-entry write — attribution named `mkdirat` (syscall 34)
    // the next-largest untouched Phase 2c holder after `renameat`:
    // docs/archive/BKL_VFS_CARVE_OUT.md §14.6.
    let _vfs_bkl = VfsBklGuard::new();

    let path = match base {
        Some(b) => akuma_vfs_glue::resolve_path(&b, &raw_path),
        None => akuma_vfs_glue::canonicalize_path(&raw_path),
    };
    let path = akuma_vfs_glue::resolve_parent(path);

    if akuma_config::SYSCALL_DEBUG_IO_ENABLED {
        akuma_primitives::safe_print!(256, "[syscall] mkdirat({}) dirfd={}\n", &path, dirfd);
    }

    super::perm::check_create(&path)?;
    match akuma_vfs_glue::fs::create_dir(&path) {
        // The requested mode, as Linux applies it: `mode & ~umask`, keeping
        // the permission bits and the sticky bit (`S_IRWXUGO | S_ISVTX`).
        // `mode` was ignored until 2026-10-08 and every directory got the
        // filesystem's default, so `mkdtemp`'s 0700 came out 0755 — and
        // Chromium's ProcessSingleton `CHECK`s that its socket directory is
        // exactly 0700 (`process_singleton_posix.cc`). A failed chmod leaves the
        // directory as created: the mkdir itself succeeded.
        Ok(()) => {
            let _ = akuma_vfs_glue::chmod(&path, mode & !super::cred::current_umask() & 0o1777);
            super::perm::own_new(&path);
            Ok(0)
        }
        Err(e) => Err(fs_error_to_errno(e)),
    }
}

pub(super) fn sys_unlinkat(dirfd: i32, path_ptr: UserAddr, flags: u32) -> SysResult {
    let path_ptr = path_ptr.get();
    let path = copy_from_user_str(path_ptr, 512)?;
    let path = expand_own_proc_fd_prefix(&path).unwrap_or(path);

    // Build the dirfd-relative base path (fd-table lookups only, no disk I/O) before
    // entering the VFS BKL window — matches sys_statx/sys_newfstatat: the early-return
    // EBADF paths must not pay for a BKL drop/reacquire when no on-disk work will happen.
    //
    // The path walk + inode deletion below is exactly the on-disk mutating work Phase 2c
    // targets: `unlinkat` (syscall 35) measured 72.6% of all cross-core BKL wait —
    // docs/archive/BKL_VFS_CARVE_OUT.md §11.6.
    let base: Option<String> = dirfd_base(dirfd, &path)?;

    // From here on is pure VFS work (directory walk + ext2 inode/block deallocation, which
    // takes the ext2 write guard) — run it BKL-free. `remove_file` of a large file can hold
    // the write guard for tens of seconds (§7.2: one 735 MB `rm` = ~40 s), which is the
    // hold this carve-out exists to remove from the peer core's view.
    let _vfs_bkl = VfsBklGuard::new();

    let resolved = match base {
        Some(b) => akuma_vfs_glue::resolve_path(&b, &path),
        None => akuma_vfs_glue::canonicalize_path(&path),
    };
    let resolved = akuma_vfs_glue::resolve_parent(resolved);

    if akuma_config::SYSCALL_DEBUG_IO_ENABLED {
        akuma_primitives::safe_print!(256, "[syscall] unlinkat({}) flags=0x{:x}\n", &resolved, flags);
        // Diagnostic (2026-08-15 hunt §14): unlink frees the inode for reuse
        // while other processes may still hold lazy regions naming it — their
        // fills then read whatever file next claims the number (decode
        // garbage). This print caught the actor (cargo clean, 1000+/build).
        // Same gate as the trace above it; target-scoped to cut noise.
        if resolved.contains("target") {
            akuma_primitives::safe_print!(192,
                "[UNLINK] pid={} path={}\n",
                akuma_exec::process::read_current_pid().unwrap_or(0), &resolved);
        }
    }

    super::perm::check_delete(&resolved)?;
    if flags & akuma_syscalls_linux::flags::at::AT_REMOVEDIR != 0 {
        match akuma_vfs_glue::fs::remove_dir(&resolved) {
            Ok(()) => Ok(0),
            Err(e) => Err(fs_error_to_errno(e)),
        }
    } else {
        akuma_vfs_glue::remove_symlink(&resolved);
        match akuma_vfs_glue::fs::remove_file(&resolved) {
            Ok(()) => Ok(0),
            Err(e) => Err(fs_error_to_errno(e)),
        }
    }
}

pub(super) fn sys_renameat(olddirfd: i32, oldpath_ptr: UserAddr, newdirfd: i32, newpath_ptr: UserAddr) -> SysResult {
    let oldpath_ptr = oldpath_ptr.get();
    let newpath_ptr = newpath_ptr.get();
    let raw_old = copy_from_user_str(oldpath_ptr, 512)?;
    let raw_new = copy_from_user_str(newpath_ptr, 512)?;

    // From here on is pure VFS work (dirfd/cwd-relative path resolution
    // plus the on-disk directory-entry rewrite in
    // `akuma_vfs_glue::fs::rename`, which takes the ext2 write guard). Mirrors `sys_unlinkat`
    // (§12) — attribution named `renameat` (syscall 38) the largest untouched-syscall
    // BKL holder after `unlinkat`/`openat`: docs/archive/BKL_VFS_CARVE_OUT.md §14.
    let _vfs_bkl = VfsBklGuard::new();

    let oldpath = resolve_entry_at(olddirfd, &raw_old)?;
    let newpath = resolve_entry_at(newdirfd, &raw_new)?;
    if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
        akuma_primitives::safe_print!(256, "[syscall] renameat: {} -> {}\n", oldpath, newpath);
    }
    check_rename(&oldpath, &newpath)?;
    match akuma_vfs_glue::fs::rename(&oldpath, &newpath) {
        Ok(()) => Ok(0),
        Err(e) => Err(fs_error_to_errno(e)),
    }
}

/// The permission side of a rename: removing the old name (sticky rules
/// included) and either adding the new one or replacing what is there.
fn check_rename(oldpath: &str, newpath: &str) -> Result<(), Errno> {
    super::perm::check_delete(oldpath)?;
    if akuma_vfs_glue::exists(newpath) {
        super::perm::check_delete(newpath)
    } else {
        super::perm::check_create(newpath)
    }
}

const RENAME_NOREPLACE: u32 = 1;
const RENAME_EXCHANGE: u32 = 2;

pub(super) fn sys_renameat2(olddirfd: i32, oldpath_ptr: UserAddr, newdirfd: i32, newpath_ptr: UserAddr, flags: u32) -> SysResult {
    let oldpath_ptr = oldpath_ptr.get();
    let newpath_ptr = newpath_ptr.get();
    if flags & !(RENAME_NOREPLACE | RENAME_EXCHANGE) != 0 {
        return Err(Errno::EINVAL);
    }
    if flags & RENAME_NOREPLACE != 0 && flags & RENAME_EXCHANGE != 0 {
        return Err(Errno::EINVAL);
    }

    let raw_old = copy_from_user_str(oldpath_ptr, 512)?;
    let raw_new = copy_from_user_str(newpath_ptr, 512)?;

    // See sys_renameat above: the window covers path resolution, the `exists` probe (a real lookup) and `akuma_vfs_glue::fs::rename`
    // (the ext2-write-guarded directory-entry rewrite).
    let _vfs_bkl = VfsBklGuard::new();

    let oldpath = resolve_entry_at(olddirfd, &raw_old)?;
    let newpath = resolve_entry_at(newdirfd, &raw_new)?;

    if flags & RENAME_NOREPLACE != 0 && akuma_vfs_glue::exists(&newpath) {
        return Err(Errno::EEXIST);
    }

    if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
        akuma_primitives::safe_print!(256, "[syscall] renameat2: {} -> {} flags=0x{:x}\n", oldpath, newpath, flags);
    }
    check_rename(&oldpath, &newpath)?;
    match akuma_vfs_glue::fs::rename(&oldpath, &newpath) {
        Ok(()) => Ok(0),
        Err(e) => Err(fs_error_to_errno(e)),
    }
}

pub(super) fn sys_symlinkat(target_ptr: UserAddr, newdirfd: i32, linkpath_ptr: UserAddr) -> SysResult {
    let target_ptr = target_ptr.get();
    let linkpath_ptr = linkpath_ptr.get();
    let target = copy_from_user_str(target_ptr, 1024)?;
    let raw_link = copy_from_user_str(linkpath_ptr, 1024)?;
    let link_path = resolve_entry_at(newdirfd, &raw_link)?;
    if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
        akuma_primitives::safe_print!(256, "[syscall] symlinkat: {} -> {}\n", link_path, target);
    }
    super::perm::check_create(&link_path)?;
    match akuma_vfs_glue::create_symlink(&link_path, &target) {
        Ok(()) => {
            super::perm::own_new(&link_path);
            Ok(0)
        }
        Err(e) => Err(fs_error_to_errno(e)),
    }
}

/// `linkat(2)`: `newpath` becomes another name for `oldpath`'s inode
/// (`Filesystem::link`).
///
/// Until 2026-10-14 this read the whole source into a kernel buffer and wrote
/// it out as a new file: every link was a copy, `st_nlink` stayed 1, and —
/// because `write_file` truncates an existing file — `link(a, b)` silently
/// **overwrote** `b` instead of failing `EEXIST`, so two processes using
/// `link()` as an exclusive create (maildir, lock files) both "won". No heap
/// now beyond the two path strings.
///
/// `oldpath` is not followed unless `AT_SYMLINK_FOLLOW` is set (Linux's
/// default: a link to a symlink names the symlink). `AT_EMPTY_PATH` with an
/// empty `oldpath` links the file `olddirfd` refers to.
pub(super) fn sys_linkat(olddirfd: i32, oldpath_ptr: UserAddr, newdirfd: i32, newpath_ptr: UserAddr, flags: u32) -> SysResult {
    let oldpath_ptr = oldpath_ptr.get();
    let newpath_ptr = newpath_ptr.get();
    use akuma_syscalls_linux::flags::at::{AT_EMPTY_PATH, AT_SYMLINK_FOLLOW};
    if flags & !(AT_SYMLINK_FOLLOW | AT_EMPTY_PATH) != 0 {
        return Err(Errno::EINVAL);
    }
    let oldpath = copy_from_user_str(oldpath_ptr, 1024)?;
    let newpath = copy_from_user_str(newpath_ptr, 1024)?;
    let _vfs_bkl = VfsBklGuard::new();

    let src = if oldpath.is_empty() {
        if flags & AT_EMPTY_PATH == 0 || olddirfd < 0 {
            return Err(Errno::ENOENT);
        }
        match akuma_exec::process::current_process_shared().and_then(|p| p.get_fd(olddirfd as u32)) {
            Some(akuma_exec::process::FileDescriptor::File(f)) => f.path,
            Some(_) => return Err(Errno::EPERM),
            None => return Err(Errno::EBADF),
        }
    } else {
        let p = resolve_path_at(olddirfd, &oldpath)?;
        if flags & AT_SYMLINK_FOLLOW != 0 { akuma_vfs_glue::resolve_symlinks(&p) } else { akuma_vfs_glue::resolve_parent(p) }
    };
    let dst = resolve_entry_at(newdirfd, &newpath)?;

    if !akuma_vfs_glue::exists(&src) && !akuma_vfs_glue::is_symlink(&src) {
        return Err(missing(&src));
    }
    if akuma_vfs_glue::metadata(&src).is_ok_and(|m| m.is_dir) {
        return Err(Errno::EPERM);
    }
    super::perm::check_create(&dst)?;
    super::perm::check_link_source(&src)?;

    match akuma_vfs_glue::link(&src, &dst) {
        Ok(()) => Ok(0),
        // A filesystem without hard links, and a directory, are both `EPERM`.
        Err(akuma_vfs_glue::FsError::NotSupported | akuma_vfs_glue::FsError::PermissionDenied) => Err(Errno::EPERM),
        Err(e) => Err(fs_error_to_errno(e)),
    }
}

pub(super) fn sys_readlinkat(dirfd: i32, path_ptr: UserAddr, buf_ptr: UserAddr, bufsize: usize) -> SysResult {
    let path_ptr = path_ptr.get();
    let buf_ptr = buf_ptr.get();
    let raw_path = copy_from_user_str(path_ptr, 1024)?;
    let path = resolve_entry_at(dirfd, &raw_path)?;

    // `/proc/self/exe` is served by the generic path below — procfs answers
    // `<pid>/exe` as a symlink now. The interception that stood here had one
    // behaviour worth naming as it goes: with no current process it answered
    // the **fabricated** target `/bin/unknown`, where the generic path answers
    // `ENOENT`. A made-up path a caller cannot distinguish from a real one is
    // the failure mode this tree keeps paying for elsewhere; the honest refusal
    // replaces it.

    // Try filesystem symlinks first (includes File fds in procfs)
    let target = akuma_vfs_glue::read_symlink(&path)
        // Fall back to procfs fd description for non-file fds (pipes, sockets, etc.)
        .or_else(|| akuma_vfs_glue::proc::proc_fd_description(&path));

    if let Some(target) = target {
        if !validate_user_ptr(buf_ptr, bufsize) { return Err(Errno::EFAULT); }
        let bytes = target.as_bytes();
        let copy_len = bytes.len().min(bufsize);
        if copy_to_user(buf_ptr, &bytes[..copy_len]).is_err() {
            return Err(Errno::EFAULT);
        }
        return Ok(copy_len as u64);
    }

    if akuma_vfs_glue::exists(&path) {
        Err(Errno::EINVAL)
    } else {
        Err(missing(&path))
    }
}

/// One `getdents64` call, pure: fill as many dirent records from `entries`
/// as fit in `buf`, starting at `position`. Returns
/// `(bytes_written, records_written)`; `(0, 0)` means end-of-directory when
/// `position >= entries.len()`, and "the next record does not fit" (the
/// caller's `EINVAL`) when records remain.
///
/// Borrowing, deliberately: the arm below used to `cached.clone()` the whole
/// snapshot **per call**, so listing the trashcan's `/root` (101,161 live
/// entries, Inode 1589249) cost ~100 k `String` allocations under the VFS BKL
/// on *every* call — a ~1,300-call stream became tens of CPU-minutes at 100 %
/// with the whole box's kernel lock starved (`ls /root` never reached EOF;
/// `docs/archive/AMD64_UNSAFE_REDUCTION_TRAP_MSR.md` "Things found on the
/// way"). A slice borrow makes that shape impossible to reintroduce here
/// without a visible `clone()` at this call site.
fn getdents_step(
    entries: &[akuma_exec::process::DirCacheEntry],
    position: usize,
    buf: &mut [u8],
) -> (usize, usize) {
    if position >= entries.len() { return (0, 0); }
    akuma_syscalls_linux::dirent::fill(
        entries[position..].iter().map(|e| (e.name.as_str(), e.d_type)),
        1,
        buf,
    )
}

/// `getdents64(fd, dirp, count)`.
///
/// `pub` since the amd64 kernel forwards to it (4b batch 3a) — the dispatcher
/// there hands the syscall to [`crate::handle_syscall`], and the forward exists
/// for that kernel's own self-tests, which call it by name.
pub fn sys_getdents64(fd: u32, ptr: UserAddr, size: usize) -> u64 {
    let ptr = ptr.get();
    if !validate_user_ptr(ptr, size) { return EFAULT; }
    // Clamped rather than trusted, and the clamp is *below* the validation so
    // a caller with a partly-unmapped buffer still gets `EFAULT` for the range
    // it named. `size` is a ring-3 number and it is this function's kernel
    // allocation: 64 KiB is the same bound the `read`/`write`/`pread` arms in
    // this file already impose, and it costs a caller nothing, because filling
    // fewer records than the buffer holds is `getdents64(2)`'s contract — every
    // caller loops until it gets 0. The amd64 arm carried this clamp before it
    // folded here (4b batch 3a) and folding must not lose a bound.
    let size = size.min(64 * 1024);
    let proc = match akuma_exec::process::current_process_shared() { Some(p) => p, None => return ESRCH };
    let _vfs_bkl = VfsBklGuard::new();

    // Borrowed peek — path and cache-miss check. NOT `get_fd`: that hands back
    // a deep clone of the fd entry, and a directory fd's `dir_cache` can hold
    // ~100 k heap `String`s — which put a ~60 ms allocation storm inside every
    // call of a listing of the trashcan's `/root` even after the arm itself
    // stopped cloning (probe on the metal: 70 ms/call average; the fill itself
    // is microseconds).
    let peeked = proc.with_fd(fd, |e| match e {
        akuma_exec::process::FileDescriptor::File(f) => {
            Some((f.path.clone(), f.dir_cache.is_none()))
        }
        _ => None,
    });
    let (path, missing) = match peeked {
        Some(Some(peek)) => peek,
        _ => return EBADF,
    };

    // Cache miss: build the snapshot once, then move it into the fd below — a
    // move, not the two full clones (one for the snapshot, one per call
    // thereafter) this arm used to do. `list_dir` walks the disk under the VFS
    // BKL, which this arm already holds; the fd-table lock is not held here.
    let mut fresh: Option<alloc::vec::Vec<akuma_exec::process::DirCacheEntry>> =
        if missing {
            let dir_entries = match akuma_vfs_glue::fs::list_dir(&path) {
                Ok(e) => e,
                Err(e) => return fs_error_to_errno(e).ret(),
            };
            // `DirEntry` carries only is_dir/is_symlink, so a device node would
            // otherwise report DT_REG. Only `/dev` can hold one, so the check
            // is hoisted out of the per-entry map: every other directory
            // listing pays one string compare total, not a lookup per entry.
            let is_dev = akuma_vfs_glue::is_dev_dir(&path);
            // Every entry of `/dev/pts` is a pty slave: a character device.
            let is_pts = akuma_vfs_glue::is_pts_dir(&path);
            use akuma_syscalls_linux::dirent::{DOT_ENTRIES, DT_DIR, DT_LNK, DT_REG};
            // `.` and `..` first, for every filesystem — they are this arm's,
            // not a `read_dir`'s (`dirent::DOT_ENTRIES`). Without them an empty
            // directory streamed zero records: `ls -la` printed only
            // `total 0`. The cursor below is an entry index, so they sit in
            // the snapshot rather than being synthesised per call.
            let dots = DOT_ENTRIES.iter().map(|&(name, d_type)| {
                akuma_exec::process::DirCacheEntry {
                    name: alloc::string::String::from(name),
                    d_type,
                }
            });
            let cache: alloc::vec::Vec<akuma_exec::process::DirCacheEntry> = dots
                .chain(dir_entries
                .iter()
                // A filesystem must not list them itself; if one ever does,
                // the stream would carry them twice.
                .filter(|e| e.name != "." && e.name != "..")
                .map(|e| akuma_exec::process::DirCacheEntry {
                    name: e.name.clone(),
                    d_type: if e.is_dir {
                        DT_DIR
                    } else if e.is_symlink {
                        DT_LNK
                    } else if is_pts {
                        akuma_vfs::dev::DT_CHR
                    } else {
                        match is_dev
                            .then(|| akuma_vfs_glue::dev_node_named(&e.name))
                            .flatten()
                        {
                            Some(node) => node.d_type(),
                            None => DT_REG,
                        }
                    },
                }))
                .collect();
            Some(cache)
        } else {
            None
        };

    let size = size.min(USER_BOUNCE_MAX);
    let Some(mut kernel_buf) = user_bounce(size) else { return ENOMEM };
    // One in-place pass over the live fd entry: store the first-call snapshot
    // (moved — no clone), fill records from the stored snapshot by borrow, and
    // advance the cursor. The record layout — offsets, the 8-byte `d_reclen`
    // rounding, the NUL and the pad — and the stop-at-the-first-misfit loop
    // live in the ABI crate with host tests. `d_ino`/`d_off` are both 1: Akuma
    // reports no real inode number through getdents64 (`stat` does), and
    // nothing seeks a directory by `d_off`.
    let mut written = 0usize;
    let mut count = 0usize;
    let mut eof = false;
    proc.update_fd(fd, |e| {
        let akuma_exec::process::FileDescriptor::File(file) = e else { return };
        if let Some(c) = fresh.take() {
            file.dir_cache = Some(c);
        }
        let Some(cache) = file.dir_cache.as_ref() else { return };
        let position = file.pos();
        if position >= cache.len() {
            eof = true;
            return;
        }
        let (w, c) = getdents_step(cache, position, &mut kernel_buf);
        if c > 0 {
            file.set_pos(position + c);
        }
        written = w;
        count = c;
    });
    // Entries remain and not one fit: the buffer is smaller than the next
    // record. Linux says `EINVAL`; returning 0 instead would tell the caller
    // "end of directory" and silently truncate the listing.
    if !eof && count == 0 {
        return EINVAL;
    }
    if written > 0 && copy_to_user(ptr, &kernel_buf[..written]).is_err() {
        return EFAULT;
    }
    if eof { return 0; }
    written as u64
}

pub(super) fn sys_fchdir(fd: u32) -> u64 {
    let proc = match akuma_exec::process::current_process_shared() { Some(p) => p, None => return ESRCH };
    let entry = match proc.get_fd(fd) {
        Some(e) => e,
        None => return EBADF,
    };
    let path = match entry {
        akuma_exec::process::FileDescriptor::File(f) => f.path,
        _ => return ENOTDIR,
    };
    if let Ok(meta) = akuma_vfs_glue::metadata(&path)
        && meta.is_dir {
            // Move a pre-built String in; `with_current_process` runs IRQ-masked
            // and must not allocate (dropping the old cwd is fine).
            let new_cwd = path.clone();
            akuma_exec::process::with_current_process(|p| p.cwd.set(new_cwd));
            if akuma_config::SYSCALL_DEBUG_INFO_ENABLED {
                akuma_primitives::safe_print!(128, "[syscall] fchdir(fd={}) -> \"{}\"\n", fd, path);
            }
            return 0;
        }
    ENOTDIR
}

/// `chroot(path)` — make `path` this process's `/`.
///
/// What it is: `Process::root`, a real directory prefix applied once, in
/// `akuma_vfs_glue::resolve_mount`, after `..` has been folded against the
/// chroot's own `/`, so a path cannot name anything outside it. Children made by
/// `fork`/`clone` inherit it; `execve` keeps it. Nested calls compose (the
/// argument is read in the caller's current view).
///
/// What it is not, stated so nobody trusts it as a sandbox: Akuma-native
/// `spawn` children start at `/` again, `/dev` and `/proc` are virtual and
/// resolved ahead of the mount table, `cwd` is **not** re-based (a relative path
/// before a `chdir("/")` is read in the new view — the escape Linux's
/// "chroot then chdir" idiom exists to close, and which every caller does), and
/// there are no capabilities, only uid 0. The caller this exists for — OpenSSH's
/// privilege-separation child: `chroot("/var/empty"); chdir("/"); setuid(sshd)` —
/// needs none of that.
pub(super) fn sys_chroot(ptr: UserAddr) -> SysResult {
    let ptr = ptr.get();
    if !akuma_exec::process::current_creds().is_root() {
        return Err(Errno::EPERM);
    }
    let path = copy_from_user_str(ptr, 512)?;
    let Some(proc) = akuma_exec::process::current_process_shared() else {
        return Err(Errno::ESRCH);
    };
    // In the caller's own view, symlinks followed (chroot follows them).
    let view = akuma_vfs_glue::resolve_symlinks(&akuma_vfs_glue::resolve_path(&proc.cwd.get(), &path));
    let meta = akuma_vfs_glue::metadata(&view).map_err(|_| missing(&view))?;
    if !meta.is_dir {
        return Err(Errno::ENOTDIR);
    }
    super::perm::check(&view, akuma_isolation::dac::MAY_EXEC)?;
    // The real directory: this view placed under the current root.
    let real = akuma_vfs::under_root(&proc.root.get(), &view).unwrap_or(view);
    akuma_exec::process::with_current_process(|p| p.root.set(real));
    Ok(0)
}

pub(super) fn sys_chdir(ptr: UserAddr) -> SysResult {
    let path = copy_from_user_str(ptr.get(), 512)?;
    let Some(proc) = akuma_exec::process::current_process_shared() else { return Err(Errno::ESRCH) };
    if path.is_empty() {
        return Err(Errno::ENOENT);
    }
    // The cwd is the directory, not the link that led to it: `getcwd` answers the resolved path on Linux, and every
    // relative path is joined to this string.
    let new_cwd = akuma_vfs_glue::resolve_symlinks(&akuma_vfs_glue::resolve_path(&proc.cwd.get(), &path));
    if !akuma_vfs_glue::metadata(&new_cwd).map_err(fs_error_to_errno)?.is_dir {
        return Err(Errno::ENOTDIR);
    }
    // Search permission on the directory itself.
    super::perm::check(&new_cwd, akuma_isolation::dac::MAY_EXEC)?;
    // Pre-built String moved into the IRQ-masked closure (no alloc inside).
    akuma_exec::process::with_current_process(|p| p.cwd.set(new_cwd));
    Ok(0)
}

#[cfg(test)]
mod getdents_tests {
    //! Host tests for [`getdents_step`] — the pure per-call decision
    //! `sys_getdents64` drives. The regression this pins: the arm used to
    /// clone the whole directory snapshot per call, which turned the
    /// trashcan's `/root` (101,161 live entries) into a 100 % CPU burn that
    /// never reached EOF inside 16 CPU-minutes
    /// (`docs/archive/AMD64_UNSAFE_REDUCTION_TRAP_MSR.md` "Things found on the
    /// way"). [`getdents_step`] takes the snapshot by slice, so the per-call
    /// clone shape cannot return; these tests pin the streaming contract at
    /// that same scale.
    use super::getdents_step;
    use akuma_exec::process::DirCacheEntry;
    use alloc::string::String;
    use alloc::vec;
    use alloc::vec::Vec;

    fn snap(names: &[&str]) -> Vec<DirCacheEntry> {
        names
            .iter()
            .map(|&n| DirCacheEntry { name: String::from(n), d_type: 4 })
            .collect()
    }

    /// The trashcan's `/root`, at its measured scale: 101,161 live entries and
    /// a 4096-byte caller buffer (~76 records a call at its name lengths). The
    /// stream must reach EOF in ceil(N/records)+1 calls, return every entry
    /// exactly once, in order, and never repeat — the old per-call-clone shape
    /// was killed before EOF inside 16 CPU-minutes; this loop is what `ls`
    /// runs.
    #[test]
    fn stream_of_101k_entries_terminates_in_bounded_calls() {
        let names: Vec<String> = (0..101_161)
            .map(|i| alloc::format!("dmesg-boot-20261009-{i:06}.txt"))
            .collect();
        let entries = snap(&names.iter().map(alloc::string::String::as_str).collect::<Vec<_>>());
        let mut buf = vec![0u8; 4096];
        let mut position = 0usize;
        let mut total = 0usize;
        let mut calls = 0usize;
        loop {
            let (written, count) = getdents_step(&entries, position, &mut buf);
            calls += 1;
            if count == 0 {
                // EOF: only acceptable at the exact end of the snapshot.
                assert_eq!(position, entries.len(), "EOF before end of snapshot");
                break;
            }
            assert!(written > 0);
            position += count;
            total += count;
            assert!(calls <= entries.len(), "stream did not terminate");
        }
        assert_eq!(total, entries.len(), "every entry streamed exactly once");
        // ~54 bytes a record at these name lengths; +1 for the terminating call.
        assert!(calls <= entries.len() / 50 + 2, "too many calls: {calls}");
    }

    /// EOF must be a stable answer, not a one-shot: `ls` calls again to
    /// confirm the directory ended.
    #[test]
    fn eof_is_repeatable() {
        let entries = snap(&[".", "..", "a", "b"]);
        let mut buf = vec![0u8; 4096];
        let mut position = 0usize;
        let mut calls = 0;
        loop {
            let (_, count) = getdents_step(&entries, position, &mut buf);
            calls += 1;
            if count == 0 { break; }
            position += count;
        }
        assert_eq!(position, entries.len());
        for _ in 0..3 {
            let (_, count) = getdents_step(&entries, position, &mut buf);
            assert_eq!(count, 0, "EOF not stable");
        }
        assert!(calls < entries.len());
    }

    /// One record longer than the whole buffer, mid-stream: the caller must
    /// see "does not fit" (its `EINVAL`), never a silent end-of-directory —
    /// returning 0 there truncated listings
    /// (`akuma-syscalls-linux::dirent::fill`'s own header documents the shape).
    #[test]
    fn record_bigger_than_buffer_is_not_eof() {
        let long = "x".repeat(3000);
        let entries = snap(&[".", "..", "short", &long, "tail"]);
        let mut buf = vec![0u8; 512];
        let mut position = 0usize;
        let mut got = Vec::new();
        loop {
            let (_, count) = getdents_step(&entries, position, &mut buf);
            if count == 0 { break; }
            position += count;
            got.push(count);
        }
        // "short" fits; the 3000-byte record does not and must stop the
        // stream with entries remaining (caller's EINVAL), not report EOF.
        assert_eq!(got, vec![3], "expected exactly the three fitting records");
        assert!(position < entries.len());
    }

    /// Records reassemble across calls with no gap and no overlap: the
    /// concatenation of every call's buffer parses back to the snapshot,
    /// in order.
    #[test]
    fn records_reassemble_across_calls() {
        let names: Vec<String> = (0..500).map(|i| alloc::format!("f{i}")).collect();
        let refs: Vec<&str> = names.iter().map(alloc::string::String::as_str).collect();
        let entries = snap(&refs);
        let mut buf = vec![0u8; 128];
        let mut position = 0usize;
        let mut seen: Vec<String> = Vec::new();
        loop {
            buf.fill(0);
            let (written, count) = getdents_step(&entries, position, &mut buf);
            if count == 0 { break; }
            for (d_type, name) in akuma_syscalls_linux::dirent::records(&buf[..written]) {
                let _ = d_type;
                seen.push(String::from_utf8(name.to_vec()).unwrap());
            }
            position += count;
        }
        let want: Vec<String> = refs.iter().map(|s| String::from(*s)).collect();
        assert_eq!(seen, want);
    }
}
