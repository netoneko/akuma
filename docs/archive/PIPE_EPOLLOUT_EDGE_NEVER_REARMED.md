# A short write to a pipe never re-armed `EPOLLOUT` (2026-12-18)

Status: **fixed** in `akuma-syscalls-glue` (`fs.rs` `sys_write`'s `PipeWrite` and pre-table `UnixSocket` arms,
`unixsock.rs` `unix_send_anc`). Verified on the yoga7 (amd64, `bt`/`sound` image): codex's first code-mode cell went
from failing nearly every run to 5 of 5, and a six-cell session with 45 s and 70 s idle cells completed.

## Symptom

`codex exec` on Akuma (0.169 and 0.179, every cached model `code_mode_only`) answered its first tool call with
`gRPC code-mode session closed` 40 s later, then `The exec runtime was replaced` for every call after. Codex's log
had `hyper::Error(Http2, KeepAliveTimedOut)`: its 30 s HTTP/2 keepalive with a 10 s timeout killed the
`codex-code-mode-host` it had spawned on a stdio pipe pair. With `RUST_LOG=h2=debug` the same run usually worked:
timing-dependent. This is the open K1/K2 of [`CODEX_CODE_MODE_HOST_KEEPALIVE.md`](CODEX_CODE_MODE_HOST_KEEPALIVE.md).

## How it was found

1. A kernel trace of the host (`strace_comm=code-mode strace_skip=228,202`, two flags added for this) showed it
   reading ~90 KB from stdin within 2 ms, then its main thread in `epoll_pwait` and a blocking-pool thread in
   `read(0)` for 40 s. No V8 runtime thread was ever spawned. `FIONREAD` on `/proc/<pid>/fd/0` said the pipe was
   empty.
2. Replacing the host with `tee /tmp/cmh.in | host | tee /tmp/cmh.out` and decoding the HTTP/2 frames: stream 5,
   the cell request, ran 8 full 16 KiB DATA frames and stopped **in the middle of the ninth**, no `END_STREAM`.
   Codex had stopped writing mid-frame; the host was correctly waiting for the rest.
3. A snapshot during the stall: every pipe between codex, `tee` and the host empty; no codex thread in `write`; one
   in `epoll_pwait`, the rest in `futex`. Codex was waiting for an `EPOLLOUT` edge on a pipe with 64 KiB of room.

## Cause

tokio treats a **short** write as "the buffer is full": `PollEvented::poll_write` clears the fd's write readiness
when `0 < n < len` and waits for the next edge, without writing again to see `EAGAIN`. The `EPOLLET` bookkeeping
(`last_ready`, `docs/reference/subsystems/syscalls/poll.md`) only reports a bit it has not already reported, so the
write side must call `epoll_on_fd_write_blocked` on every short write and every `EAGAIN`. The TCP arm did both. The
pipe arms did neither until this branch; the first fix here re-armed only when `pipe_write` returned 0 (`EAGAIN`, or a
later chunk of a looped write), which did not cure the stall, because a 16 KiB frame write into a pipe with 10 KiB of
room returns 10240, not 0. `unix_send_anc` (AF_UNIX stream sockets) and its pre-table pipe path had the same gap.

Whether codex lost the edge depended on whether the host had drained the pipe before codex's next frame write: with
`h2=debug` logging codex is slower, the pipe has room for whole frames, and no write comes up short.

## Fix

Every write-side arm that can come up short now re-arms `EPOLLOUT` on `n < len` as well as on `EAGAIN`:
`sys_write`'s `PipeWrite` and pre-table `UnixSocket` arms, and `unix_send_anc`'s stream and pre-table paths. `writev`
reaches them through `sys_write` per entry.

## Found on the way

- `sched_getparam`, `sched_getscheduler`, `sched_get_priority_max/min` were `ENOSYS` on amd64 (no x86_64 rows in
  `akuma-syscalls-abi`, no glue arms); V8 logged `pthread_getschedparam failed: 38` once per thread. Counted in
  [`CODEX_CODE_MODE_HOST_KEEPALIVE.md`](CODEX_CODE_MODE_HOST_KEEPALIVE.md).
- The amd64 kernel gained `strace_comm=<substring of exe>`, `strace_skip=<nr,...>` and a `pid=` field on `[sc>]`
  lines, so a tokio program's trace fits in the `dmesg` ring.

## Open

- No host-side regression test yet; the boot suite's `epoll_edge_rearm_symmetry` covers TCP only. A pipe case: fill
  a pipe to within less than one write of full, write once (short), read some, and expect `EPOLLOUT` from an `EPOLLET`
  instance.

## Background

- [`TOKIO_PIPE_EPOLL_HANG.md`](TOKIO_PIPE_EPOLL_HANG.md): the read-side twin (pipes never re-armed `EPOLLIN`).
- [`CODEX_CODE_MODE_HOST_KEEPALIVE.md`](CODEX_CODE_MODE_HOST_KEEPALIVE.md), `docs/runbooks/debug-codex-on-akuma.md`.
