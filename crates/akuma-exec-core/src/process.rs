//! Pure data types for the process subsystem.
//!
//! These types have no architecture-specific or runtime dependencies
//! and can be compiled and tested on the host.

use akuma_primitives::FileKey;
use alloc::string::String;
use alloc::vec::Vec;
use core::future::Future;
use core::pin::Pin;
use core::task::{Context, Poll};

/// Default environment variables for new processes when none are provided.
/// Environment handed to a process spawned with no explicit environment (herd's
/// services, `box run`).
///
/// `PATH` is the full Linux search order, not the `/usr/bin:/bin` pair it used to
/// be. An OCI image's own `Env` is not propagated through the SPAWN abi
/// (`SpawnOptions` has no env field), so a container's shell gets exactly this
/// list — and every official image installs its program under `/usr/local/bin`.
/// `redis:alpine`'s `docker-entrypoint.sh` ends in `exec "$@"` with `$1 =
/// redis-server`, which failed with "redis-server: not found" against the short
/// PATH even though `/usr/local/bin/redis-server` was right there in the overlay.
///
/// Order matches Docker's and a Linux login shell's: local before system, sbin
/// before bin at each level, so an image that ships its own build of a tool wins
/// over the distro's — which is the point of `/usr/local`.
///
/// `ENV` points busybox ash at `/etc/profile` for INTERACTIVE shells (POSIX `$ENV`
/// expansion). Akuma never spawns login shells — kernel init argv[0] is the bare
/// path, and userspace sshd spawns `/bin/sh` with no `-` — so without this hook
/// /etc/profile would be dead code on every image. Non-interactive shells ignore
/// `$ENV`; shells whose image lacks /etc/profile silently skip the dot-source.
pub const DEFAULT_ENV: &[&str] = &[
    "PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
    "HOME=/",
    "TERM=xterm",
    "ENV=/etc/profile",
];

/// A future that yields once then completes
pub struct YieldOnce(bool);

impl YieldOnce {
    #[must_use]
    pub fn new() -> Self {
        Self(false)
    }
}

impl Default for YieldOnce {
    fn default() -> Self {
        Self::new()
    }
}

impl Future for YieldOnce {
    type Output = ();

    fn poll(mut self: Pin<&mut Self>, _cx: &mut Context<'_>) -> Poll<()> {
        if self.0 {
            Poll::Ready(())
        } else {
            self.0 = true;
            Poll::Pending
        }
    }
}

/// Fixed address for process info page (read-only from userspace)
pub const PROCESS_INFO_ADDR: usize = 0x1000;

/// Process info structure shared between kernel and userspace
///
/// The kernel writes it via [`ProcessInfo::new`]; userspace reads it through
/// the matching struct in `userspace/libakuma/src/lib.rs`. Only `pid`/`ppid`/
/// `box_id` are meaningful — argv and cwd are not communicated through this
/// page (argv comes from the entry stack, cwd from the `GETCWD` syscall).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct ProcessInfo {
    pub pid: u32,
    pub ppid: u32,
    pub box_id: u64,
    /// Layout padding to the 1024-byte size the userspace side expects (asserted
    /// by `process_info_size`). Underscore-prefixed per the tree's convention for
    /// "do not read this"; clippy reads `pub _name` as "public but unused", which
    /// is the opposite of why it is `pub` — the struct is `repr(C)` and shared
    /// with userspace at `PROCESS_INFO_ADDR`, so the field must exist by name.
    #[allow(clippy::pub_underscore_fields)]
    pub _reserved: [u8; 1008],
}
akuma_pod::pod!(ProcessInfo { pid: u32, ppid: u32, box_id: u64, _reserved: [u8; 1008] });

impl ProcessInfo {
    #[must_use]
    pub const fn new(pid: u32, ppid: u32, box_id: u64) -> Self {
        Self { pid, ppid, box_id, _reserved: [0u8; 1008] }
    }
}

const _: () = assert!(core::mem::size_of::<ProcessInfo>() == 1024);

/// Process id.
///
/// Hoisted to `akuma-primitives` on 2026-08-30 so `akuma-isolation`'s box
/// registry could name it without depending on this crate
/// (`docs/archive/AKUMA_EXEC_SPLIT_AGAIN.md` §3.1). Re-exported here — it is a
/// plain alias, so this was always the same type, and the ~1,300
/// `akuma_exec::process::Pid` call sites are unchanged.
pub use akuma_primitives::Pid;

/// Stdio buffer for procfs visibility
pub struct StdioBuffer {
    pub data: Vec<u8>,
    pub pos: usize,
}

impl StdioBuffer {
    #[must_use]
    pub fn new() -> Self {
        Self { data: Vec::new(), pos: 0 }
    }

    #[must_use]
    pub fn len(&self) -> usize {
        self.data.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.data.is_empty()
    }

    pub fn clear(&mut self) {
        self.data.clear();
        self.pos = 0;
    }

    pub fn write_with_limit(&mut self, data: &[u8], max_size: usize) {
        if self.data.len() + data.len() > max_size {
            self.data.clear();
        }
        self.data.extend_from_slice(data);
    }

    pub fn set_with_limit(&mut self, data: &[u8], max_size: usize) {
        self.data.clear();
        self.pos = 0;
        if data.len() <= max_size {
            self.data.extend_from_slice(data);
        } else {
            self.data.extend_from_slice(&data[data.len() - max_size..]);
        }
    }

    pub fn read(&mut self, buf: &mut [u8]) -> usize {
        let remaining = &self.data[self.pos..];
        let to_read = buf.len().min(remaining.len());
        buf[..to_read].copy_from_slice(&remaining[..to_read]);
        self.pos += to_read;
        to_read
    }

    #[must_use]
    pub fn clone_data(&self) -> Vec<u8> {
        self.data.clone()
    }
}

impl Default for StdioBuffer {
    fn default() -> Self {
        Self::new()
    }
}

