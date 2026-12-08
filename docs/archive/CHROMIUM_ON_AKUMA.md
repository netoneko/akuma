# Chromium on Akuma: what it took (2026-10-07..11-30)

Chromium runs on the yoga7's metal as a native Wayland client of the kiosk compositor, rendering in software into
`wl_shm` buffers that the compositor puts on `/dev/fb0` (verified by the user 2026-11-30: akuma.sh scrolled, the
dinosaur game was playable from the keyboard). It got there in two stages. This page is the index; the detail is in
the records it links.

## Stage 1: headless Chromium and kami (2026-10-07..10-09)

`userspace/kami` (retired) ran headless Chromium and blitted its DevTools-Protocol PNG screencast onto
`/dev/fb0`, with keys sent back as CDP input. Running it, first under Firecracker and then on ryzen's metal, filled
a 36-row scoreboard (one row is tooling; nearly all fixed and verified live, the exceptions marked there). It is
[AKUMA_AMD64_CHROMIUM_KERNEL_WORK § Scoreboard](AKUMA_AMD64_CHROMIUM_KERNEL_WORK.md#scoreboard-kernel-bugs-found-by-running-kami--chromium).
The groups:

| Area | What Chromium needed | Fixes |
|---|---|---|
| IPC | AF_UNIX `sendmsg`/`recvmsg`/`setsockopt` on amd64, `SCM_RIGHTS`, `SO_PASSCRED`/`SCM_CREDENTIALS` | 1, 2, 5, 16 |
| Memory | shared-writable pages of unlinked files, `PROT_WRITE\|PROT_EXEC` (V8's code range), `mprotect`/`madvise` after `PROT_NONE` (PartitionAlloc recommit), `MAP_FIXED_NOREPLACE` | 3, 18, 29-30, 35 |
| Files | `ftruncate`/`fallocate` on unlinked fds, 64 KiB read cap, `mkdir` mode, `fallocate` row, system fonts (21-24) | 4, 10, 15, 20, 21-24 |
| Processes | thread table of 64, `capget`/`capset` rows, `int3` as `SIGTRAP`, exec image names, `/proc/<pid>/task`, `/proc/cpuinfo`, `oom_score_adj`, exec'd altstacks, native `SIGKILL` | 6, 9, 12-13, 17, 19, 26-28, 33 |
| Limits | machine-wide pipe cap of 256, `MAX_FDS` 256 against `RLIMIT_NOFILE` 1024 | 25, 31 |
| Time | `CLOCK_REALTIME` frozen until SNTP, per-core monotonic clocks ~1 s apart (a network-service CHECK), timed futex waits a tick late | 11, 32, 34 |

Kami's own README, with the Tumblr measurements and renderer-cap flags: [KAMI](KAMI.md); the handoffs that
planned the remaining kernel work: [KAMI_HANDOFF_ROUND4](KAMI_HANDOFF_ROUND4.md),
[KAMI_HANDOFF_ROUND5](KAMI_HANDOFF_ROUND5.md).

## Stage 2: native Wayland in the kiosk (2026-11-30)

`chromium --ozone-platform=wayland` as a client of kiosk-rs (Smithay 0.7) on a CPU wgpu backend whose surface is
`/dev/fb0`; keyboard from `/dev/input/kbd0`. Kami was retired the same day. Record:
[KIOSK_RS_WGPU_FRAMEBUFFER](KIOSK_RS_WGPU_FRAMEBUFFER.md); the pointer under herdr:
[KIOSK_HERDR_POINTER](KIOSK_HERDR_POINTER.md).

## Still open

- **Exec of Chromium's 296 MB binary reads at ~2.7 MB/s**, so starting the browser takes minutes (FUTURE_WORK F2).
- ASCII art on akuma.sh renders wrong (a monospace font fallback is the suspect).
- Kiosk on a sub-rectangle beside herdr (FUTURE_WORK F3), and whether to keep the kiosk-rs fork (F5).
- From stage 1: about one cold start in four died (SIGSEGV/SIGTRAP) on ryzen in October, not re-measured since;
  killing a hung Chromium tree wedged userspace for minutes. Both in the scoreboard's "Open" table.
- Firefox, which arrived later, reuses much of this and added its own list: [FIREFOX_ON_AKUMA](FIREFOX_ON_AKUMA.md).

## Background

[AKUMA_AMD64_CHROMIUM_KERNEL_WORK](AKUMA_AMD64_CHROMIUM_KERNEL_WORK.md), [KAMI](KAMI.md),
[KIOSK_RS_WGPU_FRAMEBUFFER](KIOSK_RS_WGPU_FRAMEBUFFER.md), [AKUMA_AMD64_SIGKILL_NATIVE_PATH](AKUMA_AMD64_SIGKILL_NATIVE_PATH.md),
[proposals/KIOSK_RS_FRAMEBUFFER.md](../../proposals/KIOSK_RS_FRAMEBUFFER.md).
