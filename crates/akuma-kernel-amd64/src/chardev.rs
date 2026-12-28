//! This kernel's character devices, served through glue's fd arms.
//!
//! `/dev/fb0`, `/dev/wifi0`, `/dev/power`, `/dev/kvm0` and `/dev/kvm`,
//! `/dev/net/tun` and `/dev/input/mouse0` belong to this kernel's drivers, not
//! to glue. They used to be intercepted in front of every fd arm in this
//! kernel's dispatcher (`is_dev_fb(fd)` before `read`, `write`, `ioctl`,
//! `fstat` and `close`, the paths before `openat`). Since slice 4 step 2 glue
//! asks [`OPS`] instead (`akuma_syscalls_glue::chardev`), so the dispatcher's
//! fd arms are glue-amd64's with nothing in front of them.
//!
//! Each operation answers `None` where this kernel never answered for that
//! device: the call then reaches glue's own arm, exactly as it did before.

use akuma_exec::process::FileDescriptor;
use akuma_syscalls_glue::chardev::CharDevOps;
use akuma_syscalls_linux::Stat;

use crate::fd::{errno, open_flags};

/// The table glue calls. Registered by [`register`] at boot.
static OPS: CharDevOps = CharDevOps { open, read, write, vectored, ioctl, fstat, close };

/// Hand [`OPS`] to glue. Boot-time, once.
pub fn register() {
    akuma_syscalls_glue::chardev::register(&OPS);
}

/// `open` of a resolved path: this kernel's device nodes, or `None`.
fn open(path: &str, flags: u32) -> Option<u64> {
    // Who may have a hardware node. These are the machine's devices, so:
    //
    // * a boxed process has none of them, except the one the host root mounted
    //   into its box (`akuma_vfs_glue::mount_device`), and that as the box's
    //   root. `None` rather than an errno, so the path resolves in the box's
    //   own filesystem like any other name;
    // * the nodes that *control* the machine (the hypervisor, power, the radio,
    //   a tap into the hypervisor's network) are the host root's, `EACCES` to
    //   any other uid, and so is the key node (`/dev/input/kbd0`), which is every
    //   keystroke typed on the machine. The screen and the pointer stay open to host users.
    //
    // There was no check here at all (`SECURITY_AUDIT_2026_11_16.md` H2).
    let control =
        matches!(path, "/dev/wifi0" | "/dev/power" | "/dev/gpu0" | "/dev/kvm0" | "/dev/kvm" | "/dev/net/tun" | "/dev/input/kbd0");
    if control || matches!(path, "/dev/fb0" | "/dev/input/mouse0") {
        if let Some(p) = akuma_exec::process::current_process_shared().filter(|p| p.box_id != 0) {
            if path != "/dev/gpu0" || !akuma_vfs_glue::device_mounted(path) {
                return None;
            }
            return Some(if p.creds.get().is_root() { open_gpu(flags) } else { errno::EACCES });
        }
        if control {
            // The machine's control nodes are the host root's; the opens below take the proof.
            let Some(root) = akuma_exec::process::host_root() else {
                return Some(errno::EACCES);
            };
            return open_control(root, path, flags);
        }
    }
    Some(match path {
        // The screen's owner is decided here (`fbdev::open`, `EBUSY` for a
        // second process). A machine with no boot framebuffer has no node.
        "/dev/fb0" => open_framebuffer(flags),
        // The touchpad's pointer stream.
        "/dev/input/mouse0" => open_mouse(flags),
        _ => return None,
    })
}

/// The nodes that control the machine, opened by the host root only (`root` is the proof; see `open`).
fn open_control(root: akuma_primitives::HostRoot, path: &str, flags: u32) -> Option<u64> {
    Some(match path {
        // The wireless driver's control node (`drivers::Wireless`).
        "/dev/wifi0" => open_wifi(root, flags),
        // The power daemon's control device (`crate::power`), on every machine:
        // a box with no EC and no screen still has idle facts.
        "/dev/power" => open_power(root, flags),
        // The GPU's BARs for a userspace driver (`crate::gpudev`), when a GPU driver offered them.
        "/dev/gpu0" => open_gpu(flags),
        // The hypervisor's control device (`drivers::Hypervisor`), when armed.
        "/dev/kvm0" => open_kvm(root, flags),
        // The census stub, only with the `kvmapi` boot flag.
        "/dev/kvm" if crate::drivers::hypervisor_api_enabled() => crate::drivers::hypervisor_api_open(flags),
        // The tap for a userspace VMM's NIC, behind the hypervisor's gateway.
        "/dev/net/tun" if crate::drivers::hypervisor_present() => crate::drivers::hypervisor_tun_open(flags),
        // Key events (`drivers::KeyEvents`), when a keyboard came up.
        "/dev/input/kbd0" => open_kbd(root, flags),
        _ => return None,
    })
}