/// File descriptor types for the per-process FD table
#[derive(Debug, Clone)]
pub enum FileDescriptor {
    Stdin,
    Stdout,
    Stderr,
    /// `/dev/tty` — the calling process's controlling terminal.
    ///
    /// Pagers (`less`, `more`) and other full-screen programs read keyboard
    /// input from `/dev/tty`, NEVER from stdin, because stdin is the pipe
    /// carrying the content being paged. Without this node, `git log | less`
    /// opened `/dev/tty`, failed, and fell back to reading stdin — the pipe —
    /// for keystrokes: it never saw a key, hung forever, and the bytes typed
    /// while it hung drained into whatever consumed the pipe.
    ///
    /// Backed by the same `ProcessChannel`/`TerminalState` as fd 0/1/2 (resolved
    /// per-syscall via `current_channel()`/`current_terminal_state()`, so a
    /// `box grab`/reattach repoint is honoured), which is why it carries no
    /// payload: the identity IS "this process's console".
    DevTty,
    Socket(usize),
    File(KernelFile),
    ChildStdout(Pid),
    PipeRead(u32),
    PipeWrite(u32),
    /// AF_UNIX socket endpoint, backed by two unidirectional kernel pipes.
    /// `rx` is the pipe this endpoint reads from; `tx` is the pipe it writes to.
    /// The peer endpoint has rx/tx swapped.
    ///
    /// `sock` indexes the entry in `akuma_net_unix::UnixTable` carrying
    /// everything a pipe pair cannot express: the bound name, the socket type,
    /// the peer's identity and credentials, shutdown state, a listener's
    /// backlog, and the record boundaries that make `SOCK_SEQPACKET` and
    /// `SOCK_DGRAM` preserve messages.
    ///
    /// **`sock == 0` means "no table entry"**, and every table operation
    /// no-ops for it. That is not a placeholder to be cleaned up later — it is
    /// what keeps two callers working unchanged: `src/rump_proxy.rs` installs a
    /// kernel-internal pipe pair at box 0's fd 3 for the sysproxy channel, and
    /// it must stay byte-for-byte identical (a regression there stops the rump
    /// stack from coming up, several layers away from any socket code). A
    /// descriptor with `sock == 0` behaves exactly as the pre-table
    /// implementation did: `read`/`write`/`send`/`recv` on the raw pipes, no
    /// framing, no name.
    UnixSocket { rx: u32, tx: u32, sock: u32 },
    EventFd(u32),
    /// `socket(AF_NETLINK, _, NETLINK_ROUTE)`: accepts requests and acknowledges them, changing nothing. Exists so a
    /// sandbox's loopback setup (`bwrap --unshare-net`) can complete; see `akuma-syscalls-glue`'s `netlink`.
    NetlinkRoute(alloc::sync::Arc<NetlinkAcks>),
    /// `signalfd4(2)`: reads return the pending signals in `mask` as
    /// `signalfd_siginfo` records. Plain data: a `dup` copies it, and there is
    /// no table entry to refcount (the signals themselves are per-thread state).
    SignalFd { mask: u64 },
    DevNull,
    DevUrandom,
    /// `/dev/zero`: reads fill the buffer with zero bytes (returning the full
    /// count), writes are discarded. Mirrors `/dev/null` except read semantics.
    /// Needed by libc/rump anonymous-memory and buffer-zeroing paths.
    DevZero,
    /// virtio-sound `/dev/dsp`. Writes stream PCM frames to the kernel audio
    /// driver; ioctl sets OSS format/channels/rate. `capture`: this open
    /// claimed the microphone (it was opened for reading), so its release gives
    /// capture up rather than stopping playback.
    DevDsp { capture: bool },
    /// Classic OSS master/PCM software gain controls (no playback slot).
    DevMixer,
    /// HDA virtual playback open description. Callbacks keep this data crate
    /// independent of the audio device; fd-table copies/releases own references.
    DevVmix { channel: u64, retain: fn(u64), release: fn(u64) },
    /// `socket(AF_BLUETOOTH, SOCK_RAW, BTPROTO_HCI)`: an HCI socket, `handle` into
    /// `akuma-syscalls-glue`'s `bt` table, which holds its binding (one controller on
    /// `HCI_CHANNEL_USER`) and its reference count. The callbacks keep this crate free of
    /// that table, as `DevVmix`'s do: an fd-table copy retains, every release path releases.
    BtHci { handle: u32, retain: fn(u64), release: fn(u64) },
    /// The framebuffer (`/dev/fb0`): the Linux fbdev ioctls and a
    /// write-combining `mmap` of the pixels. Only the amd64 kernel opens one —
    /// it is the one with a boot-loader framebuffer — and it holds the screen's
    /// ownership while any process has it open (2026-10-03).
    DevFb,
    /// `/dev/fb0` opened `O_RDONLY`: an **observer** (a screenshot tool). It owns
    /// nothing — the console and any owner carry on — and has only the geometry
    /// ioctls and `AKUMA_FBIO_READ_SCREEN`, no `mmap` (2026-11-30).
    DevFbView,
    /// The wifi control device (`/dev/wifi0`): text commands in, driver state
    /// out (`akuma-wifi`, `proposals/AKUMA_WIFI_CONTROL.md`). Only the amd64
    /// kernel opens one; reads are served per descriptor from a snapshot so
    /// `cat` sees the state once and then EOF.
    DevWifi,
    /// The power control device (`/dev/power`): `dim=<percent>` commands in
    /// from the power daemon, the kernel's idle/dim facts out. Only the amd64
    /// kernel opens one; a read regenerates the two-line snapshot fresh, so
    /// there is no per-descriptor cursor state to keep.
    DevPower,
    /// The GPU's raw device (`/dev/gpu0`) for a userspace driver: `GPU_IOC_INFO` and an `mmap`
    /// of its BARs (`akuma-gpudev`). Only the amd64 kernel opens one, for the host root, one
    /// owner at a time (2026-12-26).
    DevGpu,
    /// The hypervisor's control device (`/dev/kvm0`): a VM spec or `stop`/`status` in, the
    /// guest's console out (`akuma-vm-spec`, `crates/akuma-kvm-amd64/src/ctl.rs`). Only the amd64 kernel
    /// opens one, and only when the hypervisor is armed (`kvmctl`); one VM at a time. The id is 0 for
    /// `/dev/kvm0` and `n > 0` for handle `n` of the KVM-ioctl node `/dev/kvm` (`crates/akuma-kvm-amd64/src/api.rs`).
    DevKvm(u32),
    /// The pointer node (`/dev/input/mouse0`): 8-byte records from the
    /// laptop's touchpad (`akuma-touchpad::ptp::encode`). Only the amd64
    /// kernel opens one, and only when a touchpad came up; reads never block.
    DevMouse,
    /// The key node (`/dev/input/kbd0`): 8-byte press/release records in evdev
    /// codes (`akuma-keys::encode`) from the i8042 and USB keyboards. Only the
    /// amd64 kernel opens one, and only when a keyboard came up; reads never block.
    DevKbd,
    /// The tap clone device (`/dev/net/tun`): Ethernet frames (with a virtio-net header) to and from
    /// the hypervisor's gateway, for a userspace VMM's network device (`crates/akuma-kvm-amd64/src/tun.rs`).
    /// Only the amd64 kernel opens one, with the `/dev/kvm` node armed; one at a time.
    DevTun,
    /// The master side of pseudo-terminal pair `N` (`open("/dev/ptmx")`).
    ///
    /// Reference-counted like a pipe end — `dup`, `fork` and `close` go through
    /// `pty_clone_ref`/`pty_close` — because the pair's state (both buffers,
    /// termios, the window size) lives in `akuma-syscalls-glue`'s pty table
    /// and must outlive any one descriptor. The number is the `/dev/pts/N`
    /// index, reused only once neither side has a descriptor left.
    PtyMaster(u32),
    /// The slave side of pseudo-terminal pair `N` (`open("/dev/pts/N")`, or
    /// `/dev/tty` in a session that pair controls).
    PtySlave(u32),
    /// Raw L2 packet device (`/dev/net/tap0`) for the kernel `rump` feature.
    /// `read`/`write` move whole Ethernet frames to/from a dedicated second
    /// virtio-net NIC (bypassing smoltcp). Only ever constructed when the
    /// kernel is built with the `rump` feature and NIC1 is present; the variant
    /// is unconditional so non-rump builds still match exhaustively.
    /// `nonblock`: when false (the default for `open` without `O_NONBLOCK`), a
    /// `read` with no frame ready blocks (cooperatively yields) until one arrives;
    /// when true it returns `EAGAIN` — POSIX device-read semantics, so the rump
    /// virtif RX thread can do a plain blocking `read()` instead of busy-polling.
    Tap { nonblock: bool },
    /// A socket living in a `stack=rump` box's NetBSD `rump_server`. The box
    /// process sees a normal low-numbered fd; the kernel proxy forwards this
    /// fd's socket syscalls over the box's sysproxy channel, translating the box
    /// fd ⇄ the server's `rump_fd`. `nonblock` mirrors the requested socket type
    /// bit (the proxy keeps the rump socket blocking and emulates nonblock).
    /// Unconditional (like `Tap`) so non-rump builds still match exhaustively.
    /// A socket living in a `stack=rump` box's `rump_server`, addressed by the
    /// server-side fd number.
    ///
    /// `box_id` is carried on the descriptor because the rump fd number alone does
    /// not identify a socket: each box has its own `rump_server`, and two servers
    /// hand out the same small integers. Anything that keys per-socket state (the
    /// cross-fork reference count in `rump_proxy`) therefore needs the pair, and
    /// `SharedFdTable::clone_deep_for_fork` — which sees descriptors, not the
    /// process they belong to — has no other way to learn which server this fd is
    /// on. See `docs/archive/RUMP_SSHD_FORKED_SESSION_CLOSES_SOCKET.md`.
    RumpSocket { rump_fd: i32, nonblock: bool, box_id: u64 },
    TimerFd(u32),
    EpollFd(u32),
    PidFd(u32),
    /// Raw fd onto a virtio block device (`/dev/vdX`), addressed by
    /// `akuma_virtio::block` index. `pos` is the byte offset `read`/`write`
    /// advance (`dd` is sequential; `lseek` also updates it). `writable` is
    /// fixed at open time: an `O_RDONLY` fd cannot be upgraded by anything
    /// after the open-time mounted-device check
    /// (`docs/archive/RAW_BLOCK_DEVICE_FD.md` §3 — a raw write to a *mounted*
    /// device bypasses `Ext2Filesystem`'s cache, so write-open of a mounted
    /// device is refused with `EBUSY` and only ever an unmounted device like
    /// the `KERNEL_DROPOFF` drive gets a writable fd).
    BlockDev { idx: u32, pos: u64, writable: bool },
}

