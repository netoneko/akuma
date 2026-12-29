// SPDX-License-Identifier: BSD-2-Clause
// Copyright (C) 2026 Akuma contributors
//! `/proc`, so `ps`, `top`, `free`, `uptime` and `ttyname` work.
//!
//! The shape is `akuma_procfs::tree`'s, the same parser and listings both other kernels mount: [`Model`] answers its
//! `ProcModel` questions from the process table, and `tree::resolve` / `tree::list_node` decide what a path is and what
//! a directory holds. The bytes of `<pid>/stat`, `status` and `cmdline` are `akuma_procfs`'s renderers. What is here is
//! the kernel's part: the hook points in front of the root file system (an absolute path under `/proc`, or a relative
//! one from `/`), two descriptor kinds, and the few system-wide files (`uptime`, `meminfo`, `loadavg`, `stat`, `cpuinfo`,
//! `mounts`) rendered from this machine's counters.
//!
//! A file's contents are rendered at each `read` into a stack buffer and the descriptor keeps only the offset, so a
//! reader sees the machine as it is now. Nothing allocates.

use akuma_primitives::console::FmtBuf;
use akuma_primitives::errno::{EBADF, EFAULT, EINVAL, ENOENT, ENOTDIR, EROFS, neg_errno};
use akuma_procfs::tree::{self, Global, Kind, Node, PidDir, PidFile, ProcInfo, ProcModel};
use akuma_procfs::{ProcStat, ProcState};
use akuma_syscalls_linux::dirent;
use akuma_syscalls_linux::flags::{at::AT_FDCWD, open::O_ACCMODE};
use akuma_syscalls_linux::stat::Stat;
use core::fmt::Write as _;

use crate::fs::Fd;
use crate::kernel::{Kernel, NTASK};
use crate::process::{Process, State, gva};

const PATH_MAX: usize = 1024;
/// Largest rendered file (`status` is the longest, `akuma_procfs::STATUS_MAX`).
const FILE_MAX: usize = 2048;
const S_IFDIR: u32 = 0o040_000;
const S_IFREG: u32 = 0o100_000;
const S_IFLNK: u32 = 0o120_000;
/// `st_dev` of every `/proc` node (the root file system is 1).
const PROC_DEV: u64 = 3;

/// The process table as `akuma_procfs::tree` sees it: one box, no threads, no logs, no address-space walk.
struct Model<'a> {
    tasks: &'a [Process; NTASK],
    me: i32,
}

impl Model<'_> {
    fn task(&self, pid: u32) -> Option<&Process> {
        self.tasks.iter().find(|t| t.holder && t.state != State::Free && t.pid.cast_unsigned() == pid)
    }
}

impl ProcModel for Model<'_> {
    /// One box, numbered 1 rather than the host's 0: the host-only entries (`boxes`, `cores`, `dac`), which this
    /// machine has nothing to put in, are then absent instead of empty.
    fn viewer_box(&self) -> u64 {
        1
    }
    fn current_tgid(&self) -> Option<u32> {
        Some(self.me.cast_unsigned())
    }
    fn features(&self) -> tree::Features {
        tree::Features::default()
    }
    fn for_each_pid(&self, f: &mut dyn FnMut(u32)) {
        let mut pids = [u32::MAX; NTASK];
        for (slot, t) in pids.iter_mut().zip(self.tasks.iter()) {
            if t.holder && t.state != State::Free {
                *slot = t.pid.cast_unsigned();
            }
        }
        pids.sort_unstable();
        pids.iter().filter(|p| **p != u32::MAX).for_each(|p| f(*p));
    }
    fn process(&self, pid: u32) -> Option<ProcInfo> {
        self.task(pid).map(|t| ProcInfo { tgid: pid, box_id: 1, exited: t.state == State::Zombie })
    }
    fn for_each_fd(&self, pid: u32, f: &mut dyn FnMut(u32)) {
        if let Some(t) = self.task(pid) {
            t.names.keys().for_each(|n| f(*n));
        }
    }
    fn has_fd(&self, pid: u32, fd: u32) -> bool {
        self.task(pid).is_some_and(|t| t.names.contains_key(&fd))
    }
    fn has_syscall_log(&self, _: u32) -> bool {
        false
    }
    fn for_each_logged_pid(&self, _: &mut dyn FnMut(u32)) {}
    fn has_address_space(&self, _: u32) -> bool {
        false
    }
}