/// Allocate `desc` in the caller's table, honouring `O_CLOEXEC`.
fn install(desc: FileDescriptor, flags: u32) -> u64 {
    let Some(proc) = akuma_exec::process::current_process_shared() else {
        return errno::ESRCH;
    };
    let fd = proc.alloc_fd(desc);
    if flags & open_flags::O_CLOEXEC != 0 {
        proc.set_cloexec(fd);
    }
    u64::from(fd)
}

fn open_framebuffer(flags: u32) -> u64 {
    if crate::fbdev::geometry().is_none() {
        return errno::ENOENT;
    }
    // O_RDONLY: an observer (a screenshot), which owns nothing. Only with the
    // `fbshot` feature (privacy: off by default) and only for the host root;
    // without the feature an O_RDONLY open takes the screen as it always did.
    #[cfg(feature = "fbshot")]
    if flags & open_flags::O_ACCMODE == open_flags::O_RDONLY {
        if akuma_exec::process::host_root().is_none() {
            return errno::EACCES;
        }
        return install(FileDescriptor::DevFbView, flags);
    }
    let Some(proc) = akuma_exec::process::current_process_shared() else {
        return errno::ESRCH;
    };
    if let Err(e) = crate::fbdev::open(proc.tgid) {
        return e;
    }
    install(FileDescriptor::DevFb, flags)
}

fn open_wifi(_root: akuma_primitives::HostRoot, flags: u32) -> u64 {
    if !crate::drivers::wireless_present() {
        return errno::ENOENT;
    }
    install(FileDescriptor::DevWifi, flags)
}

fn open_power(_root: akuma_primitives::HostRoot, flags: u32) -> u64 {
    install(FileDescriptor::DevPower, flags)
}

/// For the host root, or the root of a box the device is mounted into.
fn open_gpu(flags: u32) -> u64 {
    let Some(proc) = akuma_exec::process::current_process_shared() else {
        return errno::ESRCH;
    };
    if let Err(e) = crate::gpudev::open(proc.tgid) {
        return if e == errno::ENODEV { errno::ENOENT } else { e };
    }
    install(FileDescriptor::DevGpu, flags)
}

fn open_kvm(_root: akuma_primitives::HostRoot, flags: u32) -> u64 {
    if !crate::drivers::hypervisor_armed() {
        return errno::ENOENT;
    }
    install(FileDescriptor::DevKvm(0), flags)
}

/// Only when the touchpad came up: a machine without one has no node.
fn open_mouse(flags: u32) -> u64 {
    if !crate::drivers::pointer_present() {
        return errno::ENOENT;
    }
    install(FileDescriptor::DevMouse, flags)
}

fn open_kbd(_root: akuma_primitives::HostRoot, flags: u32) -> u64 {
    if !crate::drivers::key_events_present() {
        return errno::ENOENT;
    }
    install(FileDescriptor::DevKbd, flags)
}

fn read(fd: u32, d: &FileDescriptor, buf: u64, len: usize) -> Option<u64> {
    Some(match d {
        // This descriptor's snapshot of the driver state.
        FileDescriptor::DevWifi => {
            let Some(proc) = akuma_exec::process::current_process_shared() else {
                return Some(errno::ESRCH);
            };
            crate::drivers::wireless_dev_read(proc.tgid, fd, buf, len)
        }
        // One frame behind its virtio-net header, or `EAGAIN`.
        FileDescriptor::DevTun => crate::drivers::hypervisor_tun_read(buf, len),
        // Whole 8-byte pointer records, or `EAGAIN`.
        FileDescriptor::DevMouse => crate::drivers::pointer_dev_read(buf, len),
        // Whole 8-byte key records, or `EAGAIN`.
        FileDescriptor::DevKbd => crate::drivers::key_events_dev_read(buf, len),
        // The guest's console stream: `EAGAIN` while quiet, 0 once it ended.
        FileDescriptor::DevKvm(0) => crate::drivers::hypervisor_ctl_read(buf, len),
        // The kernel's idle/dim facts, fresh per read.
        FileDescriptor::DevPower => crate::power::dev_read(buf, len),
        _ => return None,
    })
}