/// Cached directory entry for stable getdents64 enumeration.
#[derive(Debug, Clone)]
pub struct DirCacheEntry {
    pub name: String,
    pub d_type: u8,
}

/// Kernel file handle for open files
#[derive(Debug, Clone)]
pub struct KernelFile {
    pub path: String,
    /// The file offset, **shared by every copy of this descriptor**: `dup`,
    /// `fork` and fd passing clone the `KernelFile`, and the clone must keep
    /// reading and writing where the original left off (POSIX: they are one
    /// open file description). It was a plain `usize`, so each copy had its own
    /// cursor, and `{ cmd1; cmd2; } > file` in a shell kept only the last
    /// command's bytes: each child wrote from the offset it was forked with.
    /// Two `open`s of one path still get two cells. Use [`Self::pos`],
    /// [`Self::set_pos`] and [`Self::advance`].
    position: alloc::sync::Arc<core::sync::atomic::AtomicUsize>,
    pub flags: u32,
    /// Snapshot of directory entries taken on the first getdents64 call.
    /// Prevents position drift when entries are deleted between calls.
    pub dir_cache: Option<Vec<DirCacheEntry>>,
    /// The inode `open(2)` resolved this path to, or `0` for "no inode: read by
    /// path". See [`KernelFile::inode`].
    inode: u32,
    /// Which mount `inode` belongs to (`akuma_vfs::ResolvedMount::id`), captured
    /// with it at `open(2)`.
    ///
    /// An inode number is only unique within one filesystem, so this is the other
    /// half of the fd's file identity — and it is what lets `read(2)` find the
    /// filesystem **without touching the path at all**: no `resolve_path`, no
    /// mount-relative rewrite, and no chance of the path resolving somewhere else
    /// than it did at `open(2)`.
    mount_id: u32,
    /// Keeps `inode`'s data alive for as long as this descriptor exists.
    ///
    /// Nothing reads this field; like [`LazySource::File`]'s, it is load-bearing
    /// purely through `Clone`/`Drop`, which is what makes `dup`, `fork`'s
    /// `clone_deep_for_fork`, `close`, `close_all` and `exec`'s table clear
    /// balanced without any of them knowing the pin exists. Always constructed
    /// together with `inode` in [`KernelFile::with_inode`] so the two cannot
    /// drift apart.
    pin: akuma_primitives::InodePin,
    /// The file's seals (`F_ADD_SEALS`), for a memfd; `None` for every other file, which has none to add or read
    /// (`EINVAL`, as for a non-shmem file on Linux).
    ///
    /// Shared like `position`: seals belong to the file, so the `dup`, `fork` and `SCM_RIGHTS` copies of the
    /// memfd's descriptor must all see one set. Decisions: `akuma_syscalls_mem::seals`.
    seals: Option<alloc::sync::Arc<core::sync::atomic::AtomicU32>>,
}

impl KernelFile {
    #[must_use]
    pub fn new(path: String, flags: u32) -> Self {
        Self {
            path,
            position: alloc::sync::Arc::new(core::sync::atomic::AtomicUsize::new(0)),
            flags,
            dir_cache: None,
            inode: 0,
            mount_id: 0,
            pin: akuma_primitives::InodePin::none(),
            seals: None,
        }
    }

    /// Make this descriptor's file sealable, starting with `initial` seals (`memfd_create`). Fails with `ENOMEM`
    /// when the cell cannot be allocated.
    ///
    /// # Errors
    /// The allocation failed; the descriptor is unchanged.
    pub fn enable_seals(&mut self, initial: u32) -> Result<(), akuma_primitives::errno::Errno> {
        let cell = alloc::sync::Arc::try_new(core::sync::atomic::AtomicU32::new(initial))
            .map_err(|_| akuma_primitives::errno::Errno::ENOMEM)?;
        self.seals = Some(cell);
        Ok(())
    }

    /// Share `other`'s seal set: a reopen of the same file (`/proc/self/fd/N`) is the same memfd, so its seals are
    /// the same set, not a copy.
    #[must_use]
    pub fn with_seals_of(mut self, other: &Self) -> Self {
        self.seals.clone_from(&other.seals);
        self
    }

    /// The file's seals, or `None` for a file that cannot be sealed.
    #[must_use]
    pub fn seals(&self) -> Option<u32> {
        self.seals.as_ref().map(|s| s.load(core::sync::atomic::Ordering::Acquire))
    }

    /// Replace the file's seals by `update(current)` atomically (`F_ADD_SEALS`). `None` for a file that cannot be
    /// sealed; otherwise what `update` answered for the value it last saw.
    pub fn update_seals(&self, update: impl Fn(u32) -> Result<u32, u64>) -> Option<Result<u32, u64>> {
        use core::sync::atomic::Ordering;
        let cell = self.seals.as_ref()?;
        let mut cur = cell.load(Ordering::Acquire);
        Some(loop {
            match update(cur) {
                Err(e) => break Err(e),
                Ok(new) => match cell.compare_exchange(cur, new, Ordering::AcqRel, Ordering::Acquire) {
                    Ok(_) => break Ok(new),
                    Err(seen) => cur = seen,
                },
            }
        })
    }

    /// The current file offset.
    #[must_use]
    pub fn pos(&self) -> usize {
        self.position.load(core::sync::atomic::Ordering::Acquire)
    }

    /// Move the offset to `pos` (`lseek`, or a read/write that knows where it ended).
    pub fn set_pos(&self, pos: usize) {
        self.position.store(pos, core::sync::atomic::Ordering::Release);
    }

