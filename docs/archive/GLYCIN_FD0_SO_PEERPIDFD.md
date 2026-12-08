# Glycin closed fd 0: `SO_PEERPIDFD` answered "fd 0", and memfds failed inside bwrap (2026-12-08)

**Status:** two kernel fixes, verified against Linux and under KVM.

## Symptom

Firefox under the kiosk compositor lost its IPC socket about 2 s in: content processes died with `SIGSEGV`, then
the parent ("Failed to launch tab subprocess"). GLib logged `g_close(fd:0) failed with EBADF`. An `LD_PRELOAD`
shim logged `close(0)` from `libglycin-2.so.0`, the image loader gdk-pixbuf 2.44 hands every image to (Alpine:
`firefox -> gtk+3.0 -> gdk-pixbuf -> libglycin`). Mozilla's own Linux build links the system GTK and
gdk-pixbuf too, so it takes the same path.

No Firefox is needed to reproduce it: a 10-line C program calling `gdk_pixbuf_new_from_file` on one PNG does.

## 1. `memfd_create` failed inside a sandbox

Glycin runs each loader under `bwrap --unshare-all` with only `/usr`, `/dev` and two tmpfs mounts bound in.
amd64's `memfd_create` makes an unlinked file under `/tmp`, resolved in the *caller's* namespace, so inside the
sandbox it answered `ENOENT` and the loader panicked (`Failed to create memfd: ENOENT`). Every image load failed
with "Remote error: org.freedesktop.zbus.Error: i/o error".

**Fix:** `akuma_vfs_glue::with_host_view` resolves the creating thread's lookups in the host mount table (one
atomic flag per thread slot, no allocation), and `sys_memfd_create` creates and unlinks the file inside it. An open
memfd is already served by its inode (`FileKey`), so no later call needs a path.

## 2. `getsockopt(SO_PEERPIDFD)` answered 0

With loaders running, exactly one `close(0)` was still wrong: glycin's coordinating thread closed fd 0 while it was
still the process's stdin. The later two closed fds that had legitimately been given number 0 because of it.

- **Linux comparison:** the same Alpine glycin 2.2.6, test and shim in an Alpine chroot on Linux 7.2 made no
  `close(0)` at all.
- **Where:** the Alpine build matching `libglycin-dbg` (build ID `2c183f76...`), loaded on Akuma through
  `LD_LIBRARY_PATH`, symbolized the call to `OwnedFd::drop` in the drop of
  `zbus::fdo::dbus::ConnectionCredentials`, field `process_fd`.
- **Cause:** zbus fills `process_fd` from `getsockopt(SOL_SOCKET, SO_PEERPIDFD)` (Linux 6.5). Akuma's
  `getsockopt` answers any option it does not model with success and the value 0, so zbus took ownership of
  "fd 0" and closed it when the credentials were dropped.

Ruled out first, each identical to Linux from the main thread and a worker: `pidfd_open` (self, a zombie child, a
reaped one), `epoll_create1`, `eventfd2`, `timerfd_create`, `signalfd4`, `dup`, `memfd_create`; the
`SCM_RIGHTS`/`SCM_CREDENTIALS` encoders; the child's `dup2`s (the parent's table was untouched).

**Fix:** AF_UNIX answers `SO_PEERPIDFD` with a new close-on-exec pidfd for the peer captured at connect;
`ENODATA` when there is none (unconnected socket), `ESRCH` when that process is gone. Every other socket answers
`ENODATA`, as a TCP socket does on Linux. `ENODATA` (61) joined `akuma_primitives::errno`.

## Verified

- A probe (socketpair, listener client and server, unconnected, TCP) gives the same answers on Linux 7.2 and on
  the fixed kernel under KVM: a pidfd above 2, `optlen` 4, close-on-exec, `/proc/self/fd/N` a pidfd; `ENODATA`
  for the other two.
- memfd inside `bwrap --unshare-all` without `/tmp`: `ENOENT` on the old kernel, works on the new one (yoga7).
- gdk-pixbuf through glycin, sandboxed, on the yoga7: Firefox's 22 and 32 px icons load (failed before).
- amd64 boot suite with a disk: 769 passed, 0 failed (4 stdio checks skipped on timing, as the suite reports).
- `cargo test -p akuma-primitives errno`.

## Still open

- Firefox in the kiosk has not been rerun on the `SO_PEERPIDFD` fix.
- `getsockopt` still answers every other unmodelled option 0 (`docs/reference/subsystems/syscalls/net.md`). An
  option whose value is an fd or a length would mislead the same way; `SO_PEERPIDFD` is the only fd-valued one.
- After a write through a `MAP_SHARED` mapping, `read`/`pread` on the same file sees it only after `msync` or
  `munmap` (Linux: at once). Peers that map the file share the frame, which is what glycin uses.
- Glycin's bwrap probe runs `/usr/bin/true`, which Alpine does not ship; bwrap exits 1 and glycin, correctly by
  its own rule, still picks the sandbox.

## Background

- `FIREFOX_KIOSK_PIPE_LEAKS.md`: the same Firefox runs, where the crash was first seen.
- `FIREFOX_MEMFD_SEALS.md`: amd64's memfd and its seals.