fn write(_fd: u32, d: &FileDescriptor, buf: u64, len: usize) -> Option<u64> {
    Some(match d {
        FileDescriptor::DevWifi => crate::drivers::wireless_dev_write(buf, len),
        FileDescriptor::DevTun => crate::drivers::hypervisor_tun_write(buf, len),
        FileDescriptor::DevKvm(0) => crate::drivers::hypervisor_ctl_write(buf, len),
        FileDescriptor::DevMouse => crate::drivers::pointer_dev_write(buf, len),
        FileDescriptor::DevPower => crate::power::dev_write(buf, len),
        _ => return None,
    })
}

/// A tun frame is one `readv`/`writev`, never a run of per-`iovec` calls.
fn vectored(d: &FileDescriptor, write: bool, iov: u64, cnt: u64) -> Option<u64> {
    match d {
        FileDescriptor::DevTun if write => Some(crate::drivers::hypervisor_tun_writev(iov, cnt as usize)),
        FileDescriptor::DevTun => Some(crate::drivers::hypervisor_tun_readv(iov, cnt as usize)),
        _ => None,
    }
}

fn ioctl(fd: u32, d: &FileDescriptor, req: u32, arg: u64) -> Option<u64> {
    Some(match d {
        FileDescriptor::DevKvm(id) if *id > 0 => crate::drivers::hypervisor_api_ioctl(u64::from(fd), *id, req, arg),
        FileDescriptor::DevTun => crate::drivers::hypervisor_tun_ioctl(req, arg),
        FileDescriptor::DevFb => crate::fbdev::ioctl(req, arg),
        FileDescriptor::DevFbView => crate::fbdev::observe_ioctl(req, arg),
        FileDescriptor::DevGpu => crate::gpudev::ioctl(req, arg),
        _ => return None,
    })
}

/// A character device `stat`: `S_IFCHR | mode`, `st_rdev` = `major:minor`.
fn chr(ino: u64, mode: u32, major: u64, minor: u64) -> Stat {
    Stat {
        st_ino: ino,
        st_mode: 0o020_000 | mode,
        st_nlink: 1,
        st_rdev: (major << 8) | minor,
        st_blksize: 4096,
        ..Default::default()
    }
}

fn fstat(d: &FileDescriptor) -> Option<Result<Stat, akuma_primitives::errno::Errno>> {
    Some(Ok(match d {
        // A misc character device (10, 242), root-only.
        FileDescriptor::DevWifi => chr(19, 0o600, 10, 0xF2),
        // Linux's mousedev (13, 32), readable by all.
        FileDescriptor::DevMouse => chr(21, 0o644, 13, 32),
        // Linux's first evdev node (13, 64); root-only, it is every keystroke.
        FileDescriptor::DevKbd => chr(23, 0o600, 13, 64),
        // A misc character device (10, 244), root-only: the next free minor.
        FileDescriptor::DevKvm(0) => chr(22, 0o600, 10, 0xF4),
        // A misc character device (10, 243), beside wifi0's.
        FileDescriptor::DevPower => chr(20, 0o600, 10, 0xF3),
        // A misc character device (10, 245), root-only: the next free minor after kvm0's.
        FileDescriptor::DevGpu => chr(24, 0o600, 10, 0xF5),
        // An fbdev node (29, 0), size 0: the size is `FBIOGET_FSCREENINFO`'s business.
        FileDescriptor::DevFb | FileDescriptor::DevFbView => chr(17, 0o660, 29, 0),
        _ => return None,
    }))
}

fn close(fd: u32, d: &FileDescriptor) {
    match d {
        FileDescriptor::DevFb => {
            if let Some(p) = akuma_exec::process::current_process_shared() {
                crate::fbdev::release(p.tgid);
            }
        }
        // The owner keeps the device until it exits (`usermode::exit_teardown`): its mappings outlive the descriptor.
        FileDescriptor::DevGpu => {}
        FileDescriptor::DevTun => crate::drivers::hypervisor_tun_release(),
        FileDescriptor::DevWifi => {
            if let Some(p) = akuma_exec::process::current_process_shared() {
                crate::drivers::wireless_release(p.tgid, fd);
            }
        }
        _ => {}
    }
}