    /// Move the offset forward by `n` bytes.
    pub fn advance(&self, n: usize) {
        self.position.fetch_add(n, core::sync::atomic::Ordering::AcqRel);
    }

    /// Whether `other` is a copy of this descriptor (they share one offset).
    #[must_use]
    pub fn shares_offset_with(&self, other: &Self) -> bool {
        alloc::sync::Arc::ptr_eq(&self.position, &other.position)
    }

    /// Bind this descriptor to the `(mount, inode)` pair `open(2)` resolved.
    ///
    /// `read(2)` then reads by inode number instead of re-walking the directory
    /// tree on every call — the whole point of resolving here — and the pin
    /// taken alongside it gives the fd Linux's "unlinked but still open"
    /// semantics, which is what makes reading by a number that the filesystem
    /// could otherwise reissue safe. See `src/vfs::open_file_ids` for which opens
    /// get one and why the rest keep reading by path.
    ///
    /// The two are set together and never separately: an inode number applied to
    /// the wrong filesystem is the aliasing this pair exists to prevent.
    #[must_use]
    pub fn with_inode(mut self, key: FileKey) -> Self {
        let (mount_id, inode) = key.parts();
        self.inode = inode;
        self.mount_id = mount_id;
        self.pin = akuma_primitives::InodePin::new(inode);
        self
    }

    /// The inode this fd was opened on, or `0` when it must read by path.
    #[must_use]
    pub const fn inode(&self) -> u32 {
        self.inode
    }

    /// The mount this fd was opened on, or `0` when it must resolve by path.
    #[must_use]
    pub const fn mount_id(&self) -> u32 {
        self.mount_id
    }

    /// This file's identity, or `None` when it has none: the inode `open(2)` resolved and the mount it lives on, both
    /// non-zero. `None` is "read by path": the VFS functions that can fall back to the path take this as `Option<FileKey>`.
    #[must_use]
    pub const fn file_key(&self) -> Option<akuma_primitives::FileKey> {
        akuma_primitives::FileKey::try_from_raw(self.mount_id, self.inode)
    }
}

/// The acknowledgements a `NETLINK_ROUTE` stub socket owes its caller.
///
/// The 16-byte `nlmsghdr` of each acknowledged request, in order. A fixed ring of atomics (this crate holds no locks); one producer (`sendto`) and one consumer
/// (`recvfrom`) per socket, which is how the descriptor is used.
pub struct NetlinkAcks {
    slots: [[core::sync::atomic::AtomicU64; 2]; Self::CAP],
    head: core::sync::atomic::AtomicU32,
    tail: core::sync::atomic::AtomicU32,
}

impl NetlinkAcks {
    const CAP: usize = 8;

    #[must_use]
    pub const fn new() -> Self {
        use core::sync::atomic::{AtomicU32, AtomicU64};
        #[allow(clippy::declare_interior_mutable_const)] // a const is the only way to repeat a non-Copy array element
        const SLOT: [AtomicU64; 2] = [AtomicU64::new(0), AtomicU64::new(0)];
        Self { slots: [SLOT; Self::CAP], head: AtomicU32::new(0), tail: AtomicU32::new(0) }
    }

    /// Queue an acknowledgement for the request whose header is `hdr`. `false` when the ring is full.
    pub fn push(&self, hdr: [u8; 16]) -> bool {
        use core::sync::atomic::Ordering::{Acquire, Release};
        let head = self.head.load(Acquire);
        if head.wrapping_sub(self.tail.load(Acquire)) as usize >= Self::CAP {
            return false;
        }
        let slot = &self.slots[head as usize % Self::CAP];
        slot[0].store(u64::from_ne_bytes(hdr[..8].try_into().unwrap_or([0; 8])), Release);
        slot[1].store(u64::from_ne_bytes(hdr[8..].try_into().unwrap_or([0; 8])), Release);
        self.head.store(head.wrapping_add(1), Release);
        true
    }

    /// The oldest unread acknowledged request header, if any.
    pub fn pop(&self) -> Option<[u8; 16]> {
        use core::sync::atomic::Ordering::{Acquire, Release};
        let tail = self.tail.load(Acquire);
        if tail == self.head.load(Acquire) {
            return None;
        }
        let slot = &self.slots[tail as usize % Self::CAP];
        let mut hdr = [0u8; 16];
        hdr[..8].copy_from_slice(&slot[0].load(Acquire).to_ne_bytes());
        hdr[8..].copy_from_slice(&slot[1].load(Acquire).to_ne_bytes());
        self.tail.store(tail.wrapping_add(1), Release);
        Some(hdr)
    }

    /// Whether a read would return something.
    #[must_use]
    pub fn has_reply(&self) -> bool {
        self.tail.load(core::sync::atomic::Ordering::Acquire) != self.head.load(core::sync::atomic::Ordering::Acquire)
    }
}

impl core::fmt::Debug for NetlinkAcks {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        f.write_str("NetlinkAcks")
    }
}

impl Default for NetlinkAcks {
    fn default() -> Self {
        Self::new()
    }
}

/// File open flags (Linux compatible).
///
/// The definitions moved to `akuma_syscalls_linux::flags::open` on 2026-08-27.
/// They were declared here, in the process/exec crate, which put the *file
/// open* ABI in a crate that has nothing to do with it — and left the two bits
/// this module never had (`O_NONBLOCK`, `O_DIRECTORY`) to be redeclared
/// locally in `src/syscall/fs.rs` and `src/syscall/pidfd.rs`, at two different
/// widths. This alias keeps every `open_flags::O_*` call site unchanged.
pub use akuma_syscalls_linux::flags::open as open_flags;

/// Source of data for a lazy region page.
///
/// The region itself is an `MmapRegion` with `lazy` set, its file in a
/// `FileBacking`. A `LazySource` is the view a lookup hands the fault path
/// (`akuma_exec::process::lazy_source_of`) and the argument `push_lazy_region`
/// takes; it is not stored.
#[derive(Clone)]
pub enum LazySource {
    Zero,
    File {
        /// Never 0: a file with no inode identity is mapped eagerly, since a
        /// region records no path to read it by.
        inode: u32,
        /// Which mount `inode` belongs to (`akuma_vfs::ResolvedMount::id`),
        /// captured with it at mmap time; the fill reads through it. Never 0,
        /// for the same reason as `inode`.
        ///
        /// An inode number alone does not name a file: a second `mount(2)` puts
        /// another filesystem's numbers in the same range, and the page cache is
        /// global. Carrying the pair is what stops a mapping of inode 12 on one
        /// mount being served the cached page of inode 12 on another — finding
        /// F-1 of `docs/archive/EXT2_WRITEBACK_DESIGN.md`.
        mount_id: u32,
        file_offset: usize,
        filesz: usize,
        segment_va: usize,
        /// Keeps `inode`'s data alive while the holder reads it.
        ///
        /// `inode` is a raw number with no lifetime tie to the file, so without a
        /// pin the filesystem was free to truncate it and reissue the number
        /// under a live mapping — the fill then read `Ok(0)` (zero page) or, after
        /// reuse, another file's bytes. That is root cause #2 of the self-host
        /// `rustc` ICE (`docs/archive/SELFHOST_ZERO_PAGE_HUNT.md` §14).
        ///
        /// The mapping's own claim on the file is the address space's
        /// (`UserAddressSpace::pin_mapped_inode`), held for as long as a region
        /// names the inode. This one covers a fill whose region is unmapped
        /// under it. Nothing reads the field; it works through [`InodePin`]'s
        /// `Clone`/`Drop`. Construct with [`LazySource::file`] so it is never
        /// forgotten.
        pin: akuma_primitives::InodePin,
    },
}