fn model(k: &Kernel) -> Model<'_> {
    Model { tasks: k.tasks, me: k.tasks[k.cur].pid }
}

/// The `/proc`-relative part of the user path at `path`, if it names something under `/proc`, copied into `buf`.
/// `None`: not ours, the root file system resolves it.
fn proc_rel<'a>(k: &Kernel, dirfd: u64, path: u64, buf: &'a mut [u8; PATH_MAX]) -> Option<&'a str> {
    let p = &k.tasks[k.cur];
    let n = p.space.copy_in_cstr(gva(path), buf)?;
    let s = core::str::from_utf8(&buf[..n]).ok()?;
    // Absolute; relative to `/proc` itself (the working directory after `chdir("/proc")`, as `top` does, or a
    // descriptor of the `/proc` root); or relative to `/`.
    let cwd = dirfd as i32 == AT_FDCWD;
    if !s.starts_with('/')
        && ((cwd && crate::rootfs::disk().lookup(akuma_rootfs::ROOT, b"proc") == Some(p.cwd))
            || matches!(p.fd(dirfd), Some(Fd::ProcDir { node: Node::Root, .. })))
    {
        return Some(s);
    }
    let abs = if let Some(rest) = s.strip_prefix('/') {
        rest
    } else if cwd && p.cwd == akuma_rootfs::ROOT {
        s
    } else {
        return None;
    };
    let abs = abs.trim_start_matches('/');
    let rest = abs.strip_prefix("proc")?;
    (rest.is_empty() || rest.starts_with('/')).then_some(rest)
}

/// Follows `self` (the only symlink a path can pass through here other than the last component).
fn follow(k: &Kernel, node: Node) -> Node {
    match node {
        Node::SelfLink => Node::Pid(PidDir { pid: k.tasks[k.cur].pid.cast_unsigned(), thread_of: None }),
        n => n,
    }
}

fn lookup(k: &Kernel, rel: &str) -> Option<Node> {
    // `..` and `.` are not normalised by the caller here; a path with them is not ours to guess at.
    if rel.split('/').any(|c| c == "." || c == "..") {
        return None;
    }
    tree::resolve(&model(k), rel)
}

/// `openat` under `/proc`: `None` if the path is not under `/proc`.
pub fn openat(k: &mut Kernel, dirfd: u64, path: u64, flags: u64) -> Option<u64> {
    let mut buf = [0u8; PATH_MAX];
    let rel = proc_rel(k, dirfd, path, &mut buf)?;
    let Some(node) = lookup(k, rel) else { return Some(neg_errno(ENOENT)) };
    if flags as u32 & O_ACCMODE != 0 {
        return Some(neg_errno(EROFS));
    }
    let node = follow(k, node);
    let f = match node.kind() {
        Kind::Dir => Fd::ProcDir { node, cursor: 0 },
        Kind::File => Fd::Proc { node, pos: 0 },
        Kind::Symlink => return Some(neg_errno(ENOENT)), // `fd/<n>`, `exe`: readlink them, they are not opened here
    };
    let cloexec = flags as u32 & akuma_syscalls_linux::flags::open::O_CLOEXEC != 0;
    let cur = k.cur;
    Some(k.install(cur, f, 0, cloexec).map_or(neg_errno(akuma_primitives::errno::EMFILE), |n| n as u64))
}

