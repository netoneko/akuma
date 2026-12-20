# Named pipes (`mkfifo`)

2026-12-17, `post-hanukkah-cleanup`. Current rules: [`../reference/subsystems/vfs.md`](../reference/subsystems/vfs.md)
§ Pipes, PTY, TTY.

## Symptom

`mkfifo /tmp/bt.fifo` on yoga7 answered `Function not implemented`. Akuma had no `mknod`/`mknodat` at all: no arm in
glue, no row in `akuma-syscalls-abi`, no FIFO inode type in ext2. Found while piping mpv's audio into `bt play -` for
the Bluetooth headphones ([`AKUMA_BLUETOOTH.md`](AKUMA_BLUETOOTH.md)); the run had to fall back to `/proc/self/fd/3`.

## What was added

| Layer | Change |
|---|---|
| `akuma-syscalls-linux::nr` | `MKNODAT = 33` |
| `akuma-syscalls-abi` | row `Mknodat` (x86_64 259, asm-generic 33); `legacy::fold` 133 (`mknod`, musl's `mkfifo` on x86_64) -> `mknodat(AT_FDCWD, ..)` |
| amd64 | `Mknodat` forwarded to glue in `usermode/dispatch.rs` and `akuma-syscalls-glue-amd64`; without the forward the row decoded and still died `ENOSYS` (seen on the metal) |
| `akuma-vfs::Filesystem` | `create_fifo_node`, `lookup_fifo_node` (default `NotSupported`); forwarded by ext2's journal wrapper, `akuma-isolation`'s subdir and overlay filesystems, and `akuma-vfs-glue` |
| `akuma-ext2` | `S_IFIFO` inode with no blocks, dirent type `EXT2_FT_FIFO` (5); the socket node's allocation generalised to `create_special_node_internal`. 4 tests |
| `akuma-pipes::named` | the open rendezvous as pure rules (`joins`, `establishes`, `next`, `abandoned`), 6 tests |
| glue `fifo.rs` | `sys_mknodat` (FIFO, regular file, socket node; device nodes `EPERM`) and `open` of a FIFO node: a fixed 64-slot table keyed `(mount, InodePin)`, sessions built on `pipe.rs`'s pipes, descriptors `PipeRead`/`PipeWrite` |
| glue `fs.rs` | `openat` of an existing path checks for a FIFO node after the permission check and before the `File` path (so `O_TRUNC` never reaches it) |

## Design

A session is one ordinary pipe. Until a reader and a writer have both opened, the table holds one read and one write
reference of its own (the **anchor**), so a lone opener keeps the buffer and a reader does not see end-of-file before
any writer came; when both ends have an opener the anchors are dropped and the pipe's counts rule exactly as for
`pipe2`. A blocking open waits for that, re-reading the table every millisecond and answering `EINTR` to a signal
(no waker reaches an `open`); `O_NONBLOCK` readers return at once and `O_NONBLOCK` writers with no reader get `ENXIO`.

Pinned divergences: `O_RDWR` on a FIFO is `EINVAL` (one descriptor is one pipe end here); an `O_NONBLOCK` reader that
opened before any writer reads `EAGAIN`, not 0; and an opener arriving after one end of a live session has all closed
starts a new session rather than rejoining the old pipe. tmpfs-style filesystems (`akuma-vfs`'s memory filesystems)
do not create FIFOs yet (`EPERM` from their default `NotSupported`); `/tmp` and `/run` on the metal are ext2.

## Verified

- Host: `akuma-ext2` (`fifo_*`, 4), `akuma-pipes` (`named::*`, 6), `akuma-syscalls-abi` (25); clippy on both kernels.
- yoga7, 2026-12-17, GRUB entry 13: `mkfifo /tmp/f` -> `prw-r--r--`; reader first then `echo > /tmp/f`, and writer first
  then `cat /tmp/f`, both delivered; `rm` works. `bt auto` made `/run/bt.pcm`, and
  `MPV_AO=bt kiosk-mpv /root/khorne-berserker.mp4` played with sound on the WH-CH720N through it, 0 dropped frames.

## Open

- A FIFO in a memory filesystem.
- The open wait polls at 1 ms; a waker from `pipe_clone_ref` would make it event-driven.