impl LazySource {
    /// The inode this source keeps alive, or 0 for an anonymous source (and for
    /// a file read by path, which has no inode identity).
    #[must_use]
    pub const fn pinned_inode(&self) -> u32 {
        match self {
            Self::File { inode, .. } => *inode,
            Self::Zero => 0,
        }
    }

    /// The only way to build a [`LazySource::File`]: takes the pin on `inode`
    /// as part of construction, so a caller cannot create an unpinned mapping.
    #[must_use]
    pub fn file(
        mount_id: u32,
        inode: u32,
        file_offset: usize,
        filesz: usize,
        segment_va: usize,
    ) -> Self {
        debug_assert!(inode != 0 && mount_id != 0, "a lazy file region needs a (mount, inode) identity");
        Self::File {
            inode,
            mount_id,
            file_offset,
            filesz,
            segment_va,
            pin: akuma_primitives::InodePin::new(inode),
        }
    }
}

/// A lazy region as a diagnostic snapshot describes it
/// (`akuma_exec::process::lazy_regions_snapshot`). The live record is an
/// `MmapRegion` with `lazy` set.
#[derive(Clone)]
pub struct LazyRegion {
    pub start_va: usize,
    pub size: usize,
    /// The protection this region records, in the neutral vocabulary both
    /// kernels share, or `None` when it records none and the fault path picks
    /// one from the access (`akuma_mmu::lazy_map_flags`).
    ///
    /// It was the AArch64 PTE word itself (`flags: u64`, with `0` meaning
    /// "unrecorded") until step 1 of `proposals/AKUMA_MM_CONVERGENCE.md`, which
    /// is what kept a lazy region from being something the amd64 kernel could
    /// read. The word survives at the lazy API's edges only, as an exact
    /// conversion.
    pub prot: Option<akuma_mmap::Prot>,
    pub source: LazySource,
}

/// An eagerly-mapped `mmap` region, re-exported from `akuma-mmap`.
///
/// The type and its two pure operations — `inherit_mmap_regions_for_cow_child` and
/// `detach_eager_regions_in_range` — moved there so region algebra could be host
/// tested without this crate, and so a future `akuma-syscalls-mem` can name a region
/// without depending on all of `akuma-exec`. What stayed here is everything that
/// needs a process or a lock: `Process::mmap_regions` itself, the `vm_lock` /
/// `vm_with_regions` discipline that guards it, and every pid-keyed accessor in
/// `process::children`.
pub use akuma_mmap::MmapRegion;

/// Process state
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProcessState {
    Ready,
    Running,
    Blocked,
    Zombie(i32),
}

impl ProcessState {
    /// Pack into a `u64` for [`AtomicProcessState`]: tag in the low byte, the
    /// `Zombie` exit code (as `u32`) in bits [8:40).
    #[must_use]
    pub const fn to_bits(self) -> u64 {
        match self {
            Self::Ready => 0,
            Self::Running => 1,
            Self::Blocked => 2,
            Self::Zombie(code) => 3 | ((code.cast_unsigned() as u64) << 8),
        }
    }

    /// Inverse of [`to_bits`](Self::to_bits). An unrecognised tag decodes to
    /// `Ready` — unreachable for a value this module produced, and a safer
    /// default than a panic on the atomic read path.
    #[must_use]
    pub const fn from_bits(bits: u64) -> Self {
        match bits & 0xff {
            1 => Self::Running,
            2 => Self::Blocked,
            3 => Self::Zombie(((bits >> 8) as u32).cast_signed()),
            _ => Self::Ready,
        }
    }
}

/// A [`ProcessState`] behind a relaxed `AtomicU64`, so `Process::state` can be
/// read and written through `&self`.
///
/// Was a plain `ProcessState` field mutated through `&mut Process` — which the
/// process-lifecycle windows (`Process::run`, `prepare_for_execution`) needed a
/// non-IRQ-masked exclusive borrow for, one of the last things blocking
/// `akuma-exec` from `#![forbid(unsafe_code)]`. The old field was written under
/// the BKL / a local IRQ mask, never atomically; `Ordering::Relaxed` is the
/// honest equivalent, the same call `Process::brk` made
/// (`docs/archive/AKUMA_EXEC_AUDIT.md` §5a).
#[derive(Debug)]
pub struct AtomicProcessState(core::sync::atomic::AtomicU64);

impl AtomicProcessState {
    #[must_use]
    pub const fn new(s: ProcessState) -> Self {
        Self(core::sync::atomic::AtomicU64::new(s.to_bits()))
    }

    #[must_use]
    pub fn load(&self) -> ProcessState {
        ProcessState::from_bits(self.0.load(core::sync::atomic::Ordering::Relaxed))
    }

    pub fn store(&self, s: ProcessState) {
        self.0.store(s.to_bits(), core::sync::atomic::Ordering::Relaxed);
    }
}

#[cfg(test)]
mod process_state_bits_tests {
    use super::ProcessState;

    #[test]
    fn roundtrips_every_variant() {
        for s in [
            ProcessState::Ready,
            ProcessState::Running,
            ProcessState::Blocked,
            ProcessState::Zombie(0),
            ProcessState::Zombie(137),
            ProcessState::Zombie(-9),
            ProcessState::Zombie(i32::MIN),
            ProcessState::Zombie(i32::MAX),
        ] {
            assert_eq!(ProcessState::from_bits(s.to_bits()), s);
        }
    }
}

/// **A process's ring-3 register file** — what an entry to user mode is built
/// from, and what a trap from user mode saves.
///
/// # Two structs, one name, two architectures
///
/// This is the same split `Context` (the *kernel*-side switch state) already
/// carries in `thread.rs`, one level up: the AArch64 arm below is the 36-`u64`
/// `repr(C)` register file the `global_asm!` in `akuma-el0-entry` and
/// `akuma-exceptions` index **by literal byte offset**, so its layout is
/// load-bearing and cannot be reordered; the `x86_64` arm is a different, much
/// smaller type carrying the registers the `syscall_entry` assembly actually
/// saves.
///
/// `proposals/AKUMA_THREADING_ARCH_PORTABILITY.md` § "The open decision" posed
/// the alternative — one struct behind an arch-neutral accessor layer over its
/// ~47 field reads — and § "Status" records that it was tried and rejected as
/// "unnecessary work for what getting threading working on x86 actually
/// required". This follows that verdict rather than re-litigating it.
///
/// # The three fields that are deliberately spelled the same on both
///
/// `pc`, `sp` and [`UserContext::new`]. They are the *neutral* half, and they
/// are load-bearing on both kernels already: the amd64 kernel has stored
/// `UserContext::new(image.entry, image.stack)` on every registered process
/// since 5b slice 4 and reads it back through `current_entry_stack()`, and its
/// `execve` rewrites the pair under the `image` lock so a re-entry cannot pair
/// a new entry point with an old stack. Naming them `rip`/`rsp` on the x86 arm
/// would have made every shared reader need a `cfg`.
///
/// Everything else differs, and the difference is the point — see each arm.
#[cfg(not(target_arch = "x86_64"))]
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct UserContext {
    pub x0: u64, pub x1: u64, pub x2: u64, pub x3: u64,
    pub x4: u64, pub x5: u64, pub x6: u64, pub x7: u64,
    pub x8: u64, pub x9: u64, pub x10: u64, pub x11: u64,
    pub x12: u64, pub x13: u64, pub x14: u64, pub x15: u64,
    pub x16: u64, pub x17: u64, pub x18: u64, pub x19: u64,
    pub x20: u64, pub x21: u64, pub x22: u64, pub x23: u64,
    pub x24: u64, pub x25: u64, pub x26: u64, pub x27: u64,
    pub x28: u64, pub x29: u64, pub x30: u64,
    pub sp: u64,
    pub pc: u64,
    pub spsr: u64,
    pub tpidr: u64,
    pub ttbr0: u64,
}