fn stat_node(node: Node) -> Stat {
    let (mode, nlink) = match node.kind() {
        Kind::Dir => (S_IFDIR | 0o555, 2),
        Kind::File => (S_IFREG | 0o444, 1),
        Kind::Symlink => (S_IFLNK | 0o777, 1),
    };
    // A stable inode number per node: the canonical path's hash (two names for one node, `self` and `<pid>`, agree).
    // The longest canonical spelling is `4294967295/fd/4294967295` (24 bytes); rendered on the stack, as
    // `akuma-vfs-glue` does, then FNV-1a over it.
    let mut buf = [0u8; 32];
    let mut pos = 0;
    let _ = node.write_canonical(&mut akuma_primitives::console::FmtBuf { buf: &mut buf, pos: &mut pos });
    let h = buf[..pos].iter().fold(0xcbf2_9ce4_8422_2325_u64, |h, &b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
    let t = i64::try_from(crate::host::wall_ns() / 1_000_000_000).unwrap_or(0);
    Stat { st_dev: PROC_DEV, st_ino: h | 1, st_mode: mode, st_nlink: nlink, st_blksize: 1024, st_atime: t, st_mtime: t, st_ctime: t, ..Stat::default() }
}

fn put_stat(k: &mut Kernel, st: &Stat, out: u64) -> u64 {
    if k.me().space.copy_out(gva(out), akuma_pod::bytes_of(st)) { 0 } else { neg_errno(EFAULT) }
}

/// `newfstatat` under `/proc`.
pub fn fstatat(k: &mut Kernel, dirfd: u64, path: u64, out: u64, nofollow: bool) -> Option<u64> {
    let mut buf = [0u8; PATH_MAX];
    let rel = proc_rel(k, dirfd, path, &mut buf)?;
    let Some(node) = lookup(k, rel) else { return Some(neg_errno(ENOENT)) };
    let node = if nofollow { node } else { follow(k, node) };
    Some(put_stat(k, &stat_node(node), out))
}

/// `faccessat` under `/proc`.
pub fn faccessat(k: &mut Kernel, dirfd: u64, path: u64) -> Option<u64> {
    let mut buf = [0u8; PATH_MAX];
    let rel = proc_rel(k, dirfd, path, &mut buf)?;
    Some(if lookup(k, rel).is_some() { 0 } else { neg_errno(ENOENT) })
}

/// `fstat` on a `/proc` descriptor.
pub fn fstat(k: &mut Kernel, node: Node, out: u64) -> u64 {
    put_stat(k, &stat_node(node), out)
}

/// `readlinkat` under `/proc`: `self`, `<pid>/fd/<n>`, `<pid>/exe`.
pub fn readlinkat(k: &mut Kernel, dirfd: u64, path: u64, out: u64, size: u64) -> Option<u64> {
    let mut buf = [0u8; PATH_MAX];
    let rel = proc_rel(k, dirfd, path, &mut buf)?;
    let Some(node) = lookup(k, rel) else { return Some(neg_errno(ENOENT)) };
    let mut target = [0u8; PATH_MAX];
    let mut pos = 0usize;
    let model = model(k);
    {
        let mut text = FmtBuf { buf: &mut target, pos: &mut pos };
        match node {
            Node::SelfLink => {
                let _ = write!(text, "{}", k.tasks[k.cur].pid);
            }
            Node::PidFile(v, PidFile::Exe) => match model.task(v.pid) {
                Some(t) if t.exe_len > 0 => {
                    let _ = text.write_str(core::str::from_utf8(&t.exe[..usize::from(t.exe_len)]).unwrap_or(""));
                }
                _ => return Some(neg_errno(ENOENT)),
            },
            Node::Fd(v, n) => {
                let Some(f) = model.task(v.pid).and_then(|t| t.fd(u64::from(n))) else { return Some(neg_errno(ENOENT)) };
                describe(&mut text, f);
            }
            _ => return Some(neg_errno(EINVAL)),
        }
    }
    let n = pos.min(size as usize);
    Some(if k.me().space.copy_out(gva(out), &target[..n]) { n as u64 } else { neg_errno(EFAULT) })
}

/// What `<pid>/fd/<n>` points at, as Linux spells it.
fn describe(w: &mut FmtBuf<'_>, f: Fd) {
    let _ = match f {
        Fd::Console(_) => w.write_str("/dev/console"),
        Fd::Dev(d) => w.write_str(match u64::from(d) {
            crate::rootfs::DEV_NULL => "/dev/null",
            crate::rootfs::DEV_ZERO => "/dev/zero",
            crate::rootfs::DEV_RANDOM => "/dev/urandom",
            _ => "/dev/tty",
        }),
        Fd::File { ino, .. } | Fd::Dir { ino, .. } => {
            let mut path = [0u8; PATH_MAX];
            let p = crate::rootfs::disk().path(ino, &mut path).unwrap_or(b"/");
            w.write_str(core::str::from_utf8(p).unwrap_or("/"))
        }
        Fd::Pipe { id, .. } => write!(w, "pipe:[{id}]"),
        Fd::Socket { id } => write!(w, "socket:[{id}]"),
        Fd::Event { .. } => w.write_str("anon_inode:[eventfd]"),
        Fd::Proc { node, .. } | Fd::ProcDir { node, .. } => {
            let _ = w.write_str("/proc/");
            node.write_canonical(w)
        }
    };
}

/// The bytes of file `node` now.
fn render(k: &Kernel, node: Node, out: &mut [u8; FILE_MAX]) -> usize {
    let model = model(k);
    let mut pos = 0usize;
    let mut text = FmtBuf { buf: out, pos: &mut pos };
    match node {
        Node::PidFile(v, f) => {
            let Some(t) = model.task(v.pid) else { return 0 };
            let name = comm_of(t);
            let st = ProcStat {
                pid: v.pid,
                ppid: t.ppid.cast_unsigned(),
                state: match t.state {
                    State::Zombie => ProcState::Zombie(t.exit.unwrap_or(0)),
                    State::Blocked(_) => ProcState::Sleeping,
                    _ => ProcState::Running,
                },
                name,
                cpu_time_us: k.cpu_ns(slot_of(k, v.pid)) / 1_000,
                // The wasm kernel's tasks are single-threaded processes.
                num_threads: 1,
                uid: 0,
                gid: 0,
                groups: &[],
                processor: 0,
                switch_ins: None,
                size_pages: 0,
                resident_pages: 0,
            };
            let buf = &mut *text.buf;
            return match f {
                PidFile::Stat => akuma_procfs::render_pid_stat(&st, buf),
                PidFile::Status => akuma_procfs::render_status(&st, buf),
                PidFile::Cmdline => {
                    let args = t.cmdline[..usize::from(t.cmdline_len)].split(|b| *b == 0).filter(|a| !a.is_empty());
                    akuma_procfs::render_cmdline(&st, args, buf)
                }
                PidFile::Mounts | PidFile::Mountinfo => {
                    let _ = mounts(&mut text);
                    pos
                }
                PidFile::OomScoreAdj | PidFile::OomAdj | PidFile::OomScore => {
                    let _ = text.write_str("0\n");
                    pos
                }
                PidFile::UidMap | PidFile::GidMap => {
                    let _ = text.write_str("         0          0 4294967295\n");
                    pos
                }
                PidFile::Setgroups => {
                    let _ = text.write_str("allow\n");
                    pos
                }
                _ => 0,
            };
        }
        Node::Global(g) => {
            let now = crate::host::now_ns();
            let (total, used) = (crate::mem::frames_total() * 4, crate::mem::frames_used() * 4);
            let live = k.tasks.iter().filter(|t| matches!(t.state, State::Ready | State::Blocked(_))).count();
            let last = k.tasks.iter().map(|t| t.pid).max().unwrap_or(1);
            let _ = match g {
                Global::Uptime => writeln!(text, "{}.{:02} {}.{:02}", now / 1_000_000_000, now / 10_000_000 % 100, now / 1_000_000_000, now / 10_000_000 % 100),
                Global::Meminfo => write!(
                    text,
                    "MemTotal:       {total:8} kB\nMemFree:        {:8} kB\nMemAvailable:   {:8} kB\nBuffers:               0 kB\nCached:                0 kB\nSwapTotal:             0 kB\nSwapFree:              0 kB\nShmem:                 0 kB\n",
                    total - used,
                    total - used
                ),
                Global::Loadavg => writeln!(text, "0.00 0.00 0.00 1/{live} {last}"),
                Global::Stat => {
                    let busy: u64 = (0..NTASK).map(|i| k.cpu_ns(i)).sum::<u64>() / 10_000_000;
                    let idle = (now / 10_000_000).saturating_sub(busy);
                    let boot = crate::host::wall_ns().saturating_sub(now) / 1_000_000_000;
                    write!(text, "cpu  {busy} 0 0 {idle} 0 0 0 0 0 0\ncpu0 {busy} 0 0 {idle} 0 0 0 0 0 0\nbtime {boot}\nprocesses {last}\nprocs_running 1\nprocs_blocked 0\n")
                }
                Global::Cpuinfo => text.write_str("processor\t: 0\nmodel name\t: kwemu (aarch64 EL0 on wasm64)\nFeatures\t: fp asimd\nCPU architecture: 8\n\n"),
                Global::Mounts => mounts(&mut text),
                Global::Filesystems => text.write_str("nodev\ttmpfs\nnodev\tproc\n"),
                _ => Ok(()),
            };
        }
        _ => {}
    }
    pos
}

fn slot_of(k: &Kernel, pid: u32) -> usize {
    (0..NTASK).find(|&i| k.tasks[i].holder && k.tasks[i].state != State::Free && k.tasks[i].pid.cast_unsigned() == pid).unwrap_or(k.cur)
}

fn mounts(w: &mut FmtBuf<'_>) -> core::fmt::Result {
    w.write_str("rootfs / tmpfs rw 0 0\nproc /proc proc rw,nosuid,nodev,noexec 0 0\n")
}

/// `comm`'s source: the path the process was executed from, else `argv[0]` (a login shell's leading `-` dropped).
fn comm_of(t: &Process) -> &str {
    let exe = core::str::from_utf8(&t.exe[..usize::from(t.exe_len)]).unwrap_or("");
    if !exe.is_empty() {
        return exe;
    }
    let argv0 = t.cmdline[..usize::from(t.cmdline_len)].split(|b| *b == 0).next().unwrap_or(&[]);
    core::str::from_utf8(argv0).unwrap_or("?").trim_start_matches('-')
}

/// `read` (and `pread64`) on a `/proc` file.
pub fn read(k: &mut Kernel, fd: u64, buf: u64, len: u64, offset: Option<u64>) -> u64 {
    let Some(Fd::Proc { node, pos }) = k.me().fd(fd) else { return neg_errno(EBADF) };
    let mut out = [0u8; FILE_MAX];
    let total = render(k, node, &mut out);
    let at = offset.unwrap_or_else(|| u64::from(pos)).min(total as u64) as usize;
    let n = (len as usize).min(total - at);
    if !k.me().space.copy_out(gva(buf), &out[at..at + n]) {
        return neg_errno(EFAULT);
    }
    if offset.is_none() {
        k.me().put_fd(fd, Fd::Proc { node, pos: (at + n) as u32 });
    }
    n as u64
}

/// `lseek` on a `/proc` file: `SEEK_SET` and `SEEK_CUR` (the size is not known before the read).
pub fn lseek(k: &mut Kernel, fd: u64, off: u64, whence: u64) -> u64 {
    match k.me().fd(fd) {
        Some(Fd::Proc { node, pos }) => {
            let new = match whence {
                0 => off,
                1 => u64::from(pos).wrapping_add(off),
                _ => return neg_errno(EINVAL),
            };
            let Ok(new) = u32::try_from(new) else { return neg_errno(EINVAL) };
            k.me().put_fd(fd, Fd::Proc { node, pos: new });
            u64::from(new)
        }
        Some(Fd::ProcDir { node, .. }) if whence == 0 && off == 0 => {
            k.me().put_fd(fd, Fd::ProcDir { node, cursor: 0 });
            0
        }
        _ => neg_errno(EINVAL),
    }
}

/// `getdents64` on a `/proc` directory: the two dot records, then `tree::list_node`'s names.
pub fn getdents64(k: &mut Kernel, fd: u64, buf: u64, len: u64) -> u64 {
    let Some(Fd::ProcDir { node, cursor }) = k.me().fd(fd) else { return neg_errno(ENOTDIR) };
    const MAX: usize = 96;
    let mut names = [([0u8; 24], 0u8, Kind::File); MAX];
    let mut count = 0usize;
    if tree::list_node(&model(k), node, &mut |name, kind| {
        if count < MAX && name.len() <= 24 {
            names[count].0[..name.len()].copy_from_slice(name.as_bytes());
            names[count].1 = name.len() as u8;
            names[count].2 = kind;
            count += 1;
        }
    })
    .is_err()
    {
        return neg_errno(ENOTDIR);
    }
    let dots = dirent::DOT_ENTRIES.into_iter().zip(1..).map(|((name, kind), next)| dirent::Record { name: name.as_bytes(), kind, ino: 1, next });
    let rest = names[..count].iter().zip(3..).map(|((name, n, kind), next)| dirent::Record {
        name: &name[..usize::from(*n)],
        kind: match kind {
            Kind::Dir => dirent::DT_DIR,
            Kind::Symlink => dirent::DT_LNK,
            Kind::File => dirent::DT_REG,
        },
        ino: next as u64 + 1,
        next,
    });
    let mut rec = [0u8; 2048];
    let cap = (len as usize).min(rec.len());
    let result = dirent::fill_records(dots.chain(rest).skip(cursor as usize), &mut rec[..cap]);
    if result.bytes == 0 {
        return if result.full { neg_errno(EINVAL) } else { 0 };
    }
    if !k.me().space.copy_out(gva(buf), &rec[..result.bytes]) {
        return neg_errno(EFAULT);
    }
    k.me().put_fd(fd, Fd::ProcDir { node, cursor: result.next as u32 });
    result.bytes as u64
}
