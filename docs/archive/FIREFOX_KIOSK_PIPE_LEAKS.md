# Firefox under the kiosk compositor: `FIONREAD`, `O_TMPFILE` and AF_UNIX sockets that were never freed (2026-12-07)

**Status:** five kernel fixes. Firefox now completes its Wayland handshake under the kiosk compositor (`kiosk-rs`)
on the yoga7, and the compositor sends it a keymap. Firefox still crashes during startup (open, below).

## Symptom

Firefox 161 run as the kiosk compositor's Wayland client (`/bin/kiosk -- firefox --kiosk URL`, the way the kiosk
runs Chromium) painted nothing: a black pane, then nothing more. `WAYLAND_DEBUG=1` showed Firefox send
`wl_display.get_registry` and `sync` and never receive an answer. `wayland-info` against the same compositor got
its answer at once.

## 1. `FIONREAD` on an AF_UNIX socket answered 0

Firefox 161 puts its own Wayland proxy between the browser and the compositor (a thread and a
`wayland-proxy-<pid>` socket in `XDG_RUNTIME_DIR`). Its transfer loop (`third_party/wayland-proxy`) asks
`ioctl(fd, FIONREAD)` before every read and stops when the answer is 0. glue's `FIONREAD` had arms for pipes,
AF_INET sockets, eventfds, timerfds, stdin and files; an AF_UNIX socket fell to `_ => 0`. The proxy never forwarded
the browser's first request.

**Fix:** `akuma_net_unix::bytes_readable` (host test): every buffered byte for a stream, the next record's length
for `SOCK_SEQPACKET`/`SOCK_DGRAM`, as Linux's `SIOCINQ`. glue's `unix_bytes_readable` feeds it, and `FIONREAD`
answers through it.

## 2. `O_TMPFILE` answered `EINVAL`

Firefox binds `wl_keyboard` below version 7, so smithay sends the keymap through a temporary file
(`tempfile::tempfile_in(XDG_RUNTIME_DIR)`) instead of its sealed memfd. `tempfile` tries `open(dir, O_TMPFILE)`
and falls back to a named, unlinked file only on `EOPNOTSUPP`, `EISDIR` or `ENOENT`. Akuma answered `EINVAL`, so
smithay logged "Failed write keymap to client in a tempfile" and Firefox had no keyboard.

**Fix:** a writable `O_TMPFILE` open is `EOPNOTSUPP`, Linux's answer for a filesystem with no `tmpfile`
operation; a read-only one stays `EINVAL`, as on Linux. apk-tools 3 treats either as "no tmpfiles" (the reason
`EINVAL` was chosen). Both boot suites check the new value.

## 3. A listener closed with unaccepted connections leaked two pipes per connection

After a few kiosk runs `sshd` could no longer start a shell (it fell back to its built-in one) and `/proc/health`
read `pipes_live 4798`, `pipes_refused 31`, with every Firefox process gone. A probe on the yoga
(`socketpair`/`SCM_RIGHTS`/fork/crash/listener patterns, 10 rounds each, counting `pipes_live`) found two leaking
patterns:
- A listener closed with a connection that was never accepted: 2 pipes per connection.
- A socket sent over itself, a reference cycle. Linux collects these with its Unix-socket garbage collector;
  Akuma has none.

`UnixTable::close` hands back a listener's queued server endpoints and glue closed their table entries, but not
their pipes. `connect` creates the endpoint's two pipe references for the fd `accept` would return (`accept`
adopts them without a clone), so with no `accept` nothing ever dropped them.

**Fix:** `unix_sock_close` releases each orphan through `release_fd_entry` with its `rx`/`tx`/`sock`, exactly as
closing an accepted fd would: both pipe ends, then the entry. The probe now reads 0 for that pattern.

## 4. Sockets kept alive only by their own queued messages

Fix 3 did not stop the kiosk leak: still about 200 pipes per run, and about 12 sockets per *headless* run. Counters
added to `/proc/health` (pipes by which ends are still referenced, `unix_socks_live`, `unix_fds_in_flight`) gave
every leaked socket the same signature after all processes had exited:
- it was referenced only by an in-flight `SCM_RIGHTS` token (`unix_socks_live` = `unix_fds_in_flight`), and
- its two pipes were one reader-only and one writer-only.