#[cfg(not(target_arch = "x86_64"))]
impl UserContext {
    /// **This context is a child's**: the call it resumes from returns `0`.
    ///
    /// The one thing shared code has ever read `x0` for. `fork`/`vfork`/
    /// `clone` all inherit the parent's whole register file and then change
    /// exactly this, because a parent returns the child's pid and a child
    /// returns zero from the same instruction.
    pub fn set_child_return_zero(&mut self) {
        self.x0 = 0;
    }

    /// **This context enters unprivileged, with interrupts enabled.**
    ///
    /// Named for the property rather than the register because the two
    /// architectures enforce it in different places, and only one of them can
    /// get it wrong. On AArch64 it is `spsr = 0` — `M[3:0] = 0b0000` (EL0t) and
    /// `DAIF` clear — and `eret` reads that field, which is why
    /// `akuma_el0_entry::enter_user_mode_checked` exists to refuse a context
    /// whose `spsr` targets EL1. On x86_64 privilege on entry comes from the
    /// `sysret`/`iretq` selectors in the entry assembly, which no caller can
    /// influence, so there is nothing to set and nothing to check.
    ///
    /// A child inherits its parent's saved state, and the parent's was saved on
    /// a *trap from* user mode — so this is a normalisation, not a change of
    /// intent. It stays explicit because "inherited from something that was
    /// already unprivileged" is an argument, not a guarantee.
    pub fn set_unprivileged_entry(&mut self) {
        self.spsr = 0;
    }

    /// **This context runs in the address space rooted at `root`.**
    ///
    /// Always the child's *own* freshly captured root, never the value
    /// inherited from the parent's saved context: that one is read from the
    /// thread's saved context, which is refreshed only when the scheduler
    /// switches *away* from a thread, so a parent that has `execve`'d or
    /// `mmap`'d since its last switch-out has a stale one there. Loading a
    /// stale root on the child's first schedule wedged the CPU — a TLB flush,
    /// then an instruction fetch against a garbage page table, `ec=0x20` with
    /// IRQs masked, and a silent VM hang. All three child-context builders
    /// carry a comment about it because all three had the bug.
    ///
    /// On x86_64 this is a **no-op**, and that is the design: the page-table
    /// root is not part of the register file there. The scheduler installs it
    /// from the task slot's own `space_root` (`sched::set_current_space_root`)
    /// before the entry, so the staleness this method exists to prevent cannot
    /// arise — there is one authority and it is not a copy.
    pub fn set_address_space_root(&mut self, root: u64) {
        self.ttbr0 = root;
    }

    /// **The thread-local-storage base this context resumes with.**
    ///
    /// `tpidr_el0` on AArch64, `IA32_FS_BASE` on x86_64 — the register musl
    /// keeps its TLS pointer in on each. Only `clone_thread` sets it: a new
    /// thread is given its TLS block by the caller, where a `fork` child
    /// inherits the parent's whole file including this.
    pub fn set_tls_base(&mut self, tls: u64) {
        self.tpidr = tls;
    }

    #[must_use]
    pub fn new(entry_point: usize, stack_pointer: usize) -> Self {
        Self {
            x0: 0, x1: 0, x2: 0, x3: 0, x4: 0, x5: 0, x6: 0, x7: 0,
            x8: 0, x9: 0, x10: 0, x11: 0, x12: 0, x13: 0, x14: 0, x15: 0,
            x16: 0, x17: 0, x18: 0, x19: 0, x20: 0, x21: 0, x22: 0, x23: 0,
            x24: 0, x25: 0, x26: 0, x27: 0, x28: 0, x29: 0, x30: 0,
            sp: stack_pointer as u64,
            pc: entry_point as u64,
            spsr: 0,
            tpidr: 0,
            ttbr0: 0,
        }
    }

}

/// The `x86_64` ring-3 register file. See the type's header for why this is a
/// separate struct with the same name.
///
/// **The field list is not a design choice — it is what the `syscall_entry`
/// assembly saves**, and nothing more. `crates/akuma-kernel-amd64/src/usermode.rs`'s `UserCtx` is
/// where those bytes live per *task slot*, written by that assembly at fixed
/// offsets; this is the same information as a value, so a process's first entry
/// to ring 3 can be described the way the AArch64 side describes it.
///
/// What is absent, and why:
///
/// - **No `spsr`.** Privilege on entry is decided by the `sysret`/`iretq`
///   selectors in the entry assembly, not by a field a caller could get wrong.
///   The AArch64 arm carries one because `eret` reads it, which is why
///   `enter_user_mode_checked` exists to refuse a context that does not target
///   EL0. There is no equivalent mistake to guard against here.
/// - **No `ttbr0`.** The page-table root is installed by the scheduler from the
///   task slot's `space_root` (`sched::set_current_space_root`), before the
///   entry, not carried in the register file.
/// - **No `tpidr`.** Its counterpart is [`Self::fs_base`], named for the MSR it
///   is written to.
/// - **12 registers, not 15.** `syscall_entry` saves `rdi, rsi, rdx, r10, r8,
///   r9, rbx, rbp, r12, r13, r14, r15` — the System V argument registers plus
///   the callee-saved set. `rcx` and `r11` are clobbered by `syscall` itself
///   (they hold the return `rip` and `rflags`), and `rax` is the syscall number
///   on the way in and the return value on the way out, which is why it is a
///   named field rather than an array slot.
#[cfg(target_arch = "x86_64")]
#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct UserContext {
    /// `[rdi, rsi, rdx, r10, r8, r9, rbx, rbp, r12, r13, r14, r15]`, in the
    /// order `syscall_entry` writes them. The order is the assembly's, so do
    /// not sort it.
    pub regs: [u64; 12],
    /// `rsp`. Spelled `sp` on purpose — see the type header.
    pub sp: u64,
    /// `rip`. Spelled `pc` on purpose — see the type header.
    pub pc: u64,
    /// `IA32_FS_BASE` — musl's TLS pointer, set by `arch_prctl(ARCH_SET_FS)`.
    /// The counterpart of the AArch64 arm's `tpidr`. `0` means "never set", and
    /// the scheduler leaves the MSR alone for it.
    pub fs_base: u64,
    /// The program's `%gs` base, set by `arch_prctl(ARCH_SET_GS)`. Written to
    /// `IA32_KERNEL_GS_BASE`, which `swapgs` turns into the program's `GS_BASE`
    /// on the way back to ring 3 — the kernel's own per-CPU block occupies the
    /// other half of that pair, so this value can never reach `IA32_GS_BASE`.
    pub gs_base: u64,
    /// The value ring 3 resumes with in `rax`. The counterpart of the AArch64
    /// arm's `x0`, and it exists for the one reason `x0` is read by shared
    /// code: a `fork` child returns **0** where its parent returns the child's
    /// pid.
    pub rax: u64,
}

