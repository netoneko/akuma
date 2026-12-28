// SPDX-License-Identifier: BSD-2-Clause
//! Named pipes: `mknodat(S_IFIFO)` and `open` of a FIFO node.
//!
//! The node is an inode with only its type bits (`akuma_vfs::Filesystem::
//! create_fifo_node`); the pipe it names is an ordinary pipe from `pipe.rs`, and
//! the descriptors an open hands out are `PipeRead`/`PipeWrite`, so read, write,
//! poll, close, `dup` and `fork` are the anonymous pipe's. What is new is the
//! table below, keyed by the node's `(mount, inode)`, and the rendezvous at
//! open: the rules are `akuma_pipes::named`'s; this file holds the lock, the
//! pipe operations and the waiting.

use super::*;
use super::fs::{VfsBklGuard, dirfd_base, fs_error_to_errno};
use akuma_pipes::named::{self, Next, Session, Side};

/// Live FIFO sessions at once. A fixed table: no allocation under its lock.
const SLOTS: usize = 64;

struct Entry {
    mount: u32,
    /// Keeps the inode number from being reused while the session lives.
    pin: akuma_primitives::InodePin,
    pipe: u32,
    anchored: bool,
}

struct Table {
    slots: [Option<Entry>; SLOTS],
}

static TABLE: Spinlock<Table> = Spinlock::new(Table { slots: [const { None }; SLOTS] });

fn session(e: &Entry) -> Option<Session> {
    let (readers, writers) = super::pipe::pipe_counts(e.pipe)?;
    Some(Session { anchored: e.anchored, readers, writers })
}

impl Table {
    /// Forget sessions whose pipe is gone (every descriptor closed).
    fn sweep(&mut self) {
        for slot in &mut self.slots {
            if slot.as_ref().is_some_and(|e| !super::pipe::pipe_exists(e.pipe)) {
                *slot = None;
            }
        }
    }

    fn find(&self, mount: u32, inode: u32) -> Option<usize> {
        self.slots.iter().position(|s| s.as_ref().is_some_and(|e| e.mount == mount && e.pin.inode() == inode))
    }

    /// Drop the anchors of the session in `i` and forget it.
    fn drop_anchors(&mut self, i: usize) {
        if let Some(e) = self.slots[i].take() {
            super::pipe::pipe_close_read(e.pipe);
            super::pipe::pipe_close_write(e.pipe);
        }
    }
}

/// Undo an opener's reference after a failed or interrupted open.
fn release(table: &mut Table, pipe: u32, side: Side) {
    match side {
        Side::Read => super::pipe::pipe_close_read(pipe),
        Side::Write => super::pipe::pipe_close_write(pipe),
    }
    if let Some(i) = table.slots.iter().position(|s| s.as_ref().is_some_and(|e| e.pipe == pipe))
        && table.slots[i].as_ref().and_then(session).is_some_and(named::abandoned)
    {
        table.drop_anchors(i);
    }
}