That is one end of a connection queued on that same connection, where only its own `recv` (or its closed peer's)
could ever take it out again. Two shapes, both seen:
- **Socket B sent through A, then both fds closed.** The token for B sits in B's own receive queue; B's only
  reference is that token. Linux frees this cycle in its AF_UNIX garbage collector (`unix_gc`); Akuma had none.
- **B sent over B itself, so it lands in A's queue, then A closed.** Linux purges a socket's receive queue when
  the socket is released (`unix_release_sock`), dropping the token. Akuma dropped queued tokens only when the
  pipe was destroyed. That pipe's writer is B, which the token keeps alive, so the pipe never was.

**Fix:**
- `UnixTable::discard_unread` (host test). `unix_sock_close` calls it when a close tears a socket down, releasing
  its unread queued descriptors at once.
- `UnixTable::collect_garbage` (five host tests), Linux's rule:
  - A **candidate** is a socket whose every reference is a queued token.
  - Candidates reachable through queues from any other socket are **live**. A token taken by a send that has
    not queued it yet, or dequeued by a receive that has not installed it, is invisible to the table and so
    counts as an external reference: a pass can collect too little, never too much.
  - The rest are garbage: their queues are emptied and the tokens released.
- glue runs the collector when a close leaves a socket alive while descriptors are in flight, under a re-entry
  guard: releasing a garbage token closes sockets, which comes back through the same path.

**How many pipes Firefox really needs:** on Linux (Firefox 160 on the host), after 15 s: 11 processes, 54 pipes
and 78 socket endpoints. Akuma builds each socket endpoint on one pipe, so about 130 — the same scale as the ~210
live on Akuma during a kiosk run. Firefox's demand was never the problem; nothing it left behind was ever freed.

## Verified

- Host tests: `cargo test -p akuma-net-unix` (111, including the `FIONREAD` rule, the collector and the purge).
- amd64 boot suite with a disk: 773 passed, 0 failed, including both `O_TMPFILE` checks.
- On the yoga7:
  - The proxy forwards: Firefox gets the registry and sets up its window.
  - The keymap warning is gone.
  - The listener probe leaks 0, and so does the self-sent socket.
  - Headless Firefox: 0 pipes left per run (was 4 on the yoga, 24 under KVM).
  - The kiosk run: 1 pipe left (was about 210).

The AArch64 boot suite's `O_TMPFILE` case was updated but not run.

## Still open

- **Firefox still crashes under the kiosk.** About 2 s in, GTK loads icons through `libglycin`, which spawns
  loader processes; afterwards the parent's fd 0 is gone. An `LD_PRELOAD` shim logged `close(0)` from
  `libglycin-2.so.0+0x44657` and `+0x4452f` in the parent, after each child `dup2`ed its socket onto fd 0. Later
  opens reuse fd 0 and are closed under their owners (GLib's `g_close(fd:0) failed with EBADF`, 18 times).
  - The tab and loader children die with `SIGSEGV`, then the parent: "Failed to launch tab subprocess
    @FSC::SFNS::Recv".
  - A probe of `fork`, `vfork`, `posix_spawn` and `clone(VM|VFORK)` found no fd-table leak from child to parent.
  - `clone3` returns -1 on Akuma (Linux: a pidfd). `pidfd_open` behaves like Linux.
- **A kiosk run still leaves 1 reader-only pipe** behind.
- **Glycin runs unsandboxed** ("WARNING: Glycin running without sandbox"): its bwrap probe under its seccomp
  filter fails on Akuma, cause unknown. `gdk-pixbuf-csource` loading one icon reproduces both that and the
  `close(0)` sequence, so Firefox is not needed to chase it.
- **The collector is skipped** by a close on another core while a pass is running. That garbage is collected at
  the next close that triggers a pass.

## Background

- `FIREFOX_PIPE2_NONBLOCK.md`, `FD_TABLE_SHOOTDOWN_DEADLOCK.md`: the same day's headless fixes.
- `UNIX_SOCKET_IMPROVEMENTS.md`: the listener backlog and `UnixTable::close`'s orphan return.
- `KIOSK_HERDR_POINTER.md`: the kiosk compositor in a herdr pane.