#[cfg(target_arch = "x86_64")]
impl UserContext {
    /// **This context is a child's**: the call it resumes from returns `0`.
    ///
    /// The one thing shared code has ever read `x0` for. `fork`/`vfork`/
    /// `clone` all inherit the parent's whole register file and then change
    /// exactly this, because a parent returns the child's pid and a child
    /// returns zero from the same instruction.
    pub fn set_child_return_zero(&mut self) {
        self.rax = 0;
    }

    /// **This context enters unprivileged, with interrupts enabled.**
    ///
    /// Named for the property rather than the register because the two
    /// architectures enforce it in different places, and only one of them can
    /// get it wrong. On AArch64 it is `spsr = 0` — `M[3:0] = 0b0000` (EL0t) and
    /// `DAIF` clear — and `eret` reads that field, which is why
    /// `akuma_el0_entry::enter_user_mode_checked` exists to refuse a context
    /// whose `spsr` targets EL1. On x86_64 privilege on entry comes from the
    /// `sysret`/`iretq` selectors in the entry assembly, which no caller can
    /// influence, so there is nothing to set and nothing to check.
    ///
    /// A child inherits its parent's saved state, and the parent's was saved on
    /// a *trap from* user mode — so this is a normalisation, not a change of
    /// intent. It stays explicit because "inherited from something that was
    /// already unprivileged" is an argument, not a guarantee.
    // Genuinely empty, and the doc above is the argument for it. Not a `todo!`
    // and not an `unimplemented!`: there is no x86_64 field this could set.
    pub fn set_unprivileged_entry(&mut self) {}

    /// **This context runs in the address space rooted at `root`.**
    ///
    /// Always the child's *own* freshly captured root, never the value
    /// inherited from the parent's saved context: that one is read from the
    /// thread's saved context, which is refreshed only when the scheduler
    /// switches *away* from a thread, so a parent that has `execve`'d or
    /// `mmap`'d since its last switch-out has a stale one there. Loading a
    /// stale root on the child's first schedule wedged the CPU — a TLB flush,
    /// then an instruction fetch against a garbage page table, `ec=0x20` with
    /// IRQs masked, and a silent VM hang. All three child-context builders
    /// carry a comment about it because all three had the bug.
    ///
    /// On x86_64 this is a **no-op**, and that is the design: the page-table
    /// root is not part of the register file there. The scheduler installs it
    /// from the task slot's own `space_root` (`sched::set_current_space_root`)
    /// before the entry, so the staleness this method exists to prevent cannot
    /// arise — there is one authority and it is not a copy.
    // Genuinely empty — see the doc above. The root reaches the CPU from the
    // task slot, and a second copy of it here is the staleness bug this method
    // exists to prevent on the other architecture.
    pub fn set_address_space_root(&mut self, _root: u64) {}

    /// **The thread-local-storage base this context resumes with.**
    ///
    /// `tpidr_el0` on AArch64, `IA32_FS_BASE` on x86_64 — the register musl
    /// keeps its TLS pointer in on each. Only `clone_thread` sets it: a new
    /// thread is given its TLS block by the caller, where a `fork` child
    /// inherits the parent's whole file including this.
    pub fn set_tls_base(&mut self, tls: u64) {
        self.fs_base = tls;
    }

    /// A context that enters `entry_point` on `stack_pointer` with everything
    /// else zeroed — the shape a freshly loaded image starts in.
    ///
    /// Deliberately the same signature and the same meaning as the AArch64
    /// arm's: these two scalars are what every shared caller sets.
    #[must_use]
    pub fn new(entry_point: usize, stack_pointer: usize) -> Self {
        Self {
            regs: [0; 12],
            sp: stack_pointer as u64,
            pc: entry_point as u64,
            fs_base: 0,
            gs_base: 0,
            rax: 0,
        }
    }
}

/// The real trait, not an inherent `default()`.
///
/// It was inherent while this type was crate-private, where the shadowing was
/// invisible; as a public API an inherent `default` that is not `Default` reads
/// as the trait and is not one. The single call site resolves through the trait
/// unchanged.
impl Default for UserContext {
    fn default() -> Self {
        Self::new(0, 0)
    }
}

pub const MAX_SIGNALS: usize = 64;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SignalHandler {
    Default,
    Ignore,
    UserFn(usize),
}

#[derive(Debug, Clone, Copy)]
pub struct SignalAction {
    pub handler: SignalHandler,
    pub flags: u64,
    pub mask: u64,
    pub restorer: usize,
}

impl SignalAction {
    #[must_use]
    pub const fn default() -> Self {
        Self {
            handler: SignalHandler::Default,
            flags: 0,
            mask: 0,
            restorer: 0,
        }
    }

    /// Should an expired `ITIMER_REAL` (`alarm()`/`setitimer()`) force-interrupt
    /// a blocking syscall via the unconditional, `SA_RESTART`-blind Ctrl-C-style
    /// flag (`ProcessChannel::interrupted`), rather than relying solely on
    /// ordinary signal delivery?
    ///
    /// - `Default`: yes — this is the only mechanism that can break a
    ///   handler-less `alarm(); pause();`; the mask-and-handler-gated
    ///   `current_thread_has_pending_interrupt` never fires for `SIG_DFL`.
    /// - `Ignore`: no — Linux delivers nothing observable for an ignored
    ///   signal, so nothing should interrupt either.
    /// - `UserFn`: only when the handler did **not** ask for `SA_RESTART`. The
    ///   signal is still queued via `pend_signal_for_thread` regardless, so an
    ///   `SA_RESTART` handler is delivered normally at the next syscall
    ///   return — it just doesn't get this extra, restart-ignorant kick. A
    ///   handler *with* `SA_RESTART` (e.g. a periodic heartbeat/low-speed-limit
    ///   timer that expects its own blocking syscalls to keep running after
    ///   each tick) previously got force-interrupted on every single tick
    ///   regardless — docs/archive/GIT_CLONE_STALE_ITIMER_SIGALRM.md.
    #[must_use]
    pub fn wants_itimer_force_interrupt(&self) -> bool {
        const SA_RESTART: u64 = 0x1000_0000;
        match self.handler {
            SignalHandler::UserFn(_) => self.flags & SA_RESTART == 0,
            SignalHandler::Default => true,
            SignalHandler::Ignore => false,
        }
    }
}

#[cfg(test)]
mod signal_action_tests {
    use super::*;

    #[test]
    fn default_disposition_wants_force_interrupt() {
        assert!(SignalAction::default().wants_itimer_force_interrupt());
    }

    #[test]
    fn ignore_disposition_never_wants_force_interrupt() {
        let action = SignalAction { handler: SignalHandler::Ignore, ..SignalAction::default() };
        assert!(!action.wants_itimer_force_interrupt());
    }

    #[test]
    fn handler_without_sa_restart_wants_force_interrupt() {
        let action = SignalAction {
            handler: SignalHandler::UserFn(0x1234),
            flags: 0,
            ..SignalAction::default()
        };
        assert!(action.wants_itimer_force_interrupt());
    }

    /// The regression: a periodic `SA_RESTART` handler (e.g. curl's
    /// low-speed-limit heartbeat) must NOT be force-interrupted — that bypasses
    /// its own restart request and was what made `git clone`'s checkout phase
    /// die mid-write with a bogus "signal 2" exit code under real network
    /// latency (docs/archive/GIT_CLONE_STALE_ITIMER_SIGALRM.md).
    #[test]
    fn handler_with_sa_restart_does_not_want_force_interrupt() {
        const SA_RESTART: u64 = 0x1000_0000;
        let action = SignalAction {
            handler: SignalHandler::UserFn(0x1234),
            flags: SA_RESTART,
            ..SignalAction::default()
        };
        assert!(!action.wants_itimer_force_interrupt());
    }