/// `open` of the FIFO node `(mount, pin)`: a `PipeRead`/`PipeWrite` descriptor.
pub(crate) fn open(mount: u32, pin: &akuma_primitives::InodePin, flags: u32) -> SysResult {
    use akuma_exec::process::open_flags::{O_CLOEXEC, O_NONBLOCK, O_RDWR, O_WRONLY};
    let side = match flags & (O_WRONLY | O_RDWR) {
        0 => Side::Read,
        O_WRONLY => Side::Write,
        // Linux allows it (an end that never blocks); one descriptor here is
        // one end, so it is refused rather than half-served.
        _ => return Err(Errno::EINVAL),
    };
    let nonblock = flags & O_NONBLOCK != 0;
    let proc = akuma_exec::process::current_process_shared().ok_or(Errno::ESRCH)?;

    let pipe = {
        let mut t = TABLE.lock();
        t.sweep();
        let joined = t
            .find(mount, pin.inode())
            .filter(|&i| t.slots[i].as_ref().and_then(session).is_some_and(|s| named::joins(s, side)));
        let i = if let Some(i) = joined {
            i
        } else {
            // A new session; an existing entry for this node (a half-closed
            // session) stays with its holders but leaves the table.
            if let Some(old) = t.find(mount, pin.inode()) {
                t.slots[old] = None;
            }
            let free = t.slots.iter().position(Option::is_none).ok_or(Errno::ENFILE)?;
            if super::pipe::pipe_live_count() >= super::pipe::MAX_PIPES {
                return Err(Errno::ENFILE);
            }
            let id = super::pipe::pipe_create();
            t.slots[free] = Some(Entry { mount, pin: pin.clone(), pipe: id, anchored: true });
            free
        };
        let pipe = t.slots[i].as_ref().map(|e| e.pipe).ok_or(Errno::EIO)?;
        super::pipe::pipe_clone_ref(pipe, side == Side::Write);
        let s = t.slots[i].as_ref().and_then(session).ok_or(Errno::EIO)?;
        if named::establishes(s) {
            if let Some(e) = t.slots[i].as_mut() {
                e.anchored = false;
            }
            super::pipe::pipe_close_read(pipe);
            super::pipe::pipe_close_write(pipe);
        }
        let s = t.slots[i].as_ref().and_then(session).ok_or(Errno::EIO)?;
        match named::next(s, side, nonblock) {
            Next::Ready | Next::Wait => {}
            Next::NoReader => {
                release(&mut t, pipe, side);
                return Err(Errno::ENXIO);
            }
        }
        pipe
    };

    // Wait for the other end. No waker reaches an `open`; the table is
    // re-read every millisecond, as `bt.rs`'s read does.
    loop {
        let ready = {
            let t = TABLE.lock();
            t.slots.iter().flatten().find(|e| e.pipe == pipe).is_none_or(|e| !e.anchored || nonblock)
        };
        if ready {
            break;
        }
        if akuma_exec::process::should_interrupt_blocking_syscall() {
            release(&mut TABLE.lock(), pipe, side);
            return Err(Errno::EINTR);
        }
        let now = akuma_primitives::clock::uptime_us();
        akuma_exec::threading::schedule_blocking(now + 1_000);
    }

    let fd = proc.alloc_fd(match side {
        Side::Read => akuma_exec::process::FileDescriptor::PipeRead(pipe),
        Side::Write => akuma_exec::process::FileDescriptor::PipeWrite(pipe),
    });
    if flags & O_CLOEXEC != 0 {
        proc.set_cloexec(fd);
    }
    if nonblock {
        proc.set_nonblock(fd);
    }
    Ok(u64::from(fd))
}

/// `mknodat(dirfd, path, mode, dev)`: a FIFO, a regular file or a socket node.
/// Device nodes are `EPERM`: this kernel's devices are its own table, not
/// inodes.
pub(super) fn sys_mknodat(dirfd: i32, path_ptr: UserAddr, mode: u32, _dev: u64) -> SysResult {
    const S_IFMT: u32 = 0o170_000;
    const S_IFIFO: u32 = 0o010_000;
    const S_IFREG: u32 = 0o100_000;
    const S_IFSOCK: u32 = 0o140_000;
    let raw = copy_from_user_str(path_ptr.get(), 512)?;
    let base: Option<String> = dirfd_base(dirfd, &raw)?;
    let _vfs_bkl = VfsBklGuard::new();
    let path = match base {
        Some(b) => akuma_vfs_glue::resolve_path(&b, &raw),
        None => akuma_vfs_glue::canonicalize_path(&raw),
    };
    let path = akuma_vfs_glue::resolve_parent(path);
    super::perm::check_create(&path)?;
    let made = match mode & S_IFMT {
        S_IFIFO => akuma_vfs_glue::create_fifo_node(&path),
        0 | S_IFREG => {
            if akuma_vfs_glue::fs::exists(&path) {
                Err(akuma_vfs_glue::FsError::AlreadyExists)
            } else {
                akuma_vfs_glue::fs::write_file(&path, &[])
            }
        }
        S_IFSOCK => akuma_vfs_glue::create_socket_node(&path).map(|_| ()),
        _ => return Err(Errno::EPERM),
    };
    match made {
        Ok(()) => {
            let _ = akuma_vfs_glue::chmod(&path, mode & !super::cred::current_umask() & 0o7777);
            super::perm::own_new(&path);
            Ok(0)
        }
        Err(e) => Err(fs_error_to_errno(e)),
    }
}
