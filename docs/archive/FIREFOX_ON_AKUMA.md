# Firefox on Akuma: what it took (2026-12-05..08)

Firefox (Alpine's build, glibc-free musl, Wayland) runs on the yoga7's metal as a Wayland client of the
kiosk compositor (`userspace/graphics/kiosk-rs`), with its multi-process sandbox, fork server, glycin image
loaders in bubblewrap, and TLS. The user's verdict, 2026-12-08: "works pretty nice but sometimes stutters on
fast transitions on the rust self hosting talk"; satisfied for now. This is the index of the kernel work, branch
`minor-adjustments`. Each fix has its own record; this page says what each one unblocked, in the order Firefox
hit them.

## How it runs

```
kiosk (Wayland compositor on /dev/fb0, kiosk-rs `akuma` backend)
  └─ firefox --kiosk (parent)          MOZ_ENABLE_WAYLAND=1, software WebRender, wl_shm buffers
       ├─ fork server → content, socket, RDD, utility processes (seccomp sandboxed, TSYNC)
       └─ glycin loaders (image decoding) under bwrap 0.13, talking D-Bus (zbus) over AF_UNIX
```

Launch script used on the yoga (`/tmp/ffk.sh` in the session; the kiosk exits on Super+q):

```sh
url=${1:-https://akuma.sh/}
rm -rf /tmp/ffk; mkdir -p /tmp/ffk
echo 'user_pref("devtools.console.stdout.content", true);' > /tmp/ffk/user.js
export MOZ_ENABLE_WAYLAND=1 HOME=/root
exec /bin/kiosk --exit-key Super+q --exit-key Alt+F4 -- /usr/lib/firefox/firefox --kiosk \
    --profile /tmp/ffk --no-remote "$url" >/var/log/ffkiosk.log 2>&1
```

## The fixes, in the order Firefox met them

| # | Firefox's symptom | Kernel cause | Commit | Record |
|---|---|---|---|---|
| 1 | Every child: `Shared memory PlatformHandle is not safe to map`, then `MOZ_CRASH` | memfd seals were not real or shared | `b0a14b20` | [FIREFOX_MEMFD_SEALS](FIREFOX_MEMFD_SEALS.md) |
| 2 | The sandbox killed its children as unresponsive | `seccomp` ignored `SECCOMP_FILTER_FLAG_TSYNC` | `9cc9d834` | same, § TSYNC |
| 3 | Shutdown never finished | `pipe2` dropped `O_NONBLOCK`; `shutdown(SHUT_RD)` did not wake a parked `recv` | `9a2511fd` | [FIREFOX_PIPE2_NONBLOCK](FIREFOX_PIPE2_NONBLOCK.md) |
| 4 | (diagnostic) which call each thread is parked in | `/proc/<pid>/syscall` on amd64 | `7ba74f0b` | same, § Diagnostic |
| 5 | A 4-core guest froze under Firefox | a core spinning on an fd-table lock with IRQs off never acknowledged a TLB shootdown | `4cc63051` | [FD_TABLE_SHOOTDOWN_DEADLOCK](FD_TABLE_SHOOTDOWN_DEADLOCK.md) |
| 6 | Wayland clipboard / temp files failed | a writable `O_TMPFILE` answered `EINVAL` (now `EOPNOTSUPP`, so callers fall back) | `cb2615af` | [FIREFOX_KIOSK_PIPE_LEAKS](FIREFOX_KIOSK_PIPE_LEAKS.md) §2 |
| 7 | ~200 pipes leaked per run; `FIONREAD` on AF_UNIX was 0 | unaccepted connections and self-referencing queued sockets never freed | `b4008e78` | same, §1, §3, §4 |
| 8 | glycin: `memfd_create` failed inside bwrap | memfds were created in the sandbox's `/tmp` | `87cf4856` (then `428a75ba`) | [GLYCIN_FD0_SO_PEERPIDFD](GLYCIN_FD0_SO_PEERPIDFD.md) §1 |
| 9 | zbus closed fd 0 under Firefox | `SO_PEERPIDFD` answered "fd 0" | `9194e310`, `8902cacd` | same, §2 |
| 10 | Fork server: "failed to fork" | `clone` without `CLONE_VM` ignored `child_stack` | `712f5e76` | [FIREFOX_FORKSERVER_CLONE_STACK](FIREFOX_FORKSERVER_CLONE_STACK.md) |
| 11 | Ran out of processes at ~240 threads | process table smaller than the thread slots | `9794bd28` | same, §2 |
| 12 | Slow memfd use (glycin, `wl_shm`) | ext2 `ftruncate` grow wrote zeros (455 ms per 1 MiB) | `af60d06c` | [MEMFD_FTRUNCATE_SPARSE](MEMFD_FTRUNCATE_SPARSE.md) |
| 13 | memfds and `/dev/shm` on disk | memfds moved to a RAM filesystem; `/dev/shm` on every kernel | `428a75ba` | same, Fix 2 |
| 14 | (diagnostic) `[PSTATS]` blamed `memfd_create` for 600 ms | amd64 stats used x86_64 numbers with the asm-generic names | `2cd9e8f6` | same, Fix 3 |
| 15 | (diagnostic) where scroll stalls go | `[FAULTSTAT]` worst fault per window and a service-time histogram | `3fb7ecb6` | [MEMFD_FTRUNCATE_SPARSE](MEMFD_FTRUNCATE_SPARSE.md) |
| 16 | glycin loaders outlived the kiosk | `prctl(PR_SET_PDEATHSIG)` was stored nowhere | `7efb47b6` | [PDEATHSIG_IGNORED](PDEATHSIG_IGNORED.md) |
| 17 | bubblewrap 0.13 opened no bind source (`ENOSYS`) | no `openat2` | `1c798b71` | [BWRAP_013_OPENAT2](BWRAP_013_OPENAT2.md) |
| 18 | bubblewrap 0.13 binds failed | no `mount_setattr` | `18428c70` | same, Fix 2 |
| 19 | (found on the way) `sendfile` was `ENOSYS` | no `sendfile` on either kernel | `4b15b4a2` | [SENDFILE_MISSING](SENDFILE_MISSING.md) |

Also on the branch, met while getting Firefox's Alpine install onto the yoga: ext2 directories Akuma edits stop
claiming an htree index (`3ad3e0e9`), and `mkdisk` counts BusyBox's hard links (`21bb64b5`).

## Measured on the yoga7

Scrolling, by a `requestAnimationFrame` page that scrolls the site 6000 px down and back
([MEMFD_FTRUNCATE_SPARSE](MEMFD_FTRUNCATE_SPARSE.md) § Firefox scrolling):

| page | first pass | later passes |
|---|---|---|
| akuma.sh | 31 fps, worst frame 2.0 s | 69-74 fps |
| live.akuma.sh | 48 fps, worst frame 1.8 s | 85-97 fps |

`[FAULTSTAT]` over a kiosk session (boot 54): 1.53 M faults, 92% serviced under 2 µs, about a hundred in 1-8 ms,
none over 8 ms; the last window's worst BKL wait was 27 µs.

## Still open

- **Stutter on fast transitions** (the user, 2026-12-08: the Rust self-hosting talk on akuma.sh) and the slow
  first pass over new content (FUTURE_WORK B2). Not syscall time; the next reading is `[FAULTSTAT]` during it.
- **The "talks" click freeze** (FUTURE_WORK B3): once, the screen and cursor froze while the kernel still
  answered; `[BKL] stuck` named a page fault as the holder. Not reproduced since.
- The rest is listed in each record's "Still open": `NO_XDEV`, nosuid/nodev not stored, memfs as one heap `Vec`,
  `unshare(CLONE_NEWPID)`, musl's ~8,192 `mremap` probes per process start.

## Background

[FIREFOX_MEMFD_SEALS](FIREFOX_MEMFD_SEALS.md), [FIREFOX_PIPE2_NONBLOCK](FIREFOX_PIPE2_NONBLOCK.md),
[FD_TABLE_SHOOTDOWN_DEADLOCK](FD_TABLE_SHOOTDOWN_DEADLOCK.md), [FIREFOX_KIOSK_PIPE_LEAKS](FIREFOX_KIOSK_PIPE_LEAKS.md),
[GLYCIN_FD0_SO_PEERPIDFD](GLYCIN_FD0_SO_PEERPIDFD.md), [FIREFOX_FORKSERVER_CLONE_STACK](FIREFOX_FORKSERVER_CLONE_STACK.md),
[MEMFD_FTRUNCATE_SPARSE](MEMFD_FTRUNCATE_SPARSE.md), [PDEATHSIG_IGNORED](PDEATHSIG_IGNORED.md),
[BWRAP_013_OPENAT2](BWRAP_013_OPENAT2.md), [SENDFILE_MISSING](SENDFILE_MISSING.md); the compositor:
[KIOSK_RS_WGPU_FRAMEBUFFER](KIOSK_RS_WGPU_FRAMEBUFFER.md); Chromium's counterpart: [CHROMIUM_ON_AKUMA](CHROMIUM_ON_AKUMA.md).