    #[test]
    fn sa_restart_bit_ignored_for_non_userfn_handlers() {
        const SA_RESTART: u64 = 0x1000_0000;
        // SA_RESTART set but disposition is Default/Ignore — the flag is only
        // meaningful for a real handler; it must not change the outcome.
        let default_with_flag = SignalAction { flags: SA_RESTART, ..SignalAction::default() };
        assert!(default_with_flag.wants_itimer_force_interrupt());

        let ignore_with_flag = SignalAction {
            handler: SignalHandler::Ignore,
            flags: SA_RESTART,
            ..SignalAction::default()
        };
        assert!(!ignore_with_flag.wants_itimer_force_interrupt());
    }
}

/// Process info for display (used by ps command)
#[derive(Debug, Clone)]
pub struct ProcessInfo2 {
    pub pid: Pid,
    pub ppid: Pid,
    pub box_id: u64,
    pub name: String,
    pub state: &'static str,
    pub current_syscall: u64,
    pub last_syscall: u64,
    pub args: Vec<String>,
}

// SharedSignalTable moved to signal.rs (as it had internal dependencies)
#[cfg(test)]
mod tests {
    use super::*;
    use core::task::Waker;

    #[test]
    fn process_info_size() {
        assert_eq!(core::mem::size_of::<ProcessInfo>(), 1024);
    }

    #[test]
    fn process_info_new() {
        let info = ProcessInfo::new(42, 1, 7);
        assert_eq!(info.pid, 42);
        assert_eq!(info.ppid, 1);
        assert_eq!(info.box_id, 7);
    }

    #[test]
    fn stdio_buffer_write_and_read() {
        let mut buf = StdioBuffer::new();
        assert!(buf.is_empty());
        buf.write_with_limit(b"hello", 1024);
        assert_eq!(buf.len(), 5);
        let mut out = [0u8; 3];
        let n = buf.read(&mut out);
        assert_eq!(n, 3);
        assert_eq!(&out, b"hel");
        let n = buf.read(&mut out);
        assert_eq!(n, 2);
        assert_eq!(&out[..2], b"lo");
    }

    #[test]
    fn stdio_buffer_write_over_limit_clears() {
        let mut buf = StdioBuffer::new();
        buf.write_with_limit(b"hello", 8);
        buf.write_with_limit(b"world!", 8);
        assert_eq!(buf.len(), 6);
    }

    #[test]
    fn stdio_buffer_set_with_limit_truncates() {
        let mut buf = StdioBuffer::new();
        buf.set_with_limit(b"abcdefghij", 5);
        assert_eq!(buf.len(), 5);
        assert_eq!(buf.clone_data(), b"fghij");
    }

    #[test]
    fn stdio_buffer_clear() {
        let mut buf = StdioBuffer::new();
        buf.write_with_limit(b"data", 1024);
        buf.clear();
        assert!(buf.is_empty());
    }

    #[test]
    fn kernel_file_new() {
        let f = KernelFile::new(String::from("/etc/test"), 0o100);
        assert_eq!(f.path, "/etc/test");
        assert_eq!(f.pos(), 0);
        assert_eq!(f.flags, 0o100);
    }

    /// [`UserContext::new`]'s two scalars — the neutral half, which is the same
    /// on both architectures and is what every shared caller sets.
    ///
    /// This used to also assert `ctx.x0 == 0`, and **that line would not
    /// compile on an x86_64 host**: this module is built for the host, so
    /// `target_arch` here selects the host's arm of the struct, and an x86_64
    /// developer running `cargo test` would get the x86 `UserContext`, which has
    /// no `x0`. Same trap `akuma_syscalls_linux::nr` carries and CLAUDE.md
    /// states — `cfg!(target_arch)` under `cargo test` resolves to the *host*.
    /// The arch-specific half is covered by the next test, per arm.
    #[test]
    fn user_context_new() {
        let ctx = UserContext::new(0x1000, 0x2000);
        assert_eq!(ctx.pc, 0x1000);
        assert_eq!(ctx.sp, 0x2000);
    }

    /// The four arch-neutral setters map onto **this** host arch's fields, and
    /// none of them disturbs the neutral half.
    ///
    /// These exist because `fork`/`vfork`/`clone_thread` build a child's
    /// register file by inheriting the parent's and changing four things, and
    /// each of the four means something different per architecture — see the
    /// setters' own docs. Poisoned first, so a setter that silently did nothing
    /// on the arm that needs it would fail here rather than pass against a
    /// zeroed struct.
    #[test]
    fn user_context_setters_map_to_this_arch() {
        let mut ctx = UserContext::new(0x1000, 0x2000);
        #[cfg(not(target_arch = "x86_64"))]
        {
            ctx.x0 = 7;
            ctx.spsr = 0x3c5; // EL1h, DAIF set — the state a child must NOT enter
        }
        #[cfg(target_arch = "x86_64")]
        {
            ctx.rax = 7;
        }

        ctx.set_tls_base(0xbeef_0000);
        ctx.set_address_space_root(0xdead_0000);
        ctx.set_unprivileged_entry();
        ctx.set_child_return_zero();

        // The neutral half survives all four.
        assert_eq!(ctx.pc, 0x1000);
        assert_eq!(ctx.sp, 0x2000);

        #[cfg(not(target_arch = "x86_64"))]
        {
            assert_eq!(ctx.x0, 0, "the child's fork() return value");
            assert_eq!(ctx.spsr, 0, "EL0t with DAIF clear");
            assert_eq!(ctx.ttbr0, 0xdead_0000, "the child's OWN root, not the inherited one");
            assert_eq!(ctx.tpidr, 0xbeef_0000, "tpidr_el0");
        }
        #[cfg(target_arch = "x86_64")]
        {
            assert_eq!(ctx.rax, 0, "the child's fork() return value");
            assert_eq!(ctx.fs_base, 0xbeef_0000, "IA32_FS_BASE");
            // `set_unprivileged_entry` and `set_address_space_root` are no-ops
            // on this arm *by design* — there is no field for either, and their
            // docs are the argument. Nothing to assert but that they compile
            // and leave the rest alone, which the two checks above do.
        }
    }

    #[test]
    fn signal_action_default() {
        let sa = SignalAction::default();
        assert_eq!(sa.handler, SignalHandler::Default);
        assert_eq!(sa.flags, 0);
    }

    fn noop_waker() -> Waker {
        Waker::noop().clone()
    }

    /// Moved here with `YieldOnce` on 2026-09-01 — it had stayed behind in
    /// `akuma-exec`, where it still compiled (the type is re-exported) but was
    /// testing this crate's type from the wrong side of the boundary.
    #[test]
    fn yield_once_future() {
        let waker = noop_waker();
        let mut cx = core::task::Context::from_waker(&waker);
        let mut y = YieldOnce::new();
        let pinned = core::pin::Pin::new(&mut y);
        assert_eq!(pinned.poll(&mut cx), core::task::Poll::Pending);
        let pinned = core::pin::Pin::new(&mut y);
        assert_eq!(pinned.poll(&mut cx), core::task::Poll::Ready(()));
    }
}
