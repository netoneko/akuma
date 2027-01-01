# Akuma bugfix audit — itemized list

Counting rule: one item per distinct, dated/named bug confirmed fixed/resolved/implemented.
Plans/proposals with no landed fix, duplicate mentions of the same fix, and narrative
table-of-contents sections are excluded (noted per-file where relevant). Subsystem tags
are assigned per *file* (the dominant subsystem of that investigation doc), not per bullet —
a handful of grab-bag docs (e.g. `AKUMA_SELF_HOSTING.md`, `KERNEL_SPLIT_BUGS.md`) mix bugs
from several subsystems under one write-up.

Taoxichuan's own fixes (the tokio kernel in `crates/akuma-tokio-kernel-amd64`, its rigs and its experiment) are in
[`TAOXICHUAN_BUG_FIX_LIST.md`](TAOXICHUAN_BUG_FIX_LIST.md). A fix found through Taoxichuan in code the other kernels
also run (glue, a shared crate) is counted here, once, and that list points at it.

## Statistics

- **Total distinct fixes counted:** 1923
- **Docs contributing at least one fix:** 598
- **Subsystem categories:** 15

| Subsystem | Fixes | % | Docs |
|---|---:|---:|---:|
| Syscall / ABI Compatibility Audits | 290 | 15.1% | 61 |
| Memory & Virtual Memory | 217 | 11.3% | 79 |
| Scheduler & Process Management | 170 | 8.8% | 61 |
| SMP & Locking | 147 | 7.6% | 65 |
| Networking | 147 | 7.6% | 52 |
| Userspace Apps & Libraries | 75 | 3.9% | 29 |
| Rump Kernel & Syscall Proxy | 26 | 1.4% | 6 |
| Toolchain & Self-Hosting | 100 | 5.2% | 16 |
| SSH | 65 | 3.4% | 25 |
| VFS & Filesystem | 163 | 8.5% | 56 |
| Boot & Drivers | 202 | 10.5% | 48 |
| Signals & Exceptions | 62 | 3.2% | 26 |
| Misc / Cross-cutting | 104 | 5.4% | 31 |
| Console & Terminal | 67 | 3.5% | 25 |
| Containers | 88 | 4.6% | 18 |
| **Total** | **1923** | **100.0%** | **598** |

**Largest single write-ups** (most distinct fixes documented in one file):

- 44 — `docs/archive/GOLANG_MISSING_SYSCALLS.md`
- 35 — `docs/archive/AKUMA_AMD64_CHROMIUM_KERNEL_WORK.md`
- 29 — `docs/archive/AKUMA_MULTIARCH_ATTEMPT_0.md` (split across ten categories)
- 21 — `docs/archive/AKUMA_FIRECRACKER_AMD64.md`
- 21 — `docs/archive/GO_FORK_EXEC_FIXES.md`
- 20 — `docs/archive/AKUMA_AMD64_SELFHOST_BUILD_SLOWNESS.md`
- 20 — `docs/archive/AKUMA_AMD64_ON_HP_500_502NJ.md`
- 20 — `docs/archive/GOLANG_IPC.md`
- 19 — `docs/archive/AKUMA_AMD64_ON_RYZEN_LAPTOP.md`
- 19 — `docs/archive/AKUMA_FIRECRACKER_KVM.md`
- 18 — `docs/archive/DASH_MISSING_SYSCALLS.md`
- 16 — `docs/archive/AKUMA_SELF_HOSTING.md`
- 15 — `docs/archive/SMP_SHARED.md`
- 15 — `docs/archive/AKUMA_AMD64_USB_XHCI.md`

---

## Syscall / ABI Compatibility Audits (290 fixes, 61 docs)

### docs/archive/ZERO_LENGTH_IO_EFAULT.md
- A zero-length `write`/`pwrite`/datagram `send`/`recv`/`getdents64`/`getcwd` with Rust's empty-slice pointer (address 1) answered `EFAULT` where Linux returns 0 (or the call's own errno): `validate_user_range` judged the pointer of a zero-length range; now a zero-length range is always valid.

### docs/archive/AKUMA_NAMED_PIPES.md
- `mkfifo` answered `Function not implemented`: Akuma had no `mknod`/`mknodat` at all; glue gained `sys_mknodat` (FIFO, regular file and socket nodes; device nodes `EPERM`) and opening a FIFO node, sessions built on the pipe code.

### docs/archive/PYTHON_PIP_XATTR_ENOSYS.md
- amd64 answered the xattr syscalls 188-199 with `ENOSYS`, which `shutil.copystat` does not tolerate, so `pip install` failed building markupsafe (`copytree` of `.egg-info`); they now answer `EOPNOTSUPP` like a filesystem without xattrs

### docs/archive/TOKIO_KERNEL_GATES_RERUN.md
- `read_user_cstr` prefaulted a page-aligned string start on aarch64 only (`9cc41207`); on the tokio kernels, whose ring-0 fault handler fills only zero pages, `open` of a lazily mapped `.rodata` path returned `EFAULT` and tokioprobe's DNS lookup failed with `Invalid flags`; the prefault runs on every architecture again (found through Taoxichuan)

### docs/archive/SECCOMP.md
- Codex could not install its seccomp filter. Native amd64 and AArch64 now install and enforce filters across exec, including on the signal return path.

### docs/archive/GOLANG_MISSING_SYSCALLS.md
(44 items with explicit `**Status:** Fixed/Implemented` markers — trusted directly per task instructions; includes items 1–14, the 15–18 batch (rt_sigreturn state restore, fork/vfork_complete race, user_va_limit), 19–21, 23–25, 27, 29–32, 37, 39–46, 49–52, 54–55, 57. Items 22/26/28/33 don't exist in the doc's numbering; 34/35/36 duplicate 30/31/32; 38/47/53/56 are explicitly not-fixed or tests-only and excluded.)

### docs/archive/DASH_MISSING_SYSCALLS.md
- §8: incorrect SPSR in forked/execve'd children (parent vs child expectations) — fixed by enforcing SPSR=0
- §9.1: child process context was all zeros
- §9.2: `get_saved_user_context` returned stale PC/SP
- §9.3: missing ProcessInfo write for forked children
- §9.4: `enter_user_mode` zeroed all registers
- §9.5: duplicate PID counters
- §9.6: `execve` did not activate the new address space
- §9.7: exit code contamination via shared ProcessChannel
- §9.8: forked child output invisible
- §9.9: `wait4(pid=-1)` not implemented
- §10.3: pipe reference counting broken across fork and dup
- §10.4: `stat` returned `st_ino=0` for every file
- §10.5: `unlinkat` ignored dirfd
- §10.5: `unlinkat` ignored `AT_REMOVEDIR`
- §11: no canonical-mode (ICANON) line editing in kernel TTY
- §12 Bug 1: raw mode not restored after meow exits (broken echo)
- §12 Bug 2: ICRNL not restored (commands silently swallowed)
- §12 Bug 3: dash's own terminal config overwritten by meow's

### docs/archive/GIT_MISSING_SYSCALLS.md
- Issue 1: no `/dev/null` device
- Issue 2: `mkdirat` returned wrong errno
- Issue 3: `chmod`/`stat` permissions not working
- Issue 4: `O_CREAT` did not create the file on disk
- Issue 5: `clone3` not implemented
- Issue 6: `O_CREAT` ignored the `mode` parameter
- Issue 7: fork didn't copy dynamic-linker pages
- Issue 8: fork didn't copy main binary code pages (dynamic binaries)
- Issue 9: `CLONE_THREAD` not implemented (pthread_create failed)
- Issue 10: `pread64` not implemented (index-pack failed)
- Issue 11: `CLONE_CHILD_CLEARTID` not implemented (pthread_join hung)
- Issue 12: `CLONE_THREAD` exit destroyed the shared FD table (git-clone exit 128)
- Issue 13: `CLONE_THREAD` registered as a `waitpid` child (git hung 110s)
- Issue 14: `futex_wake` missed private-futex waiters (pthread_join hung again)

### docs/archive/BUN_MISSING_SYSCALLS.md
- 20 previously-missing syscalls implemented for bun runtime support (epoll_create1/ctl/pwait, timerfd_create/settime/gettime + read, eventfd2, sched_setaffinity/getaffinity/yield/setparam/getparam, tkill, close_range, ftruncate, fchown, sysinfo, uname, clock_getres)
- Page-tracking corruption on preemption during `bun install`
- `madvise` calls mislabeled as `mremap` in syscall-name logging
- `epoll_event` struct alignment wrong on ARM64 (Bun Install Express crash)
- Bug 1: epoll never reported EPOLLIN for a listening TCP socket
- Bug 2: `accept4`/`accept` blocked instead of returning EAGAIN
- Bug 3: `accept4`/`accept` returned -1 (EPERM) instead of -EAGAIN
- Bug 4: EPOLLIN not reported after remote peer closes connection
- Bug 5: EPOLLHUP not emitted for fully-closed TCP sockets, causing epoll spin

### docs/archive/KNOWN_ISSUES.md
(Only unique items not already documented as the authoritative source elsewhere; items 8/9/12 are the same fixes as GOLANG_MISSING_SYSCALLS.md #23/#24/#27 and are not double-counted here.)
- #6: bun HTTPS fetch hang — `epoll_pwait` computed the absolute deadline instead of the per-iteration sleep
- #6: related — EPOLLET edge not reset after a drained `recvfrom`/`recvmsg`
- #7: `apk`/ppoll/select hang — same per-iteration-deadline bug in `sys_ppoll`/`sys_select`
- #10: devbox tap0 `poll()` always-ready — RX fiber busy-polled instead of blocking
- #10: `epoll_check_fd_readiness` had no match arm for `FileDescriptor::Tap`, defaulting to always-ready
- #10: `rump_server`'s idle loop self-rearmed a 1ms timer forever
- #11: BSP idle loops spun on bare `yield_now()` with no halt, pinning host CPU at ~100%
- #11: CPU-time accounting billed a thread's whole quantum residency even while WFI-halted

### docs/archive/CURL_MISSING_SYSCALLS.md
- `recvmsg` did not zero `msg_controllen`
- Non-blocking sockets not supported
- `eventfd2` (syscall 19) not implemented
- `read()`/`write()` on UDP sockets called TCP-only functions
- `sys_socket` returned wrong errno for IPv6
- `getsockopt` stub did not write to userspace
- `ppoll`/`pselect6` reported TCP sockets as always writable

### docs/archive/NODEJS_MISSING_SYSCALLS.md
- Unknown syscall 90 — `capget`
- Kernel heap OOM on file-backed mmap
- `sys_fcntl` missing fd validation — 46MB kernel heap leak

### docs/archive/SPLIT_SYSCALLS.md
- `sys_nanosleep` — fabricated rewrite broke the libakuma raw-value ABI and looped incorrectly
- `sys_pselect6`/`sys_ppoll` — rewritten with different fd-readiness logic instead of copied; reverted to match original

### docs/archive/APK_MISSING_SYSCALLS.md
- mmap region placement overlapped PIE code; `mmap_start` now computed dynamically 256MB after code end

### docs/archive/BUSYBOX_MISSING_SYSCALLS.md
- `wait4` ignored the `rusage` pointer, leaving it uninitialized instead of zero-filled

### docs/archive/XBPS_MISSING_SYSCALLS.md
- 16 previously-missing/broken syscalls implemented for XBPS: `uname`, `flock`, `umask`, UDP socket support, `sendmsg`/`recvmsg`, `getsockname`/`getpeername`, `setsockopt`/`getsockopt`, `utimensat`, `fdatasync`/`fsync`, `fchmod`, `madvise`, `readv`, mmap file-backed mappings, `openat` dirfd support + path canonicalization, `fchownat`, `unlinkat` proper error codes

### docs/archive/FUTEX_REQUEUE_LOST_WAKEUP.md
(5 confirmed Linux divergences, measured on real aarch64 Linux vs. Akuma via `userspace/forktest/c_stress/futexops.c`)
- A requeued futex waiter was never removed from its original wait queue, permanently double-registering it — the lost-wakeup generator behind `pthread_cond_broadcast`/`timedwait`; fixed by re-locating the waiter across its whole tgid's queues after every wake-return
- `FUTEX_WAIT_BITSET`/`FUTEX_WAKE_BITSET`'s bitset argument was ignored, letting a selective wake steal a wake owed to a non-matching waiter; fixed by storing/matching the bitset per queue entry
- An unreadable (but non-null) futex timeout pointer was silently treated as "no timeout" instead of `EFAULT`
- `FUTEX_WAKE_OP` never performed the atomic read-modify-write on `uaddr2`; fixed with full op decode + RMW
- `FUTEX_WAKE_OP`'s conditional second wake (on `uaddr2`) was never performed

### docs/archive/CLONE_TIDFLAGS_THREAD_LIST_LOCK.md
- `clone_thread` wrote the child's tid into `CLONE_CHILD_CLEARTID`'s pointer unconditionally regardless of clone flags — musl passes that flag pointing at `__thread_list_lock`, so every thread spawn stamped a live tid into musl's own mutex word, permanently wedging it; fixed by gating all three tid-flag writes on the actual `flags` word

### docs/archive/VIDEO_FFMPEG_FRAMEBUFFER.md
- `eventfd2` with unknown flag bits returned a descriptor (on eventfd id 0) instead of `EINVAL`: the glue's `eventfd_create` swallowed `akuma-syscalls-eventfd`'s refusal, so Chromium's mojo start-up probe `eventfd2(0, ~0)` succeeded and Chromium aborted with `Check failed: . : Invalid argument (22)` on the kiosk; fixed by propagating the crate's `EINVAL` before any fd is allocated

### docs/archive/UNAME_LINUX_COMPAT_RELEASE.md
- `uname -r` answered Akuma's own `0.0.x`, below every glibc's minimum Linux version, so every glibc program (johnvansickle's static ffmpeg 7.0.2: minimum 3.2.0) aborted at startup with `FATAL: kernel too old` on every kernel; fixed by the default-on `linux-compat` feature (`6.6.6-akuma-<version>`, one string from `akuma-build-identity`)

### docs/archive/UNAME_BUILD_IDENTITY.md
- `uname -v`'s profile was made up from feature flags: every main kernel said `release-smp-shared` (a feature removed 2026-11-11), a debug build said `release`, and the wasm kernel hard-coded `release-wasm64`; fixed by one host-tested `AKUMA_BUILD_ID` in `akuma-build-identity` (the commit, plus cargo's profile only on a non-release build) that every kernel reads
- Taoxichuan, Shanghai and Denver reported their own crate version (`0.1.0-<sha>-<name>`) as the release, with the commit twice; they now report the workspace release and build id like every kernel
- `denver/probe-faultname.sh`'s rig check was a whole-string `case` pattern (`0.1.0-*-denver`) against a `uname -a` line that starts with the system name, so it could never match; now `Akuma denver *`

### docs/archive/UNAME.md
- `sys_uname`'s `release`/`version` fields were hardcoded literals disconnected from the build (`release` drifted from `Cargo.toml`; `version` carried no commit/profile info); fixed via `env!("CARGO_PKG_VERSION")` and a `build.rs`-emitted git-SHA + build-profile string

### docs/archive/THREAD_SLEEP_MISSING_CLOCK_NANOSLEEP.md
- `std::thread::sleep()` panicked on every call, on every build — Akuma never implemented `clock_nanosleep` (Linux aarch64 syscall #115), which is what Rust's `std` actually calls for `sleep` on `target_os = "linux"` (not plain `nanosleep`); the resulting `ENOSYS` (38) tripped an `assert_eq!` inside `std` that only ever expected 0 or `EINTR` (4) back; fixed by implementing `sys_clock_nanosleep` with full relative/absolute (`TIMER_ABSTIME`) clock handling

### docs/archive/REDIS_END_TO_END.md

Same shape as the `*_MISSING_SYSCALLS` docs above — "make one Linux program work" — so it is tagged here per the per-file rule, though three of its ten fixes are Networking and two are VFS. `DEVBOX_ISSUES.md` Issues 14-16 describe the same fixes from the symptom side and are **not** counted again there.

- `connect(2)` handed every call straight to `smoltcp::tcp::Socket::connect`, which rejects any socket that is not `Closed` with `InvalidState` — reported as `ECONNREFUSED`, so the standard non-blocking idiom (`connect` → `EINPROGRESS` → poll → `connect` to collect the result, which is what hiredis and therefore `redis-cli` does) failed against a listener that was up and healthy; the socket's TCP state is now classified first (`connect_step`) — `Established` → success, `SynSent`/`SynReceived` → `EALREADY` for a non-blocking caller or a wait-for-completion that does not re-issue the SYN for a blocking one
- `bind(addr, 0)` on a **TCP** socket stored the literal port `0` (only the UDP arm allocated an ephemeral port), so the following `connect` handed smoltcp `local_port = 0` and got `Unaddressable` — every client that binds before connecting (`busybox nc`, anything setting a source address) failed with what was then reported as `ECONNREFUSED`
- every non-`Established` outcome of `connect` returned `ECONNREFUSED`, the 10-second timeout included, so "nothing is listening", "the connect never completed" and "the local address is unusable" were indistinguishable from userspace — which is what hid the two bugs above behind one symptom; now `ECONNREFUSED` / `ETIMEDOUT` / `EADDRNOTAVAIL` / `EISCONN` / `ENETDOWN` are distinct (`connect_outcome`), and splitting them located the port-0 bug in a single run
- `spawn_process_with_channel_ext` did not honour `#!` scripts (only `do_execve` did), so nothing on the SPAWN abi — herd's services and all of `box run` — could start a script, and every official OCI image's Entrypoint is one; `resolve_shebang_chain` now follows up to 4 hops **inside the namespace override**, because a container's `/bin/sh` exists only in its own mount table
- `exec_shebang` shadowed the interpreter-as-written in the `#!` line with its symlink-resolved target and used the resolved path as `argv[0]`; busybox is a multi-call binary that dispatches entirely on `argv[0]`, so `#!/bin/sh` ran `/bin/busybox` with `argv[0]="/bin/busybox"` and busybox never knew it was meant to be a shell. Both paths now share one parser and one argv rule so they cannot diverge again
- `DEFAULT_ENV`'s `PATH` was `/usr/bin:/bin`, and an OCI image's own `Env` is not propagated through the SPAWN abi (`SpawnOptions` has no env field), so a container's shell could not find the program the image installs under `/usr/local/bin` — every official Entrypoint died on `exec: <prog>: not found`; `DEFAULT_ENV` now carries the full Linux search order
- `getresuid` (148), `getresgid` (150) and `getgroups` (158) were undispatched, and util-linux's `setpriv` treats `ENOSYS` from them as fatal, killing `redis:alpine`'s entrypoint under its `set -e` (this closes the `getgroups` gap `MINIMAL_DEV_BUSYBOX_APPLETS.md` recorded as a "fix shape" rather than a fix)
- `capget` returned success for **any** `hdr.version`; Linux answers an unknown version by writing back the version it does support and returning `EINVAL`, and libcap-ng performs exactly that negotiation by calling `capget` with version 0 to learn the layout — so every later call used a layout the kernel never agreed to, surfacing as `setpriv: activate capabilities: No error information` (musl's `strerror(0)`, i.e. a failure that was not a syscall). Now negotiates properly and reports a full-root set, matching procfs
- `/proc/self/<anything>` did not resolve: the VFS hands procfs the literal path rather than chasing the `self` symlink, so `/proc/self/status` arrived as the string `self/status` and matched nothing, in box 0 and in containers alike, for every file that existed under `/proc/<pid>/`. This is the *actual* root cause behind `LONG_ROAD_TO_REDIS.md`'s "`/proc/self/` is empty" — which was worked around there by adding the missing files, so `/proc/self/smaps` would have failed even once written; fixed properly with `resolve_self`, which leaves the bare `self` symlink alone
- `/proc/<pid>/status` had no `CapInh`/`CapPrm`/`CapEff`/`CapBnd`/`CapAmb` lines, which is where **libcap-ng reads a process's capabilities from** (it does not call `capget`); it returns -1 without setting errno when it cannot. Added alongside `FDSize`/`Groups`, and the four near-identical per-state `format!` arms were merged into one so a future field cannot be added to three of them


### docs/archive/WRITEV_SHORT_WRITE_SPLICE.md
- `sys_writev` did not stop at a **short** write: after an iovec that wrote fewer bytes than it was given, it moved on to the next one, so the tail that never went out was replaced by the following iovec's bytes and the caller — told only a total — resumed from a point that did not correspond to what had actually been written. Short writes are the normal case here (`socket_send` returns whatever fit in smoltcp's 16 KB TX buffer, and it ends with a `poll()` that frees TX space so the *next* iovec usually succeeds), so every socket reply larger than the TX window came out spliced; `redis-cli` reported it as `Protocol error, got "\n" as reply type byte`, and an A/B on the same VM showed 4/16 KiB replies clean while 64 KiB, 256 KiB and 1 MiB corrupted — with the first wrong byte `0x0d` in all three, i.e. the `\r\n` of the next iovec. `sys_readv` had always had the mirror guard

### docs/archive/NCA_MISSING_SYSCALLS.md
- `flock(2)` (syscall 32) was a bare `=> 0` no-op stub — every call unconditionally reported success with zero actual locking, so `sh`'s `flock` applet never errored and a lock-contention probe never saw a second caller block on a first caller's held lock; fixed with real advisory locking (`src/syscall/flock.rs`) keyed by path string, blocking `LOCK_EX`/`LOCK_SH` via 10ms poll-retry, and auto-unlock-on-close wired into both `sys_close` and `SharedFdTable::close_all` — implemented and clean under `cargo check`/`build`/`clippy --release`, not yet re-verified against a booted kernel

### docs/archive/MISSING_NTP_SYSCALLS.md
- `clock_settime` (112), `adjtimex` (171) and `clock_adjtime` (266) were all unimplemented — Akuma could read the clock but never set it, so `date -s`, `rdate`, and `ntpd -q` all had no way to apply a correction; implemented in the new `crates/akuma-time` crate, with `adjtimex`/`clock_adjtime` applying `ADJ_OFFSET`/`ADJ_SETOFFSET` as an immediate step rather than a gradual PLL slew
- On a platform with no RTC (Firecracker exposes no PL031 on aarch64), the guest booted at epoch 0 with no way to correct it, so every outbound TLS connection failed certificate-validity checks ("certificate is not yet valid") even though the CA bundle, DNS, and TCP were all fine; fixed with a boot-time SNTP client (`crates/akuma-time::{boot, sntp}`, wired via `src/ntp_boot.rs`) that runs whenever `utc_time_us()` comes up unset, deriving the wall-clock offset from uptime-relative round-trip timestamps (since the client's own clock has no absolute epoch yet to plug into the classic four-timestamp NTP formula) and applying it via `set_utc_time_us` before IRQs are unmasked

### docs/archive/AKUMA_EXTRACT_SYSCALLS.md
- Converting `sys_sysinfo`'s hand-written `[u8; 112]` byte-offset writes into a `repr(C)` `Sysinfo` struct left its tail padding uninitialized (`#[derive(Default)]` does not zero padding), so the first version handed userspace 4 bytes of live kernel stack on every `sysinfo(2)` call — an info leak invisible to every gate tier because nothing reads those bytes; fixed with a named `_f: [u8; 4]` field plus `defaulted_sysinfo_has_no_uninitialised_bytes`, asserting all 112 bytes are zero
- The syscall epilogue re-used the prologue's process identity across the whole dispatch (Finding A of `IDENTITY_CACHE_SMP_REVIEW.md`, left open there), reachable when `kill_thread_group` retires a `CLONE_THREAD` sibling still inside a blocking syscall and a reclaim drain runs before the epilogue writes — a witness found at depth 2 by exhaustively enumerating `claim`/`retire`/`reclaim` interleavings rather than by a soak; fixed by having the epilogue re-resolve the identity cache after dispatch (`IdentitySource::Reresolve`) and skip its `Process` writes on a miss

### docs/archive/AKUMA_AMD64_4B_FOLD_BATCH4B.md
- `poll`/`select`'s finite timeout was a lap counter ("200 laps per millisecond, capped at two million") on a target whose lap cost is not fixed; the wait machine reads the real clock now
- `ppoll` with `nfds == 0` yielded once and returned 0, so musl's `pause()` — and with it `alarm()` + `pause()` — was a no-op that returned instantly
- the budget loop had no interrupt check, so a `poll(-1)` slept through its own `SIGALRM`
- a blocked `poll` was a `yield_now` spin consuming a full share of every scheduling round; it parks now
- the `Ppoll` arm folded its `timespec` to milliseconds, so a sub-millisecond timeout became 0 and returned immediately
- `poll`/`select` on a **listening** TCP socket could never report a pending connection: the probe resolved one smoltcp handle where a listener is a pool of `MAX_BACKLOG`, so an event-driven server that waits before `accept` waited forever
- dead and half-closed TCP reported neither `EPOLLHUP` nor `EPOLLRDHUP`
- `pselect6` (270) was `ENOSYS`
- glue's `sys_ppoll` allocated `vec![PollFd; nfds]` from an unbounded ring-3 `usize` — a `poll` with `nfds = 2^40` asks for 8 TiB and aborts in the infallible `Vec`; one cap (`fdset::nfds_ok`) for both kernels where there had been three answers
- the boot suite's `poll with too many fds is EINVAL` check passed `nfds = 999`, which the new cap makes legal — under `BypassValidationGuard` it then wrote 7 992 bytes of `revents` over an 8-byte stack array and took the return addresses with it (`#GP`, non-canonical `rip`)
- `ioctl` gained `FIONBIO` (the non-blocking flag `fcntl` tracked and `ioctl` could not set), `FIONREAD`, `FIOCLEX`/`FIONCLEX` and `FIOASYNC`, without which nginx's `ngx_spawn_process` refuses to fork

### docs/archive/AKUMA_AMD64_C1_DISPATCH_VOCABULARY.md
- x86_64 88 is `symlink`, and the dispatcher sent it to `sys_utimensat` (mislabelled `futimens`), which returns 0 — so `ln -s` reported success, created nothing, and had done for months

### docs/archive/AKUMA_AMD64_C1_STEP3_PREREQUISITES.md
- the amd64 panic handler printed a location and **discarded the message**, so every `Registered` panic arrived as a bare `lib.rs:208`
- `akuma-user-access`'s x86 `copy_from_user_safe` — the copy every glue-served syscall uses — was the only x86 user copy in the tree with no `stac`/`clac` brackets; the `#PF` inside `rep movsb` became `EFAULT` and the caller retried, so it presented as a hang
- `akuma_mmu::get_current_ttbr0` had no x86 arm and fell back to `0`, so `is_current_user_range_mapped` answered false for **every** pointer and every folded syscall returned `EFAULT`; the x86 arm is `CR3`, and its walk ANDs `U/S` **and `R/W`** down every level
- `exec_runtime::init()` was registered from `kmain` (PVH) and not `kmain_mb2`, so both VMM rigs were green and the bare-metal box died at the first folded syscall — both entries share `boot::install_shared_sinks` now
- `net::netpoll_spawn_selftest` bounded its wait with `uptime_us()` while `boot::self_tests` had already called `lapic::stop_timer()`, so on the OVMF/GRUB rig the boot hung instead of failing a check — *a timeout expressed in a clock the caller can stop is not a timeout*
- the same check's `yields >= 200_000` backstop fired at ~0.2 s on real hardware and pre-empted the 2 s budget it exists to protect; it is a stalled-clock detector now, failing a check of its own
- `getgroups` had no `akuma-syscalls-abi` row, so x86_64 115 decoded to nothing and `busybox id` printed `id: can't get groups` (asm-generic 158 is `getgroups`, x86_64 158 is `arch_prctl` — the two-number shape earning itself)
- glue's `getrandom` named `akuma_virtio::rng` outright, which no rig of this target has, so folding it would have answered `EIO` to every caller including `sshd`'s key exchange; the source is `akuma_primitives::rng` now, with `None` ("no source") and `Some(false)` ("the source failed") kept apart
- the local `getrandom` returned the byte count regardless of whether the fill succeeded, so a `RDRAND` that ran out of entropy handed ring 3 a buffer whose tail was kernel stack — and capped every call at one 256-byte chunk
- `prlimit64` was `=> 0`: success without writing `old_rlim`, so musl's `getrlimit` read the caller's own stack as its limits
- `ExecConfig::user_stack_size` was `sched::STACK_SIZE`, the 32 KiB per-thread **kernel** stack, so `ulimit -s` printed `32` the moment `RLIMIT_STACK` started reading it (512 KiB is the real figure)

### docs/archive/AKUMA_AMD64_C3_CLOCK.md
- `akuma-syscalls-time` — linked into this kernel and serving the family for the other one — read `akuma_timer::uptime_us`, i.e. CNTVCT, i.e. **`0` on x86 forever**, against a UTC offset nothing on this target ever wrote; both halves live in `akuma_primitives::clock` now, and folding without noticing would have made `nanosleep` an unkillable spin rather than a wrong number
- `clock_getres`, `clock_nanosleep` (the spelling `std::thread::sleep` emits), `clock_adjtime`, `setitimer`, `times` and `getrusage` were `ENOSYS` on this target: glue had implemented them all along and there was no `akuma-syscalls-abi` number to reach them by
- itimers never fired here — `ExecRuntime::check_itimers` was `|| {}`; `idt::timer_dispatch` drives glue's now, ungated by `from_user` because an `alarm` is set by a process that then blocks
- `wants_force_interrupt` took `proc.signal_actions.actions`, a plain `Spinlock` with no IRQ masking, so a tick landing on a core already inside `rt_sigaction` for the same process would spin forever on a lock that core owns; `try_lock` now
- **`pause(2)` did not exist**: x86_64 34 is x86-only, musl emits it raw here, so `alarm(n); pause();` — the oldest idiom in POSIX — had answered `ENOSYS` for this kernel's whole life
- **every delivered signal cost the next syscall a spurious `EINTR`** on *both* kernels: `interrupt_thread`'s flag is consumed by whoever reads it, and a *running* thread has no reader, so `getpid()` came back `-4` after a handler returned; consumed at the frame-install point in each kernel, after the `Ignore`/`Default` arms
- the shared `sys_nanosleep` had no argument validation, so `tv_sec = -1` reinterprets to ~584 000 years — an unbounded wait reachable from unprivileged ring 3 by one bad argument, where Linux returns `EINVAL`

### docs/archive/AMD64_SYSCALL_ABI_REGISTER_CLOBBER.md
- the amd64 syscall path clobbered **six** registers the Linux x86_64 ABI preserves: `syscall_entry` shuffled the argument registers into System V positions and `call`ed an `extern "C"` Rust handler, under which `rdi`/`rsi`/`rdx`/`r10`/`r8`/`r9` are caller-saved, so every one came back holding whatever the handler left in it — invisible for five stages, and visible the moment a program was compiled by a compiler instead of assembled by the kernel

### docs/archive/AKUMA_AMD64_EPOLL_EVENTFD_FOLD.md
- `struct epoll_event` is `__attribute__((packed))` **only on x86_64** (12 bytes, no pad before `data`) while `akuma-syscalls-linux`'s struct is the 16-byte aarch64 shape unconditionally, so `epoll_ctl`'s argument and `epoll_wait`'s output array were marshalled at the wrong stride on every call — `data.fd` came back `0` — fixed with a packed `EpollEventX86` used only at the two user-memory boundaries, every step in between left in the 16-byte shape on both architectures
- the same wrong stride sized the copy-out and its `validate_user_ptr` bound, so `ready_count * 16` bytes were written into a caller's real `maxevents * 12`-byte array once more than three-quarters of the requested slots were simultaneously ready (reasoned from the copy math, not reproduced — the bound only checks the destination is mapped, never that it matches the caller's allocation); `EPOLL_EVENT_SIZE` is arch-conditional now
- the whole epoll/eventfd family answered `ENOSYS` on amd64 although `akuma-syscalls-glue` implemented it — table rows and dispatch arms, plus the eventfd/epoll teardown hooks that were `not_wired!`
- `timerfd_create`/`settime`/`gettime` and `pidfd_open` were undispatched for the same reason, and `pidfd_close` was a `not_wired!` stub that panicked once a `FileDescriptor::PidFd` could exist; `pidfd_open`'s number is the **same on both architectures** (every syscall added since ~5.1 is), which a `syscall_table!` row cannot express — it asserts the two disagree — so those get a third dispatch category rather than a forced row
- `pidfd_send_signal` (424) had no implementation in glue at all; written over the same tracked-pid table and `deliver_signal` that `kill(2)` uses, with `flags != 0` rejected `EINVAL`
- the `sc-aio` and SysV message-queue families were undispatched; `io_setup`'s asm-generic number is **0**, the number `read` claims on x86_64, so a transposed hop there would have compiled to a working `read(2)` fed an `nr_events`/`ctx_idp` pair rather than to `ENOSYS`

### docs/archive/AKUMA_AMD64_AGENT_STAGING_AND_ACCOUNTING.md
- the TV console shell never read `/etc/akuma-dev.env` (only login shells read `/etc/profile`), so it had no Rust environment; `/etc/console.rc` now sources it, in the live box and in the `mkdisk.sh` template
- `userspace/nca/build.rs` hardcoded the aarch64 triple, linker/CC env, NEON feature and output path; it now derives them from `NCA_ARCH`/`CARGO_CFG_TARGET_ARCH`, uses cross tools only if found, and writes amd64 to `nca-x86_64`
- `fcntl(F_GETFL)` returned `O_RDONLY` for every file because it answered only `O_NONBLOCK`, so BFD's `bfd_fdopen` refused its own `mkstemp` fd (`ar: invalid operation`, which killed every `ring`/`aws-lc-sys` build script); `getfl_status` now returns access mode | `O_APPEND` | `O_NONBLOCK`
- `times`, `getrusage` and `wait4`'s `rusage` wrote literal zeros; the child's thread-group CPU time is now recorded in `ProcessChannel::cpu_time_us` before the channel is marked exited (the slot can be recycled before the parent reaps) and reported at all four reap sites
- `/proc/stat` billed idle as busy on amd64 because `idle_loop`'s `sti; hlt; cli` was charged to the thread; `credit_halted_time` now credits the halt back as aarch64's `idle_halt` does
- `uname -v` showed a day-old commit because `akuma-syscalls-glue/build.rs` tracked only `.git/HEAD` and a branch ref that was a loose file at that run; it also tracks `.git/logs/HEAD` and `.git/packed-refs`
- epoll's `scan_entry` decided and recorded in two steps, so a reader's re-arm could slip between them; pinned by a host test of the interleaving (not the cause of the tokio stall below)
- mio's waker `eventfd` is registered `EPOLLET` and never read, and the kernel raised an edge only on the first write, so a cross-thread wake of a tokio reactor parked in `epoll_pwait` was lost and a streaming body stalled with the receive window shut; every eventfd write now re-arms the `EPOLLIN` edge, and a read does too
- `fcntl(F_GETLK)` answered `F_WRLCK` for a byte nobody held, which SQLite's WAL shared-memory setup reads as `SQLITE_BUSY` and reports as `SQLITE_PROTOCOL`, so goose never started; it now answers `F_UNLCK`
- `exit_group` from a non-leader thread (Rust's `main` on a spawned thread, as goose runs it) set `GROUP_EXIT` and left only the calling thread, while the leader parked in an untimed `FUTEX_WAIT` was never told, so `goose --version` and `nca run` hung or exited 134; the code is recorded in `GROUP_EXIT_STATUS` and the leader is interrupted and leaves with it
- `socket(AF_UNIX, …)` answered `EAFNOSUPPORT` on amd64 (only `socketpair` was routed), disabling nca's IPC; `socket`/`bind`/`listen`/`accept`/`accept4`/`connect` now follow the descriptor into glue's `unixsock`
- `F_SETLK`/`F_SETLKW` succeeded unconditionally, so two goose processes wrote one SQLite WAL at once (`database disk image is malformed`); new `akuma-reclock` implements POSIX record locks released with the last close of any descriptor for the file or at exit, and amd64's `exec_runtime` `flock_release` was a deliberate no-op that left a dead holder's lock held forever
- `nca run` aborted its event task right after `run_turn` returned and discarded whatever was still queued, ending replies mid-sentence with exit 0; it drains before aborting

### docs/archive/AKUMA_AMD64_CHROMIUM_KERNEL_WORK.md
- amd64 sent every `sendmsg`/`recvmsg` to the AF_INET socket layer, so a unix fd got `ENOTSOCK` and plain unix `sendmsg` had never worked on the target; the two arms now go "AF_UNIX first" to glue like the rest
- `SCM_RIGHTS` did not exist (`sendmsg` ignored `msg_control`, `recvmsg` reported `msg_controllen = 0`), so Chromium's 628 passed descriptors per page load went nowhere; `akuma_net_unix::scm` parses and encodes the `cmsghdr`, glue's `IN_FLIGHT` table holds one fd reference per descriptor in transit, `recvmsg` installs them (`MSG_CTRUNC`, `MSG_CMSG_CLOEXEC`), channel teardown closes unread ones, and a `SOCK_STREAM` read stops after the first message carrying descriptors
- a shared-writable page of an unlinked file was never flushed when its writer exited (the path no longer named the inode), so another mapper refilled the page without the writer's bytes; the flush goes through the new `Filesystem::write_at_by_inode`
- `ftruncate`/`fallocate` on an unlinked fd answered `ENOENT` (they went by path), leaving Chromium's unlinked shared-memory file at 0 bytes so every write-back fell past EOF; they go by inode once the path no longer names it
- amd64 `setsockopt` on a unix fd answered `ENOTSOCK` (the same routing hole as `sendmsg`), so crashpad's `SO_PASSCRED` failed and the browser `CHECK`-crashed; it now routes to glue
- `execve` recorded the literal path as the image name, so a process started via `/proc/self/exe` could read `/proc/self/exe` back as itself; the name is resolved through symlinks before the swap
- `hpbox.deploy()` reported success when its `git reset` failed inside a status-hiding pipeline, so the box stayed 210 commits back and the patch was applied onto a stale tree; it refuses when the box did not land on the intended commit
- `execve` read the whole executable into one kernel-heap `Vec` (Chromium is 250 MB and re-execs itself, so two copies did not fit a 512 MiB heap); the loader streams the file through a 64 KiB window and the exec needs about 11 MB
- IDT vector 3's gate was DPL 0, so a ring-3 `int3` (every Chromium `CHECK`) raised `#GP` and arrived as `SIGSEGV`; the gate is DPL 3 and `#BP` is `SIGTRAP`/`SI_KERNEL`
- every regular-file `read`/`pread` was clamped to 64 KiB (`MAX_IO`), a short read Linux never gives before EOF, so the V8 snapshot's 776 KB `pread` came back 65 536; amd64 loops glue's read to the request, EOF or an error
- `CLOCK_REALTIME` read a constant 0 until SNTP set it, so musl's `mkdtemp` seeded the same name 100 times and the ProcessSingleton could not create its socket directory; the userspace readers count from the epoch at boot until the clock is set
- `prctl(PR_SET_NAME)` rewrote `/proc/<pid>/exe` (it rendered `ProcessImage::name`), so Chromium computed its install directory as `""` and could not find its crashpad handler, its V8 snapshot or itself; `/proc/<pid>/exe` reads a field of its own, set at spawn/`execve` and inherited on `fork`
- `/proc/<pid>/task` did not exist and directories reported `st_nlink` 2, so the zygote's thread-count `CHECK` (`fstatat(proc_fd, "self/task/")`, `st_nlink == 3`) failed; procfs serves `<tgid>/task` with nlink `2 + threads` and aliases `task/<tid>` onto `<tid>`
- `brk` had a row but no dispatch arm and fell into a silent `ENOSYS` (54 times in one run); it answers the current break, and the default arm now names a decoded number with no arm
- `mkdir` ignored its mode (every directory got 0755), so the ProcessSingleton's `CHECK` that its socket directory is exactly 0700 failed; `sys_mkdirat` applies `mode & ~umask & 01777` on both kernels
- `SO_PASSCRED` was accepted and produced no `SCM_CREDENTIALS`, so the browser's `RecvMsgWithPid` never learned a zygote child's pid; each unix record carries its sender's credentials, stream reads stop where the sender changes, and `recvmsg` writes `SCM_CREDENTIALS` before `SCM_RIGHTS`
- x86_64 `capget`/`capset` (125/126) had no row, so the zygote child's post-fork `capset` (inside a `CHECK`) was `ENOSYS` and every child died before its ping ("Did not receive ping from zygote child", then "GPU process isn't usable"); both rows reach glue's arms, and glue's `capget` answers an unknown version with a NULL `data` as Linux does (0, version written) instead of `EINVAL`
- amd64 `mmap`/`mprotect` refused `PROT_WRITE | PROT_EXEC` with `EINVAL` (a W^X rule Linux has not), `Prot::from_prot` dropped the execute bit beside `PROT_WRITE` on both kernels and the x86 encoder made even the RWX token non-executable, so V8's 512 MB code range could not be made RWX and every Chromium renderer died on a `CHECK`; all three grant it now, the ELF loader's segment rule stands
- the amd64 non-main thread table held 64 entries system-wide, so a Chromium session's 65th thread got `EAGAIN` from `clone` and the GPU process `CHECK`ed five times; it holds 448, sized to the 512-slot task budget
- x86_64 `fallocate` (285) had no row, so Chromium's 171 shared-memory sizing calls were `ENOSYS` (82 per headless run) and fell back to `ftruncate`; row `Fallocate` in `akuma-syscalls-abi` plus a dispatch arm into glue
- newer musl does `pwrite(2)` as `pwritev2(..., RWF_NOAPPEND)` and every nonzero `RWF_*` was refused (990 `EOPNOTSUPP` per run); `RWF_NOAPPEND` is accepted as a no-op
- `pwrite`/`write` to an unlinked file went by path while `pread` went by inode, so the bytes read back as nothing (Chromium 152 FontDataService text rendered blank); both write by inode now
- `open("/proc/self/fd/N")` of an unlinked file answered `ENOENT` because the fd symlink named a path that was gone; `openat` binds the new fd to the inode instead
- a read-only mapping of a file another process maps shared-writable saw the file's old bytes (`fill_file_pages` ignored the writer's unflushed page in the shared-writable table); it consults that table first
- `MAX_PIPES = 256` machine-wide starved the zygote on a heavy page (`pipe2` -> `ENFILE`, a `CHECK` in `zygote_linux.cc`, no renderers); raised to 2048
- `/proc/cpuinfo` did not exist on either kernel (`Failed to initialize cpuinfo`); shared glue renders it from a per-arch block source, amd64 fills it from CPUID
- `/proc/<pid>/oom_score_adj`, `oom_adj` and `oom_score` did not exist (`Failed to adjust OOM score of renderer`, `ENOENT`); served as constant `0` files with writes discarded (the log line itself turned out to name already-dead zygote children)
- `mprotect` skipped every page a `PROT_NONE` had made `user = false`, so a recommit never took and PartitionAlloc's pool pages stayed inaccessible (every renderer died at its third document load); an inaccessible leaf is skipped only for a `PROT_NONE` request
- `madvise(DONTNEED)` skipped present pages of a `PROT_NONE` region, leaving old bytes behind a recommit where the allocator expects zeros; a present page in a NONE region is zeroed like any other
- `crates/akuma-kernel-amd64/src/fd.rs::MAX_FDS` was 256 while `prlimit64` answers `RLIMIT_NOFILE` 1024, so Chromium's network service took 200+ `EMFILE` from `socket(2)` in 15 s of tumblr.com; the bound is 1024
- `CLOCK_MONOTONIC` subtracted the BSP's `TSC_START` from whichever core's `rdtsc` ran, and the metal's cores differ by ~1 s, so the network service's `TimeTicks` `CHECK(start <= end)` tripped ~4 s into every start; each AP's TSC offset is measured by a ping-pong at bring-up and subtracted
- `execve` cleared `Process::sigaltstack_*` but not the calling slot's per-thread altstack, so an exec'd helper's signal frames aimed at the parent image's VA (`sig 5 declined: frame write failed`); `install_image` clears the slot's altstack too
- timed futex waits overshot by a whole tick (an `hlt` ran before the deadline test on every pass, and a halted core waited for its next periodic tick); the pre-deadline halt is gone, `lapic::arm_deadline` programs a one-shot for the earliest waiter, and `ThreadWaker::wake` kicks a halted core with an IPI (futex 1 ms: 10.0 -> 1.013 ms)
- `MAP_FIXED_NOREPLACE` was treated as a hint on amd64 (it fell into the unhinted branch, even over text and stack); it maps exactly at `addr` or fails `EEXIST`
- glue's stdout `write` applied ONLCR whenever the session's stdin was still open, without asking whether the channel was a terminal, so an ssh exec session raced the client's stdin EOF and `\r` landed before some `\n` (2 MB over `ssh host cmd` corrupted 2 of 3 runs); only `is_terminal()` channels translate

### docs/archive/AKUMA_GENTOO.md
- boxes got no synthetic `/dev` (the `dev_node` arm was host-only and nothing could `mknod`), so `/dev/null` did not exist in any box; a box now gets a fresh instance of the standard set, `ptmx` and `pts` included
- `resolve_symlinks` canonicalized the whole path and followed only a *final* symlink, dropping every component after an interior one, so `/bin/sh` through `bin -> usr/bin` resolved to `/usr/bin` and a usr-merged Gentoo tree could not spawn anything; the walk is `akuma_vfs::resolve_symlink_chain` (12 host tests), wired into both kernels
- `run_init` read its path with `read_file`, which follows no symlink, so `init=/bin/sh` on a usr-merged root was "not on the disk"; it resolves symlinks first, like `execve`
- the rtw89 firmware loader looked up `/lib/firmware/...` with `metadata`/`read_at`, neither of which follows links, so with `/lib -> usr/lib` no firmware loaded and `/dev/wifi0` never registered; it resolves the path once and reads the resolved name
- `sethostname`/`setdomainname` were in neither syscall table, so OpenRC's `hostname` service got `ENOSYS` and `netmount` never started; rows in `akuma-syscalls-linux::nr` and `akuma-syscalls-abi`, a handler in `akuma-syscalls-glue::proc`, and `uname` overlays the two fields (`akuma_syscalls_linux::uts`)
- `getsockopt(IPPROTO_IP, IP_OPTIONS)` answered a 4-byte zero, which OpenSSH's `check_ip_options` reads as source routing and drops the connection; it reports length 0
- there was no `chroot(2)` in either kernel, so OpenSSH's privilege separation (`chroot("/var/empty")`) failed `ENOSYS`; a real per-process root (`Process::root`, applied in `resolve_mount` after the path is canonicalised against the chroot's own `/`, `akuma_vfs::under_root`)
- the wifi scan table (`MAX_BSS = 24`) was crowded out by hidden-SSID beacons before the sweep reached the home AP's channel, so some boots said "no known network in range" forever; `rtw89_sta::sweep` skips empty-SSID beacons
- the user stack was 128 pages mapped at exec and never grown, so a program using more (coreutils `wc -l` keeps a 256 KiB buffer on the stack) took a `#PF` with `cr2 == rsp` that nothing serviced; below the eager pages one demand-paged anonymous region now grows to 8 MiB (`ELF_STACK_MAX_PAGES`, `mm::lazy_stack_region`) and `RLIMIT_STACK` reports it
- `chown`/`chmod` on a live `/dev/pts/N` slave returned `ENOENT` because the handlers probed the real filesystem first, so OpenSSH's monitor `fatal()`ed at pty allocation and interactive login closed; `akuma_vfs_glue::is_pty_slave` makes them accept and ignore, like device nodes
- `/proc/self` was reported as a symlink but `read_symlink("self")` had no arm, so procps's `open("/proc/self", O_PATH | O_DIRECTORY)` was `ENOENT` and `ps` printed "mount -t proc"; it answers the caller's tgid, and the `strace_err` flag, parsed only on the PVH boot path, is now read on the GRUB path too

### docs/archive/AKUMA_GENTOO_PORTAGE_CRASH.md
- AVX was advertised by cpuid but never enabled (`CR4.OSXSAVE` and `XCR0` stayed off), and CPython 3.14's HACL* `_blake2` dispatches on cpuid without `xgetbv`, so it ran AVX2 and took `#UD`/`#GP` (`_blake2` SIGSEGV, `emerge` SIGILL); `smp::enable_xsave()` sets them on the BSP and every AP and the context switch uses `xsave64`/`xrstor64` on an 832-byte area
- opening `/dev/fd/N` (or `/dev/std*`, `/proc/self/fd/N`) on a pipe returned the link text `pipe:[id]` or `ENOENT`, which broke bash process substitution and emerge's "sane /dev" check; `openat_path` dups the pipe end with its refcount

### docs/archive/UNIX_PERMISSIONS.md
- `kill`/`tkill`/`tgkill` checked neither box nor uid, and amd64's `kill(-1)`/group form signalled every process on the machine from inside a box; `check_signal` (box reach always, uid while enforcing) is wired into both kernels
- x86_64 had no rows for `setreuid`/`setregid`/`setgroups`/`getresuid`/`getresgid`/`setfsuid`/`setfsgid`, so they were `ENOSYS` on amd64
- ownership was never stored: `fchown`/`fchownat` returned 0 and kept nothing, every create wrote uid/gid 0, `stat` reported no owner, x86_64 `chown`/`lchown` had no shims and its `fchown` shim passed the fd as a dirfd with a NULL path; `Metadata.{uid,gid}`, `Filesystem::chown` (ext2 including the high halves), real `fchown`/`fchownat`, new files owned by their creator
- `umask(2)` returned a constant `0o022` and could not be set, and `open(O_CREAT)` never applied the umask; both are real
- memfs reported a fixed `0755 root` for every directory, which would lock every non-root writer out of any tmpfs once enforcing; its root is `1777` as on Linux
- overlay copy-up of a directory (and of a file's parents) kept the upper's default `0755`, so a container's `/tmp` lost `1777` the moment anything wrote under it; copy-up carries mode and owner
- `akuma-tar` never applied directory modes and discarded uid/gid; it applies both and `lchown`s as root
- amd64 has its own `execve` path with no permission check and x86_64 `truncate` (76) was `ENOSYS`, both found by `permprobe` on the metal
- `box` ignored the image config's `User`, so every container ran as root; `boxlib::spec::resolve_user` (runc rules) and `box run -u`, with credentials installed before the child is published

### docs/archive/AMD64_UNSAFE_REDUCTION_TRAP_MSR.md
- `arch_prctl(ARCH_SET_FS | ARCH_SET_GS, addr)` wrote the MSR with whatever the program passed, and a non-canonical address raised `#GP` in ring 0, which halted the machine; it is `EPERM` now (as in Linux) via the canonical-checked `set_fs_base`/`set_user_gs_base`, and the context-switch restore skips a non-canonical stored value

### docs/archive/NETLINK_POLL_SPIN.md
- `FileDescriptor::NetlinkRoute` had no readiness arm and fell into `Unmodelled`, so Chromium's idle network-change netlink socket polled readable forever while `recv` returned `EAGAIN`, ~63 000 calls/s, one core on yoga7; `FdState::Netlink` is readable only while an acknowledgement is queued.

### docs/archive/EPOLL_ONESHOT_AND_NESTED_SPIN.md
- `EPOLLONESHOT` was masked off as a registration bit and never acted on, so Bun's one-shot writability poll on stdout/stderr (always writable here) returned the same event forever and `claude` spun (318 M syscalls in 72 s), starving its UI of keyboard input; `InterestList` disarms a one-shot entry once it reports, until `EPOLL_CTL_MOD` or a re-ADD
- `FileDescriptor::EpollFd` had no readiness arm and fell into `Unmodelled` (ready for whatever was asked), so an `epoll_wait` over an inner epoll returned at once forever and Claude Code spun at ~2 M syscalls/s; an inner epoll is `EPOLLIN`-ready only while its own list has something pending (`Entry::would_report`, which records no edge, depth-bounded at 4)

### docs/archive/DUP_LOST_O_NONBLOCK.md
- glue's `sys_dup` and `F_DUPFD`/`F_DUPFD_CLOEXEC` (and `akuma-fdtable`'s `dup`/`dup_min`) did not copy the old number's `O_NONBLOCK` bit to the new one, as `dup3` did, so tokio's signal driver drained a blocking `try_clone()` of its non-blocking socketpair and parked forever on the second read, stopping the whole runtime; every kernel on glue had it, Taoxichuan's signal delivery was the first to run the drain

### docs/archive/FORKED_DESCRIPTORS_DID_NOT_SHARE_AN_OFFSET.md
- `KernelFile`'s offset was a plain `usize` copied by value at `dup`, `fork` and fd passing, so every copy of a descriptor had its own cursor: `{ cmd1; cmd2; } > file` kept only the last command's bytes (each forked child wrote from the offset it was forked with) and two `head -c 3` on one redirected file read the same bytes; the offset is an `Arc<AtomicUsize>` behind `pos`/`set_pos`/`advance` now, so copies share it and a second `open` still gets its own (host fd-table tests, amd64 boot suite under QEMU 832 passed, AArch64 devbox grouped output and input checked; concurrent writers through copies of one descriptor still race on the offset, and a directory's `getdents` snapshot, a block device's position and `nonblock` are still per copy)

### docs/archive/TAOXICHUAN_B9_MADVISE_PIDFD_SIGSUSPEND.md
- glue's `pidfd_open` accepted `O_CLOEXEC` and made the fd close-on-exec only on request; Linux accepts only `PIDFD_NONBLOCK`, answers `EINVAL` for anything else and makes every pidfd close-on-exec (found by `pidfdprobe` on Linux 6.17 first; fixed for all three kernels)
- `rt_sigpending` (x86_64 127, asm-generic 136) was served by no kernel: no abi row, no glue arm; new `signal::sys_rt_sigpending` (Linux's `do_sigpending`) routed on all three

### docs/archive/PROC_SELF_FD_PATH_PREFIX.md
- `faccessat2` (439) was `ENOSYS` on amd64; the table gained the row and it routes to glue
- `close_range` (436) was `ENOSYS`, so Bun's fd sweep fell back to 9111 `fcntl` `EBADF` calls; now implemented, with the fb/tun/wifi fd releases run for closed fds

### docs/archive/OPENAT_NULL_AND_EMPTY_PATH.md
- `copy_from_user_str` refused page 0 only with validation on, so under the boot tests' bypass a NULL path read as `""`; page 0 is refused always
- `openat("")` opened the current directory on both kernels; it is `ENOENT`

### docs/archive/AKUMA_MULTIARCH_ATTEMPT_0.md
- AArch64's `AT_RANDOM` was sixteen zero bytes (no RNG hook registered), weakening musl's and glibc's stack protector and pointer guard
- The initial user SP was 8 bytes off when `argc + envc` was odd: the parity padding was pushed before the strings and discarded by the re-alignment
- An argv/envp larger than the eager stack hit `write_at`'s `assert!` and panicked the kernel; it is `E2BIG`
- AArch64 `execve` wrote back shared mappings before the load, so a failed `execve` lost its `MAP_SHARED` writable mappings
- AArch64 `comm` was the full path instead of the basename
- AArch64 ran a script with `$0` as the symlink-resolved path instead of the cwd-resolved one
- AArch64's close-on-exec sweep skipped releasing `flock`s and `/dev/dsp`

### docs/archive/HX_MMAP_EINTR_ALLOC_ABORT.md
- glue's prologue answered `EINTR` to `mmap`/`munmap`/`mprotect`/`mremap`/`madvise`/`brk` while a process-directed signal was between post and delivery; musl's `mmap` does not retry, so hx aborted in `malloc` ("memory allocation of N bytes failed") with 14 GiB free; the six are on `never_interrupted` now (`memintr` probe)

### docs/archive/CLOCK_GETTIME_EINTR_ON_SIGNAL.md
- The syscall prologue answered `EINTR` to every syscall while the thread's interrupt flag was set and the first syscall consumed it, so a `clock_gettime` (which Linux never fails with `EINTR`) landed in the window between a signal's post and its handler frame and panicked codex's TUI on a resize; `never_interrupted` now lists the calls that cannot block (`clock_gettime`, the id getters, `uname`, `sysinfo`, `getrandom`, `getrlimit`, ...) so they no longer consume the flag

### docs/archive/AKUMA_ECOSYSTEM_DEMO.md
- `getcpu` (x86_64 nr 309) was unserved on the main amd64 kernel, so HotSpot fell back to the unmapped legacy vsyscall page and the JVM died before `main` with `SIGSEGV at pc=0xffffffffff600800`; the kernel serves it, and the gate probe has a `getcpu` check

### docs/archive/CODEX_CODE_MODE_HOST_KEEPALIVE.md
- `sched_getparam`, `sched_getscheduler` and `sched_get_priority_max/min` were `ENOSYS` on amd64 (no x86_64 rows in `akuma-syscalls-abi`, no glue arms), so V8 logged `pthread_getschedparam failed: 38` per thread; they now answer as Linux does for a `SCHED_OTHER` task, `ESRCH` for an invisible one
- `getrandom(buf, 0)` returned `EFAULT` for the dangling pointer (address 1) Rust passes for an empty slice, because `sys_getrandom` validated `buf` before looking at `len`; Linux answers 0, so a zero-length request now returns 0 first (codex-code-mode-host's runtime process hit it)

### docs/archive/SENDFILE_MISSING.md
- `sendfile` did not exist on either kernel (no `nr`, no x86_64 row, no glue arm: `ENOSYS`); it now reads the regular `in_fd` through the `pread64` path and writes each chunk with `write(2)`'s own body (`fs::write_from`, a `WriteSrc` that is user memory or a kernel slice), so `out_fd` is anything `write` serves, with Linux's refusals.

### docs/archive/SENDMMSG_MISSING.md
- `sendmmsg` did not exist (x86_64 307 `ENOSYS`), so glibc's stub resolver, which sends A and AAAA in one call, failed every lookup with `EAI_AGAIN` (a static glibc MicroPython could not resolve); it is now `sendmsg` per `struct mmsghdr`, filling each `msg_len`.
- The first `sendmmsg` took Linux's 1024 entries under one BKL hold (it is not on the opt-out list); it now sends at most 64 per call and returns the short count.

### docs/archive/FIREFOX_MEMFD_SEALS.md
- `F_ADD_SEALS` stored nothing and `F_GET_SEALS` reported no seals (and a `/proc/self/fd/N` reopen built a new file that would have lost them), so every Firefox child refused the parent's shared memory (`Shared memory PlatformHandle is not safe to map`) and `MOZ_CRASH`ed; seals are now one set per inode with Linux's decisions (`akuma_syscalls_mem::seals`).
- `seccomp` refused `SECCOMP_FILTER_FLAG_TSYNC` with `EINVAL`, so Firefox fell back to signalling each thread to install its filter, the threads never answered, and the sandbox killed its children as unresponsive; `TSYNC` now makes the new filter every compatible thread's chain under one install lock.

### docs/archive/FIREFOX_PIPE2_NONBLOCK.md
- `pipe2` dropped `O_NONBLOCK`, so the last `read` of Firefox's shutdown drain blocked on an empty pipe and the parent waited for children that never got reaped.
- `shutdown(SHUT_RD)` on an AF_UNIX socket recorded the state but did not wake a thread parked in `recvmsg`, so Firefox's IO thread never returned and shutdown never finished; it now wakes every reader.

### docs/archive/GLYCIN_FD0_SO_PEERPIDFD.md
- `memfd_create` created its file in the calling sandbox's `/tmp`, so it failed inside bubblewrap without one (glycin's image loaders); it moved to the host's `/tmp` (later a RAM filesystem, `MEMFD_FTRUNCATE_SPARSE.md`).
- `getsockopt(SO_PEERPIDFD)` wrote 0 as the pidfd, so zbus took fd 0 as its peer's pidfd and closed stdin; AF_UNIX now answers with a real close-on-exec pidfd of the peer captured at connect.

### docs/archive/SOUND_YOGA7_ALSA_AND_PI_FUTEXES.md
- `/dev/dsp` was `ENODEV` on every amd64 kernel since sound became opt-in: the root's `sound` feature named `akuma-syscalls-glue/sound`, which on amd64 does not reach glue (a dependency of `akuma-kernel-amd64`), so the open arm was compiled out; `akuma-kernel-amd64`'s `sound` now forwards it
- PI futexes (`FUTEX_LOCK_PI`/`TRYLOCK_PI`/`UNLOCK_PI`) answered `ENOSYS`, which musl's `pthread_mutexattr_setprotocol(PTHREAD_PRIO_INHERIT)` returns as is, so libpulse's `pa_mutex_new` assertion aborted mpv and Chromium's audio service; implemented (no errno satisfies both glibc's and musl's probes), with an atomic user `cmpxchg` for the word
- `execve` of a large binary resolved its path once per 64 KiB read window (the eager loader's `ElfSource::Path`): Chromium's 299 MB binary took 108 s to exec against 10 s to `cat`, holding a non-preemptible amd64 core throughout; the loader now resolves the file once and reads by inode (18 s)

### docs/archive/SOUND_DSP_LOCK_HELD_ACROSS_YIELD.md
- amd64 HDA: `dsp_write` and `drain` yielded on a full ring with the `HDA` spinlock held; the next `/dev/dsp` control ioctl or close spun on it holding the BKL, which the parked writer needed to run again, so the whole machine stopped (a second Chromium starting while the first still had the device); every wait now drops the lock

### docs/archive/YOGA7_WIFI_MISSED_SCANS.md
- `wifi auto` waited for ever while the MT7925 station retried a network that had gone (`not-found` every 30 s, ~15 minutes on yoga7 boot 54) with another known network in range; it now switches after a 10 s grace to the best known network in the driver's scan
- the MT7925 station cleared its scan results after every failed join, so nothing above it could see what its scans had found; kept after `not-found`
- a scan that missed every known network at `wifi auto` startup (8 of 44 starts) cost a 10-60 s backoff; the last network joined is now tried first with no scan, and a lost link retries the lost access point directly before scanning

### docs/archive/SELECT_NFDS0_NO_SLEEP.md
- `select`/`pselect6` with `nfds == 0` returned 0 at once instead of sleeping out the timeout (`pselect6_timeout_us`'s early return), so Perl's `select(undef,undef,undef,t)` and other zero-descriptor sleeps did not sleep: a harness's "60 s" wait for `llama-server` lasted ~2 s and killed it mid-load; the wait loop now handles the empty set (sleep to the deadline, `EINTR` on a signal, block on a NULL timeout)

## Memory & Virtual Memory (217 fixes, 79 docs)

### docs/archive/FPCACHE_NEVER_SHRANK_AMD64.md
- The amd64 kernel registered a no-op for the file-page cache's pressure hook and its page fault skipped the pressure ladder, so a process was killed for lack of memory with 2.3 GiB of unmapped file pages cached
- `akuma_fpcache::shrink` allocated its victim lists on the heap when memory had run out, and scanned the whole table in one hold with interrupts masked

### docs/archive/CLAIMED_RAM_FORK_COW.md
- amd64 `fork` decided page ownership from the leaf's cache type, so `gpumem=`/`kvmmem=` RAM (write-back, held by its owner for the boot) was made copy-on-write: the parent's writes went to a private copy the GPU never saw, and a child that took the frame in place handed a gpumem page to the allocator at exit; fixed by `akuma_pmm::claims`, one registry the free/`cow_ref_inc` paths refuse (and log) and fork treats as device memory. Verified with `gpu forkcheck` on the yoga7.

### docs/archive/AMD64_EXIT_GROUP_MEMBERS_LEAK.md
- amd64 `run_process` is `-> !` and ended in `sched::finish()` with `group_members` (a `collect_pids` `Vec` reserved at `MAX_PROCESSES`) still live, so every process exit leaked 2 KiB of kernel heap until the 1 GiB heap ran out (~500 000 exits); the exit work moved into `exit_teardown`, whose locals drop before `finish`. Found by the `leak-instr` histogram and an amd64 `rbp` chain walk.

### docs/archive/AKUMA_FOUR_PAGE_TABLE_WALKS.md
- `map_user_page_inner` (the AArch64 demand-paging install) ignored `get_or_create_table_atomic`'s out-of-frames `0` and walked on into physical frame 0, reading and writing it as a page table. Fixed when the descent moved onto `akuma_pagetable::walk::descend`: a failed table allocation now stops the walk and reports "not installed", so the caller frees `pa`

### docs/archive/BUN_MEMORY_STUDY.md
- GIC/UART MMIO collision with the heap
- Heap exhaustion — hardcoded 64MB limit replaced with `compute_heap_lazy_size()`
- VirtIO MMIO collision as heap grew to reach `0x0A00_0000`
- 128GB mmap rejection blocking JSC's gigacage allocation
- Fork `stack_top` bug
- Eager ELF loading exhausted physical memory (needed lazy loading)
- Unaligned segment page placement
- Kernel data abort on lazy mmap pages / kernel identity mapping gap (opencode crash) — resolved by routing `phys_to_virt()` through TTBR1
- Safe user memory access principled fix — resolved the `bun install` hang from malformed DNS-response reads
- `sysinfo` hardcoded 256MB total RAM / wrong `mem_unit` byte offset
- Missing `statx`/`truncate` syscalls
- `EPOLLET` (edge-triggered epoll) not implemented
- JSC Gigacage SIGSEGV — `mprotect` on a sub-range clobbered the entire lazy region's flags
- `sys_io_setup` wrote a bogus small integer instead of a real mmap'd `aio_ring` VA (opencode hang)

### docs/archive/NODEJS_LIBUV_IMPLEMENTATION.md
- Bug 1: `mprotect` eager allocation exhausting physical memory
- Bug 2: demand paging mapped anonymous pages read-only
- Bug 3: exception handler ignored permission faults
- Bug 4: kernel-side pointer validation rejected lazy pages
- Bug 5: `sys_munmap` blindly unmapped eagerly-mapped pages
- Bug 6: exception handler had no fallback for eager mmap regions
- Bug 7: non-atomic page-table-entry creation (race condition)
- Bug 8: exception handler used the wrong process for CLONE_VM threads
- Bug 9: memory syscalls used the wrong process for CLONE_VM threads
- Bug 10: `sys_munmap` ignored length for eager regions (partial unmap destroyed the entire region)
- Bug 11: `ensure_user_pages_mapped` tracked frames on the wrong process for CLONE_VM
- Bug 12: `sys_munmap` removed safety-net PTE clearing
- Bug 13: `sys_mprotect` didn't update lazy-region flags

### docs/archive/FIX_MEMORY_MAPPING.md
- 1A: no OOM fallback in demand-paging readahead
- 1B: `fault_mutex` missing an RAII guard
- 1C: timer re-arm hardening gap
- 6: `MAP_POPULATE` flag not implemented
- 6: `MADV_WILLNEED` advice not implemented
- 8A: fork lazy-copy hang
- 8B: signal frame `uc_stack` bug
- 8C: IC flush + signal delivery interaction bug
- 10A: IC flush delivered SIGSEGV with wrong context
- 10B: IC flush replayed SVC with wrong register state, spurious `io_setup`
- 12: `io_submit` WILD-DA crash
- 13: CoW EL1 signal-delivery crash — kernel write to a CoW-RO altstack page bypassed the fault handler

### docs/archive/LOW_MEMORY_ENVIRONMENT.md
- OOM hardening — small PMM emergency reserve so the kernel survives and kills the process instead of panicking
- `tcc hello.c` OOM at 8MB — root cause A: dead ELF size-profile gates
- `tcc hello.c` OOM at 8MB — root cause B: kernel heap watermark was one-way (never reclaimed)
- Kernel-heap growth runaway during llama's concurrent graph-buffer mmap burst
- meow→ollama OOM at 7MB — lazy-ELF segment-boundary zeroing bug
- Interpreter loader exceeded `HEAP_SLURP_MAX`
- `kernel_profile_size` read the whole file instead of 256 bytes for shebang detection
- File-backed lazy `mmap` needed before process start (`MMAP_FILE_BACKED_LAZY`)
- Extreme thread-spawn crash (EC=0x25) — `memset` on a wrapped near-null stack base

### docs/archive/FAR_0x5_AND_HEAP_CORRUPTION_FIX.md
- Bug 1: FAR=0x5 kernel panic — `read_current_pid()` read garbage without checking TTBR0
- Bug 2: heap corruption during concurrent execution
- Bug 3: PMM spinlock without IRQ protection
- Bug 4: `talc_realloc` gap in IRQ protection
- Bug 5: PROCESS_TABLE lock without IRQ protection
- Bug 6: missing TLB flush in `activate()`
- Bug 7: missing TLB flush in `switch_context`
- Bug 8: incomplete TLB flush in activate/deactivate

### docs/archive/GO_BINARY_VA_SPACE.md
- forktest_parent OOM — VA space exhaustion root cause
- Follow-up: fork `code_start` SIGSEGV
- Follow-up: vfork signal-interrupted wait
- Follow-up EL1 crash Bug 1: `fork_process` missing THREAD_PID_MAP entry
- Follow-up EL1 crash Bug 2: `clone_thread` plain EL1 store to a CoW-RO page

### docs/archive/MEMORY_SYSCALL_STUB_FIXES.md
- Fix 1: signal delivery for synchronous faults
- Fix 2: `mremap` EFAULT for unmapped addresses
- Fix 3: `mremap` lazy-region handling
- Fix 4: `set_robust_list`
- Fix 5: `membarrier` command dispatch

### docs/archive/LLAMA_MMAP_OOM_KERNEL_ABORT.md
- Userspace `std::bad_alloc` under memory pressure
- Intermittent kernel hang under concurrent mmaps
- Kernel-heap growth runaway (real root cause of the OOM abort)

### docs/archive/FORK_EXEC_HEAP_LAZY_REGION_SIGSEGV.md
- `( cmd; more-cmds ) &` SIGSEGV — grandchild fork lost inherited mmap regions (double-pointer deref through a fixed global)
- Separate fork lazy-region propagation gap — `propagate_lazy_regions_to_child` missing

### docs/archive/GO_FORKTEST_DEBUG.md
- Pattern 3: PROT_NONE lazy region accessed without a prior `sysMap`
- Pattern 4: QEMU TCG `DC ZVA` EC=0x15 misrouting for `stp xzr, xzr` (Go 1.26 GreenTeaGC)

### docs/archive/PMM_DOUBLE_FREE_AND_EL1_CRASH.md
- Bug 1: `user_frames` refcount over-free (unmap/Drop ignored the refcount)
- Bug 2: ELF heap-slurp — `spawn.rs` read the whole binary into the 8MB heap, the real EC=0x22 cause

### docs/archive/ALLOCATOR_FIXES_AND_IMPROVEMENTS.md
- Virtual address space exhaustion under long-running workloads, addressed via kernel VA reclamation + hybrid allocator

### docs/archive/ALLOCATOR_REALLOC.md
- `realloc` calling `munmap` directly hung the kernel; worked around via a deferred free queue

### docs/archive/COW_OPTIMIZATIONS.md
- CoW fork correctness restored (fork was "just broken", not merely slow) before the perf work in this doc

### docs/archive/HEAP_CORRUPTION_ANALYSIS.md
- Userspace heap corruption — layout-sensitive bug in the allocator

### docs/archive/HEAP_CORRUPTION_INVESTIGATION.md
- EC=0x0E (illegal execution state) crashes

### docs/archive/IDENTITY_MAPPING_DEPENDENCIES.md
- Raw PA used instead of `phys_to_virt()`-translated VA across PMM/allocator/ELF-loader/MMU/VirtIO call sites (fixed 2026-03-13)

### docs/archive/KERNEL_OOM_ALLOCATION_FIX.md
- Kernel panic on large memory allocation failure

### docs/archive/NET_BOUNCE_OOM_KERNEL_ABORT.md
- Net syscalls' 64KB bounce buffer was an infallible allocation, aborting the whole kernel under pressure

### docs/archive/OOM_VIRTUAL_ADDRESS_SPACE_EXHAUSTION.md
- Memory failure — virtual address space exhaustion root cause

### docs/archive/USER_STACK_SIZE_INCREASE.md
- User stack size increased 64KB→128KB after a root-caused overflow

### docs/archive/EXECVE_STACK_LEAK_OOM_HANG.md
- Every successful `execve` leaked its whole syscall stack (ELF file buffer, `args`/`env`/`resolved_path`) because `enter_user_mode`'s `eret` never returns and no destructor runs — ~1MB/exec ratchet that hit the kernel-heap wall after a few hundred spawns; fixed by dropping the buffers explicitly before `eret`

### docs/archive/OOM_KILL_DEFERRED_RECLAIM_GAP.md
- No pressure-driven reclaim of RETIRED processes existed — a fault-killed process's whole address space sat parked until the 100ms `netpoll_maint` cadence, which pressure itself could starve (measured: PMM pinned at 15 free pages through 500 polls); fixed via `process::reclaim`'s `request_retired_reclaim()`/`drain_retired*()` wired into exit-path terminal parks, idle loops, and the page-alloc eviction ladder

### docs/archive/BOOT_SUITE_PMM_DEFERRED_RECLAIM.md
- `test_mmap_file_oom_survives` halted the whole boot suite at its PMM-conservation assert because the deferred process-teardown chain (thread-slot recycle → `unregister_process` → `reclaim_retired_processes`) was never driven by the test itself — not a leak, a suite-harness gap; fixed by having the test force the whole collector chain and converting the fatal assert to a non-fatal `[FAIL]` print

### docs/archive/FILE_PAGE_CACHE_MMAP_AMPLIFICATION.md
- File-backed `mmap` demand faults allocated a fresh PMM frame per process instead of sharing, so N concurrent processes mapping the same toolchain library (e.g. 4× `rustc` mapping a 295MB `librustc_driver.so`) held N physical copies filled by N separate ext2 read sweeps, driving memory pressure → eviction → re-read in a loop that made `-j4` self-host builds scale far worse than the job count justified; fixed by `src/file_page_cache.rs` deduplicating on `(inode, file_offset)`, reusing the existing CoW refcount for teardown

### docs/archive/TRIM_FAT_EMBARASSING_DUPLICATIONS.md
- `madvise(MADV_FREE)` did not return `EINVAL`, so allocators that probe for the hint and fall back to `MADV_DONTNEED` on `EINVAL` (jemalloc, mimalloc) instead saw success and used a hint this kernel does not implement, blocking redis's memtest; fixed by returning `EINVAL` (`MADV_DONTNEED`'s own divergence — zeroing the physical frame rather than dropping the mapping, corrupting a CoW/shared peer — is unchanged and tracked via the `dontneed_unaligned`/`dontneed_shared_frame` counters)
- `update_current_user_page_flags` (mmu page-table walk) never checked the `TABLE` bit at L1/L2, so a block descriptor's output address could be misread as a table base and walked as one; found while merging three duplicate page-table-walk implementations into one shared helper, fixed by adding the check `remap_current_user_page`'s copy always had
- three of the four boot-TTBR0 teardown test helpers cleared only the leaf L3 PTE and then freed the page-table frames anyway, leaving the boot L1 pointing at a freed L2 that could be recycled as a new address space's L1 and cause spurious translation faults in later tests; fixed via one `clear_boot_ttbr0_pte` helper (with an explicit `PtClear` depth argument, since one caller genuinely needs leaf-only clearing) used by all four

### docs/archive/COW_PILE_AUDIT.md
- Both EL1 CoW-break paths (`ensure_cow_page_writable`, `try_resolve_el1_cow_fault`) copied the source page's 4 KiB out of `old_pa` *before* taking the lock that the EL0 CoW path's own comment says is required for `old_pa` to stay valid, so a peer core's `munmap` or CoW break could free and quarantine-poison the frame while the copy was still reading it (F1); fixed by moving the copy inside `with_address_space` (`complete_cow_break`'s `TakingAsLock` arm)
- Even after that fix, both EL1 paths still translated the faulting VA and read the CoW refcount *outside* the lock, so `old_pa` could already be stale by the time the hold began (F1b); fixed by re-validating the translation and refcount inside the hold and declining the break — freeing the unused frame — on a mismatch (boot test `cow_break_declines_stale_old_pa`)
- `try_resolve_el1_cow_fault` resolved the CoW-break owner via `read_current_pid()` instead of `address_space_owner_pid_for_fault()` like its two sibling paths, so for a `CLONE_VM` worker thread it operated on the worker's own empty `user_frames` map and its own never-waited-on `as_lock` instead of the thread-group leader's — leaking two physical frames per kernel-side CoW break taken by any threaded process (F2); fixed by switching to the correct owner-resolution function
- `cow_fault_lock`/`cow_fault_unlock` were documented as the cross-PID serialization preventing double-free races in the CoW-break protocol, but they only incremented/decremented a counter nothing else in the tree ever read, so two cores breaking CoW on the same page both "acquired" it and proceeded — the actual correctness came entirely from the unrelated `released_last_va` gate (F3); deleted, with the real invariant documented on that gate instead
- Three of the four sites performing post-fault I-cache maintenance placed the completion barrier (`dsb ish`) *after* publishing the frame (to `file_page_cache` or the PTE) instead of before, so a peer core could fetch instructions from a newly-faulted-in page before the `ic ivau` invalidation had completed inner-shareable — the same defect class as the previously-fixed "x8 race" self-hosting corruption (F4); fixed by routing all six open-coded maintenance sequences through the existing `mmu::sync_icache_range` helper, which retires the barrier before every publication by construction
- A re-entrant `fault_slot_acquire` on the same page by the same thread returned the same `Acquired` variant as a fresh acquire, so an inner guard's release could silently drop the outer guard's hold (F6, established unreachable in this tree but latent); fixed by adding a distinct `FaultSlot::AlreadyHeld` variant that the guard's `Drop` skips releasing on

### docs/archive/USER_COPY_FOLD.md
- `mremap`'s payload move validated the source range and never the destination, so a lazy page in the freshly-created destination mapping faulted mid-copy, the byte loop broke out, and the move silently truncated — indistinguishable from success at the call site; fixed by prefaulting the destination through `copy_to_user`
- `is_current_user_range_mapped` tested leaf-PTE *presence*, not EL0-accessibility, so a mapped **kernel** RAM VA (identity-mapped EL1-only in every user address space) passed validation as a legitimate syscall buffer and the EL1 copy loop wrote through it — silent kernel corruption, reachable only because the user VA allocator happens to avoid the kernel VA range as a layout convention rather than a check; fixed by testing the leaf PTE's AP bits instead (`is_page_user_accessible_ptr`), which also correctly rejects `PROT_NONE` pages while still accepting read-only ones
- `BYPASS_VALIDATION` was a single kernel-wide flag rather than per-thread, so one thread's `store(false)` could close another, unrelated thread's validation-bypass window mid-syscall — surfaced by the AP-bit fix when a woken futex waiter's bypass-close cost the main thread its own window, `EFAULT`ing a legitimate wake and leaving a sibling waiter unwoken; fixed by making the flag per-thread (unchanged `store`/`load` call sites) plus a `BypassValidationGuard` so nested windows restore correctly
- `read_current_pid` dereferenced user VA `PROCESS_INFO_ADDR` gated only on "TTBR0 is not the boot address space", so a live-but-uninitialized address space (several boot-test fixtures construct exactly this via a bare `UserAddressSpace::new()`) had nothing mapped at that address and the read was a wild EL1 access that wedged the VM with no output; fixed by checking `is_current_user_range_mapped(PROCESS_INFO_ADDR, ...)` before the read

### docs/archive/FPCACHE_EVICTION_PREFERS_UNMAPPED.md
- `file_page_cache::insert`'s over-cap eviction took whatever entry sat at the rotating cursor regardless of whether anything still mapped it, so evicting a mapped entry freed nothing and cost the next mapper a full `read_at` — the same "more pressure → more eviction → more I/O" spiral the cache exists to prevent, and the self-host build's cache sat pinned at its cap on every measured arm; fixed by preferring an unmapped victim via a bounded scan (falling back to the cursor entry only if none is found), reusing `shrink`'s existing `cow_ref_get(pa) <= 1` test

### docs/archive/MADV_DONTNEED_SHARED_FRAME.md
- `sys_madvise`'s `MADV_DONTNEED` arm called `zero_mapped_page(va)`, which `memset`s the physical frame directly — correct only while the frame has one holder, but after `fork` the frame is CoW-shared, so the `memset` wrote straight through the peer process's live page (proven with a hand-built shared-frame probe: the peer lost its whole page, 0/4096 bytes survived); this was the mechanism behind the cargo-null-`Rc` self-host heap corruption, since jemalloc/mimalloc fall back to `MADV_DONTNEED` after Akuma's `MADV_FREE` returns `EINVAL`; fixed by breaking the CoW share (installing a fresh private zero frame) instead of zeroing in place whenever `cow_ref >= 2`

### docs/archive/PREFAULT_INODE_STUB_ZERO_PAGES.md
- `ExecRuntime::read_at_by_inode` had been registered as an always-failing `Err(-1)` stub since a March 2026 crate extraction (the real `vfs::read_at_by_inode` needed a `path` argument the hook signature lacked), and its only caller, `prefault_user_range`, silently dropped the error — so every syscall that prefaulted a read-only file-backed lazy page (rustc's rlibs/rmeta, linker inputs) installed a silently zero-filled page instead of the file's real content, 856 times per self-host build; fixed by giving the hook the `path` parameter and wiring it to the real `read_at_by_inode`

### docs/archive/MAPPED_PAGE_PREMATURE_FREE_FIX.md
- `file_page_cache::lookup_and_ref` copied the cache entry under the `PAGES` lock but took the mapper's `cow_ref_inc` only after dropping it, so a free path (`insert`-eviction, `invalidate_inode`, `shrink`) could see the refcount at 1, decrement to 0, and free-and-quarantine-poison the frame inside that window — the late `inc` then resurrected a fresh refcount on the now-poisoned frame, which is the dominant self-host build failure (the linker rejecting a just-written `.rlib` whose bytes decoded as PMM quarantine poison), reproducing on 6/10 clean builds; fixed by taking the `inc` inside the same `PAGES` hold
- `file_page_cache::insert` took the cache's own `cow_ref_inc` after the publish closure and unconditionally, leaking one frame on every lost insert race and leaving a window where a fully-unmapped cache entry still pointed at a frame nothing referenced; fixed by taking the `inc` inside the publish closure, only on an actual insert

### docs/archive/SELFHOST_ZERO_PAGE_HUNT.md
- `sys_munmap`'s whole-region arm freed the frame the region record named instead of the frame the live PTE actually held, so any operation that replaced a mapping without rewriting the region's frame list (a CoW break, `MADV_DONTNEED`'s share-break, a CoW write fault) left `munmap` freeing the wrong frame — a matched premature-free-and-leak pair, 11,255 stale-record hits in one build; fixed by trusting the PTE (`translate(va)`), falling back to the region record only when nothing is mapped
- `mmap(MAP_SHARED|MAP_ANONYMOUS)` behaved exactly like `MAP_PRIVATE` — `fork` CoW-copied the region instead of sharing it, so a child's writes were invisible to the parent; fixed via `process::share_rw_range`, the fork-time counterpart to the CoW-share path that hands the child the parent's PTEs verbatim with no RO demotion
- `LazySource::File` held no reference on the inode number it recorded at `mmap` time, so `open(O_TRUNC)` or `unlinkat` could truncate, free and reissue an inode a live mapping still named — a dependent mapper then read back zero pages, or another file's bytes entirely, which was the root cause of a long-running self-host-build ICE; fixed via `akuma_primitives::InodePin`, a `Clone`/`Drop`-based pin that defers ext2's truncate and bitmap-free until every mapping referencing the inode is gone

### docs/archive/EXTREME_SSHD_KERNEL_STACK_OVERFLOW.md
- The `extreme-size` profile's 64 KB user-thread kernel stack was ~10 KB too small for the userspace-sshd session path (measured 74 KB), so every ssh session ran off the end of its kernel stack and corrupted whatever frame sat below it — usually the session process's own L3 page table, unmapping part of its heap and producing a SIGSEGV with no relationship to the real cause; fixed by raising `USER_THREAD_STACK_SIZE` to 128 KB on `extreme`
- `ENABLE_STACK_CANARIES` painted a canary at every stack base and `check_all_stack_canaries()` existed to check them, but nothing anywhere called it, so a stack overrun that corrupted a page table left no diagnostic trail; fixed by checking the canary at thread teardown and from a periodic idle-maintenance pass for still-live threads, printing `[STACK-OVERFLOW] tid=N ran off its NKB kernel stack`

### docs/archive/AKUMA_SCHEDULING_EXTRACTION.md
- The file-page cache cap was a fixed `RAM/8` with no headroom, so a single mmap'd file larger than the cap (a 532 MB llama.cpp model against a 512 MB cap at `MEMORY=4096`) evicted its own still-mapped hot pages every pass, costing the next mapper of the same file a `read_at` off ext2; fixed with an elastic cap (`FPCACHE_INFLATE_PCT`, default +20%, granted when free RAM clears a 2x headroom threshold and withdrawn only below 1x, hysteresis-gated so a workload parked on the line can't flap the cap) — real for any workload with more than one mapper of the same oversized file (concurrent `rustc`s on one `.so`, boxes sharing a rootfs), though it did not move the single-mapper llama.cpp throughput it was raised to fix

### docs/archive/FPCACHE_MOUNT_IDENTITY.md
(Fixes finding F-1 of `EXT2_WRITEBACK_DESIGN.md` plus the keying half of D-9. D-9's capacity half is still open, and the doc's "a defect found and left alone" is by its own title not fixed here.)
- The file page cache was keyed without any notion of *which* filesystem a page came from, so the same inode number on two different mounts shared one cache entry — a box and the host, or two mounts of different images, could read each other's file data; fixed by assigning each mount an identity at mount time and folding it into the key, with invalidation deliberately left identity-free

### docs/archive/GRANT_RECORDS_VS_DENY_RECORDS.md
- `mprotect(PROT_READ)`/`mprotect(PROT_NONE)` was not enforced across `fork` — the write-fault handler's CoW-break arm fired on `cow_ref > 0` alone and handed the writer a private writable copy regardless of protection; fixed by gating the CoW break on the region's recorded protection
- `MmapRegion::owned()` defaulted `flags` to `NONE`, documented as "protection unrecorded", with no way to distinguish that from an explicit `PROT_NONE` once `flags` gained a denying reader — every region built without explicit flags was silently denied a write; fixed by `MmapRegion::prot_recorded`/`recorded_prot()`
- `update_eager_region_flags` recorded a sub-range `mprotect` against the *whole* region, so `mprotect(PROT_NONE)` on one page also marked its neighbours' pages as denied; `mprotect` now splits eager regions (`akuma_mmap::mprotect_eager_regions_in_range`) so each piece's flags describe only that piece
- `sys_mremap` turned an unknown source protection into an explicit `PROT_NONE` via `old_flags.unwrap_or(NONE)`, denying every `mremap` of a lazy or sub-range source — hit on every allocator `realloc`; fixed to fall back to `MmapRegion::owned()` (unrecorded) instead
- `fork`'s region copy carried only the `flags` value and dropped whether it had ever been recorded, so a child of an unrecorded parent stated an explicit `NONE` and was denied writes its parent would have granted; fixed by carrying `prot_recorded` through the copy too

### docs/archive/AKUMA_EXTRACT_MMAP.md
- `madvise(addr, len, MADV_DONTNEED)`'s zero-range rounding guarded the first addition (`saturating_add`) but not the page-alignment rounding after it, so a `len` near `usize::MAX` wrapped `end` to 0 and produced a ~4.5e15 page count — an unbounded kernel loop inside an `MmBklGuard` window, reachable from unprivileged userspace since `len` was passed straight from a user register with no validation; fixed by validating the range against the user VA limit at the syscall boundary (`madvise::range_fits_user_va`) before any page-count arithmetic, plus saturating arithmetic as a second line of defense
- `MAP_FIXED`'s kernel-VA overlap guard (`fixed_overlaps_kernel_va`) computed `pages * 4096` with no overflow protection, so a mapping length near `usize::MAX` wrapped the computed `map_end` back down to `addr` and the guard answered "no overlap" for a mapping spanning the kernel's own identity map; presented as a hang rather than a compromise, since `sys_mmap` then looped `for i in 0..pages { aspace.unmap_page(va) }` before it could corrupt anything; fixed by validating `len` at the syscall boundary (`mmap::len_too_large`) plus saturating arithmetic

### docs/archive/BUSYBOX_HASH_MISCOMPUTE.md
- `sync_el1_handler` (`src/exceptions.rs`) saved only x0-x3/x29/x30, but the EL1 paths that *resolve* a fault (`try_resolve_el1_cow_fault`, `try_resolve_el1_user_copy_lazy_fault`) `eret` back to re-execute the faulting instruction, so a page fault mid-copy replayed the widened multi-register `stp` store with x4-x18 holding leftover handler state instead of the copy's own live data — busybox `md5sum`/`sha*sum` returned a wrong, non-deterministic digest for an unmodified file roughly 40-50% of the time, for any file over one page; fixed by making the vector transparent to x4-x18, guarded by `test_el1_sync_exception_preserves_gprs`


### docs/archive/SELFHOST_KERNEL_HEAP_LEAK.md
- `drain_pending_ttbr_frees` `swap_remove`d `PendingAsFree` entries into a local `Vec` and only then freed them, on a deferred-reclaim path documented as running on an already-terminated thread that can be permanently preempted mid-sweep — so the carried entries were orphaned: gone from the global list, still holding whole `UserAddressSpace::user_frames` maps, unreachable. The kernel heap climbed 13 MB -> 760 MB across repeated in-guest clean builds and OOM-killed `rustc`. Fixed by a terminal gate on `drain_retired` plus `CACHE_CHUNK_BYTES` 1 MB -> 64 KB: abandoned drains 77 -> 0, orphaned entries 1 466 360 -> 0, and `heap_mb` flat within 7 MB across eight consecutive builds

### docs/archive/AKUMA_AMD64_B3_ADDRESS_SPACE.md
- `akuma-mmu`'s glob re-export plus a `cfg`-gated x86 `Prot` struct made `akuma_mmu::Prot` a **different type per architecture** — a shared caller's `Prot::from_prot` would have produced a page-table encoding on one and a region record on the other; `Prot` (what a region records) and `PteProt` (what the hardware is told) are named apart now
- `map_page` — the walk that allocates the first three tables of **every** address space — used the untracked walker, so those frames were reachable only from the page table that referenced them and were lost permanently when the space was torn down

### docs/archive/AKUMA_AMD64_COW.md
- three teardown sites freed frames raw — `loader::free_all_frames`, `mm::release_anon_frames` and `mm::sys_munmap` — which is a use-after-free on a page the surviving process is still reading the moment CoW sharing exists; all three go through `cow_ref_dec` now, and that is what took the box from "wedged after four commands" to working
- `sched::finish()` set `State::Finished` and nothing ever set `Unused` again, so `MAX_TASKS = 512` was a ceiling on **total processes for the life of the boot**: `fork` failed at ~500 cumulative forks with 1.5 GB free, reporting `can't fork: Out of memory` and naming the one resource that was not exhausted

### docs/archive/AKUMA_AMD64_DYNAMIC_LINKING.md
- `loader::FrameSet` was a fixed 2048-entry array, one entry per mapped user page, so a modest fork storm exhausted it and `fork` answered `ENOMEM` — `sh: can't fork: Out of memory` on an idle 2 GiB machine
- the same set could not count references: every entry was freed exactly once at teardown, which is correct only while no two mappings share a frame; `akuma_user_space::FrameLedger` (host-tested, two-counts rule) replaced it, which is CoW's prerequisite rather than its consequence
- `fork_from`'s mapping-failure path called `free_page` on a frame the set had already recorded, so the bail-out freed it a second time
- `STACK_WORDS_MAX` budgeted 12 auxv words while the new code wrote 14 — an index-out-of-bounds panic in the kernel for a program with a full argv; both derive from one `AUXV_WORDS` constant with an assertion now

### docs/archive/AKUMA_AMD64_MMAP_REGIONS.md
- `crates/akuma-kernel-amd64/src/mm.rs` was an eager bump allocator with no region table, and every limit that came with it was a wall `rustc` hits — `MAX_MAPPING`, "never lazy", the global `NEXT_VA` bump and the `MAP_FIXED`/`mprotect` refusals are all gone now that `akuma-mmap` holds the regions and the `#PF` handler demand-pages out of them
- a `fork` child leaked **every page it `mmap`ed after forking**: those frames were in neither the ledger nor the bump-window walk, and a shell is exactly that shape (fork, then let musl's allocator `mmap` an arena)
- `sys_munmap` called `cow_ref_dec` + `free_page` on any frame it unmapped, including one the ledger still held, which `Process::free` then released a second time
- `MAP_SHARED | MAP_ANONYMOUS` was recorded on the region and ignored by `fork`, so a shared anonymous mapping was CoW-copied and the child's writes were invisible to the parent
- three guest properties broke the memory harness silently: `2>&1` is `Bad file descriptor` in this guest's shell (so all ten probes failed before they started), busybox here has no `base64` applet and the shell's redirect leaves a **zero-byte** file when it is missing, and there was no `/dev`, so `dd if=/dev/zero` produced nothing and both file probes failed in a way that reads like an mmap defect
- the trial reporter let `EXPECTED_FAIL` excuse a probe that had **not run**, printing six reassuring `known` lines for a boot that executed nothing; `NOT REACHED` beats the excuse now

### docs/archive/AKUMA_AMD64_MEMORY_GAPS.md
- `dynspawn`'s `=== DYNSPAWN DONE — 0 divergence(s) ===` marker is also true when **nothing ran**: with the spawnee absent, all 800 `posix_spawn`s failed and nothing could diverge, under a green marker; the marker is a count of children reaching `main` now, and `dynchild` is staged (dynamically linked, which is the point of it)
- two probes on `disk.img` were **stale binaries** — `cowstale`, already in the gate, and `smapsdirty`, whose DIVERGE classification the staged build predated — so the gate had been scoring an old build
- `pattern2_parent` was built inside `build.sh`'s `WITH_FORKTEST` block despite being pure C, so it had never reached `disk.img` at all

### docs/archive/AKUMA_AMD64_MEMORY_CLOSEOUT.md
- `pread64` (x86_64 17) was not dispatched at all; implemented as the one arm that does **not** move `file.position`, with seven boot checks for what a guest cannot reach
- `madvise` was `ENOSYS`; implemented through the host-tested `akuma_syscalls_mem::madvise::action`, with a real `MADV_DONTNEED` whose per-page rule reads the **CoW share count** (zeroing a frame another address space can see is the null-`Rc` corruption of `CARGO_HEAP_NULL_RC.md`) and which touches only pages inside a recorded region
- `access(2)` went straight to the disk and never consulted the `/proc` synthesis, so it answered `ENOENT` for files `open` and `stat` both served; `proc_consistency_check` now asserts all three agree in both directions
- `/proc/<pid>/maps` and `statm` were absent; both are rendered from the same walk of **two** sources, because the region list alone reports an empty `maps` for an ordinary program (the ELF image and initial stack are placed by the loader and are deliberately not regions) — and an empty `maps` is worse than an absent one
- `mremap` was not implemented; this target re-points each present page at the new VA instead of copying through a bounce buffer, so the truncation and `unwrap_or(NONE)` bugs the AArch64 copy path has cost the tree are structurally impossible here
- file-backed `MAP_PRIVATE` `mmap` was refused outright; it is served now, with three guards keeping the zero-filled-file failure unreachable — the last of them being that the frame is zeroed *before* the fill, never instead of it

### docs/archive/AKUMA_AMD64_PHYSMAP_ABOVE_4GIB.md
- `PHYSMAP_LIMIT` was 4 GiB, so `mem::init` silently `continue`d past every region above it — 13 046 MiB of a 16 GiB machine, with nothing printed; it is 64 GiB now, with the page-directory count passed into `boot.s` as the same constant rather than written down twice
- `mem::init` picked **one** region for both the heap and the PMM, so raising the limit alone would merely have flipped which region was dropped; `init_reserving` chooses two and every region is accounted for in the log
- `boot.s` built each physmap PDE's address in `%eax`, which **wraps** at entry 2048, so the physmap past 4 GiB was a second alias of the low 4 GiB — self-consistent to every walk the kernel performs and disagreed with only by the CPU's own page walker (`#PF` on a virtual address `translate` reported as correctly mapped); `adcl $0, %edx` is the fix, with a live-table boot check that fails at `-m 2048`
- `ApBootTables::build` allocated the secondaries' PML4 from the PMM, and the AP trampoline loads `CR3` as a **32-bit** register, so once the PMM sat above 4 GiB a root at `0x1_2000_0000` was loaded as `0x2000_0000` and the core triple-faulted with no output
- `akuma-multiboot2`'s `usable_coalesced` filled its 16-slot array from the **raw** map and merged afterwards, dropping overflow in arrival order — and on a PC the last entry is the high-memory region holding most of the RAM

### docs/archive/AKUMA_AMD64_SPARSE_ARENA.md
- `akuma-pmm` managed one contiguous `base..base+size`, and a PC has two RAM regions with the MMIO hole between them, so half of every amd64 machine was unmanaged: 2554 MiB of a 6 GiB Firecracker guest, 13 GiB of the trashcan's 16 — and the loss was **non-monotonic** in the configured size, a 4 GiB guest seeing less than a 6 GiB one. One bitmap spans the gap now (`init_sparse`/`add_ram`), with the `contains` check short-circuiting for AArch64's plain arena
- the boot's memory accounting block had grown a way to lose memory silently — a region size tagged with a fate (`3071 MiB heap`) said nothing about the 2554 MiB of that region that went nowhere; `usable` and `managed` are printed side by side now, so an unmanaged region is a difference between two numbers on one line
- the sub-1 MiB region (IVT, BIOS data area, EBDA) was taken as ordinary RAM, which also meant frame 0 — whose address reads as a null pointer everywhere it is passed — could be handed out

### docs/archive/AKUMA_AMD64_STEP5A_ONE_WALKER.md
- the x86 `UserAddressSpace` had no `Drop`, so every boot leaked 12 KiB of page-table frames and the suite said so in a note; `drop_returns_frames_test` pins it as a PMM free-count round trip with the frame count as an equality, not a lower bound

### docs/archive/AKUMA_AMD64_STEP6_ONE_LOADER.md
- `akuma_elf::interp` compared `e_machine` to a literal `EM_AARCH64` where `load.rs` had had a `cfg`-selected `EM_NATIVE` for weeks, so it would have refused **every** dynamically-linked binary on this target — after loading the program successfully, with an error naming the interpreter rather than the mismatch
- amd64 never registered `akuma-elf`'s four VFS callbacks (it calls `runtime::register`, not `akuma_exec::init`), so the first dynamic binary would have panicked on a `require()`
- the x86 walk had **no upper-half guard** — the check lived in one caller in `loader.rs` — and `UserAddressSpace::new` aliases the kernel's PML4 slots 256/257/511 into every user root while `x86_next_table` widens every entry it descends through to `P|RW|US`: so one `map_page` at an upper-half VA made a live kernel table user-accessible in **every** address space and installed a leaf in it, with no fault and no message. The guard is inside the single funnel now, and its boot check probes both an aliased slot (256, allocates nothing) and an absent one (300, allocates three frames) because they fail differently

### docs/archive/AKUMA_USER_ACCESS_X86_FIXUP.md
- a non-canonical user pointer is `#GP`, not `#PF` — the CPU rejects it before translation — and `#GP` was fatal on this target; `USER_VA_LIMIT` is the canonical half on x86_64 now and vector 13 goes through the same fixup stub as 14
- 31 raw `read_volatile`/`write_volatile` dereferences of user pointers across `usermode.rs`, `fd.rs` and `sock.rs` went through no validation or fault recovery at all; they all go through `crates/akuma-kernel-amd64/src/uaccess.rs` now, whose `read_cstr` reads to the end of the current page at a time so a string ending just before an unmapped page is not failed by a speculative over-read

### docs/archive/POST_EXIT_PMM_RECLAIM.md
- the 2026-09-03 "terminated thread must not drain" gate turned **all three** exit-path reclaim sites into no-ops by construction — each calls `drain_retired` immediately after marking its own thread terminated — so `retired_reclaim_ab` had been a standing failure on `main`, measuring `0p` on both arms with a slot stuck `RETIRED`; the gate's hazard is real, so the fix pins the reaper (preemption disabled + a reaper pin) instead of skipping the sweep

### docs/archive/AKUMA_AMD64_SWITCH_FREED_CR3_UAF.md
- `[SWITCH FREED-CR3]`, the page-table use-after-free that killed the bare-metal box: amd64 never registered `akuma_mmu::SchedHooks`, and that cell **degrades to `None` when unregistered**, so the address-space free gate's saved-context arm silently answered "nobody" on both the free and drain paths — a thread parked off-CPU with a dead process's root in its `space_root` could not stop that L0 going back to the PMM, and the next switch-in installed a reissued frame as CR3 (`kill -9` on a process blocked in a syscall is the reproducing shape)
- registering those hooks then parked 413 pages: the saved-root probe's own doc comment claimed a TERMINATED slot's root is always overwritten by `finish()`, which is true only of the normal exit path, and this target claims TERMINATED slots directly (no recycler) — fixed with a carve-out proved from the picker and the claim path rather than assumed, a slot that is TERMINATED or FREE and not `ON_CPU` cannot install its `space_root`
- the tripwire destroyed its own evidence twice over: the message was seven separate `serial::puts` calls, shreddable by a peer core and truncatable by a dying one, and it then fell through into the `mov cr3` it was reporting — now one `StackWriter::<192>` flush, and the slot is demoted to the kernel root so the thread takes an ordinary `SIGSEGV` instead of taking the machine; `freed_cr3_trips()` is asserted zero by the boot suite

### docs/archive/AKUMA_AMD64_SHARED_WRITE_MMAP.md
- writable `MAP_SHARED` file mappings were refused on amd64 by design, so ParityDB's reopen failed with `ENOSYS`; implemented lazily with write-back, because parity-db maps every file as `len + 1 GiB` and an eager fill allocates a gigabyte of zero frames
- ext2 `truncate` returned `Ok(())` for an extend without growing the file, so `set_len` → map → `msync` → remap read the header back as zeros
- `posix_fadvise` (x86_64 221) had no table row and returned `ENOSYS`

### docs/archive/MIOT_MESH_ON_AKUMA.md
- `fadvise64` had no aarch64 dispatch arm, so ParityDB's reopen failed with `ENOSYS`; now an advisory no-op success
- lazy writable `MAP_SHARED` file mappings on aarch64 were never written back, so a clean close then reopen found an empty store; registered for write-back and flushed by a present-page walk bounded by the file's size, with `msync`, `munmap` and exit through one `flush_shared_mapping`
- `amd64/mkdisk.sh` linked ~400 busybox applets with `debugfs ln`, which cannot grow a full directory and whose errors were discarded, so every name from `pwd` on — `/bin/sh` included — silently went missing and sshd answered every exec with `failed to spawn '/bin/sh'`; `/bin` is pre-grown and the script fails if `/bin/sh` is absent
- `guest-setup.sh`'s "socat already forwarding" check (`pgrep -f 'socat.*4444'`) matched its own `sh -c`, so the SSH forward was never started on a fresh VM; anchored to `^socat TCP-LISTEN:`

### docs/archive/AKUMA_AMD64_SHARED_WRITABLE_PAGES.md
- writable `MAP_SHARED` file mappings were per-process copies with write-back on `munmap`/`msync`, so SQLite's WAL index (`-shm`) diverged between processes and goose's `sessions.db` came back malformed; new `akuma-fpcache-rw` + `crates/akuma-kernel-amd64/src/shmpages.rs` give every mapper one frame per `(mount, inode, page)`, and `write(2)`/`ftruncate`/`fallocate` reach mapped frames through `MappedFileHooks`
- exit and `execve` freed a shared-writable mapping's frames with no flush (the address space's `Drop`), so a process killed with a live mapping lost its writes; `release_shared_write_mappings` gives them `munmap`'s treatment
- `fork` from a non-leader thread read that thread's own, empty region list, so the parent's `MAP_SHARED` pages were CoW-split and the private `-shm` copy's write-back overwrote every other process's index; it reads the owner's list (`share_parent_memory_into`)

### docs/archive/AMD64_UNSAFE_REDUCTION_TRAP_MSR.md
- A loaded-segment page whose map failed was never freed; the owned, not-yet-published `phys::FreshFrame` (freed on `Drop`, handed on with `publish()`) replaces the raw physmap view
- The test program's failure arm freed a frame the address space already tracked; the same `FreshFrame` ownership removes it

### docs/archive/KVM_GUEST_RAM_CAP_LIFTED.md
- Guest RAM was capped at 1 GiB by the NPT's single directory page of 2 MiB leaves, echoed by `MAX_RAM_MIB = 1024` in the spec crate and `GPA_LIMIT = 1 << 30` in the memslot table, so any bigger VM was refused before boot (the self-hosting fixed point needs 3 GiB); the layout is now `akuma_svm_amd64::rammap` — flat to 3 GiB, then the PC shape: the 3..4 GiB device window (virtio-mmio, local APIC) stays unmapped and excess RAM moves above 4 GiB, with the NPT growing one directory page per RAM-holding GiB, the PVH memory map reporting both extents, and memslots refused in/across the window

### docs/archive/KVM_GUEST_4GIB_PVH_HANDOFF.md
- `pvh::plan` put cmdline, memmap and `hvm_start_info` under the top of the **upper** RAM extent, above 4 GiB, and the PVH entry hands the guest that address in 32-bit EBX, so a 4 GiB guest read a truncated pointer and stopped at `no hvm_start_info magic`; the handoff pages sit under the top of the low extent whatever the RAM size
- `write_start` always wrote `memmap_entries = 1` and only `add_acpi` (never called for an Akuma guest, which scans for its RSDP) corrected it, so the 4 GiB guest saw its low 3 GiB; the count comes from the layout

### docs/archive/YOGA7_VM_BOXES.md
- A stock Linux kernel at 2048 MiB faulted before it had an IDT (`#GP` 0x72 delivering vector 14): the PVH handoff pages sat under the top of low RAM, above the first GiB its early page tables map; they were capped under 1 GiB, then moved to `0x5000..0x8000` for service guests (`pvh::plan_low`)
- The virtio-net model's `interrupt` results were never raised on PIC line 6, so a guest's DHCP never saw an offer; `NetDev` and the owner's periodic `deliver_rx` raise `NET_IRQ`
- Spec guests got no `tsc_early_khz=`, so Linux's PIT calibration (a loop of VM exits) failed; the spec command line carries the host's TSC rate
- String port I/O (`INS`/`OUTS`) stopped every guest that used it, NetBSD at its first userland console write (`rep outsb`); `exitinfo::string_io` plans the exit (count, direction, index, 4096-element cap) and the run loop moves elements through the guest's page tables
- FreeBSD zeroed past the end of its RAM (nested page fault at `0x3020_0000` in 768 MiB, `#DF` at 2048 MiB) because it puts page-table scratch above the highest block it was handed, and the handoff pages were that block; they sit at `0x5000` for service guests, out of RAM in the memory map
- FreeBSD's PVH path panicked in `pvclock_get_timecount` with no TSC rate from CPUID; a service guest sees `CPUID.1:ECX.HV` and the timing leaf `0x4000_0010` under the signature `Akuma-SVM-HV` (`cpuid::hypervisor_leaf`)

### docs/archive/TAOXICHUAN_PROT_NONE_AND_SHARED_FILE_PAGES.md
- `akuma_vfs_glue::write_at_open_file`, the by-inode write, never invalidated the shared file-page cache, and its `_or_path` caller invalidated by path, which for a file unlinked while open names nothing (and amd64's `msync` write-back calls it directly), so a cached page of the inode kept serving the bytes from before the write; it invalidates by inode after the write

### docs/archive/TAOXICHUAN_SHARED_MAPPINGS_AND_LAZY_IMAGE.md
- glue's `copy_from_user_str` read a path byte by byte and left each page to the fault handler, which on Taoxichuan fills no file page from ring 0, so a path in a lazily mapped library's or image's `.rodata` was `EFAULT` (git: `could not open '/dev/null' ... Bad address`); it prefaults each page it enters

### docs/archive/COW_FRESHFRAME_STAGING.md
- The EL0 write-fault arm allocated its CoW destination before `as_lock` and, when `stale_write_fault_absorbed` made the break unnecessary, returned without freeing it: one 4 KiB frame leaked per absorbed fault; the frame is a `FreshFrame` now, freed by `Drop` on that exit

### docs/archive/AKUMA_MAP_FIXED_EAGER_LEAK.md
- `MAP_FIXED` over an eager mapping cleared only the PTEs: the old frames stayed in the address space's ledger until exit (32 MB over 2000 rounds of `mapfixed`) and the old region stayed under the new one; the replaced range now goes through `munmap`'s `unmap_range`

### docs/archive/AKUMA_MPROTECT_CONVERGENCE.md
- AArch64 `mprotect(RW)` wrote the protection into every present PTE, so a forked child's write to a CoW-demoted page (or a shared `akuma-fpcache` page mapped private) changed the parent's copy; one `mprotect` in glue keeps CoW-marked pages read-only

### docs/archive/AKUMA_THREAD_ASID_SHARE.md
- Every thread allocated its own ASID and held it through two 10 ms cooldowns after exit, so a create/join loop exhausted the 256 ASIDs (`pthread_create` `EAGAIN`, `sys_spawn` failing); threads now share their group's ASID
- `register_process` panicked the kernel when the 256-row process table filled with exited threads' rows; it now reclaims and refuses

### docs/archive/AKUMA_ONE_SHARED_WRITABLE_TABLE.md
- The shared writable page table skipped executable mappings, and `PROT_READ` is executable on AArch64, so a read-only map never saw a writer's bytes
- A page straddling EOF got no table key, so writers and readers of a file's last partial page did not share it
- Glue's `flush_shared_write` wrote a buffered snapshot back over the shared page, undoing peers' stores (`shmwrite` lost 10-25 % of increments); it writes from the frame

### docs/archive/AKUMA_ONE_BRK.md
- AArch64 `brk` growth over another mapping aliased it; it is refused
- AArch64 `brk` growth that ran out of memory left holes and reported success; it is undone and refused
- AArch64 `brk` shrink-then-regrow returned the old bytes instead of zeros

### docs/archive/AKUMA_ONE_MMAP.md
- AArch64 `MAP_FIXED_NOREPLACE` mapped over an existing mapping instead of `EEXIST`
- AArch64 `MAP_FIXED` at address 0 was treated as a hint instead of `EINVAL`
- AArch64 `MAP_FIXED` past the user half walked the page table instead of `EINVAL`

### docs/archive/AKUMA_ONE_MREMAP_MADVISE.md
- AArch64 `mremap` ignored `MREMAP_FIXED` and chose an address; it is `EINVAL`
- AArch64 `mremap` of a file mapping turned it anonymous, so unfaulted pages came back as zeros
- `MADV_DONTNEED` on an ELF image page (in no region) zeroed it

### docs/archive/PROC_MAPS_WALK_FREED_TABLES.md
- `/proc/<tid>/maps` for a `CLONE_VM` thread walked the leader's page tables under the thread's own lock, so a concurrent teardown freed them under the walk (ring-0 `#PF` on the metal); it resolves and locks the address-space owner

### docs/archive/HOOKED_EL1_PREEMPTION.md
- The hooked scheduler's switch never published its TTBR0 to the freed-page-table gate's registry, so a table could be freed while a core still ran on it

### docs/archive/AKUMA_MULTIARCH_ATTEMPT_0.md
- The amd64 heap request was a flat 512 MiB below its threshold with no floor tied to RAM, so a 512 MiB machine failed boot (`heap ends ... but the region holding it ends ...`); `akuma-mem-policy` sizes it, for all four kernels

### docs/archive/TYPE_SAFETY_DEFECTS_2026_11_17.md
- `brk` near the top of the address space wrapped to page 0 in `set_brk` and unmapped the process's own image and heap; `page_ceil` refuses it
- ELF `PT_LOAD` segments were unvalidated, `vaddr + memsz` could wrap; `validate_load_segments` checks once before any rounding
- `akuma-mmu` range checks wrapped `va_start + len + PAGE_SIZE - 1`; `page_span` treats a wrapping range as not mapped
- `prefault_user_range` and `madvise(WILLNEED)` rounded unchecked; `checked_add` plus `page_ceil`

### docs/archive/APK_STATIC_PIE_LOADER.md
- The mmap allocator started at a hard-coded `0x1000_0000`, where static-PIE binaries are loaded, so musl's first `mmap` (TLS) remapped code pages `RW_NO_EXEC` and the process died with an instruction permission fault; `mmap_start` is now placed 256 MB past `code_end`. (Accepting `ET_DYN` in the loader, in the same doc, is a capability, not counted.)

## Scheduler & Process Management (170 fixes, 61 docs)

### docs/archive/PROC_THREADS_LISTED_AS_PROCESSES.md
- `/proc` listed every thread as a top-level pid and a leader's `stat` carried only its own thread's CPU and `num_threads` 1, so busybox `top` showed workers as separate processes beside an idle leader: the root now lists group leaders, a leader reports the group's CPU and live thread count.
- `/proc/<pid>/stat` `State` read `R` for sleeping processes: `S` now when the row's thread is `WAITING`.

### docs/archive/SCHED_WAKE_TARGETING.md
- amd64: an event wake rang the first halted core rather than the woken thread's own, so a thread pinned to a reserved core woke at its core's next tick (6.8 ms); `wake_core` now calls `smp::kick_if_halted(LAST_CORE)`.
- amd64: a deadline readied by `wake_pass` on another core left the sleeper's halted core asleep until its tick, so a 1 ms sleep overshot ~9 ms on every core; `wake_pass` rings the sleeper's core (`set_deadline_wake_kicks`).

### docs/archive/GO_FORK_EXEC_FIXES.md
- 1: PROCESS_INFO_ADDR overwritten by `cow_share_range`
- 2: `clone(flags=0)` routing / garbage flag cascade fork-bombed
- 3: `clone_thread` stack=0 crash
- 4: `sys_kill` ignored the signal argument (always reported exit 137)
- 5: `exit`/`exit_group` returned to userspace instead of terminating the thread
- 6: zombie processes — `sys_exit` skipped `unregister_process`
- 7: missing `tgid` (thread-group leader ID) for goroutine-thread signal delivery
- 8: `futex` on an unmapped address returned EFAULT, breaking Go's exit coordination
- 9: `is_interrupted` flag never cleared, so blocking syscalls returned EINTR forever after one SIGTERM
- 10: `copy_to_user_safe` byte-by-byte writes silently EFAULT'd Go's `mp.procid` page
- 11: EL1 user-copy fault-handler fast path caused a POOL-lock deadlock (reverted)
- 2026-04-10: exit_group ordering fix (close_all deadlock)
- 2026-04-10: boot-test thread-leak fix
- 2026-04-10: boot-test crash fixes (thread-state manipulation)
- 2026-04-10: fatal signal in clone thread failed to trigger exit_group
- 2026-04-10: ext2 spinlock deadlock
- 2026-04-10: signal frame layout bug (uc_mcontext offset)
- 2026-04-10: lazy region lookup miss (RESOLVED)
- 2026-04-12: SIGURG delivery to uninitialized Go threads
- 2026-04-12: sigaltstack inheritance bug in `clone_thread`
- 2026-04-12: ext2 orphaned lock recovery

### docs/archive/GOLANG_IPC.md
- Missing executable permission for signal handlers (v2026-03-21)
- Post-success hang: parent epoll vs child exit (2026-03-22)
- Demand-paging icache invalidation bug (2026-03-22)
- Fd number allocation: monotonic counter → lowest-available (2026-03-22)
- SIGSEGV after exit_group in a CLONE_THREAD group
- Process identity collision after `kill_thread_group` (SIGSEGV at 0x6006c15c)
- Kernel hang Bug 1: fd-table spinlock deadlock
- Kernel hang Bug 2: orphan children not killed on parent exit
- Kernel hang Bug 3: `CLONE_PIDFD` pidfds not marked O_CLOEXEC
- `O_APPEND` not honoured in `sys_write`
- Use-after-free of page tables during `exit_group`
- SIGSEGV/Hang investigation update (2026-03-26) fix
- Go Build SIGSEGV four-bug follow-up (2026-03-26), incl. `alloc_mmap` straddle bug
- `si_code=0` causing Go crash (SIGSEGV treated as software signal)
- FAR=0x0 null deref in Go `asm` — root cause 1: nil `g.m` dereference
- FAR=0x0 null deref in Go `asm` — root cause 2: "killing process" log was a lie (didn't actually kill)
- Spurious wakeup in FUTEX_WAIT
- EventFd use-after-exec EBADF
- mmap VA recycling — root cause A: `free_regions` recycling caused an infinite mmap/munmap loop
- mmap VA recycling — root cause B: `alloc_mmap` not IRQ-safe for CLONE_VM goroutine threads

### docs/archive/UNIFIED_PROCESS_ABI_IMPLEMENTATION_ISSUES.md
- 1: TTBR0 ASID corruption — raw TTBR0 register value used as a physical address without masking ASID bits
- 2: SPAWN/EXECVE signature mismatch — kernel expected a flat null-separated buffer, libakuma sent a `char**` array
- 3: string visibility in ABI tests — missing DSB/ISB barriers after writing test data via the identity map
- 4: missing null termination in libakuma syscall wrappers (`&str` isn't null-terminated)
- 5: VFORK/EXECVE bridge PID leak — `sys_execve` returned 0 instead of the real spawned PID
- 6: stack alignment — `StackBuilder` didn't round the final SP down to 16 bytes

### docs/archive/CONTEXT_SWITCH_BUGS.md
- Bug 1: SPSR=0x4 (EL1t mode) crash
- Bug 2: nested IRQ context corruption
- Bug 3: deadlock in cleanup + timer IRQ
- Bug 4: allocator deadlock in IRQ handler
(Bug 5, NULL pointer deref, was still open at time of writing — not counted)

### docs/archive/THREADING_RACE_CONDITIONS.md
- Dangling `pool_ptr` after lock release
- `POOL.data_ptr()` read without holding the lock
- `CURRENT_THREAD` timing race — fixed via CPU register (TPIDRRO_EL0)
- POOL + allocator deadlock — fixed via IrqGuard around `POOL.lock()`

### docs/archive/FORK_MMAP_AND_WAIT_STATUS_FIX.md
- Bug 1: forked children crash — missing mmap regions
- Bug 2: signal deaths encoded as normal exits (wrong wait-status encoding)
- Bug 3: `set_brk` page mapping started at a non-page-aligned address

### docs/archive/LOCK_FREE_THREADING.md
- Thread-pool `Spinlock` contention caused SSH hangs/input staggering — fixed via lock-free atomic thread states (incl. the INITIALIZING-state race that let the scheduler run an uninitialized thread, FAR=0x0)
- Embassy-net `RefCell` double-borrow panics under concurrent SSH polling
- Async yielding inside `block_on` context hung — fixed with a `YieldOnce` future

### docs/archive/THREAD_SCHEDULING_INVESTIGATION.md
- Issue 1: memory leak in `realloc`
- Issue 3: `munmap` not properly implemented

### docs/archive/TTBR0_AND_THREADING_FIXES.md
- TTBR0 corruption during thread spawning
- Zombie thread cleanup gap

### docs/archive/CONTEXT_SWITCH_FIX.md
- Thread 0 format-panic crash (January 2026 context switch investigation)

### docs/archive/HERD_BLOCKING_FIX.md
- Herd process spawn hung the kernel when `AUTO_START_HERD` was enabled

### docs/archive/INITIALIZING_RACE_CONDITION_FIX.md
- INITIALIZING slot race condition

### docs/archive/SENDTO_PREEMPTION_FIX.md
- `sys_sendto` called with preemption disabled

### docs/archive/STACK_CORRUPTION_ANALYSIS.md
- Thread-slot cleanup race — closure lifetime vs. stack lifetime

### docs/archive/THREAD_STACK_ANALYSIS.md
- EC=0x25 thread-spawn crash — `memset` on a wrapped near-null lazy stack base

### docs/archive/CURRENT_TRAP_FRAME_STALE_ON_EXIT.md
- `CURRENT_TRAP_FRAME[tid]` was never cleared on process exit or thread teardown, so a recycled thread slot inherited a pointer into an already-freed kernel stack, dereferenced by diagnostic readers (`current_trap_frame_elr`, `dump_thread_resume_points`); fixed by clearing it at slot-recycle, both exit paths, slot-claim, and `enter_user_mode`

### docs/archive/TRIM_FAT_COOPERATIVE_SCHEDULING.md
- ThreadWaker tests (`test_thread_waker_marks_ready`/`_idempotent`/`_roundtrip`) fabricated WAITING/READY state on a bare FREE slot with `Context.sp=0`; removing thread 0's cooperative grace window let the scheduler actually dispatch to the phantom slot, crashing with `[SGI-S FATAL] new_sp=0x0 invalid!` — fixed by spawning a real (never-dispatched) slot instead
- `test_thread_slot_reclaim_on_spawn` assumed its fill-and-terminate loop always ran under the 10ms reclaim cooldown, an assumption that depended on thread 0's old preemption immunity; fixed by measuring elapsed time and only asserting zero-reclaim when it's provably still inside the cooldown window

### docs/archive/TRIM_FAT_EMBARASSING_DUPLICATIONS.md
- `write_stdin` (`process/channel.rs`) used the same drop-oldest FIFO semantics as the (already-fixed) stdout side, so stdin past `MAX_BUFFER_SIZE` (1 MiB) was silently dropped rather than backpressured; fixed by making it a short write instead — `sys_write`'s `File` arm returns `EAGAIN` on a zero-byte accept to avoid spinning, and sshd's stdin fd joined the non-blocking set with a residue queue and deferred EOF

### docs/archive/SCHEDULING_INVESTIGATION.md
- Expired sleepers/pollers rejoined the back of the round-robin queue instead of running next, and the 10 ms timer tick meant every sleep/poll deadline paid a full round (~35 ms floor at SMP=1, ~13 ms more per additional runnable thread) — measured as terminal output forwarded in ~27 Hz bursts; fixed via `WAKE_DEADLINE_PREEMPT` (arms the existing `PREEMPT_WAKE_TID` run-next hint from the deadline wake-pass instead of only from `ThreadWaker::wake`) plus dropping `TIMER_INTERVAL_US` 10 000→1 000, profile-gated (`extreme-size` keeps 10 ms) — A/B'd clean on release SMP=1/SMP=4, the 4 MB extreme-size floor, and devbox-smoltcp SMP=4

### docs/archive/SELFHOST_CARGO_BUILD_REGRESSION.md
- `fork_process`'s CoW-fork path collected every sibling thread's eager mmap regions into a fixed `Vec::with_capacity(2048)`, silently dropping regions past the cap with only a warning; a `cargo`/`rustc` build's many concurrently-live worker threads routinely crossed 2048 aggregate sibling regions, and if the dropped set held the child's about-to-be-used heap/stack range, its very next syscall (observed: `chdir()` on `std::process::Command`'s fork-before-exec path) faulted `EFAULT` — fixed with a two-pass collect (count under IRQs-disabled, allocate exactly that size, then collect) instead of a fixed-capacity guess

### docs/archive/IDENTITY_CACHE_LAZY_RESTAMP.md
- The per-thread identity cache added to speed up `getpid` was stamped once at thread-map insert time and never repaired on a lost race, so under thread churn the cache ran at a **0.11% hit rate** — ~556 million slow-path table scans (lock + map walk + IRQ-masked process-table scan) per run instead of the fast path it was built to replace; fixed via a bounded lazy re-stamp on miss (`identity_get` re-runs `identity_store_locked` under an IRQ mask, `MAX_REPAIR_ATTEMPTS = 4`, budget reset only when both the pid and tgid halves have resolved — two earlier reset rules each made an unresolvable entry re-scan the whole table on every syscall instead of exhausting its budget), restoring a 99.999% hit rate

### docs/archive/KTG_GRACE_EXPIRY_KILL_INTERRUPT.md
- `exit_group` paid its full 2 s kill-grace per multithreaded process: a thread parked in an untimed `FUTEX_WAIT` (or any yarn-driven blocking wait) was woken by the deferred-kill request but re-parked, because neither `sys_futex`'s re-evaluation nor `should_interrupt_blocking_syscall` consulted `PENDING_KILL` — both read only signal paths — so the wake was consumed by the very loop it was meant to end and the only exit was grace expiry plus hard kill; fixed by adding the kill check first in both readers, returning `EINTR` that unwinds to the thread's self-termination boundary (boot test `test_pending_kill_interrupts_blocking_wait`, probe `userspace/forktest/c_stress/futexkill.c`)

### docs/archive/AKUMA_AMD64_BLOCKING.md
- `CR0.WP` was never set, so a kernel `copy_to_user` onto a copy-on-write page wrote straight through and silently corrupted the **parent**; the `#PF` arm meant to break the sharing required `PF_USER`, which reflects the CPL of the access, so it could never fire from ring 0 — both halves fixed together
- `current_thread_id()` answered `0` for every thread on x86 (it reads `TPIDRRO_EL0`), so `schedule_blocking` published `WAITING` for the boot thread instead of its caller
- `trigger_sgi` was registered as `unreachable!()` on the reasoning that x86 never raises an SGI; `ThreadWaker::wake` raises one unconditionally after a successful CAS, so it panicked on the first wake
- the multiboot2 boot path had never run seven of the PVH path's tests — the entire process-lifecycle suite — on the least-tested path in the tree; bare metal reported 262 checks where QEMU reported 295 and both said `0 failed`
- the `net: the netpoll daemon is being scheduled` check counted daemon laps after 4000 yields, which asks the wrong question at `SMP=4` where the daemon may be waiting on the lock this core keeps re-taking; it waits on the clock now
- a failed suite withheld `init` on the multiboot2 path, so one slow check left a headless box with a network, a synced clock and **no sshd**; both entry points start `init` regardless of the verdict

### docs/archive/AKUMA_AMD64_C1_5C_SURVEY.md
- this target's `execve` never killed its `CLONE_VM` siblings, so a sibling kept running the old program in the address space `execve` had just replaced and freed (the frames are parked by `free_or_defer_as_frames`, which is why nothing had noticed)

### docs/archive/AKUMA_AMD64_EXECVE_INSTALL_IMAGE.md
- `execve` did not reset `clear_child_tid`, so a `CLONE_CHILD_CLEARTID` address from the *previous* image was zeroed and futex-woken at exit — a write into whatever the new program happens to have at that VA
- `execve` left custom signal handlers and the alternate signal stack pointing into the address space it had just replaced, where POSIX requires `SIG_DFL` (`SIG_IGN` preserved) and a disabled sigaltstack

### docs/archive/AKUMA_AMD64_RING3_SEAM_SLICE1.md
- `akuma-exec-core`'s `user_context_new` host test asserted `ctx.x0 == 0`, and `#[cfg(test)]` builds for the **host** — so `cargo test` on an x86_64 machine got the x86 struct and a compile error; the arch-specific half is now its own test, which poisons every field first so a setter that does nothing on the arm that needs it fails instead of passing against a zeroed struct

### docs/archive/AKUMA_AMD64_RING3_SEAM_SLICE2.md
- `akuma_threading::update_thread_context` was `unimplemented!()` on x86_64, on the argument that this target has no fake-IRQ trap frame; it writes the task slot's `UserCtx` now, through an `X86ArchHooks` arm, and gets a boot test because the shared caller that reaches it does not arrive until `sys_fork` folds

### docs/archive/AKUMA_AMD64_RING3_SEAM_SLICE3.md
- there are two reap paths on this target and only one of them released the child's exit channel, leaking an `Arc<ProcessChannel>` and its `CHILD_CHANNELS` row per child (~200 bytes, measured as heap drift +131 kB over 60 ssh sessions); `reap_child_channel` moved inside `reap_exec_process`, which both callers reach
- this target's own `wait4` loop, global waiter bitmap and private wake path are replaced by glue's, which brings `ECHILD` for a non-child, `EINTR` and `rusage` — none of which the local loop had

### docs/archive/AKUMA_AMD64_RING3_SEAM_SLICE5.md
- `get_saved_user_context` returned `None` and `ThreadPool::spawn_user_closure_initializing` returned `Err` on x86_64 — the two sides of one seam, both failing unconditionally; each is now the existing amd64 spelling behind the shared name, with `sched::set_task_space_root` as the piece the crate's spawn cannot supply (a child otherwise arrives with `space_root` 0, i.e. kernel `CR3`)

### docs/archive/AKUMA_AMD64_RING3_SEAM_SLICE6.md
- a `fork` child was given `image_top: 0`, so it inherited no `brk`; the CoW share pass makes the old reason obsolete — the child owns a copy of the parent's heap pages — and `inherit_from` carries the parent's, which is what Linux does
- `hpbox.build` ran `cargo build … | tail -25`, so the pipeline's status was `tail`'s and a failed compile reported `rc 0`; `stage()` then installed the **previous** kernel and armed GRUB for it (measured: an `E0063` reported `build rc 0`, `stage rc 0`)

### docs/archive/AKUMA_AMD64_RING3_SEAM_SLICE7.md
- two pid counters minted into one process table: `clone_thread` allocates from `akuma-exec`'s `NEXT_PID` (starting at 1) where amd64 minted from its own (starting at 2), so the first shared allocation drew **pid 1** — init's — and the new thread ran init's image at `pc = 0`; a collision with any other live pid would have run the wrong program silently
- `clone_thread`'s parameter order is neither x86_64's nor asm-generic's, and passing the syscall's order handed `flags` to `stack` — which does not fail, it produces a plausible `sp` that is the *parent's*
- the futex namespace keyed `(tgid, uaddr)` from `usermode::current_pid()`, which became a *thread's own* pid once each thread had a `Process` — so a thread enqueued on one key and its waker used another; a lost wakeup that failed 2 runs in 3, exactly as AArch64's `read_current_pid` comment had predicted
- `with_current_regions`/`with_current_address_space` resolved through the own-half `Process`, whose `mmap_regions` is empty by construction, so the first `clone` child faulted on the first push to its own stack and the handler killed the process
- a `Process` leaked per `pthread_create`: nothing retired a thread's `Process` here, because x86 slots are recycled by `x86_claim_slot` directly rather than through the crate's collector that fires `on_thread_cleanup` — and a dead `Process` keeps `thread_id = Some(task)`, so `resolve_thread_process` started finding it for whoever inherited the slot (`[TRAMP-MISMATCH]`)

### docs/archive/AKUMA_AMD64_RUST_STD.md
- `clone(CLONE_VM|CLONE_THREAD)`, `futex`, `gettid` and a distinct `exit` were implemented so a real Rust `std` binary runs — `exit` and `exit_group` had been **one arm**, which is the same call for a single-threaded process and could not be more different for a threaded one (musl's `pthread_exit` uses the first)
- `syscall_entry` dropped Linux's sixth argument `a6` because nothing needed one; `futex` takes six, and Rust `std` emits `FUTEX_WAIT_BITSET` for every timed wait where `val3` **is** the bitset, which a zero makes `EINVAL`
- a thread parked in an **untimed** `FUTEX_WAIT` has already passed the syscall-entry "your group is exiting" check, so `exit_group` on one side and `thread::drain` on the other both made progress and neither terminated — nothing looked stuck; the wait loop checks `should_leave_now` itself now, and `drain` is bounded and prints `DRAIN INCOMPLETE`
- `nanosleep` was `{ yield_now(); 0 }` under a comment about the clock being coarse: **a sleep that returns immediately is not a coarse sleep, it is no sleep**, and every program sequencing two threads with one was silently losing its ordering
- fixing that exposed the clock it waits on: `uptime_us` counts LAPIC ticks, a syscall runs with `IF` clear, and the only `sti` was in `idle_loop` — so two tasks spinning in the kernel bounced off each other forever with the counter both steered by **frozen**; `sched::allow_tick()` opens a one-instruction window

### docs/archive/AKUMA_AMD64_STALE_FALSE_HOOKS.md
- `ProcessHooks::is_current_interrupted` was `|| false` under a comment saying the line would change when signals landed; signals landed the same day and it did not, so a thread parked in this target's scheduler was never interrupted out of its wait
- `drain_in_flight` was `|_| false`, so the reaper could free a terminated thread's stack out from under a live `drain_retired` sweep
- `clear_draining` was `|_| {}`, so a thread killed inside a sweep left `DRAINING[tid]` set and the slot's next occupant took the "already draining" early return **forever**; the two tracer rows (`pid_for_thread`, `find_pid_by_thread`) answered `None`, which is a hang with no attribution
- `amd64`'s `Nanosleep` loop could be left only by a group exit, so **`^C` on a sleeping foreground job was a no-op on both machines** — the earlier "works on QEMU, broken on the metal" reading was an artifact of TCG's ~6x-fast guest clock, and the fix (`should_interrupt_blocking_syscall`) takes the probe to 3.3 s killed on both

### docs/archive/AKUMA_AMD64_STEP5B_SLICE1_REGISTRATION.md
- `uaccess::init_smap` read **garbage** for the SMAP/SMEP feature word for as long as the function had existed: `rbx` is callee-saved and LLVM reserves it, so both hand-written `cpuid` templates in the tree were wrong — the first let LLVM allocate the *result* operand to `rbx` and then overwrote it with the restore, which made SMAP detection depend on code layout (the same CPU answering `on` on one build and `off` on the next), and the second left `rbx` holding the feature word while LLVM believed it had survived, so every secondary printed the feature word as its cpu number. `core::arch::x86_64::__cpuid_count` (the `xchg` form) is correct for every allocation; `net::has_rdrand` carried the same latent hazard and moved too. The self-test could not see it: it compared `CR4.SMAP` against the value that programmed it, so both sides read the same corrupted word

### docs/archive/AKUMA_AMD64_STEP5B_SLICE4_PROCS.md
- `execve` never refreshed `/proc/<pid>/cmdline` — it refreshed `ProcessImage::name`, which nothing reads — so every `execve`d process listed the argv of whatever spawned it (`54 0 0:00 /bin/sh -c ps` where Linux shows `ps`)
- `execve` leaked its predecessor's mmap extents once the process outlived its image: a `fork` child's inherited extents survived into the program it `execve`d and reserved VA ranges nothing maps
- the reap was not a reclaim drain site, so a **parent** collecting a child left a whole image outstanding — the child's own drain ran before the retire, the idle loop does not run while a busy shell reaps, and parking one image is not pressure; `sys_waitpid` is the fourth site
- a task was published to the scheduler before it was registered, so it could be picked before the entry point and stack `run_process` reads out of the registration existed
- `exec_runtime`'s `futex_wake` stub was left unwired under a reason that named the wrong half of the table — the waiter *identity* is a task slot, but the **key** is `(tgid, uaddr)`, and that tgid has been `akuma-exec`'s own pid since slice 2

### docs/archive/AKUMA_AMD64_THREAD_LIFECYCLE.md
- `thread::drain`'s `wake_group` made siblings *runnable*, which only a futex waiter can act on: a thread parked in a pipe `read`, `poll` or the console re-checked its own condition, parked again, and never reached the syscall entry where the group-exit flag is tested — so `drain` spun out 100 000 rounds, printed `DRAIN INCOMPLETE`, and the process was never reaped and its parent waited forever (a `cargo` build stopping dead at a random crate with nothing in its own log). `wake_group` arms `request_thread_kill` alongside the wake, which is what `exit_group` is on Linux
- `crates/akuma-kernel-amd64/src/fs.rs` passed **seconds** to `Ext2Filesystem::new`'s `utc_time_us` parameter, so every inode this kernel wrote was stamped `epoch/1e6` = **1789** (1970-01-01T00:29:49Z) and constant for eleven and a half days at a stretch — which is total for `cargo`, whose fingerprinting is mtime-based: no output was ever newer than its input and nothing was ever up to date
- `Process table full (256 slots, 246 reclaimable RETIRED)` panicked a kernel that could have collected 96% of the table: every `pthread_create` on this target registers a `Process` row and all five drain sites are on *process* exit paths, so a thread-churning workload retires rows nobody collects; `sys_clone_thread` drains at syscall entry, before it claims anything
- `pthread_kill_eintr_enabled: false` was true when written and expired when signal delivery landed the day before, so a signal could not reach a thread parked in a blocking syscall at all — **`kill -9` on a process parked in a blocking read did nothing**, its parent waited forever, and the orphan held its `Process` row and thread slots for the life of the boot
- `GROUP_EXIT` is indexed by process slot and only the `execve`/`spawn` path cleared it, so a plain `fork` child bound to a recycled slot was born into a group that "was exiting": the child ran fine, and every thread it created answered `EINTR` at its first syscall and tore down before running an instruction
- a fatal signal to a non-leader **thread** unwound that thread and nothing else, so the leader ran on, the parent's `waitpid` never resolved, and the group's task slots, `Process` rows and address space leaked per crash; the death is pended on the leader now and travels the complete path
- `x86_claim_slot` takes a `TERMINATED` slot directly and never passes through `FREE`, so it never called `scrub_thread_slot` — a group-fatal'd thread left a pending-signal bit on the slot and the *next* occupant delivered the dead process's signal, which showed up as innocent `futextest` threads and ssh session shells dying of a `SIGSEGV` they never touched

### docs/archive/AKUMA_AMD64_WAIT4_OWNERSHIP.md
- `sys_waitpid` scanned the **global** spawn table with no parent filter, so `wait4(-1)` asked "does any process exist?" rather than "do I have any children?": a forked subshell that had just reaped its only child saw **its own** row, got "a child exists, none has exited", and parked forever waiting on itself — the shell above it, then `sshd`'s session thread, then every later session joined the same queue, and on the metal the box needed a power cycle
- it answered `ESRCH` where POSIX gives "you have no such child" its own errno — `ECHILD`, which the `wait` builtin, `system()` and make's jobserver all test for
- and the `ppid` filter creates a leak the loose scan did not have, so `spawn_record_exit` reparents a dying process's children onto pid 1, the way Linux does

### docs/archive/AKUMA_SPAWN_EXT_ENV_TEST_PARENT_TEARDOWN.md
- `test_spawn_ext_passes_env` tore down its fake parent **before** draining the child's output, and reclaiming a retired spawner runs `FdTable::drop → close_all → remove_child_channel` — which deletes the `CHILD_CHANNELS` entry with the child's bytes still buffered in it; deterministic under KVM (~11 yields) and invisible under TCG, where the 2000-yield drain wins the race

### docs/archive/AKUMA_AMD64_TRAP_ENTRY_DIRECTION_FLAG.md
- no orphan was ever reapable on amd64: exit rewrote the children's `Process.parent_pid` to 1 in the table, but `wait4(-1)`, `has_children` and `find_exited_child` read the child-channel registry, which kept the dead parent, so init got `ECHILD`; shared `reparent_children_to` moves both, called from amd64's exit path and both kill paths in `akuma-exec`
- AArch64 had the same hole with no reparenting site at all; the call sits in glue's `sys_exit_group` after the child-channel notify (not `return_to_kernel`, where the process is already gone on that route), with boot test `test_orphan_reparented_to_init`
- herd reaped only its own service pids by `waitpid_status(pid)`, so orphans reparented to it stayed zombies; `check_process_exits` now ends with a `wait4(-1, WNOHANG)` sweep that routes any service pid it reaps through normal exit handling
- `libakuma::print_dec` emitted a stray NUL before the digits: its fill loop decremented one slot past the first digit and printed from there

### docs/archive/AKUMA_AMD64_NO_SLOT_RECYCLER.md
- amd64 thread slots went `TERMINATED → INITIALIZING` directly and never through `FREE`, so a dead thread's futex queue entry lingered until its slot was reused; `x86_reap_terminated_slots` (CAS-arbitrated against `x86_claim_slot`, gated on `ON_CPU == 0`) plus a purge at the moment of death in `x86_finish_current`
- a dead thread's BKL dropped-window depth was never cleared on amd64 (`clear_dropped_windows_for_dead_thread` had no x86 caller), so a reused slot inherited it; the reaper clears it, pinned by a boot self-test whose control slot must keep its own depth
- orphaned-lock recovery did not exist on amd64: the ext2 mount registry was typed `Ext2Filesystem<KernelBlockDevice>` while this target mounts `Ext2Filesystem<RootDevice>`, so any sweep would walk an empty set; the registry is `Weak<dyn Filesystem>` populated by `mount_with` for both kernels now, with a boot check that the root mount is enrolled

### docs/archive/AKUMA_AMD64_STALE_GROUP_EXIT_STATUS_241.md
- amd64 `spawn_process_task` never cleared the per-process-slot `GROUP_EXIT_STATUS`/`GROUP_EXIT` flags a multithreaded process leaves when a thread dies by signal (only `fork` cleared them), so after one SIGTERM'd tokio program every later spawn landing in that slot was killed by `deliver_pending` at its first syscall return — "every exec returns 241 until a power cycle"; one clear at the shared slot claim now covers every non-`fork` spawn, and a boot self-test that fails without it (760 passed / 27 failed) pins it
- amd64's private `sys_waitpid` (syscall 303, polled by sshd and herd) encoded every status as a normal exit, so a SIGTERM death (`-15 & 0xff`) read as "exit code 241" and `WIFSIGNALED` never fired, erasing the one clue that named the cause; it goes through glue's `encode_wait_status` now

### docs/archive/AMD64_PROC_REPORTS_ONE_CORE.md
- amd64's `smp-shared` feature never forwarded `akuma-vfs-glue/smp-shared`, so `active_core_count()` compiled its `1` fallback and `/proc/stat` and `/proc/cores` showed one core on a four-core box — no build error, no runtime error; the AArch64 root and amd64 feature lists are maintained separately and had drifted
- the x86 switch arm (`x86_yield_now`) recorded CPU time but never stamped `akuma-threading`'s `LAST_CORE`, which only the generic `commit_switch` writes, so every slot stayed `0xFF` and `core < cores` dropped every thread from the per-core buckets (`cpu0` busy column 0 next to a non-zero aggregate); amd64's own `sched.rs` has a second array of the same name, which is why the kernel's diagnostics looked right
- `/proc/cores` was the literal string `core state role
0 online bsp
` on both kernels, a multikernel leftover; it renders one row per active core now

### docs/archive/AKUMA_STALE_TID_ZOMBIE_SLOT.md
- On amd64 a zombie's tid was reissued before the parent reaped it, so a `kill` of the zombie's pid could resolve to the tid's new owner; the slot is held (`SLOT_HELD_BY`, one `slot_reusable` rule shared by claim and reap) from `run_process`'s exit until `retire_process` releases it

### docs/archive/CHILD_OF_EXITED_THREAD_UNREAPABLE.md
- `register_child_channel` recorded the **forking thread's** pid as the child's parent, so once Bun's idle pool thread exited `wait4` answered `ECHILD` for a live child of the caller while its pidfd stayed readable (a hot epoll loop, Claude Code's input stall); the child now belongs to the thread group
- `waitid(2)` (including `P_PIDFD`) was `ENOSYS` on amd64 though glue implements it; `Syscall::Waitid` now routes to glue

### docs/archive/AARCH64_SPAWN_RECLAIM_SKIPPED.md
- AArch64 `fork`/`clone` matched the reclaim-and-retry on `"No free user thread slots"` while the shared spawn returned amd64's `"No free x86 task slots"`, so an exhausted pool failed instead of reclaiming
- `spawn_user_thread_fn_internal` returned the first claim's result with its reclaim/retry body unreachable below the `return`, so `spawn_process` threads never reclaimed

### docs/archive/HOOKED_IDLE_CPU_BURN.md
- `idle_halt` yielded instead of parking on the hooked path, so an idle guest burned a host core
- The netpoll loop's hooked branch never halted without `smp-shared`
- The hooked idle loop did not credit its halt, so `/proc/stat` counted idle time as `user`

### docs/archive/HOOKED_IDLE_TICK.md
- sshd polled its listener every millisecond; it blocks in `poll` with a 1 s timeout
- Every core took a 1 kHz tick while idle; the hooked idle thread arms its timer for the earliest deadline (tickless idle)
- The hooked path sent itself an SGI on every tick; the timer interrupt is the reschedule point

### docs/archive/HOOKED_TPIDR_EL0_SWITCH.md
- The hooked scheduler's switch did not save and restore `TPIDR_EL0`, so a thread returning from a blocking syscall copied another thread's TLS pointer into its frame (`SIGSEGV` in `epoll_wake_latency`)

### docs/archive/SPAWN_TID0_CHANNEL_PLACEHOLDER.md
- The shared spawn registered each child's channel under placeholder tid 0, amd64's boot task, then removed it, deleting the boot task's own channel (`TIOCGWINSZ` boot checks failed)

### docs/archive/AKUMA_MULTIARCH_ATTEMPT_0.md
- The hooked `spawn_user_closure_initializing` ran `prepare_task_slot` under `POOL`, and its first `spawn_fn` deadlocked on the non-reentrant lock
- A recycled slot on the hooked path skipped the collector's cleanup and inherited a dead process's tid -> pid row, so a futex waiter keyed on a finished process's tgid
- A socket wait that halts relied on a tick to displace it, which the hooked path does not have, so httpd's `accept` held the only core at SMP=1

### docs/archive/TYPE_SAFETY_DEFECTS_2026_11_17.md
- `tkill` and the hard terminates could hit a recycled thread slot; they act through the recorded `ThreadRef` with `with_live`

### docs/archive/GETPPID_RETURNED_THREAD_PID.md

- `getppid` returned the forking thread's pid, not its thread-group id, so codex's post-`PR_SET_PDEATHSIG` parent check failed on every command forked from a tokio worker and the child SIGTERM'd itself (`exited 143 in 0ms`); `sys_getppid` now resolves the parent thread to its tgid.

### docs/archive/EXEC_FROM_THREAD_DETACH.md
- `execve` from a non-leader thread replaced the thread group's address space under its live siblings (the amd64 kernel keeps the space in the leader's `Process` and `stop_siblings` drained only for the leader), so siblings faulted in ring 3 or panicked ring 0 inside `sys_mmap`; the caller now runs detached (`usermode::sys_execve_detached`) and the group is left alone

### docs/archive/DENVER_SCALA_CLI_CRASHES.md
- The tokio kernels' `execve` from a non-leader thread replaced the group's address space under live sibling threads; the exec now ends every other thread first (`kill_siblings`, rescanning until no sibling is live) and the leader slot owns the new root.
- A thread cloned just before its group's `execve` loaded the freed root and triple-faulted the Denver guest; `Process::run` now ends a thread whose root is not its leader's.
- A non-leader `execve` left the calling thread's own `Process` on the old root, so every thread the new image created started on the freed root (`scala-cli run` died after its exec); the caller's view now points at the new root.

### docs/archive/TOKIO_EXEC_LEADER_SLOT_REUSE.md
- `execve` from a non-leader thread stopped the leader without holding its ring slot, so the new image's first `clone` took it and the image's `exit_group` published its status on the caller's thread record while the real parent waited on the leader's pid: every threaded exec target (`scala-cli run` of a program that exits) hung at exit on the tokio kernels; `exec_strs` now takes `hold_exited_thread_slot` before `kill_siblings`, as `task_exit_code` does

### docs/archive/FIREFOX_FORKSERVER_CLONE_STACK.md
- `clone` without `CLONE_VM` ignored `child_stack` and started the child on the parent's stack pointer, so Firefox's fork server (which clones onto its own stack) failed with "failed to fork".
- The process table held fewer entries than the thread slots (Firefox ran out at about 240 threads); it is now as large as the thread table (512 on amd64).

### docs/archive/PDEATHSIG_IGNORED.md
- `prctl(PR_SET_PDEATHSIG)` was accepted and stored nowhere, so bubblewrap's `--die-with-parent` did nothing and glycin's loaders outlived the kiosk; the signal is stored per process and sent when the parent dies and the child is reparented.

### docs/archive/MICROPYTHON_TLS_ON_AKUMA.md
- The wasm kernel accepted only `clone(SIGCHLD)`, so musl's `posix_spawn` child (`CLONE_VM | CLONE_VFORK | SIGCHLD` on a new stack) was `ENOSYS` and MicroPython's `os.system` (meow.py's Bash tool) failed; its `fork` now takes `akuma_syscalls_proc::clone::decode`'s `Fork` and `SpawnFork` and serves both with its eager copy on the given stack.

### docs/archive/AMD64_AVX512_STATE.md
- amd64 left AVX-512 state off in `XCR0` (0x7) while cpuid advertised AVX-512F, so ggml's `zen4` backend took `#UD` on its first `zmm` instruction on the yoga7; `XCR0` now adds opmask/`ZMM_Hi256`/`Hi16_ZMM` when the CPU can save them, and the per-thread FP area, signal frames and the KVM vCPU's host area carry the cpuid-sized image (2,432 bytes on Zen 5) instead of a fixed 832.

## SMP & Locking (147 fixes, 65 docs)

### docs/archive/LLAMA_DECODE_GAP_KVM_AND_AFFINITY.md
- amd64 futex bodies ran under the BKL even with futex on the per-syscall opt-out list, so every barrier wake in llama.cpp's decode queued behind whatever held the lock (15.0 us per barrier against Linux's 3.2 us); the body now runs outside the BKL when futex is opted out (8.5 us).
- The console pump's touchpad I2C poll (~0.9 ms, 91/s) and the MT7925 station daemon's idle lap (~0.2 ms, 426/s) ran holding the BKL, about 8 % of wall time each, so idle cores (the decode threads' SMT siblings) waited ~460 us per locked lap; both now run in a dropped window (idle-lap wait 98 us, decode 49.5 -> 50.5 tok/s, level with Linux).

### docs/archive/IDLE_TICK_BKL_CONVOY.md
- amd64 idle cores queued on the BKL on every 1 ms tick (the tick's preemption path and the idle loop's housekeeping each took it), so a woken user thread waited behind a convoy of idle cores: `preempt_if_needed` no longer takes the BKL for an idle core, and the idle loop halts without it unless housekeeping is due (every 10 ms); `usleep(100)` 190 -> 125 us and thread create+join 160 -> 38 us under KVM.

### docs/archive/AKUMA_EXEC_AUDIT.md
(The `akuma-exec` -> `#![forbid(unsafe_code)]` campaign is a refactor and is not counted — see `AKUMA_EXEC_FORBID_UNSAFE.md`; these are the soundness defects it surfaced and fixed. §5b's triplicated `FrameSource` enum + converters is a duplication cleanup with no bug and is not counted; §6.E group 3 turned out to be non-problems and is not counted.)
- §4: three kernel-registered hooks in `threading/mod.rs` were stored as `AtomicUsize` holding `cb as usize` and `transmute`d back to `fn(usize)` at each read — `transmute` converts any address to any signature with `!= 0` as the sole guard; replaced with `OnceCopy<fn(usize)>`
- §5a: `Process::brk` was a plain `usize` mutated through `&self` via `&mut *(addr_of!(self.brk) as *mut usize)` — a `&mut` derived from `&self` to a non-`UnsafeCell` field is aliasing UB no matter how well `vm_lock` serialized the writers; now `AtomicUsize`
- §5c-bis: `Process::mmap_regions` and `ProcessMemory::free_regions` were `Vec`s beside a `Spinlock<()>` (`vm_lock`) that could not hand out `&mut`, so `&self` methods reached them with `&mut *(addr_of!(..) as *mut Vec<_>)`; the `Vec`s moved inside their own `Spinlock`s and `vm_lock` was deleted
- §6.E group 2a: `Process::{state, exited, exit_code}` were plain fields written from a peer core (signal / exception teardown) under nothing but the BKL and read on the syscall + first-run paths — a torn read of the `Zombie(i32)` enum is UB-adjacent; now atomics (`state` an `AtomicU64` packing the tag + payload), and `Process::run` / `prepare_for_execution` take `&self`
- §6.E group 2b: `Process::{entry_point, initial_brk, process_info_phys, clear_child_tid, sigaltstack_*}` and all five `ProcessMemory` scalars were plain fields re-set wholesale by `execve` while peer readers (`for_each_process`, the fault path) could observe the half-swapped struct; now atomics plus a `ProcessMemory::reset(&self)`, and `name`/`args`/`context` moved behind one `Spinlock<ProcessImage>`, so `replace_image` takes `&self`

### docs/archive/AKUMA_EXEC_ADDRESS_SPACE_MERGE.md
(The `address_space` + `as_lock` merge is a refactor; these are the two `&self -> &mut` casts it removed and the deadlock it exposed.)
- `AKUMA_EXEC_AUDIT.md` §5's last two casts: `Process::with_address_space` bridged `address_space: UserAddressSpace` and a `Spinlock<()>` beside it with `&mut *(addr_of!(self.address_space) as *mut UserAddressSpace)`; the two became one `ProcAddressSpace` field (`Spinlock<UserAddressSpace>` + a lock-free atomic mirror of the four fault-path scalars), no cast and no `UnsafeCell`
- `CowRemap::CallerHoldsAsLock`'s arm called `owner.address_space.{track_user_frame,remove_user_frame}` as lockless field pokes; once those moved behind `as_lock` — which the EL0 permission-fault CoW break already holds across the whole break — they would self-deadlock the non-reentrant `Spinlock`; the arm now carries the caller's own `&mut UserAddressSpace` guard and calls the trackers on that

### docs/archive/SYSCALL_UNSAFE_CLEANUP.md
(The `src/syscall/` `unsafe`-to-zero conversion is a refactor and is not counted; this is the defect it surfaced. The `with_own_process_exclusive` clause the doc leaves unproven is a documented obligation, not a fix.)
- `io_setup` called `map_user_page` **without holding `as_lock`**, then walked `proc.address_space` directly — on `smp-shared` a concurrent unmap could free a page-table frame that walk was descending through. Converting the site to the safe wrapper forced the fix, because the wrapper's `&mut self` made the unlocked spelling inexpressible; the frame allocation stays outside the hold, since the PMM's reclaim path re-enters `as_lock`

### docs/archive/IRQ_HANDLER_TABLE_DEADLOCK.md
- `register_handler` called `gic::enable_irq()` **while holding `IRQ_HANDLERS`**, the non-reentrant spinlock `dispatch_irq` takes from the interrupt vector, so a line delivering on that core before the guard dropped self-deadlocked it — with the BKL still held, surfacing as an `SMP>1` boot freeze with `[BKL] stuck: owner=1 waiter=2/3/4`. Fixed with a fixed `[Option<IrqHandler>; 256]` table (also removing up to 49 `Vec::push` heap allocations inside that lock), publishing under `with_irqs_disabled`, and moving `enable_irq` outside the lock

### docs/archive/SMP_GO_STRESS_CORRUPTION_FIX.md
(standalone writeup of the same 2026-07-22 investigation SMP_SHARED.md's own
running log already covers — its phantom-SVC, exit/exit_group-to-EL0,
stale-core-id BKL wedge, and deferred-pending-kill fixes are counted there,
not duplicated here. Two boot-self-test bugs surfaced validating those fixes
aren't recorded anywhere else.)
- `process_tests.rs`'s `test_kill_thread_group_reaps_futex_blocked_sibling` fabricated a futex-parked sibling from a bare claimed thread slot forced into WAITING — a state no real thread can be in (WAITING with no saved context); the new deferred-kill wake path (`request_thread_kill`) woke the parked slot and the scheduler dispatched it, halting with `[SGI-S FATAL] new_sp=0x0` on every SMP=1..4 run; fixed by making the sibling a real initialized thread whose trampoline runs the wake→schedule→self-terminate boundary dance end-to-end
- `test_mmap_file_oom_survives`'s lazy-path assertion expected only `-11` (OOM-SIGSEGV) from an oversized mmap, predating clean file-page eviction — which now legitimately lets the process finish with exit 0; the test now accepts both outcomes

### docs/archive/SMP_SHARED.md
- M2c bug 1: 16KiB secondary stack overflow
- M2c bug 2: BKL acquire re-entrancy self-deadlock (nested timer IRQ)
- M2c bug 3: voluntary reschedules rang PE0 instead of self
- M2c bug 4: idle-loop contention livelock at SMP=4 vs. missed worker pickup
- Profiler `HOLDER_TAG` false-sharing tipped a flaky test into a wedge
- LifecycleGuard was a no-op — multi-step process lifecycle ops weren't actually preemption-safe
- Per-core `VOLUNTARY_SCHEDULE` — a single global flag let a peer's tick steal a voluntary yield
- BKL fair-FIFO ticket leak — self-healing acquire added (root mechanism still open, but the deadlock itself is resolved)
- Cross-core CoW/TLB: missing `dsb ish` barrier in `demote_range_to_ro`
- Cross-core CoW/TLB: CoW fault serialization was per-PID not per-physical-page, causing a double-free race
- forktest_parent (Go) hang — `sys_waitid` blocked on non-child processes instead of returning ECHILD
- Phantom-SVC misclassification — ESR/FAR read after the BKL wrapper's preemptible spin window, using stale syndrome registers
- `exit`/`exit_group` returned to EL0 when `current_process()` was None (CLONE_VM sibling)
- `enter_kernel`/`leave_kernel` read `current_core_id()` in preemptible context, racing a mid-read migration
- Terminated-thread lock leak — hard-terminated siblings stranded locks held mid-EL1 (fixed via deferred pending-kill)

### docs/archive/BKL_VFS_CARVE_OUT.md
- §9: `[BKL] stuck` regression — IRQ-epilogue reconcile converted every dropped window into a BKL-held run at the next timer tick
- §10.3: `MADV_DONTNEED`/`MADV_WILLNEED` zero-filled file-backed lazy pages instead of pre-faulting them
- §11.7: thread-slot reclamation starved under load (p50 24s / max 192s), stalling `fork` for minutes
- §16: profiler tag-restore bug — `rust_irq_handler_with_sp` stamped `HOLD_TAG_IRQ` unconditionally, miscrediting a preempted thread's syscall to `irq/sched`
- §18: `irq/sched` BKL-wait attribution was an artifact of per-core (not per-thread) tag tracking

### docs/archive/STABILITY_URGENT_ISSUES.md
- Idle kernel deadlock — `RUNTIME` spinlock self-deadlock from an IRQ handler
- SSH lifecycle guard never dropped — function-scope guard placement bug
- SSH connection counter permanently drifted after a panic-unsafe path
- Connect-storm stall root-caused and fixed (Phase 2)
- SSH exec of external binaries lost output — `execute_external_interactive` ignored a channel argument

### docs/archive/EPOLL_PERFORMANCE.md
- Lock inversion deadlock #1 — EPOLL_TABLE ↔ PROCESS_TABLE
- Lock inversion deadlock #2 — NETWORK ↔ SOCKET_TABLE
- Epoll multi-poller pipe test failure
- Zombie processes after CLONE_VM thread-group exit

### docs/archive/PROCESS_TABLE.md
- Stage D: `list_processes()` fixed to a two-phase collect-then-build to avoid a lock-order issue
- Stage B: writer (fork's `register_process`) starvation under RwSpinlock
- Stage C: reads not wrapped in `with_irqs_disabled`
- Stage C: allocator could stall/deadlock with IRQs disabled during a process-table read

### docs/archive/BKL_FINE_GRAINED_LOCKING_PLAN.md
- Phase 2: socket refcount missing on `clone_deep_for_fork`, causing cross-socket data injection / SSH stream corruption
- Phase 2: `wait_until` busy-spun holding the BKL forever under constant network progress (no relax after 4 fruitless rounds)
- Phase 2: pipe `SIGPIPE` self-deadlock — signal raised while holding the `PIPES` spinlock

### docs/archive/BKL_PHASE7E_PROCESS_TABLE_RECLAIM.md
- On-demand reclaim in `register_process` self-deadlocked (non-reentrant spinlock re-entry from an unrelated zombie's teardown)
- Unbounded pipe buffer growth ran the allocator inline while holding `PIPES`, replaying the SIGPIPE-in-lock deadlock via OOM
- `sys_exit_group` released its fd table AFTER notifying its reaper, so a peer-reaped thread never released fds — `head`/`yes` pipe never drained

### docs/archive/BKL_MM_CARVE_OUT.md
- `ProcessMemory::free_regions`/`alloc_mmap()` had no lock at all
- `sys_mmap`'s OOM/reclaim sweep mutated page tables with no `as_lock` hold

### docs/archive/BKL_PHASE7E_ACCESS_HALF.md
- Three sites (`ensure_cow_page_writable`, `try_resolve_el1_cow_fault`, signal handler/restorer RX fix-up) edited live PTEs with no `as_lock` hold
- `cleanup_process_fds`'s `strong_count == 1` gate never fired for externally-killed multithreaded groups (deferred reclaim), stranding pipes/sockets

### docs/archive/BKL_PROCESS_CARVE_OUT.md
- fork-corruption bug (cross-core CoW/TLB, see SMP_SHARED.md) validated fixed and promoted to default-on
- `cargo_runner.sh` didn't always regenerate the kernel binary before boot (stale `.bin`)

### docs/archive/BKL_PHASE7A_TIMER_IRQ_CARVE_OUT.md
- `ALARM_QUEUE`'s `critical_section` lock gave no real cross-core exclusion under `smp-shared`; replaced with a real Spinlock

### docs/archive/BKL_PHASE7C_OPENAT_RESIDUAL.md
- `sys_openat`'s `VfsBklGuard` opened after `resolve_symlinks` already did real ext2 I/O under the BKL

### docs/archive/BKL_PHASE7_AUDIT.md
- §4.1: BKL's own ticket accounting broken — `acquire_no_ticket` advanced `now_serving` without allocating a ticket

### docs/archive/NETWORKING_DEADLOCK_INVESTIGATION.md
- Priority inversion between the network poller and VFS-lock-holding threads (Strategy A)

### docs/archive/SMP_SHARED_ONCPU_GATE.md
- Cross-core stack-sharing corruption from two unguarded windows — the switch-out tail (POOL released before the core is off the outgoing stack) and wake-before-switch-out (a peer resumes a thread from stale `ctx.sp` while it's still running) — fixed via a per-thread `ON_CPU` gate that blocks a thread from being picked until the core is truly off its stack

### docs/archive/STALE_THREAD_SLOT_KILL.md
- `kill_thread_group` PHASE 2 acted on a recorded `thread_id` long after the slot could've been recycled (~10ms cooldown vs. a 2s grace-wait), killing an unrelated live process (a different rustc's `gcc`/`collect2`) and leaving it threadless forever; fixed via a `THREAD_PID_MAP` ownership check in `unregister_process`/`kill_process`/`kill_process_with_signal`

### docs/archive/TRAMPOLINE_STALE_PROCESS_RELR.md
- `entry_point_trampoline` resolved a new thread's `Process` via a first-ACTIVE-match table scan on a stale `thread_id`, running a wrong/unrelated process's image (re-executing ld-musl's RELR relocation loop on its data page — the months-old `N × INTERP_BASE + 0x6c964` crash); fixed via `resolve_thread_process` reading `THREAD_PID_MAP` instead of scanning the table, plus a refusal gate in `Process::run`

### docs/archive/GRACE_EXPIRED_HARD_KILL_ORPHANS.md
- `kill_thread_group`'s grace-expiry branch force-terminated every recorded sibling unconditionally — ignoring its own straggler test and acting on a stale (up to 2s old) `thread_id` snapshot, killing unrelated processes' threads (measured: 261 hard kills, 179 non-stragglers); fixed via `grace_kill_should_terminate` (ownership + pending-kill guard), plus a guard on PHASE 2's `THREAD_PID_MAP` eviction

### docs/archive/KTG_STALE_TID_EXIT_STAMP_J4_HANG.md
- `kill_thread_group` PHASE 2 stamped a thread-group's exit code onto a per-tid channel without re-checking that the recorded tid still belonged to that sibling — during the ~2s kill grace, a dead sibling's slot recycled to an unrelated live process (`ld`, mid-link), forging a clean exit for it; `wait4` reaped the still-running linker, its fd teardown was abandoned mid-sweep, and a leaked pipe write-ref hung an entire `-j4` self-host build forever (rustc blocked in `read()` waiting for an EOF that could never arrive); fixed via the same `THREAD_PID_MAP` ownership guard on PHASE 1 and PHASE 2, plus `SharedFdTable::close_all()` popping one entry at a time instead of snapshot-then-clear so an abandoned teardown no longer loses every still-unclosed fd (verbatim session record: `J4_HANG_LIVE_AUTOPSY.md`)

### docs/archive/J4_WRITE_PERM_FAULT_AND_HALF_WRITTEN_LINKER_OUTPUT.md
- Failure C: a thread parked in an untimed `FUTEX_WAIT` never reaches the EL1→EL0 boundary that consumes a pending-kill request, so `kill_thread_group`'s grace-wait treated "request no longer pending" as "thread died" while its hard-kill gate refused to act on that same (correct) ownership evidence — sparing the thread twice and hanging its whole group's `wait4` forever; fixed by gating `grace_kill_should_terminate` on ownership alone and requiring actual termination (not just an absent pending-kill flag) before the grace-wait can declare success early

### docs/archive/THREAD_STATES_RACES_TID_GENERATIONS.md
- Four check-then-store races on `THREAD_STATES` (`ThreadWaker::wake` and three TERMINATED-overwrite sites) let a stale wake/ready resurrect a recycled slot with a foreign TTBR0/kernel-stack; fixed via CAS/`fetch_update` transitions that refuse invalid states

### docs/archive/LAZY_REGION_TABLE_ALLOC_UNDER_LOCK_HANG.md
- `LAZY_REGION_TABLE`'s `mmap`/`mprotect` mutators allocated on the heap while holding the lock; an OOM there abandoned the lock via `return_to_kernel`, and the exit path's `clear_lazy_regions` then re-acquired the same (now-wedged) lock forever — the `-j4` self-host freeze of 2026-08-02; fixed structurally by moving the per-pid map onto `Process::lazy_regions`, removing the second global-lock acquisition from the exit path entirely

### docs/archive/EPOLL_MULTI_POLLER_PIPE_FLAKE.md
- `test_epoll_multi_poller_pipe`'s intermittent `woken=1 (expected 2)` (31% at SMP=2, distinct from the earlier always-`woken=0` bug in `EPOLL_PERFORMANCE.md`) was a test-harness defect, not a kernel bug: a 2ms "assume both threads are scheduled" delay with no handshake, plus a wake-budget that exactly equaled the poll-interval fallback (10ms vs. 10ms, a coin flip under scheduler jitter); both fixed in the test — **§9 (2026-09-01) establishes this was not the root cause**: it removed two real defects and lowered the rate without touching what actually failed, which is why §8's ten clean boots did not hold
- The real cause, found when it came back: the test waited with a bare `yield_now()` spin in the handshake, the wake budget and both pollers' terminal parks. The boot suite runs with the BKL held, and `yield_now` returns without switching when nothing else on the core is READY — so the main thread re-entered the loop still holding the BKL, freezing every peer core out of the kernel. The poller co-located on core 0 always finished (hence `woken=1`, never `woken=0`) while the peer-core poller spun forever on the BKL acquire its `epoll_pwait` lap needed. Fixed in the test by using `blocking_relax()` at every wait, whose `idle_halt` drops the BKL around a WFI; still no kernel change

### docs/archive/MPROTECT_TLB_ASID_BUG.md
- `flush_tlb_range` invalidated with `tlbi vale1is`, whose ASID comes from operand bits [63:48] — zero for every user VA, while user processes run under non-zero ASIDs — so `sys_mprotect`'s permission downgrades (musl's guard-page `PROT_NONE`, RELRO GOT `PROT_READ`) never reached the TLB and stayed silently writable; fixed by widening to `vaae1is` (all-ASID), required because `new_shared` puts one L0 table under several live ASIDs at once

### docs/archive/PMM_TALC_LOCK_CYCLE_SILENT_WEDGE.md
- `BitmapAllocator::alloc_pages` allocated a `Vec` **while holding the `PMM` spinlock**, and the kernel heap's OOM-growth path (`PmmOomHandler::handle_oom`) takes `PMM` while `TALC` is held — a cycle between two non-reentrant, ownerless `RawSpinlock`s that froze all four cores with zero console output (the `PMM` side spins inside `with_irqs_disabled`, so the stuck core takes no timer IRQ and looked identical to "busy, not hung" from outside); previously misfiled as the `[BKL] stuck` storm, though the BKL was idle throughout (6 of 7 campaign deaths, vs. 1 genuine storm). Fixed via `alloc_pages_into`, reserving the result `Vec`'s capacity with `try_reserve_exact` *before* taking `PMM.lock()` instead of growing it while the lock is held; A/B-verified 6/25 silent wedges → 0/23 (Fisher p=0.023)

### docs/archive/PAGE_TABLE_UAF_BKL_STORM.md
- `execve` swapped in the new address space with no equivalent of `exit_group`'s "kill sibling `CLONE_VM` threads before dropping the owner" step, so a `CLONE_THREAD` sibling that outlived the phase that spawned it (a parked thread-pool worker — rustc uses one) could keep running under the address space `execve` was about to free, a POSIX-correctness gap and a plausible trigger for page tables being freed and PMM-poisoned while a peer core's `TTBR0_EL1` still pointed at them; fixed via `kill_exec_siblings` in `replace_image`/`replace_image_from_path`, reaping other thread-group members after the new ELF loads and before the destructive address-space swap
- No path that frees page-table frames ever checked whether any core's live `TTBR0_EL1` still pointed at them — three independent routes (a reaper on another core racing the exiting thread's final switch, `exit_group`'s own reclaim freeing the table the calling core still stood on mid-syscall, and a grace-expired hard-killed straggler whose core never ran the switch-out) could each free and poison a page table still installed in a running core's `TTBR0`, which then faulted un-fetchably on its own exception vector while holding the BKL forever (`[BKL] stuck owner=N` storms of tens of thousands of lines); fixed via a per-core live-TTBR0 registry (`ACTIVE_L0`/`PREV_L0` in `crates/akuma-exec/src/mmu/mod.rs`) that defers a page-table frame's free to `PENDING_TTBR_FREES` (`[AS-FREE-DEFER]`) instead of releasing it whenever a peer core is still on that table, draining once the holder has demonstrably moved off; A/B-verified 4 storms in 21 rounds (~19%) → 0 storms in 32 rounds

### docs/archive/CARGO_NULL_RC_MEMORY_REFERENCE_AUDIT.md
(grab-bag investigation doc chasing a cargo null-`Rc` defect that itself remains open; six bugs were found and fixed along the way — some unrelated to it, some on its own path but not enough to close it)
- §5.1 (D8): `sys_munmap` matched only a single eager region by exact `start_va`, so an unmap starting mid-region or spanning several regions freed only the first match, reported success, left the rest mapped with its VA never recycled, and skipped lazy regions entirely whenever an eager one matched; fixed by extracting `detach_eager_regions_in_range` to drain every region a range touches (9 host tests + a boot self-test)
- §12.4/§12.7: the BKL's out-of-band `acquire_no_ticket` barge (the BKL-free EL0-preempt reconcile) compensated with a `next_ticket.fetch_add(1)` that kept the ticket counters equal in aggregate, but a waiter that lost the ownership CAS at its own turn abandoned its allocated ticket for a fresh one with nothing left to ever advance `now_serving` past the abandoned slot — a genuinely lost FIFO ticket producing `[BKL] stuck owner=0` storms (lock reads *idle* while cores spin) until a 20M-spin self-heal forced recovery; fixed by having a waiter that loses that CAS keep its ticket and keep spinning in place instead of re-ticketing, and by having the barge leave the ticket queue completely untouched on both acquire and release
- §12.2–§12.4: on a multi-threaded `fork()`, every sibling thread that touches the same demoted page faults at once; the first thread through `fault_slot_acquire` breaks CoW and repairs the PTE, but the threads behind it — now holding a fault for a write that is already legal — had no repair path for pages with no lazy/eager region record (an ELF `.data`/`.bss` page from the image loader is never registered as either), so they fell through to a spurious SIGSEGV and took the whole `CLONE_VM` process down with them; fixed via `stale_write_fault_absorbed`, re-reading the PTE at EL0 permission-fault entry and absorbing (invalidate + retry) whenever it already grants the write, budgeted per-(VA, PTE) so a genuinely-declined repair still runs; A/B-verified 10/10 and 8/8 probe SIGSEGVs → 0
- §13.5a: a fatal EL0 fault called `notify_child_channel_exited_pub` *before* tearing the thread group down, so the woken parent's `wait4` could have a peer core reap the crashed process first — `return_to_kernel` then resolved no current process and skipped its entire cleanup block, orphaning every `CLONE_VM` sibling in `FUTEX_WAIT` with a live `Process` row and a pinned address space; fixed by routing all six fatal-fault terminal paths in `src/exceptions.rs` through `sys_exit_group`'s ordering (`kill_thread_group` → close fds → notify parent → self-terminate) via a new `fatal_signal_group_exit` helper (boot self-test `test_fatal_fault_group_exit_precedes_parent_notify`, probe `userspace/forktest/c_stress/segvgroup.c`)
- §13.9: `COW_REFCOUNTS` counts *address spaces* (the first share inserts 2, parent + child) while `user_frames` counts *VAs*, but all three CoW-break sites in `src/exceptions.rs` discarded `remove_user_frame`'s `#[must_use]` bool and called `cow_ref_dec` unconditionally, so an address space mapping one frame at several VAs surrendered its reference on the first break and the next holder's decrement freed a frame still mapped RW — a use-after-free whose quarantine poison then read back as a pointer; fixed by gating the decrement on `remove_user_frame` returning true (boot self-test `test_cow_break_dec_only_on_last_va`)
- §13.9.4: the matching increment side, `cow_share_and_demote_range` (`crates/akuma-exec/src/process/mod.rs`), incremented once per *(VA, PA)* entry, so a parent mapping one frame at several VAs over-counted and the frame outlived its last unmapper (a leak); fixed by taking one reference per distinct PA per address space (boot self-test `test_fork_cow_share_incs_once_per_frame`)

### docs/archive/TRIM_FAT_PROFILES_AND_ACCEPTANCE.md
(latent build-config defects exposed by moving `smp-shared` into the default feature set, i.e. compiling a configuration nobody had compiled before)
- `crates/akuma-exec/src/bkl.rs`'s `KERNEL_LOCK` was gated `#[cfg(kernel_smp_shared)]` while every consumer required `target_os = "none"` too, so the first host build compiling `smp-shared` carried it unreferenced and tripped `dead_code = "deny"`
- `threading::disable_preemption()` called the panicking `runtime()` accessor for a diagnostic timestamp, breaking `PreemptGuard`'s "works in host tests too" contract and failing `akuma-ext2 tests::append_to_file`; now probes `is_registered()` and degrades to `0`
- `crates/akuma-net/src/socket.rs`'s `PreemptGuard` import, consumed only by the `smoltcp`-gated `with_table`, carried no gate of its own, tripping `unused_imports = "deny"` on any build without the native stack — `scripts/build_devbox.sh` had been unbuildable; import now carries its use site's gate

### docs/archive/COW_PILE_AUDIT.md
- The page-table-UAF free gate (`ACTIVE_L0`/`PREV_L0`) only checked TTBR0 values live on cores, not saved thread contexts, so a thread preempted mid-exit — or externally killed — could leave a dying address space's L0 referenced only by its *saved* `ctx.ttbr0`, invisible to the gate, which then freed and quarantine-poisoned it; when that zombie thread was later revived through an existing WAITING-over-TERMINATED overwrite route, the scheduler SGI installed the freed L0 into `TTBR0_EL1` and every subsequent instruction fetch — including the exception vector itself — took a translation fault, wedging the core in a silent recursive fault loop with no console output and no time-jump signal (F8); fixed by adding a saved-context scan (`any_saved_ctx_on_l0`) to the free gate (boot test `test_as_drop_defers_while_saved_ctx_on_l0`)

### docs/archive/PMM_EXTRACT.md
- The CoW/thread-admission probe was being invoked as `bssfork spread=1` across multiple investigation sessions, but `bssfork.c`'s CLI is positional (`rounds threads spread`), not `key=value` — the string `"spread=1"` parsed as `rounds=0` via `strtoul`, so the fork loop never ran and every worker thread was flagged `[never ran]` before the scheduler touched it, chased as a real CoW/frame-allocation regression across several sessions; fixed by running the correct positional form (`bssfork 20 8 1`) and adding it to `scripts/verify_trim.py` as its own exercise alongside the mis-invoked one

### docs/archive/COWSTALE_FORK_THREAD_SEGV.md
- The `[EAGER-UPGRADE]` page-permission repair rewrote AP bits that already said writable — it was really just `update_current_user_page_flags`'s trailing `flush_tlb_page` doing the actual work, dressed up as a permission fix; fixed by checking the PTE first and, when the write is already permitted, only invalidating the stale TLB entry instead of rewriting page-table state that was already correct
- The stale-write-fault absorb above ran only at EL0 write-fault entry, before the loser waited on the per-page fault slot — a queued loser still reached `cow_ref==0` with no region record and died for a legal write (`ap_rw=true`); fixed by re-running the absorb after the fault-slot wait and again at SIGSEGV delivery (SMP=4 in-boot rate ~30-60% → 1/15 hammer storm / 0/8 classic; one hammer survivor with the old signature remains)

### docs/archive/SMP_SECONDARY_IDLE_STACK_CANARY.md
- Every `SMP=N>1` boot printed `SMP-1` false `[STACK-OVERFLOW]` reports: `adopt_current_as_core_idle` registered each secondary's static `.bss` boot stack in the pool but never painted a canary on it, and the sweep cannot tell an unpainted canary from a smashed one — which also left those per-core idle stacks permanently un-monitorable, since the reporter latches per slot on `base`; fixed by painting the canary where the stack is registered (closes `DEVBOX_ISSUES.md` Issue 11)

### docs/archive/SMP_SECONDARY_TICK_KILLED_BY_WFI_PROBE.md
- The boot-time host-WFI probe permanently disarmed every *secondary* core's virtual timer: IRQ 27 is a per-CPU PPI but `irq::register_handler` writes one shared dispatch table, so each secondary's periodic tick landed in `probe_irq_nop` → `akuma_timer::disarm()`, and a secondary arms its tick exactly once at bringup with nothing to re-arm it — cores came online then sat in WFI forever with all work on core 0 (`smp_shared_{scheduler,userspace,migration}` FAILED, `core1=0`); fixed by publishing the probing core in a `PROBING_CORE` atomic so only that core disarms and a secondary re-arms and returns
- The eight `preempt::tests` all operated on thread slot 0 (host builds report tid 0 for every thread) while `cargo test` ran them in parallel, so one test's `disable_preemption`/`scrub_slot` corrupted another's counter under load — and the resulting panic aborted the crate's run, truncating the host suite to 482 tests and masquerading as a commit having disabled tests; fixed by serializing the six state-touching tests behind a poison-recovering `Mutex` that scrubs slot 0 on both acquire and drop

### docs/archive/SMP_ADOPTED_IDLE_SLOT_CLOBBER.md
- `threading::init` stored `FREE` over the `RUNNING` state of thread slots secondary cores had already adopted (self-test image brings secondaries up before init), handing live slots back to the allocator for the next `claim_free_slot` to hand out a second time — fixed by skipping adopted core-idle slots in the state-reset loop
- The same init's stack pre-allocation loop overwrote those slots' `stacks[i]` and `exception_stack_top` with fresh PMM stacks nothing was executing on, so `validate_current_sp`, the canary check and the high-water probe all read the wrong memory for a live core — and it silently vacuumed the boot suite's `spurious == 0` canary assertion, which is why the bug above went unnoticed; fixed by the same `is_adopted_core_idle` guard, with regression `test_core_idle_slots_survive_init`

### docs/archive/CROSS_CORE_THREAD_COLLAPSE.md
- `CNTKCTL_EL1` was never programmed, so EL0 reads of `CNTVCT_EL0`/`CNTFRQ_EL0` stayed trapped to EL1 (~1M pairs/s under a multi-threaded compute workload, 30-80% of every core), and the EC=0x18 trap emulation returned 0 for every register except `CTR_EL0` — userspace's hardware clock was frozen at zero, which turned ggml's spin/park heuristics pathological; fixed by setting `CNTKCTL_EL1 = 0b10` (EL0VCTEN) at boot and secondary bringup plus real-value fallbacks in the trap emulation (llama.cpp decode `-t 1`: 36.0 → 45.6 tok/s)
- The SGI scheduler switch performed an unconditional `tlbi vmalle1` (flushes all ASIDs on the core, including the kernel's own translations) on every context switch, even between sibling threads of the same process sharing one TTBR0 — with a 1 ms tick, two threads alternating on one core paid a full TLB + walk-cache rebuild up to 1000x/s over an mmap'd model's working set; fixed by skipping the `msr ttbr0_el1` + flush when the incoming thread's TTBR0 already matches the live one (`-t 2` decode: 1.61 → 2.5-4.2 tok/s)
- The involuntary-tick idle fallback switched a RUNNING thread out to the per-core idle thread whenever the scheduler scan found no other READY thread, even though nothing else was runnable, so every CPU-bound single-busy-thread bounced core → idle → another core every tick (idle threads billed ~39% CPU each); fixed by returning "keep running" from the fallback instead, gated on the tick having interrupted EL0 (an EL1-interrupted thread still needs the idle bounce as the BKL's release valve)
- Round-robin displaced a RUNNING thread for any other READY thread with no preference for routing that work to an idle core first, so barrier-synchronized worker threads (llama.cpp `-t 2`+) bounced off-CPU every tick while their partner spun waiting on the barrier, degrading to futex park/wake at ~1ms per round trip; fixed with a bounded displacement-immunity mechanism (a thread may decline displacement for up to 4 consecutive ticks unless an idle peer core is found first) — `tg16 -t 2` 2.5 → 21.8-22.3 tok/s (13.5x)

### docs/archive/BLOCKING_RELAX_YIELD_SMP4_REGRESSION.md
- Commit `1a29c9c3` dropped `blocking_relax()`'s leading `yield_now()` for every caller to speed up the socket wait loop (+27% HTTP throughput), but the spawn/exec/reap waiters — woken by another thread on their own core, not by a device interrupt — genuinely need that yield to hand off, so removing it kernel-wide permanently wedged `SMP=4` in the spawn/exec/reap path (boot suite: 294 passed → 23 passed, wedged); fixed by splitting the primitive into `blocking_relax_net` (no yield) wired only into `NetRuntime::blocking_relax`, keeping the yield everywhere else (294 passed, +30% HTTP throughput preserved)

### docs/archive/SECOND_LISTENER_SMP1_FREEZE.md
- At `SMP=1`, a non-idle socket waiter parked via `idle_halt` (the yield-less `blocking_relax_net` path) disabled preemption for the whole halt without ever marking itself WAITING, so it stayed the only RUNNING thread on the sole core, holding it in an uninterruptible `wfi` loop that no timer tick or voluntary reschedule could ever displace — reproduced by starting a second listening server (`httpd`/`nginx`) after a first one was already bound and parked in `accept`, freezing the whole kernel with no panic; fixed by gating the preempt-disable (and matching `HOLD_TAG_IDLE`) on `IS_IDLE_THREAD[tid]`, so a non-idle halter's `wfi` stays preemptible

### docs/archive/AKUMA_AMD64_SMP_SHARED_UNBLOCK.md
- `akuma-cpu`'s x86 `daif` arm did not exist, so every `IrqGuard` and `akuma_primitives::irq::*` on this target was a silent no-op; they are real `cli`/`sti`/`pushfq`-`popfq` masks now, with the polarity divergence documented rather than normalised
- `akuma_primitives::cpu::current_core_id` read `mpidr_el1`, whose x86 stub returns 0, and `preempt::current_tid` was a stated 0 — so the `smp-shared` flip would have compiled clean and put **four cores on core 0**, sharing one `PREEMPTION_DISABLED` counter and one BKL dropped-window ledger
- the flip would have run `akuma_bkl`'s `KernelLock` alongside `crates/akuma-kernel-amd64/src/smp.rs`'s private ticket lock — two locks answering one question, with `idle_halt` and every ring-3 boundary taking different ones; the private lock is deleted and `smp-shared` is a required amd64 feature enforced by a const assert
- `akuma_primitives::park`'s x86 `wfi` arm was a bare `hlt`, which with `IF=0` sleeps until an NMI where AArch64's `wfi` wakes on a *pending* masked interrupt — so the first `blocking_relax_net` → `idle_halt` park under the feature slept forever

### docs/archive/AKUMA_AMD64_SSH_WEDGE_CONTEXT_SWITCH_PF.md
- `sched::yield_now` switched context with **no kernel lock held**: `bkl_drop_window` returns immediately for a caller that holds nothing, and several of its ~20 callers are wait loops that do — so `ON_CPU[cur]`, cleared before the stack moves, became visible to peers immediately and another core resumed the outgoing slot on a stack this core was still executing on (`[SWITCH NO-BKL]`, four times in one `apk update` boot). Every symptom — a `TF`/`IOPL`/`NT`/`AC` flags word, a `CS` of `0x0000013c_00000008`, a single-step trap on a different core — is that one cause
- every vector but 0/6/8/13/14 was installed as **one `unhandled` handler**, so the crash dump could not say which exception had fired and three theories were built on a misread vector; per-vector stubs name it now, and `#DB` has a real handler — a ring-3 program single-stepping itself was killing the **kernel**
- `IA32_FMASK` masked neither `TF`, `IOPL` nor `NT`, and `syscall` is not an interrupt gate: set `TF` through a signal frame, issue any syscall, and the kernel single-steps into a `#DB` it could not handle — a ring-3 kill switch for the machine
- the TLB shootdown's `wait_for_acks` spun forever **holding the BKL** waiting for a peer that had taken a fatal exception and halted with interrupts off — a silent wedge on top of the crash
- the 64-word stack dump's `>= KERNEL_VMA` guard excluded the physmap, which is where amd64 thread stacks actually live, so it had never printed for this crash; peer cores' `[BKL] stuck` lines interleaved with the dump, and `put_hex`'s sixteen digits under one acquire let a peer's byte land *inside* a number (`cs=0x0000]00000000008`)
- this target's two per-task kernel stacks are `vec![0u8; 32K].leak()` — no guard page, and `akuma-threading`'s canary machinery only paints the stacks it allocates itself, so nothing would have noticed an overflow; four words at each base are checked on both sides of every switch now
- `any_saved_ctx_on_l0` answered a hardcoded `None` on x86 under "nothing on this target saves a `ttbr0`-shaped value anywhere", which expired when `Machine::space_root` became one per task slot — the address-space free gate documented a protection it did not have

### docs/archive/AKUMA_AMD64_TLB_SHOOTDOWN.md
- two comments justified having no TLB shootdown and both rested on "an address space is only ever active on one core", which `clone(CLONE_VM)` made false: from then on CoW `fork` demoted the parent's live PTEs with a core-local `invlpg` and a peer core holding a stale writable translation **wrote straight through a page it was supposed to fault on** (`cowstale` 1/4 clean at `SMP=4`, 4/4 after)
- `flush_tlb_range_all_asid`'s x86 arm emitted **nothing at all** below 512 pages, because its per-page bodies are `cfg(aarch64)`; latent until the C1 mem fold would have installed it

### docs/archive/AMD64_SMP_BRINGUP.md
- `yield_now` dropped the BKL only when it found nothing to switch to, so two runnable tasks on one core kept the window shut forever and a forked child on another core sat in `bkl_enter` for an `execve` it never got to make
- `finish()` yielded with the dead process's root still in `CR3`, the BSP freed its frames, and the next `sys_spawn` got the same PML4 frame back — so `want == active_root()` skipped the `CR3` write and its flush, and the new process ran on the dead one's translations (a garbage `argc`, and busybox `#GP`ing inside musl's `__init_libc`)
- the SSE register file belonged to the **core**, not the task: the kernel is soft-float so a preempted task's xmm state survived by accident on the same core, and a task that resumed elsewhere found that core's registers; `Task::fx` is an `fxsave` area initialised to the reset state, because an all-zero `MXCSR` unmasks every exception
- a ring-3 fault took the `fatal` path written for kernel faults and **halted the core**, leaving the machine otherwise fine and the test reading "busybox exited -1"; vectors 13 and 14 check the saved `CS` now
- `sys_accept`'s `*addrlen` and `sys_recvmsg`'s `msg_namelen` were bare `write_volatile`s the SMAP sweep had missed, and no self-test calls `accept` with a non-null `addrlen` — under SMP the resulting `#PF` killed a core that held the BKL and the other three spun on `[BKL] stuck … owner 3` forever
- `kmain_mb2` built its `MachineDescription` from the memory map alone, so on the one machine that really has four cores it would have said "no MADT — single core"; the loader's multiboot2 ACPI tag is the only way in under UEFI. The first rig run then found the BSP parking in `halt`/`cycle_forever` still holding the lock at depth 1, with every AP's next tick spinning on it

### docs/archive/AKUMA_AMD64_BKL_NETWORKING.md
- amd64 `sched::yield_now` took the BKL "just for the switch" without checking for a deliberately dropped window, so a thread parked in a socket `read(2)` held the core-scoped reentrant lock for everything that ran on that core until it resumed — a `[BKL] stuck` storm in which sshd could not even send its banner; it checked `in_dropped_window()`, as `reconcile_for_spsr` does on AArch64 — **that exception was removed 2026-09-26**: it made `yield_now` a second route to a lockless switch and ended in two silent metal hangs (`[SWITCH NO-BKL] from=4 to=2 via=yield_now`), so every cooperative switch takes the lock again; whether the stalled-peer `[BKL] stuck` storm returns is unverified on the metal
- the amd64 idle thread held a lifetime depth-1 BKL and the wake-side re-ticket made every idle core win ownership it was not using; it now takes the lock around its protected work and halts bare
- `x86_yield_now`/`x86_pick_next` had no Linux-style `prev` handoff: the pick now claims a candidate by a 0→1 CAS on its gate and the predecessor's gate is cleared after the switch returns, which also closed a pre-existing waker/picker double-run race

### docs/archive/AMD64_THREE_CRASHES.md
- a TLB shootdown could never be acknowledged by a core running IRQ-masked kernel code with the BKL deliberately dropped — the xHCI driver polls the disk that way inside `bkl_free_io`, so a stalled drive left the `munmap` sender holding the BKL in `wait_for_acks` while the other cores queued behind it (`[TLB] stuck`, `[BKL] stuck … tag=11`); `shootdown::masked_wait_assist()` runs in every `spin_us` iteration and in a `try_lock` wrapper for the `XHCI` spinlock, and the stuck line now names `sender=` and a `missing=` mask
- a ring-3 `#SS` (from musl's `__libc_free` dereferencing a garbage `meta` pointer through `rbp`) entered a generated `x86-interrupt` stub that never `swapgs`'d and went straight to `fatal()`, so one process's heap corruption halted all five cores; `#DE`/`#NP`/`#SS`/`#AC`/`#MF`/`#XM` now enter through `TrapRegs`-saving stubs and become the signal Linux raises from ring 3, killing only the process (`#DE` was the same bug — any C program dividing by zero would have halted the box)

### docs/archive/CONNECT_TIMEOUT_LOCK_INVERSION.md
- `poll()`'s `SynSent` connect-timeout sweep called `mark_connect_timed_out`, which takes `SOCKET_TABLE`, from inside its `NETWORK` section, while every other path takes `SOCKET_TABLE` first — a two-core AB-BA deadlock with IRQs masked that pegged both vCPUs silently for 40 days' worth of builds (no console line, no panic, no `[BKL] stuck`); the sweep only collects expired handles under `NETWORK` (its signature has no route to the socket table) and the flag and `abort()` happen after it, each lock taken alone

### docs/archive/AKUMA_AMD64_TARGETED_SHOOTDOWN.md
- `shootdown::broadcast` IPI'd every online core and waited for every ack on every flush, so each `munmap` paid a full round trip under the BKL to cores not running the address space (59 µs per call; 27 `[BKL] stuck … tag=11` per build); it now addresses only the cores whose published root is the sender's `CR3` (`cores_on_l0_mask`), waits on its own generation, and skips the IPI when there is no target, −22% at `-j4`
- the targeted shootdown exposed an `execve` `EIO` that was really `read_image`'s `try_reserve_exact` failing when three concurrent `rust-lld` images (158 MB each) filled the 512 MiB kernel heap; it now yields and retries for up to ~20 s
- `fill_file_pages` allocated, zeroed and read a 64 KiB window buffer on every file fault before consulting the shared cache, wasted for the 95% of pages that hit; it is loaded on the first miss, file-fault service 38.5 µs to 8.0 µs, and the metal `-j4` build went from ~580 s to 114-177 s

### docs/archive/AMD64_TLB_STUCK_AS_LOCK.md
- `ProcAddressSpace::lock` masked IRQs and spun with a plain `lock()` while `munmap` held the same `as_lock` across `wait_for_acks`, so a core in `fork`'s BKL-free share pass could never acknowledge the shootdown it was blocking (`[TLB] stuck … missing=0x8`); every acquire now goes through a `try_lock` loop calling `masked_spin_assist()` (fix in tree, root cause inferred, not verified on the metal)
- `wait_for_acks` never serviced its own mailbox, so two IRQ-masked senders (fork's BKL-free window broadcasts itself) could wait on each other forever; it calls `service_pending()` each spin

### docs/archive/AKUMA_AMD64_SMP_WIDTH.md
- `KernelLock::barged` was sized for 8 cores, so on core index 8 and up releasing a ticket-free (barge) hold consumed a waiting core's ticket and acquiring one leaked a ticket nobody would hold, wedging every 9+ core boot with `ticket=N serving=N-1` forever; `BARGE_MAX_CORES` and `PROFILE_MAX_CORES` are 16
- `ACTIVE_L0`/`PREV_L0` were indexed `core % 8`, so core 8 overwrote core 0's published page-table root and the page-table free gate could free a table in use; `TTBR_TRACK_CORES` is 16
- `VOLUNTARY_SCHEDULE` was indexed `core % 8`, so cores 8-15 shared the reschedule flag with 0-7; `MAX_CORES` is 16

### docs/archive/AARCH64_SMP_HOOKS_RACE.md
- At `SMP>=2` the AArch64 self-test image intermittently panicked `ExceptionHooks not registered` because `kernel_main` brought the secondaries up before `exceptions::register_hooks`, so a secondary's first tick called `hooks()` on an empty cell; `secondary_shared_start` now waits on `BSP_IRQ_READY` (opened by `open_secondary_irq_gate()` after hooks, `exceptions::init` and `timer::init`) before it unmasks anything

### docs/archive/AMD64_TLB_STUCK_MMAP_REGIONS.md
- `Process::mmap_regions` had no shootdown assist, so a BKL-free `/proc/<pid>/maps` read (`fd::pid_map_rows`) spun IRQ-masked on it while a `munmap` sender held it in `wait_for_acks`, and a multi-threaded `claude` wedged the whole ryzen (no ssh, no ping, no watchdog); it is an `AssistedSpinlock` now (the sibling of the `as_lock` fix)

### docs/archive/KVM_BKL_EXIT_HANDLING_AND_BULK_WEDGE.md
- A service guest's exits were handled with the BKL held, so two vCPU groups on two cores serialised on it (relay bulk 8-11 MB/s against 14-17 MB/s for one vCPU); the `serve` loop now runs inside one dropped-BKL window with lock order device lock -> BKL, taking the BKL only for non-RAM `HostDisk` I/O, the stop check's foreign-pid lookup and `yield_now`'s own switch.

### docs/archive/KVM_CPU_ACCOUNTING.md
- `/proc/stat` reported cpu0 100 % busy with an idle guest: `allow_tick` halted inside the calling task without crediting the halted time (`idle_loop` already did), so a core whose only task halts that way read fully busy; TSC measurement showed 12-13 % and `allow_tick` now credits its halt.
- A task spinning on the hypervisor's device lock while holding the BKL deadlocked against a holder that needed the BKL back (found with on-demand cores, `smp::ensure_started`); `lock_dev` now drops the BKL between attempts.

### docs/archive/AMD64_YIELD_POLLER_SHOOTDOWN_DEAF.md
- A kernel thread polling by yielding with the BKL held never serviced its shootdown mailbox (ring 0 runs with `IF` clear), so a TLB shootdown stuck; `yield_now` services it first

### docs/archive/UNREGISTER_PRINT_BKL_HOLDS.md
- A temporary diagnostic print in `unregister` ran once per thread exit under the BKL and produced most `[BKL] stuck` lines under thread churn; it is rate-limited, and the hooked path tags its holds

### docs/archive/M5C_BKLFREE_EL0_SCHEDULER_DEADLOCK.md
- A kernel thread held the BKL across a cooperative wait loop while a peer needed it to un-strand a BKL-free-stolen child: a cross-core circular deadlock; waits drop the BKL (`idle_halt`)
- The residual livelock came from the unfair test-and-set BKL; `KernelLock` became a FIFO ticket lock

### docs/archive/AKUMA_MULTIARCH_ATTEMPT_0.md
- A kernel thread that yields kept the BKL across the switch on the hooked path, so two yielding waiters on one core wedged the other; `x86_yield_now` hands the lock off

### docs/archive/TYPE_SAFETY_DEFECTS_2026_11_17.md
- xHCI `KEYS` deadlocked one core (unmasked reader preempted onto the pump spinning on the masked producer's lock); now an `IrqSpinlock`

### docs/archive/FD_TABLE_SHOOTDOWN_DEADLOCK.md
- A core spinning on a process's fd-table lock with interrupts masked never acknowledged a TLB shootdown, while the core holding the BKL waited for that acknowledgement forever (a 4-core Firefox guest froze); the fd-table locks now service pending shootdowns while they spin.

### docs/archive/UNSAFE_BOUNDARIES.md
- `OnceCopy::set` let two concurrent setters both pass its load before either stored (torn or second write); it now claims the cell with a compare-exchange and readers see only `READY`.

## Networking (147 fixes, 52 docs)

### docs/archive/CLOSED_SOCKET_NO_RESET.md
- A socket closed with unread data never reset its peer (`abort()` and removal in one step), whose `write` blocked for ever; the reset is sent, and before the socket goes.
- A send on a connection the peer had reset waited for ever, or returned `EAGAIN` for ever; it returns `EPIPE`.
- `httpd` served one connection at a time, so a silent client or a large download held up all others; those go to a forked child.
- Sockets from `accept` had 16 KiB buffers whatever `tcp_wmem` said; a listener's pool gets up to 256 KiB each.

### docs/archive/TCP_RECEIVE_WINDOW_16K.md
- Every TCP socket had a 16 KiB receive buffer, so a download got at most one of those a round trip (0.22 MB/s at 58 ms); sockets from `socket(2)` get up to 4 MiB from a budget on amd64.
- `SO_RCVBUF`/`SO_SNDBUF` were accepted and ignored and `getsockopt` always said 128 KiB; they now set and report the real buffers until the socket connects.
- A full wifi transmit queue dropped what TCP sent beyond it (an upload with a 512 KiB buffer: 0.4 MB/s); the stack now waits for room.
- The MT7925 driver took frames off the queue with no transmit token free and lost them; it asks first.
- The 32-frame loopback ring dropped frames when full, stalling two of four parallel local connections for a second at a time; it refuses instead.
- Connecting to the machine's own LAN address failed, from the host and from boxes; those frames now go round the loopback ring.

### docs/archive/LISTENER_SHUTDOWN_ACCEPT_HANG.md
- A listener shutdown left blocked `accept` waiting and let later accepts proceed; shutdown wakes its waiters and accept refuses a terminal listener.

### docs/archive/MSG_ERRQUEUE_ATE_DATAGRAMS.md
- `recvfrom`/`recvmsg` ignored `MSG_ERRQUEUE` and returned the next datagram as an error report; libslirp asks before every UDP read, so QEMU's user-network DNS answers were consumed and dropped. Now `EAGAIN`.
- `alloc_net_bounce(0)` returned a 1-byte buffer, so a zero-length inet or AF_UNIX `send` sent the byte after the caller's pointer (every slirp TCP stream began with a stray byte: HTTP 400, TLS failure); length is now capped at the request.
- The same buffer made a zero-length inet `recv` consume one byte and write it past the caller's buffer.

### docs/archive/WIFI_QUEUE_SIZES.md
- yoga7 downloads fell from ~700 to ~250 KiB/s with `frame TX ring full`: the 16-frame queues between the MT7925 driver and the stack and its 64 TX tokens were too small for one TCP window; now 128 of 256 frames and 256 tokens (`wifiq=`, `wifitx=`).

### docs/archive/WIFI_RX_STALL.md
- Connected MT7925 receive silence with continuing TX had no recovery deadline; a tested 30-second watchdog now records source 5 and retained rings and starts normal rejoin.
- Passive MT7925 scan requests left dwell and timeout zero; request 120 ms per channel and an explicit whole-plan timeout, covering DFS 56/60 without probes.
- MT7925 scan work made the outer lap stale and produced false daemon-stalled warnings; track inner progress for the stale check.
- Local MT7925 leave printed AP deauthentication despite source 1; log the shared recorded source and remove the misleading sentence.
- Wi-Fi debug copied terminal instructions and noisy prefixes into filtered kernel/log sections and omitted DNS; clean CSI/OSC/control bytes before filtering and slice mixed lines at their first tag.
- Shared route text and Wi-Fi debug hardcoded eth0 for the amd64 Wi-Fi NIC; opt in to a named route formatter from the selected NIC and use that name in the report, preserving AArch64 output.
- The 24-entry scan table was first-come and swept 2.4 GHz first, so a crowded 2.4 GHz band hid every 5 GHz access point and the station retried one unanswering AP for 25 minutes (boot 80); a full table now evicts its weakest entry not of the wanted network (`akuma_wifi::status::admit`, MT7925 and rtw89), and the table holds 256 (statics, in-place rendering, 48 KiB snapshots).

### docs/archive/AKUMA_PING_AND_PROC_NET.md
- Implement IPv4 raw ICMP and datagram ping sockets through the shared socket, fd, readiness and wait paths, including loopback replies and receive TTL.
- Expose the live default route and connected subnet through Linux-format `/proc/net/route` on both kernels.
- Make `/proc/net/arp` discoverable with the Linux header and explicitly document that smoltcp's private cache cannot be enumerated.
- Expose DHCP lease/server/DNS state and existing lifecycle counters through `/proc/net/dhcp`, clearing lease facts on deconfiguration.
- Replace the prior default route on every DHCP ACK, including ACKs with no router, so an omitted router cannot leave a stale gateway active.
- Let a caught, unmasked SA_RESTART SIGALRM reach its handler during an ICMP receive, fixing BusyBox -W hanging on an unanswered ping without changing TCP/UDP wait policy.


### docs/archive/WIFI_DROPS_TRACE.md
- The Wi-Fi missing-network grace timer follows the observed SSID/connect generation and resets on submission, so a manual connect completed between manager polls cannot inherit an expired timer and be switched away from immediately.
- MT7925 accepts broadcast deauthentication/disassociation from its associated AP in the handshake and idle paths instead of waiting for a later beacon-loss event.

### docs/archive/YOGA7_WIFI_PREFER_5GHZ.md
- yoga7 joined its home network on 2.4 GHz (ch 11), where the link stopped transmitting, because the join's one scan missed the 5 GHz AP on DFS ch 56; nothing looked again while a 2.4 GHz candidate existed. Fixed by a per-network `prefer_5ghz` switch (default on, `connect ... band=any` turns it off) and `Reconnect::wants_5ghz_rescan`, which rescans up to twice before settling for 2.4 GHz

### docs/archive/AKUMA_WASM_RUNTIME_SEAM_AND_PORTS.md
- Local ports came from two counters in `akuma-net` (plus a third in the wasm kernel), and `smoltcp_net::init` seeded only the one used by the in-kernel `tcp_connect`, so DNS, `bind(0)`, `connect` and UDP sends always started at 49152 despite the comment claiming otherwise, and the two counters could hand one port to two sockets. Fixed by one public `socket::alloc_ephemeral_port` that `init` seeds through `seed_ephemeral_port`

### docs/archive/KVM_RELAY_SYN_STALL.md
- The KVM host relay wedged on the ryzen under overlapping sessions: a forward slot reused one source port for every connection and the gateway's TCP sent its SYN once (no retransmit), so a guest holding the previous connection on that tuple never answered, the slot stayed `connecting`, the listen backlog filled and the port refused. Fixed with a rotating source-port generation per slot and a SYN retry (4 s) that gives up by resetting the client (`Gateway::fwd_reopen`, `relay.rs`); the SYNs a first 1.5 s retry chased were slow, not lost

### docs/archive/UDP_REPLY_WAIT_TIMER_STORM.md
- `nc -u -w 2` hung after a UDP reply: the blocking-recv wait loop (`net_blocking_relax` -> `allow_tick`) halted without ever running the wake pass, so a sleeper with a past deadline stayed `WAITING`, `lapic::arm_deadline` armed a 1-count one-shot every lap and the core spun at interrupt rate with the sleeper starved. Fixed by yielding when `wake_is_due`

### docs/archive/AKUMA_NET_SPLIT.md
- `VirtioSmoltcpDevice::receive` built its tx token as `unsafe { &mut *(&raw mut *self) }` while the rx token was live, so two `&mut` to the same device existed at once — UB by the language's rules independently of whether the NIC raced them. The fix is a reorder, and works because `take_rx_frame` returns a raw pointer whose provenance is the BSS frame arena rather than `self`; `LoopbackAwareDevice::receive` had already solved the same problem 200 lines below
- The frame-slot accessors (`rx_buf`, `tx_buf`, `loopback_buf`) were `unsafe fn` whose stated contract was `slot < RING`, computing `base.add(slot * LEN)` with nothing enforcing it — a slot index that desynchronised from its ring wrote past the array into whatever BSS followed, with no fault and no counter. Replaced by `FrameArena::slot_ptr`, which bounds-checks and returns `None`, plus a per-slot borrow flag so a second exclusive borrow is refused rather than aliased
- `MsgHdr` was 56 bytes with only 52 named, the one struct in `akuma-syscalls-linux` carrying *implicit* padding, so the layout test's `transmute` to `[u8; 56]` read four uninitialised bytes. `sys_recvmsg` is safe today only because `read_user_into` overwrites all 56 from user memory first — a property of one call flow, not of the type. Fixed by naming the tail (`_pad3: u32`, no size or offset change) and pinned with a `const` assertion
- `is_valid_handle` transmuted smoltcp's private `SocketHandle` to an index and bounds-checked it against `MAX_SOCKETS`, which covers only one of the two ways `SocketSet::get_mut` panics: an in-range handle whose socket had already been freed by the `pending_removal` sweep reached `None` and panicked, and this kernel's `#[panic_handler]` calls `halt()` — every core stops. Replaced by a membership test against the live socket set, which needs no transmute and catches both

### docs/archive/LONG_ROAD_TO_REDIS_PART_2.md
- `sys_pselect6` passed `None` for its waker, alone among the three poll syscalls, so `select(2)` could only ever wake on the 10 ms `BLOCKING_POLL_INTERVAL_US` tick however fast the peer answered — cargo's vendored libcurl compiles the `select()` branch, so every cargo network wait rode the tick while `poll(2)` callers were woken immediately
- `sys_pselect6` had no `should_interrupt_blocking_syscall()` check, which `epoll_pwait` and `ppoll` both had: a process blocked in `select()` could not be interrupted by Ctrl-C or `kill`, and `alarm()` + `select()` slept through its own signal (the unfixed kernel slept the full 300 ms timeout and returned 0 instead of `EINTR`)
- `dup`/`dup3`/`fcntl(F_DUPFD)` matched only 4 of the 6 `FileDescriptor` variants then `_ => {}`, so `dup(eventfd)` and `dup(rump_socket)` produced unreferenced aliases and the first `close()` destroyed the object under the survivor; the three drifted copies were deleted for one `akuma_exec::process::clone_fd_refs`, shared with `clone_deep_for_fork`
- The `[epoll] ctl` trace in `src/syscall/poll.rs` was **ungated** while every neighbouring trace sat behind a compiled-`false` flag, so it printed on every `epoll_ctl` ADD/MOD — ~40 bytes out the emulated 16550 at one MMIO trap per byte, on the request path, and 99.3 % of a running guest's console output. Gating it took a redis 8.8.0 UNIX-socket round trip from 303 µs to 41 µs; 14 further per-operation traces (`socket`, `connect`, `sendto`, `setsockopt`, unix-socket and timerfd/eventfd creation) were gated with it

### docs/archive/REDIS_ROUND_TRIP_CEILING.md
- Akuma emitted a bare ACK **and** the response for every request — 1.97-2.00 TX packets per RX packet in every `[NICSTAT]` window, at every core count and on both branches — because `socket.set_ack_delay(None)` disabled delayed ACK outright rather than tuning it. Removing the duplicate ACK is **+43 %** on the round-trip ceiling

### userspace/sshd/docs/PROCESS_PER_SESSION.md
- `MAX_BACKLOG = 8` (`crates/akuma-net/src/socket.rs`) was a hard ceiling on **simultaneous connection arrivals**, not the soft hint `listen(2)`'s backlog is on Linux: this stack has no SYN queue, a listener *is* a fixed pool of pre-created sockets sitting in `Listen` that `socket_accept` replenishes one at a time, so arrivals past the 8th got a RST regardless of how fast the server accepted. Every caller's requested backlog was silently clamped to it (`libakuma`'s `TcpListener::bind` asks for 128). Measured on devbox-smoltcp/SMP=4: 8/8 connections clean, 12/16, 17/24 before; 16/16 and 24/24 after. Raised to 32 behind the default-on `many-sessions` feature, which also lifts the smoltcp socket table from 32 to 128 on `small-sockets` builds — a 32-deep backlog is meaningless against a 32-socket budget. `kernel_profile_extreme` overrides both back down, so the 4 MB floor is unaffected

### docs/archive/NETWORKING_POLLING_AND_ACK_FIXES.md
- 1: smoltcp 10ms delayed ACK (primary throughput killer)
- 2: `poll_input_event` syscall argument order mismatch
- 3: main loop always yielded regardless of work done
- 4: `wait_until` only polled once per iteration
- 5: no poll after recv/send
- 6: `top`'s first-frame CPU calculation

### docs/archive/EPOLL_EL1_CRASH_FIX.md
- Fix 1: EL1 data-abort recovery with landing pad
- Fix 2: epoll cleanup missing on explicit `close`
- Fix 3: eagerly-allocated (non-lazy) stack region caused stack-overflow SIGSEGV
- Fix 4: EpollFd incorrectly inherited across fork
- Fix 5: `EPOLL_CLOEXEC` not honored

### docs/archive/MULTIKERNEL_NETWORKING_EXPERIMENT.md
- Reply latency bounded by the timer tick
- Stage 2 (B): kernel `copy_to_user` fault on curl's lazy receive-buffer page truncating DNS replies
- Fixed (D): kernel RX-DMA truncation for frames >~586 bytes
- `--service` fallback recursion — herd forking itself repeatedly, exhausting a fixed resource

### docs/archive/SMOLTCP_MIGRATION_CHALLENGES.md
- Shared `SocketSet` conflict between VirtIO and Loopback interfaces dropped local packets
- Ephemeral port blindness — `connect` passed port 0, smoltcp doesn't auto-allocate
- Waker misses — `TcpStream::read`/`write` returned Pending without registering a waker
- DHCP deconfiguration flakiness — no static-IP fallback when QEMU's Slirp NAK'd the lease

### docs/archive/VIRTIO_RECEIVE_FIX.md
- Bug 1: receive buffer never posted to the VirtIO device
- Bug 2: VirtIO net header not stripped from the receive buffer
- Bug 3: incorrect Ethernet MTU

### docs/archive/USERSPACE_NETWORKING_SUCCESS.md
- `TcpSocket` moved after `accept()`, corrupting it — fixed by boxing immediately
- Empty responses — `socket.abort()` called before data transmitted

### docs/archive/DHCP_LOOPBACK_TEST_FIX.md
- DHCP loopback test root-cause fix

### docs/archive/LOOPBACK_ARP_RATE_LIMIT_BUG.md
- Loopback test crash — smoltcp global ARP rate limiter

### docs/archive/MEOW_OLLAMA_TIMEOUT_FIX.md
- meow↔ollama connection timeout root cause fix

### docs/archive/SOCKETSET_EXHAUSTION_FIX.md
- `SocketSet` exhaustion panic — fixed-size borrowed slice panicked instead of growing/handling gracefully

### docs/archive/TCPSTREAM_CORRUPTION_FIX.md
- `TcpStream::read` corrupted pointer causing a recurring EL1 data abort

### docs/archive/VIRTIO_MMIO_LEGACY_TO_MODERN.md
- `force-legacy` incorrectly defaulted to true, masking the modern VirtIO MMIO v2 path


### docs/archive/SOCKET_DELAYED_FIRST_BYTE_HANG.md
- A TCP socket still in `SynSent` was reported read-closed — `is_active() && !may_recv()` is the same pair a peer's FIN produces, so a *connecting* socket raised `EPOLLIN`+`EPOLLRDHUP` and a non-blocking `recv` on it returned `Ok(0)`; a tokio/hyper client that polled inside the one-round-trip SYN window concluded the connection was dead and parked forever **without ever sending its request** (~1 run in 3 at a 64 KiB POST body), fixed by gating both predicates on `tcp_reached_established`
- Blocking TCP `read`/`recv` was capped at an undeclared 30 s (and `write`/`send` at 5 s), returning `ETIMEDOUT` at a deadline no client had set — a 35 s-delayed response died at 30069 ms, and it killed **mid-stream** reads just as readily (a 40 s idle after a good first chunk died at 30125 ms), so the symptom was never specific to the first byte; both now block indefinitely unless the caller sets a timeout
- `SO_RCVTIMEO`/`SO_SNDTIMEO` were accepted by `setsockopt` and silently discarded, with no `getsockopt` arm at all, so a 2 s read timeout actually fired at 30041 ms (the cap above) and the client could not detect the loss; now a real per-socket `struct timeval` with POSIX zero-means-block-forever, `EINVAL` on a malformed value, and a working 16-byte readback
- The `EPOLLET` **write** edge was never re-armed — `epoll_on_fd_drained` reset `EPOLLIN` and had no `EPOLLOUT` counterpart — so a client that filled the 16 KB transmit buffer and waited for `EPOLLOUT` could wait forever; intermittent because `epoll_pwait` drives `smoltcp_net::poll()` at the top of its own loop and usually flushed the buffer before `can_send()` was ever *observed* false. Added `epoll_on_fd_write_blocked`, called from `sendto`/`sendmsg`/`write` on every short write and every `EAGAIN`

### docs/archive/PIPE_EPOLLOUT_EDGE_NEVER_REARMED.md
- `sys_write`'s pipe arms (`PipeWrite`, the pre-table `UnixSocket` pipe pair) re-armed the `EPOLLET` `EPOLLOUT` edge on no short write, so a tokio writer that filled a pipe (tokio clears write readiness on `0 < n < len` and never writes again to see `EAGAIN`) waited forever on an empty pipe; codex stopped mid-frame writing a cell request into its code-mode host's stdin and its keepalive killed the host 40 s later; fixed by calling `epoll_on_fd_write_blocked` on every short write and `EAGAIN`, as the TCP arm does
- `unix_send_anc` had the same gap for AF_UNIX stream sockets and their pre-table pipe path (no re-arm on a short write or a non-blocking `EAGAIN`); fixed the same way

### docs/archive/TOKIO_PIPE_EPOLL_HANG.md
- `PipeRead` ignored `O_NONBLOCK` and blocked instead of returning `EAGAIN`, and a pipe's `EPOLLET` `EPOLLIN` edge was never re-armed on read/EAGAIN (nor was `EPOLLHUP` ever reported once the last writer closed), so any edge-triggered reader (tokio/mio, and therefore `nca`) that drained a child's stdout then went back to `epoll_wait` for EOF hung forever, looking like a healthy-but-stuck process; fixed by honoring `fd_is_nonblock` in `PipeRead`'s `sys_read` arm and calling `epoll_on_fd_drained` on every pipe read and `EAGAIN`, plus reporting `EPOLLHUP` once the last writer is gone
- The `Stdin` arm of `sys_read` had the identical two defects (no `O_NONBLOCK` check, no `epoll_on_fd_drained` re-arm), independently and never carried over from the `PipeRead` fix above — since `nca`'s keystroke path also goes through edge-triggered epoll (crossterm's default `mio` backend) on fd 0, a read after draining one keystroke blocked inside the syscall for the full idle gap until the next one arrived, manifesting as multi-minute input freezes; fixed the same way, mirroring the `PipeRead` fix in the `Stdin` arm

### docs/archive/AKUMA_NET_ISSUES.md
- No virtio-net RX interrupt was registered at all (`src/main.rs` enabled only the timer IRQ) because `gic_v3::enable_irq`'s SPI arm only wrote `GICD_ISENABLER`, whose reset state is Group 0 while the kernel only enables Group 1 — an SPI configured that way never reaches the CPU; every packet wait therefore fell back to the 3 ms timer tick (measured 4.9-5.2 ms average park); fixed by programming `GICD_IGROUPR`/`GICD_IPRIORITYR`/`GICD_IROUTER` before `GICD_ISENABLER`
- An SPI is delivered to one core only, so a `blocking_relax` waiter halted on a different core never saw the NIC's interrupt and slept to the next tick regardless; fixed by broadcasting the scheduler SGI from `nic_irq_handler`, rate-limited by a `NIC_WAKE_PENDING` doorbell coalescer so a burst rings once per drain instead of once per packet (median request latency 2,148us → 645us)
- Socket slots exhausted under a round-trip HTTP workload (26% connection errors at ~175 req/s) — a closed socket sat in `pending_removal` until TCP teardown or the 30s `SOCKET_GC_TIMEOUT_US` expired, and connection-per-request traffic retired sockets faster than that GC allowed; fixed with pressure-driven socket reclaim (26% errors → 0%)
- The netpoll drain re-armed the NIC doorbell (`NIC_WAKE_PENDING.store(false)`) *after* draining, not before — a packet arriving between the last `poll()` returning false and the re-arm found the doorbell already set, so the interrupt handler raised no broadcast and the packet's wake was then erased by the re-arm, leaving every core to sleep to the next tick; fixed by re-arming before the drain instead of after (+65% req/s, p99 2.3x-2.7x tighter, p50 to Linux parity)

### docs/archive/CARGO_CRATES_IO_CONNECT_FAIL.md
- `sys_pselect6` never wrote the caller's `exceptfds` set back, so any `select(2)`-based caller reading it after a call saw whatever was passed in as still set; the nightly musl toolchain's vendored libcurl (built without `HAVE_POLL`) uses the `select(2)` branch and puts a connecting socket in `exceptfds` to watch for `POLLPRI`, so `FD_ISSET` stayed true, libcurl synthesised a false `POLLPRI`, mapped it to `CURL_CSELECT_ERR`, and discarded sockets that had already reached `Established` with `SO_ERROR == 0` — `cargo fetch`/`build` looped on "spurious network error" forever; fixed by zeroing `exceptfds` on both the ready and timeout path (`src/syscall/poll.rs`)

### docs/archive/SMOLTCP_STALE_CONNECTING_HANDLE_PANIC.md
- `socket_close` queued a closed socket in `pending_removal` for GC but never purged it from `net.connecting` (the list `poll()` uses to enforce the non-blocking-connect timeout), so a socket closed while still `SynSent` sat in both lists at once; the next `poll()` freed its `SocketSet` slot via the `pending_removal` sweep, then the `connecting` sweep immediately after dereferenced the now-freed handle and smoltcp panicked unconditionally — deterministic for any non-blocking `connect()` closed before the handshake finishes, not a rare race; fixed by purging the `connecting` entry in the same step `socket_close` queues the handle for removal

### docs/archive/UNIX_SOCKET_IMPROVEMENTS.md
- `SHUT_RD` on a unix socket returned 0 immediately instead of draining already-buffered bytes first, silently discarding a complete message the peer had successfully sent (Linux returns the buffered bytes, then EOF)
- `UnixTable::pair` never set `peer_creds`, so `SO_PEERCRED` reported pid 0 for both ends of every `socketpair`, breaking any daemon that identifies its peer by pid
- `bind` on a unix socket path created a plain regular file (`mode=0o100644, S_ISSOCK=false`) instead of a real socket node, so a client that checks `S_ISSOCK` before connecting — the normal thing to do — refused to talk to a working socket; fixed by adding `S_IFSOCK`/`EXT2_FT_SOCK` and a real `create_socket_node` path
- `socket(AF_UNIX, ...)` returned `EAFNOSUPPORT` inside a `stack=rump` box because `rump_proxy` intercepted every socket-family syscall and forwarded it to NetBSD's sysproxy, which has no AF_UNIX; fixed by letting AF_UNIX fall through to the native path (a unix socket has no wire, so this doesn't weaken the proxy's network-isolation guarantee)
- `recvmsg`/`getsockopt`/`setsockopt` on a unix socket answered `ENETDOWN` on the rump-only build because the syscall-ungating list missed those three, so a unix socket got a *network* error for having no network
- the rump-only devbox target had not compiled for some time: four `#[cfg(feature = "smoltcp")]` gates were lost, the worst in `akuma-net/src/lib.rs` where a doc comment and a `pub use` inserted between the attribute and `pub mod smoltcp_net` silently relocated the gate onto the re-export, producing 40+ "unlinked crate `smoltcp`" errors from `scripts/build_devbox.sh`; all four gates restored

### docs/archive/AKUMA_AMD64_NETPOLL_LAPS_ZERO.md
- the SNTP retry rate limit was armed **inside `sync_tick`**, so a *failed* boot-time `sync_via_sntp` left `NEXT_RETRY_US` at `0` and the netpoll daemon's very first lap re-attempted it for the full 2.5 s timeout against a 2.0 s test budget — the check could not pass on any machine whose boot SNTP failed, which read as a starved daemon and a scheduler bug
- `NETPOLL_LAPS` was one counter, bumped last in the loop, answering four different questions; the check is split into "the daemon is being scheduled" (entered) and "the daemon completes laps" (throughput)
- `multiboot2.rs`'s `boot_to_init` called `spawn_netpoll()` unconditionally after the suite had already spawned one, so **every full-suite bare-metal boot ran two netpoll daemons** for the life of the machine, each calling `smoltcp_net::poll()` on its own core — the concurrent kernel-stack access that deadlocked a spinlock in `AKUMA_FIRECRACKER_AMD64.md` §3.30, arranged permanently

### docs/archive/AKUMA_SELF_HEALING_PORT.md
- `resolve_host` (Akuma-private syscall 300) had no amd64 dispatch arm, so every `no_std` TLS fetch failed at `DNS resolution failed` while `busybox wget http://…` resolved the same name fine through musl's own resolver
- the kernel DNS client sent every query to `10.0.2.3`, QEMU usermode's fixed proxy — correct for every VMM and a black hole on bare metal; it reads the configured resolver now
- a single-resolver client has no way past an uplink resolver that answers some names and NXDOMAINs others (measured: this box's resolver NXDOMAINs `example.com` while resolving `pool.ntp.org`); `resolve_a` walks the configured server then `1.1.1.1` and `8.8.8.8`, moving on for a timeout *or* an NXDOMAIN/SERVFAIL/empty answer
- `clock::sync_via_sntp()` ran exactly once, right after `settle_for_dhcp`, so a lease that was not ready in time or one lost datagram left the machine at the epoch **forever** — which makes every TLS certificate not-yet-valid and `apk` report `server certificate not trusted`; `sync_tick()` retries from the netpoll daemon, rate-limited
- scrolling the framebuffer console redrew a near-full screen per printed line, which on a television reads as a tear sweeping down the picture; mitigated by scrolling 8 rows at a time (the real fix, a RAM shadow or a WC-aware block copy, is still open)

### docs/archive/AKUMA_AMD64_DNS_CONNECTED_UDP.md
- `sys_socket` masked `SOCK_NONBLOCK`/`SOCK_CLOEXEC` out of `type` and never applied them, so every amd64 socket was blocking however it was asked for (the self-test also asserts a plain socket is *not* marked, or it would pass on a kernel that marks everything)
- `sendto(…, NULL, 0)` on a **connected** UDP socket fell through the `dest_addr != 0` guard into the TCP sender and came back `EBADF` — which tells c-ares its own descriptor bookkeeping is wrong rather than that a send failed — while `write(2)` on the same descriptor worked, because glue has always consulted `udp_default_peer`; the no-peer case answers `EDESTADDRREQ` now, as Linux and glue both do
- `getsockname` was `ENOSYS` on amd64 — not missing code but a missing `syscall_table!` row for a call glue had implemented for as long as AArch64 has had sockets
- `getpeername` was `ENOSYS` for the identical reason; both now route to glue's `dispatch_getsockname`, which serves AF_UNIX too

### docs/archive/AKUMA_AMD64_MEOW_TLS_STALL.md
- amd64's `NetRuntime::blocking_relax` was a plain `yield_now`, which opens a short pause window, **re-takes the BKL** and switches with it held — so a socket waiter with nothing to do sat on the lock the netpoll daemon needed, the wedge `akuma-net`'s park arm names in its own comment; pointed at `sched::allow_tick` (drop the lock, `sti; hlt`, take it back), zero `[BKL] stuck` lines in a 4-vCPU boot that previously stormed
- the first version of that fix called `allow_tick` unconditionally, and it falls back to `sti; nop; cli` — **keeping the lock held** — when the LAPIC timer is stopped, which is exactly the boot path's state while SNTP resolves `pool.ntp.org`; the box came up serving nothing with one owner stuck forever, so the shipped version tests `timer_running()` and falls back to `yield_now`

### docs/archive/AKUMA_AMD64_STREAM_END_STALL.md
- the RTL8169 receive-stall watchdog armed off a lap count (`STALL_LAPS = 2_000_000`, calibrated when the poll loop busy-spun); once `netpoll_daemon` gained its one-tick idle park an idle lap runs ~100 times a second, so the horizon had silently become **5.5 hours** and the recovery could not fire after boot — it is wall-clock now (`STALL_QUIET_US`), measured from the last frame actually taken off the ring, with the lap count kept only as the pre-clock fallback
- `meow` ended a stream only on the SSE `[DONE]` sentinel, which is the 14-byte chunk that arrives late; it now also ends on a non-null `choices[0].finish_reason`, so the answer completes before the late chunk is due (`nca` cannot be fixed this way — hyper fails below SSE, at the chunked-body layer)

### docs/archive/AKUMA_NET_BIND_NO_ADDRINUSE.md
- `socket_bind` never checked the table for a live socket already on the port, so three processes each got their own smoltcp listener on `127.0.0.1:7700` and meow's bind-race hub election had no single winner; now `EADDRINUSE` per protocol namespace (TCP and UDP separate, port 0 exempt), on both kernels

### docs/archive/AMD64_SMOLTCP_STALE_HANDLE_KILL9_WEDGE.md
- `kill -9` on a multi-threaded socket user left a sibling parked in `wait_until` holding a raw `SocketHandle` that `poll()`'s GC then removed, and smoltcp's `SocketSet::get` panics on a dead handle — a dark box on bare metal; ~20 raw sites in `socket.rs`/`udp_api.rs` now go through guarded `tcp_get`/`udp_get` accessors, pinned by five host tests

### docs/archive/AKUMA_AMD64_EPOLLET_REARM_KOT_WEDGE.md
- `accept4` (x86_64 288) had no ABI row; added, applying `SOCK_NONBLOCK`/`SOCK_CLOEXEC` to the accepted fd and `EINVAL` for unknown bits
- amd64's own `sendto`/`recvfrom`/`sendmsg`/`recvmsg` (`crates/akuma-kernel-amd64/src/sock.rs`) never re-armed `EPOLLET` the way glue's paths do, so every tokio program — Rust `std` reads with `recv` and writes with `send` — got one edge per connection and a `kot` node went deaf within minutes; re-armed on drain/`EAGAIN` and on a short write, plus the listener on an `accept4` `EAGAIN`

### docs/archive/AKUMA_NET_LOOPBACK_BIND_EXPOSED.md
- `bind()` kept only the port (`KernelSocket` had no field for the address) and every listener was a smoltcp `addr: None` endpoint, so a socket bound to `127.0.0.1` accepted connections to the NIC's address — herd's unauthenticated control socket on `:7117` answered from the LAN on all three boxes; `KernelSocket` carries `bind_ip` through every listen and UDP bind, `EADDRINUSE` compares addresses, and an address the interface does not own is `EADDRNOTAVAIL`
- the one smoltcp `Interface` owns `127.0.0.1/8` and `LoopbackAwareDevice::receive` handed up whatever the NIC delivered unchecked, so a frame from the wire addressed to `127.0.0.1` was accepted as local (Linux drops it as a martian); `receive` drops and counts external frames that match `is_loopback_frame`, at most 16 per call so a flood cannot hold `NETWORK` for a whole ring

### docs/archive/WIFI_FUZZ_AND_LOSSY_SIM.md
- `eapol::Key::parse` cut the frame to the sender's 802.1X body length and then indexed bytes 97–98, so a body length under 95 panicked the kernel from a single data frame to the station's address (message 1 carries no MIC, so anyone in range can send it); the cut frame must still hold a header
- `trace_tcp` in `rtw89_sta.rs` sliced the packet to the IPv4 total length and then `p[12..20]`/`p[ihl..]`, so a total length under the header panicked the kernel from any peer on the LAN; bounds-checked
- the supplicant recorded the replay counter on message 1, which has no MIC, so one spoofed message 1 with a large counter made every real frame after it "replayed" until the access point deauthenticated (241 of 300 simulated joins lost); only MIC'd frames move the counter now (802.11-2020 12.7.2)
- a single candidate key meant one spoofed message 1 between the real message 1 and message 3 replaced the nonce and failed message 3's check (114 of 300 still lost after the counter fix); a ring of the last four `(ANonce, PTK)` candidates matches message 3 by nonce
- message 1 derived its PTK into the one field the group-rekey and retransmitted-message-3 paths verify with, so any message 1 after the keys were in left the station unable to verify the AP's next frame; the installed key now changes only when a message 3 verifies under a candidate
- `idle()` ignored a pairwise rekey (`Action::Complete` for a new handshake), so a network that rekeys the PTK deauthenticated the station every time and forced a rejoin plus a new DHCP lease; `Complete` carries `fresh`, `idle()` answers message 1 under the installed key and installs fresh keys by replaying `JOIN4` (simulated under 40 % loss, not yet run on the metal)
- `cmd::write` of a `connect` with an empty SSID emitted two blanks that `cmd::parse` skipped, reading the key as the SSID; the writer refuses an empty SSID
- `wifi auto` treated anything but `connected` as "scan and join", so its `scan` made the daemon sweep all thirteen channels in the middle of the kernel's own rejoin and its `connect` restarted the three-attempt join; `auto_step` waits on `scanning`/`associating` and acts only on `down`/`failed`
- the amd64 kernel never read the CMOS RTC (its header said "this target has no RTC", true of Firecracker and `microvm`, false of metal and q35), so `clock::now_us()` was 0 until SNTP ran and every offline boot dated files 1970 and stamped `dtime = 0` (fsck `Deleted inode has zero dtime`); `akuma-cmos-rtc` decodes it and `clock::seed_from_rtc` seeds the clock before the root mounts
- the RTC was read and never written, so a machine whose CMOS was wrong stayed at 1970 on every offline boot for ever; `akuma_cmos_rtc::write` (SET bit, chip format, century, read-back verified) is called from `report_outcome` on an SNTP success, rate-limited to 11 minutes
- the PVH `no-tests` boot ran `late_init` and went straight to `init` with no `settle_for_dhcp`, `sync_via_sntp` or `spawn_netpoll`, so no SNTP retry, no memory watchdog and no netpoll RX pump; the PVH entry runs the same three calls the multiboot2 entry has had since 2026-09-05

### docs/archive/POST_AMD64_CODE_AUDIT.md
- smoltcp's DNS socket failed on the first `NXDOMAIN` with one configured server (QEMU slirp `NXDOMAIN`s `example.com` while `1.1.1.1` answers) while the hand-rolled `crates/akuma-kernel-amd64/src/dns.rs` walked resolvers; one shared, host-tested `akuma-dns` client walks the resolver list on a timeout or an answer without a record, and `dns.rs` and smoltcp's DNS socket are deleted

### docs/archive/AKUMA_VIRTIO_IN_TREE.md
- the in-tree `NetRaw::send` sent the Ethernet frame verbatim where `virtio-drivers`' `send` had chained a zeroed `virtio_net_hdr` in front, so QEMU read the frame's first 12 bytes as the header: DHCP was never answered and ssh never connected while the disk on the same ring code worked; `send` now chains a static zero header descriptor ahead of the frame

### docs/archive/UNIX_SOCKET_READ_WRITE_BYPASSED_RECORDS.md
- `read`/`write` on an AF_UNIX socket moved raw bytes through the endpoint's pipe and skipped the record queue `recv`/`send` use, so Rust std's exec-failure report over a `SOCK_SEQPACKET` pair was invisible: cargo read EOF as "exec succeeded" (and never took its `@argfile` retry), or the parent's `recv` spun with the BKL held and wedged the guest; both arms delegate to `unix_send`/`unix_recv` when the fd has a table entry

### docs/archive/AKUMA_MULTIARCH_ATTEMPT_0.md
- `socket`/`accept4` argument checks diverged between the kernels (unknown type and flag bits accepted, `EAFNOSUPPORT`/`EBADF` where Linux says `EINVAL`/`ENOTSOCK`); one copy in glue answers as Linux
- AArch64 `accept`/`accept4` never wrote `*addrlen`
- AArch64 `accept`'s `EAGAIN` did not re-arm the listener's `EPOLLET` edge
- `listen(fd, 0)` gave the listener zero handles on AArch64, so it never accepted; the backlog is clamped to 1
- `accept` leaked a dequeued connection when there was no process
- AF_INET `sendmsg` sent and `recvmsg` filled only the first iovec
- `msg_iovlen` was unbounded into an infallible `vec!` (up to 64 GiB); over `UIO_MAXIOV` is `EMSGSIZE`
- UDP blocking `recv` ignored `SO_RCVTIMEO` (a fixed 10 s), and socket timeouts expired as `ETIMEDOUT` instead of `EAGAIN`

### docs/archive/AMD64_SOCKET_WAIT_STARVATION.md
- the main amd64 kernel's socket wait halted without yielding while another thread was READY, and ring 0 is not preempted there: with more waiting threads than cores (loopback echo client, server and reader) the peer a waiter needed never ran until an unrelated timeout, so `tcp_loopback` stalled for 20 s in about 1 boot in 8; `SocketWait::yield_before_relax` now yields when `runnable_exists()`

### docs/archive/FIREFOX_KIOSK_PIPE_LEAKS.md
- `ioctl(FIONREAD)` on an AF_UNIX socket answered 0 regardless of queued bytes.
- A writable `O_TMPFILE` answered `EINVAL`, so callers did not fall back; it is now `EOPNOTSUPP`, Linux's answer for a filesystem without tmpfile.
- Closing a listener leaked both pipes of every queued, never-accepted connection (about 200 pipes per Firefox run).
- Sockets kept alive only by descriptors queued unread on their own receive queues were never freed; a socket's teardown now discards its unread descriptors and a garbage collector frees unreachable cycles.

### docs/archive/AWS_ENA_EC2_ISSUES.md
- ENA CREATE_CQ descriptor layout: the command wrote its fields at the wrong offsets and EC2 rejected it with status 6; fixed against the queue command structs.
- MAX_QUEUES_EXT was parsed with the MAX_QUEUES_NUM layout (wrong version and fields, no separate TX/RX SQ/CQ limits); fixed, with asymmetric-ring host tests.
- `akuma-comconsole` gated `puts` on its own `PRESENT` flag, which only its `init()` set, so glue trace output was silently dropped; both boot paths now init it beside the kernel's serial.
- Base RX completions with BUFFER clear were rejected as `InvalidRxReqId(0)` and DHCP never settled; whole frames are accepted, unexpected request ids still rejected.

## Userspace Apps & Libraries (75 fixes, 29 docs)

### docs/archive/HTTPD_ONE_LOOP.md
- `libakuma::time()` used a private syscall the amd64 kernel lacks and read its error as a time, so `httpd` sent `Date: Wed, 19 Jan 586524`; it falls back to `clock_gettime`

### docs/archive/LFM3_GPU_DECODE_840M.md
- The battery fabric ceiling watched CPU load alone and could throttle a busy GPU while the host slept; powersaved also watches GPU power.
- A rejected HIP launch consumed the pending cache invalidation; the runtime retains it for the next accepted launch.
- A synchronous launch timeout could look successful to `drain`; the runtime propagates the timeout.
- A new HIP process could reuse an arena while earlier launches still ran; startup submits and waits for a queue fence before using it.
- A stuck queue made each later call wait for another timeout; the runtime records the failure and rejects later calls immediately.
- The compiler could reuse a fence value read by a plain copy in a polling loop; the fence load is volatile.
- GPU runtime comparisons could load the same library via an absolute dependency path; `libamdhip64.so` gained a SONAME.

### docs/archive/POWER_EXPERIMENT_YOGA7.md
- `powersaved`'s fabric ceiling opened for a single 100 ms burst lap, holding the yoga7's fabric clock high ~40 % of idle time (package 3.16 W instead of 2.70 W); it now opens only on sustained load (`policy::Fabric`).

### docs/archive/AKUMA_YOGA7_POWER_WIFI_USERSPACE_REVIEW.md
(The review's proposals, landed on `yoga7-power-wifi`, merged 2026-12-01 as `94563890`. Host-tested; not yet checked on the yoga's panel.)
- yoga7 GRUB entries 6 and 7 passed herd an explicit `--service` list without `powersave.conf`, so the enabled `powersaved` never ran on the wifi boots; both entries list it, and the new default entry 0 runs herd with no arguments, so p5's `/etc/herd/enabled` decides
- `powersaved` read `/dev/power` through a helper that sized its buffer from `st_size`, which a character device reports as 0, so it never saw the snapshot; one bounded `read_fd` of the device
- `powersaved`'s dim write opened `/dev/power` with create/truncate flags and reported success after a failed or short `write_fd`; it opens the existing node write-only and requires the full line written
- repeated `stage=` arguments each cleared the staircase, so only the last stage survived, an invalid list silently fell back to the defaults, and `after_ms=` could push the first step past the second; the whole list is validated (distinct times, non-increasing brightness, `after_ms=` before the second step and not combined with custom stages) and a bad one exits 2
- a missing or malformed `idle_ms` in the power snapshot counted as fresh input and undimmed the panel; the lap now reports the error once and leaves the dim alone until a valid sample
- `wifi auto` answered every `failed` with a new scan and connect, resetting the MT7925's own retry backoff, and a profile that failed authentication won every later selection; it waits while the driver reports `retry_pending=yes` and cools a terminally failed profile for 60 s so another can win
- `wifi disconnect` printed success on submission and the next `wifi auto` lap rejoined; it waits for the driver's confirmation and leaves a pause (kept across service restarts and reboots on p5) that `wifi resume` or a successful `wifi connect` clears

### docs/archive/DOOM.md
- SIGSEGV in `R_Init` — `strncpy` stub off-by-one corrupted an adjacent struct field
- `STCFN33 not found` crash — `vsnprintf` didn't handle integer precision (`%.3d`)
- Extreme WAD-loading slowness — re-read entire file per lump instead of mmap-once
- SSH disconnect after ~60s — TCP socket timeout too short
- SSH disconnect after ~120s — server didn't answer SSH keepalive global requests during exec
- Kernel OOM panic during ANSI rendering — unbounded process channel buffer growth
- ANSI art scrolled instead of rendering in-place — raw_mode checked at wrong time
- Syscall mismatch after merge — doom binary built against stale syscall numbers
- SSH log spam during gameplay — `SSH_MSG_CHANNEL_WINDOW_ADJUST` not handled

### docs/archive/SIDEBAND_PARSER_FIX.md
- Sideband pkt-line parser root-cause fix
- Chunked-transfer CRLF consumption bug
- Silent error swallowing in libakuma-tls

### userspace/devtools/scratch/docs/PACK_PARSING_CRASH.md
- Problem 1: trial decompression handled incorrectly
- Problem 2: incorrect bytes-consumed estimation
- Real root cause: stack overflow (FAR address inside the stack guard region)

### userspace/libakuma-tls/docs/ERROR_HANDLING_FIX.md
- Non-streaming HTTP(S) reads silently swallowed I/O errors, returning `Ok` with truncated data
- Streaming `read_chunk` reads returned `StreamResult::Done` for a connection failure, indistinguishable from clean EOF

### userspace/libakuma/docs/ALLOCATOR_MEMORY_FIX.md
- `DeferredFreeQueue` capacity too small (16 slots), leaking old buffers past that count
- Queue only flushed on `dealloc`, so allocation-heavy code (e.g. `scratch clone`) leaked before any deallocation occurred

### userspace/devtools/scratch/docs/GIT_ADD_FIX.md
- Bug 1: `read_dir` returned true for regular files
- Bug 2: incorrect staging count for existing files

### docs/archive/PACKAGES.md
- `pkg install` buffered entire HTTP responses in a kernel-heap `Vec<u8>`, OOM-panicking on large downloads

### docs/archive/SCRATCH_CLONE_DECOMPRESSION_FIX.md
- scratch clone zlib decompression root-cause fix

### docs/archive/SQLD.md
- Duplicate `argv[0]` — shell passed the program path twice in the argument list

### userspace/libakuma-tls/docs/TLS_BUFFER_TRUNCATION_FIX.md
- TLS buffer truncation bug

### userspace/libakuma/docs/POLL_INPUT_EVENT_FIX.md
- Terminal input polling overflow

### docs/archive/LLAMA_CPP_MMAP_PATCH.md
- File-backed mmap KV-cache buffer-type selection gate corrected vs. the original plan (checked after `buft` is resolved)

### userspace/devtools/scratch/docs/CHECKOUT_PERFORMANCE.md
- O(n²) `sys_read` usage during checkout — switched to block-level `read_at`

### userspace/devtools/scratch/docs/MEMORY_LEAK_FIX.md
- Allocator leak — userspace deferred free queue too small during `realloc`-heavy operations

### userspace/devtools/scratch/docs/POSSIBLE_MEMORY_LEAK.md
- scratch memory-leak case, fixed (Feb 5 2026)

### userspace/herd/docs/SIGNAL_EXIT_HANDLING.md
- herd reaped with `waitpid`, which returns `WEXITSTATUS` only, so a service killed by a signal decoded as exit code 0 and took the clean-exit branch — respawning with no `restart_delay_ms`, `restart_count` reset to 0, `max_retries` never consulted and `ServiceState::Failed` unreachable (a service crashing on startup became a hot restart loop); now reaped with `waitpid_status` and classified through the host-tested `herd::exit::classify`, recording `shell_code()` (128+signal)
- `stop_service` called `libakuma::kill`, which hardcodes signal 0 — the kernel's existence probe, never delivered — so herd cleared `svc.pid`, marked the service `Stopped` and left the process running unsupervised while `start_stopped_services` spawned a second copy; now sends a real SIGTERM via the new `libakuma::kill_signal`

### userspace/devtools/meow/docs/MLX_SERVER_TOOL_CALLS.md
- `meow`'s streaming client recognized a completed tool call by a literal byte match, `json.contains("\"finish_reason\":\"tool_calls\"")`, which only matches ollama's compact JSON serializer; `mlx-server`'s spaced `"finish_reason": "tool_calls"` never matched, silently dropping every tool call; fixed via a whitespace-tolerant `json_field_is` helper

### docs/archive/LIBAKUMA_AUDIT.md
- `libakuma::fstatat` passed the raw `&str` pointer with no NUL terminator — the one path-taking wrapper of fourteen that skipped `format!("{}\0", path)` — so the kernel's `copy_from_user_str` walked past the string into adjacent memory (usually harmless, occasionally EFAULT, rarely a different file); its only caller had been pre-terminating by hand, which is now dropped

### docs/archive/PAWS_DUPLICATED_ARGV0.md
- `paws` passed its full argument vector — including `args[0]`, the command name it had already consumed for its own path lookup — straight through to `spawn`, which itself prepends the resolved path as `argv[0]`, so every child process received its own name twice in `argv`; invisible for multicall binaries like busybox (which expect and re-dispatch on a leading applet name) but fatal for `tcc`, which read the duplicate as an input file (`"file 'tcc' not found"`); fixed by `.skip(1)`-ing the command name at all four of `paws`'s spawn sites

### docs/archive/SCHEDULING_INVESTIGATION.md
- `nca`'s `--no-tui` `Repl::run()` (an `async fn`) called reedline's blocking `read_line()` directly with no `spawn_blocking`, monopolizing one of tokio's 4 worker threads for as long as a keystroke was pending and starving every other task scheduled on it (event-fanout, IPC command consumer, subagent consumer); fixed by moving the call onto `tokio::task::spawn_blocking` (`crates/tui/src/repl.rs`)
- `nca`'s TUI event bridge (`spawn_tui_bridge`, `crates/tui/src/tui/bridge.rs`) called a blocking `std::sync::Mutex::lock()` directly inside a `tokio::spawn` task once per event; the render loop held that same lock across its own synchronous `terminal.draw()` pty I/O, so a slow draw blocked the bridge's tokio worker on the lock and the render loop's own input `poll()` — sequenced after its critical section on the same thread — never got reached, producing multi-minute input freezes; fixed by moving the lock-and-mutate onto `tokio::task::spawn_blocking`

### docs/archive/LITTER_TRASHCAN_RYZEN_JOIN.md
- meow's peer probe ran inline on the hub's serve thread with a real request's 5 s I/O budget, so two litters listing each other starved each other's serve loops permanently; probes get 500 ms plus doubling backoff on a silent peer
- meow discarded `start_raft_thread`'s result and printed `raft thread up` unconditionally; the child now sets `RAFT_ALIVE` as its first act and the parent waits for it
- meow's raft thread logged with `format!` through the herd-captured stdout; it writes to its own file through a fixed stack buffer now (`libakuma::FixedBuf` with `safe_write!`)

### docs/archive/LINUX_ABI_SPAWN_FD_LEAK.md
- libakuma's `linux-abi` spawn (sshd's) passed the spawner's open descriptors to every child; the child calls `close_range(3, ~0U, 0)` after its `dup3`s

### docs/archive/AKUMA_MULTIARCH_ATTEMPT_0.md
- herd restarted a service that failed at once every `restart_delay` forever (69 times a minute on `server`); `backoff = true` doubles the delay up to 60 s

### userspace/herd/docs/ISSUES_2026_11_16.md
- `backoff` and `console` accepted `yes` but `boxed` and `oneshot` did not, and `restart` was true for anything except `false`/`0`/`no`, so `oneshot = yes` made a service that restarts forever; `parse_bool` gives every key `true/yes/on/1` and `false/no/off/0`, and anything else keeps the default with a warning (verified on a QEMU guest)
- ` # comment` after a value became part of it, so `restart_delay = 5000  # five seconds` silently gave the one-second default (the README's own `1000 # ms` worked only because 1000 is the default); `strip_inline_comment` drops it on every key except `env`, and a number that does not parse keeps the default and says so (verified live)
- unknown config keys were skipped without a word, so a typo was invisible; they are still skipped, so a newer config loads on an older herd, but with a warning (verified live)
- a `.conf` that could not be read on one reload was left out of the list, so the removal pass treated its service as disabled and stopped it; unreadable files are kept in the list and their services left as they were (not run live)
- every 20 s herd printed `[herd] Reloading config...` and re-parsed every file, so a bad line's warning repeated forever; each service keeps the text it was parsed from, a reload re-parses only changed files and logs `Config changed: <svc>` once (verified live: one line over two quiet reloads)
- `spawn_in_box` hard-coded `cwd = "/"`, so `workdir` on a boxed or `join_box` service and an OCI bundle's `process.cwd` did nothing; it takes `workdir`, else `process.cwd`, else `/` (an unboxed `workdir` was checked live, the boxed path was not)
- when `core_init` was unavailable (every shared-kernel SMP boot) a service pinned with `core = N` fell back to a bare `spawn` that dropped `env`, `workdir`, `console` and `cpus` and never set `started_at_ms`, so every exit counted as a quick failure for `backoff`; the fallback calls `start_service` again with `core = 0` (not run live)
- `log_size` started at 0 on every herd start, so a log could grow another `MAX_LOG_SIZE` past the limit, and rotation read the whole log into memory on the supervisor's thread before writing `.old`; the size starts from the file and rotation is a `rename` (not run live)
- `write_file` issued one `write` and returned true whatever happened and `append_file` returned nothing, so a short write was reported as success; both loop over short writes and report failure, and `herd enable` removes a half-written copy
- CLI service names went straight into paths (`herd add ../x` wrote outside `/etc/herd/available`) and every CLI command exited 0 on failure, and read-only commands created the directory tree as a side effect; `valid_service_name` guards the CLI and the control socket, failures exit 1 (verified live)
- `start`/`stop` on the loopback control socket needed no credential, so any process that could reach loopback could stop any service; the daemon writes a random 128-bit token to `/var/run/herd/control.token` (0600, temp file and rename), `start`/`stop` must carry it, `status` stays open, and request lines are no longer logged because they carry it (verified live; the kernel does not yet enforce file modes, so until it does the token keeps out only what cannot see the host's `/var/run`)
- `read_request_line` waited up to 1 s per connection for a silent control client while nothing else was supervised; the timeout is 250 ms and `serve_control` stops taking connections after 500 ms in one tick

### userspace/wifi/docs/ISSUES_2026_11_16.md
- `save` opened `/etc/wifi/<name>` with `O_TRUNC` and wrote into it, so a crash or full disk left a file that would not parse, which `wifi auto` refuses to use; it writes `.<name>.tmp`, makes it 0600 before the key goes in and renames it over the real file, and a failed `chmod` of `/etc/wifi` stops the save
- `wifi add` read the passphrase with terminal echo on; it clears `ECHO` for the read and restores it, and does nothing when stdin is not a terminal
- `wifi forget` loaded the file first and stopped at the parse error, so a broken network file could only be removed with `rm`; it validates the name and unlinks whatever the contents, disconnecting only when the file parses and names the current link
- re-adding a known network wrote a default `Network`, so changing a password also reset its priority, autoconnect and bssid; `replacing(new, old)` keeps the first two and the bssid only if the SSID is unchanged
- `wifi scan` marked a network `*` whenever its SSID matched a saved one, so an open twin of a saved WPA2 network looked the same; `scan_mark` gives `*` only when a saved network can join that BSS and `!` when the SSID is known but the security differs (the wifi fixes are host-tested; no `wifisim` boot was done)

## Rump Kernel & Syscall Proxy (26 fixes, 6 docs)

### docs/archive/OPTIONAL_SMOLTCP.md
- `sendmsg` UnixSocket passthrough missing for rump box 0's own channel I/O
- WAITPID pid ↔ rump-fd numeric collision misrouted `waitpid` through the rump proxy, hanging sessions
- One-shot `ssh host <cmd>` didn't spawn the child (only `shell` channel-request type recognized)
- `clone_thread` copied a stale/bogus TTBR0 from `THREAD_CONTEXTS`, wedging the box on `curl https://host`
- `fork_process` had the identical stale-TTBR0 bug (git/wget fork+exec hung the VM)
- `vfork_process` had the identical stale-TTBR0 bug (the one `git clone` actually hit)
- c-ares DNS failure — `fcntl(F_SETFD)` on a rump socket returned EOPNOTSUPP, fatal to c-ares
- `socketpair()` hijacked by the rump proxy purely by syscall number, breaking every Rust subprocess spawn
- CLOEXEC-pipe EBADF — rump proxy also hijacked `sendto`/`recvfrom` by syscall number instead of fd type
- Concurrent SSH: `fcntl(F_SETFL, O_NONBLOCK)` on a rump socket was hard EOPNOTSUPP'd

### docs/archive/FIBER_HANDOFF.md
- Networked sysproxy `rump_server` under fiber — handshake banner: kernel handshake read timed out (errno 5)
- Networked sysproxy under fiber — idle loop used `sleep()` instead of blocking `nanosleep`
- Networked sysproxy under fiber — a third coupling bug in the non-blocking-recv path (2026-06-24 batch)
- LATENCY root-caused & fixed — the 16s cost was not per-syscall, but a scheduling artifact
- tap-fd poll support: RX fiber busy-polled instead of blocking (2026-07-06)
- tap-fd poll support: a second busy-floor uncovered after the first fix — idle main loop 1ms self-rearm
- Update (2026-07-07): remaining ~100% host CPU — two further bugs (BSP idle-loop spin + CPU-time accounting lie)

### docs/archive/RUMP_SYSPROXY_LATENCY_FIX.md
- Scheduler `reset_sched()` helper needed — a stale global overwrote state before it resumed
- sshd TTY path opened its fd per-session instead of once and reusing it
- Phase 3j race — global overwritten before resume; fixed by capturing into a local
- Phase 3q Tier-1 fix for the ~48ms/leg Akuma scheduler round-trip cost

### docs/archive/RUMP_SYSPROXY.md
- Bug fixed en route to Phase A dispatch (kernel can't drain its ProcessChannel early in boot) — fixed via idle-through-`nanosleep`
- Self-interception bug — the sysproxy server drove its own channel and intercepted its own replies
- `box use` accepted a bare hex box id only with a `0x` prefix, so pasting the id exactly as `ps` prints it (hex, e.g. `185c61f8b7`, while `/proc/boxes` writes decimal) fell through to a name lookup and missed; `boxes::resolve` now takes the name, `0x`-prefixed hex, bare hex and decimal, with **bare hex tried last so a name that is also valid hex stays a name** (`db` = 0xdb = 219 and is a real box name). An all-digit hex id still reads as decimal by construction — use the `0x` form

### docs/archive/ARCHITECTURE_QUESTIONS.md
- `ifcreate` hang — `rumpuser_clock_sleep` didn't release the rump CPU around its sleep

### docs/archive/RUMP_SSHD_FORKED_SESSION_CLOSES_SOCKET.md
- On the rump devbox, every ssh session reset at kex (`kex_exchange_identification: Connection reset by peer`): `RumpSocket` was the one fd family `clone_deep_for_fork` did not refcount, so a forked sshd session's parent `drop(stream)` closed the socket out from under its own still-running child; fixed by refcounting `RumpSocket` the same way every other fd family already was (superseded the wrong DHCP-path diagnosis in `DEVBOX_ISSUES.md` Issue 10)


## Toolchain & Self-Hosting (100 fixes, 16 docs)

### docs/archive/MERGE_GATE_PROBES_AND_EXT2_TESTS.md
- Cold Akuma root prep looked for default-target probes before the gate's kernel build; it now uses probes from the required headless build.
- Parallel ext2 cache tests shared the crate's cache-size setting; both fixtures use per-mount caps.
- Socket and FIFO fixtures could leave an inode pinned while the deferred-free test expected its notification; they share the pin test lock.

### docs/archive/GATE_AND_HOOK_TAKE_EVERY_CORE.md
- `scripts/gate.py` pinned itself to a fixed core set at low priority, capped cargo/test threads, and ran the cloc lexer once (it took every core and drove the load to 42)
- `akuma-wpa` tests built at `opt-level=3` in the dev profile (33 minutes of unoptimized crypto to ~50 s)
- The Denver JVM gate and two other QEMU runners boot under KVM when `/dev/kvm` is usable (software emulation timed out at 600 s; KVM answers in 43 s)

### docs/archive/AKUMA_SELF_HOSTING.md
- §3: boot self-test VA collision causing MEMORY≥8G `map_user_page` crash
- §5: link step stdin-EOF killed the SSH session (parked forever pre-waker-registration-check)
- §7d: rustc futex deadlock — FUTEX_WAIT_BITSET absolute timeout treated as relative
- §7d: MAP_SHARED writeback — lld's writable file-backed mmap silently downgraded to MAP_PRIVATE, 0-byte link output
- §7g: fault_mutex poison recovery — dead thread mid-fault permanently poisoned the per-page demand-paging lock
- §7g.1: clear_child_tid always-wake correctness fix (gate only the user-memory write, not the wake)
- §7h: exit_group reaped CLONE_THREAD siblings AFTER notifying the parent — orphaned rayon workers stuck forever
- §7i/7j: argv >1KB silently truncated (dropping trailing args) instead of E2BIG — smoltcp build wall
- §7i/7j: getpriority/setpriority ENOSYS return used as a pointer → WILD-DA crash
- §7j: "x8 race" — missing `dc cvau` before `ic ivau` left stale instructions in I-cache after RW→RX permission flip
- §7k.2: kernel wedge — fault-with-IRQs-masked left `yield_now` looping forever, escalating a process-local fault to a VM-wide hang
- §7k.3: release-profile system-thread stack was smaller (64KB) than size/extreme profiles — stack-size inversion
- §7k.3: intermittent rustc SIGSEGV root cause — signal mask was per-process not per-thread under a SIGUSR1 storm
- §7k.4/7k.6: intermittent rustc register corruption — stale-I-cache spurious `svc`
- §7k.5: `rt_sigsuspend` was an unconditional `=> 0` stub
- §7k.5: `tgkill` ignored `tgid`, should return ESRCH on mismatch

### docs/archive/RUST_TOOLCHAIN.md
- §1: `socketpair` (AArch64 syscall nr 199) unimplemented
- §4a.3: `lseek` on a non-seekable fd returned EINVAL instead of ESPIPE
- §4b′: multithreaded-fork dropped sibling thread stacks (lazy regions enumerated by pid not tgid, eager mmap regions not shared)
- §4c: CLOEXEC fds closed even on a failed `execve` (should survive to report the errno)
- §4d: `recvmsg`/`sendmsg`/`recvfrom`/`sendto` didn't route `UnixSocket` fds, EBADF on the CLOEXEC handshake pipe

### docs/archive/RUST_TOOLCHAIN_ISSUES.md
- Scheduler/timer freeze during `execve` under load

### docs/archive/SELFHOST_DEVBOX_SMOLTCP.md
(grab-bag doc, `-j4` self-host thread-spawn-SIGSEGV investigation, 2026-08-02 – 2026-08-06)
- `Drop for UserAddressSpace` freed the dying ASID *before* flushing its TLB entries, opening an SMP window where a peer core could allocate and start using the same ASID while stale translations into the dead address space were still live (root cause of small-integer `FAR` values `0`/`5`/`7`); fixed by flushing before freeing
- `clone_thread`'s slot-claim path (`spawn_user_closure_initializing`) had no reclaim-and-retry on a FREE-slot miss, unlike the sibling spawn path — real `pthread_create`-heavy workloads hit `EAGAIN` at iteration ~58-68 of a tight loop despite gigabytes free; fixed by adding the same reclaim-and-retry fallback to the shared `spawn_user_thread_initializing` wrapper covering fork/vfork/clone_thread
- Three different thread-slot-claim paths cleared three different sets of per-slot state; the path every real `pthread_create` takes cleared only the trap frame, so a cloned thread inherited the previous occupant's signal mask, sticky wake flag, and other stale registers; fixed via a single `scrub_thread_slot()` called from every claim/free path
- The effective thread-slot ceiling was capped at `crates/akuma-exec`'s own duplicate `MAX_THREADS=64` constant regardless of `config::MAX_THREADS`, so raising the configured limit (256) silently did nothing (`threadmax` ceiling stuck at ~52-56); fixed by making `config::MAX_THREADS` a re-export of the single source of truth
- `clone_thread` published/returned the process pid (not the thread's own slot/tid) for `CLONE_PARENT_SETTID`/`CLONE_CHILD_CLEARTID`, and `sys_set_tid_address` had the identical bug — `tkill`/`abort`/`raise` from a spawned thread targeted the wrong kernel thread slot entirely (a stray SIGABRT could land on sshd); fixed by publishing the real thread slot
- A fatal `SIG_DFL` signal delivered through the pending-signal path was silently dropped when `try_deliver_signal` found no userspace handler (no default-action fallback existed — also broke `kill(pid, SIGTERM)`); fixed via `apply_default_signal_action`, performing `exit_group` for fatal default-disposition signals
- `THREAD_SIGNAL_MASK` (the authoritative per-thread mask) was never seeded on `fork_process`/`vfork_process`, and was seeded racily-late (after the child was already runnable) on `clone_thread`, reopening exactly the pre-exec signal window callers block signals to protect; fixed by seeding at every creation leaf before the child becomes runnable
- `FUTEX_WAITERS` never removed a thread's queue entry when it died while parked (only self-removal on timeout/EINTR existed), so a dead tid could silently absorb a future `FUTEX_WAKE` meant for a live waiter; fixed via `futex_purge_tid`, called at both `mark_thread_terminated` and the slot recycler
- `DRAINING[tid]` (the pressure-reclaim in-progress flag) had the identical stuck-forever shape — a recycled slot's new occupant inherited a stale "already draining" flag; fixed by clearing it in `scrub_thread_slot`

### docs/archive/USERSPACE_BUILD_SH_OUT_OF_WORKSPACE_MEMBERS.md
- `userspace/build.sh` still built the four submodule-backed members with `cargo build -p <name>` after they were dropped from `userspace/Cargo.toml`'s `members`, so `set -e` killed the script at `meow` (10th of 21) and `tcc`/`tar`/`sshd`/`llama-cpp`/`wavplay`/`scratch`/`nca` were never built at all — `nca`'s `-p` name had never been right either, its package is `native-cli-ai`; now built through `--manifest-path` from an explicit member table that also skips a member whose submodule is absent
- `llama.cpp` and `nca` carried no `[workspace]` table (unlike `meow`/`tcc`), so building them standalone failed with "current package believes it's in a workspace when it's not", and excluding them in `userspace/Cargo.toml` only moved the identical error up to the repo-root workspace; fixed with an empty `[workspace]` in each manifest
- the repo-root `.cargo/config.toml` contributes a *relative* `-Clink-arg=-Tlinker.ld`, which rustc resolves against its cwd — the workspace root — so `meow`/`tcc` built through their own manifests died at the link step with "cannot find linker script linker.ld"; fixed by passing an absolute `-T` via `CARGO_ENCODED_RUSTFLAGS`, which *replaces* the config-file rustflags where a `--config` override would merge with them and keep the relative path
- the binary copy loop looked under `userspace/target/` for every member, but a member that is its own workspace has its own `target/`, so a freshly built `meow`/`tcc` was never copied into `bootstrap/bin`
- `llama-cli` and `nca` were in the copy list even though their own build scripts install them into `bootstrap/bin`, so every successful build printed `Warning: Binary … not found` for both
- every path in the script is relative to `userspace/` while the documented invocation is `userspace/build.sh` from the repo root, where the first `cargo build -p libakuma` resolved against the kernel workspace and failed; fixed by anchoring with `cd "$(dirname "$0")"`, which also fixes toolchain/target resolution for the out-of-workspace members

### docs/archive/RAW_BLOCK_DEVICE_FD.md
- Adding `crates/akuma-scheduler`'s `sched-sim` CLI binary to the workspace's `default-members` made a bare `cargo run --release` (and every `overlays/devbox/run*.sh` script) fail with "could not determine which binary to run" since cargo now had two candidate binaries; fixed with `default-run = "akuma"` in the root `Cargo.toml`, disambiguating `cargo run` without touching `cargo build`/`cargo test`

### docs/archive/EXT2_WRITEBACK_FOLLOWUP_FIXES.md
(§2's three `#[allow(...)]` removals and §3's six clippy warnings are cleanup with no defect attached; §7 answers a question, §8 records host wall-clock drift, and §9 retires D-4's premise — none is a fix.)
- `extreme-size` did not build
- A test in the write-back suite asserted nothing, so it passed regardless of the behaviour it named
- `ext2probe-host` could never be built `--release` — the profile had never been exercised, so the release path was broken on first use
- `cargo build --release` left a stale `akuma.bin` behind: the flat binary is produced by a separate step, so a plain `cargo build` silently kept the previous image and every boot ran the old kernel
- The linker wrapper would have broken the self-hosted build

### docs/archive/RUST_TOOLCHAIN_AMD64.md
- `execve` truncated `argv` at **16** entries silently, so every linker ran without its inputs
- `ftruncate` had a handler, a number in `akuma-syscalls-linux` and no row in `akuma-syscalls-abi` — the shape that recurred four times; `syscall_dispatch` now *names* a missing number on the console, which is what found the next three
- `socketpair` was the last thing between `rustc <file>` and a working link (Rust `std`'s spawn carries a child's exec errno through one), and it took three fixes: the row and arm, two `not_wired!` `ExecRuntime` hooks that panicked on the first `fork` of a process holding a pair, and testing the address family **before** the smoltcp table in `recv`/`send`, which had answered `ENOTSOCK` for a descriptor `socketpair(2)` returned three syscalls earlier
- `eventfd2` (290) is compiled out of glue on this target, not merely undispatched, which is what `git clone https://…` reports as `curl_multi_init failed`
- ten numbers `cargo` asked for had an implementation in glue and no row: `pwrite64` and `fsync` (cargo's cache is SQLite, and its `disk I/O error` named each of them in turn through the *extended* errno — 778, then 1034), `pwritev2`, `fdatasync`, `linkat`, `fchownat`, `prctl`, `umask`, `membarrier`, and **`sched_getaffinity`, whose `ENOSYS` had been quietly making every in-guest build single-threaded**
- every file mapping on this target was eager — a frame allocated and a page read for all of it before the syscall returned — so starting `rustc` spent **207 ms inside a single `sys_mmap`**, holding the BKL, to map 311 MB of `librustc_driver.so` it uses a few per cent of; demand-paged file mappings plus `akuma-fpcache` take four concurrent mappers of that library from 1.17 GiB resident to 303 MiB
- `execve` resolved a relative path against `/` while relative `open` used `cwd`, so `cargo build && ./target/debug/prog` said "not found" for a file `ls` had just listed — and silently ran a same-named file at the root where one existed
- `MAX_ENVP` was 64 and a cargo build script's environment is ~62: `execve` refuses rather than truncating, the child `_exit(1)`s before its first instruction and the errno never reaches the parent, so cargo reported `exit status: 1` with no stdout and no stderr, and two extra exported variables were enough to flip a working crate into it
- every argv/envp string was read with a 512-byte cap that answered by *ending the list*, so an argument past it vanished along with every argument after it
- **every wait spun the core**: `schedule_blocking`'s x86 arm ended in `allow_tick()`, which was `sti; nop; cli`, so the last thread to park spun until its deadline — an idle guest burned 102% of a host core and `zerocopy` never finished compiling; `sti; hlt; cli` when the timer is armed takes idle to 3% and the crate to 11 m 41 s

### docs/archive/AKUMA_SELF_HOSTING_AMD64.md
- `MAX_ARGV` was 256 and one `cargo`-generated `rustc` command line for this kernel's own graph is **300 arguments**, so the in-guest self-host build stopped at `E2BIG` with cargo reporting `could not compile` and no diagnostic at all — raising the cap first needed the initial-stack word block off the 32 KiB kernel stack, where it was an array sized by the caps inside an `execve` frame; it is a fallible heap `Vec` sized to the call now
- the staged source tree had no vendored fonts, because `git archive` skips submodules, so `akuma-fbcon`'s build script panicked in the guest
- the RTL8169 stall path was gated on `INT_RDU` alone, which a receiver that never started cannot raise, so a box receiving nothing never dumped and never kicked; a `blind` arm (`!rx_seen && link_up`, uncapped, escalating to a full `Nic::init` every fourth try) plus a receiver re-arm on a link `down → up` edge
- a restarted receiver resumes at the ring base while the driver's cursor stays put, hiding a completed frame one wrap away; `resync_rx_cursor` scans descriptors (no MMIO) from the idle receive lap, with a `FakeChip::restart_receiver` host test
- the persistent-root shell over ssh had no `PATH` (sshd sets no environment), so bare `ls`, `ps`, `reboot` and `hget` did not resolve; it gets `PATH=/sbin:/usr/sbin:/bin:/usr/bin`

### docs/archive/AKUMA_AMD64_SELFHOST_BUILD_SLOWNESS.md
- every context switch reloaded CR3 even when the next task shares the outgoing task's root, flushing the TLB for nothing — `hook_switch_to` activates only when `want != active_root()`, sound because the L0-free gate refuses to free a root any core's live CR3 references (anchor 102 s → 83.5 s)
- untimed futex waits ran the loop's `allow_tick()` **before** the membership test, so every wait cost 1-2 LAPIC ticks (10 ms each) of pure latency on a core whose waker was already runnable; timed waits keep the window, since their deadline reads `uptime_us`, which does not advance while `IF` is clear
- `allow_tick` held the BKL across its `hlt` and the netpoll drain ran lock-held, so at 4 vCPUs the daemon's near-continuous ownership put every peer core into a `[BKL] stuck` storm and sshd never answered — the drain is a scoped dropped window now and the park is made harmless rather than moved inside one (parking *inside* a dropped window breaks the resume protocol at SMP: `[SWITCH BADFRAME]` then an instruction fetch from 0)
- `fill_file_pages`'s miss arm took a third `cow_ref_inc` on top of the allocation's and the file-page cache's own, so **one reference was stranded per freshly filled shared file page** and the frame could never be freed; every `write(2)` invalidates that inode's entries, so a rewriting workload re-stranded on every rewrite — ~2.5 GiB gone over a ten-minute `-j4` build, `pmm_free=0`, and every downstream symptom from `EAGAIN` to a dead network
- fork's BKL-free share pass raced a sibling thread's CoW break: amd64's `cow_write_fault` serviced the break through a raw-CR3 view with **no address-space lock at all** (AArch64's handler takes the owner's, which is the whole reason the carve-out is sound), and `share_parent_memory_into` locked the *forking thread's* `Process` — for a `CLONE_THREAD` sibling that is a fresh lock nothing else takes — so fork incremented a stale leaf and mapped it into the child; refcounts stranded (66k frames), frames freed while still mapped, `cr2=0x30` and `rip=0x0` deaths
- the LAPIC/TSC were never calibrated on QEMU `microvm`: calibration gated on PIT channel 2 through port `0x61`, which is board glue nothing answers there, so every timeout and every `clock_gettime` ran on a hardcoded guess up to **6x** off — switched to channel 0 and the 8254's own read-back command, which needs no board glue; the first read-back byte had the latch bits inverted and *looked* calibrated, caught immediately by the kernel's own `clock_rate_check` self-test
- `uptime_us()` — what `clock_gettime`, `nanosleep`, futex deadlines and every network timeout derive from — was `lapic::ticks() * 10_000`, i.e. 10 ms granularity; it reads a calibrated `rdtsc` delta now and falls back to the tick counter only where no PIT was found
- `akuma-virtio`'s `read_bytes`/`write_bytes` always allocated a sector-aligned temp buffer and copied through it, and `write_bytes` additionally did a full read-modify-write **including the read** for a write that replaces the sector wholesale — for sector-aligned callers, which is every ext2 call site; a fast path takes aligned requests straight to `read_sectors`/`write_sectors` (aligned 4 KiB writes 9.1-9.6 → 16.1 MB/s)
- `/proc/<pid>/stat`'s CPU time on amd64 was not "10 ms-quantized" as a prior doc recorded — it was exactly and permanently zero, so `ps`/`top` reported no CPU time at all
- `find_free_va` re-scanned the **entire** region list from the top on each collision, making a single `mmap` O(n²) against `n` scattered regions; a `rustc` with ~1500 of them stopped making forward progress altogether (`zerocopy` never finished in 15+ minutes) and a 2 MB read of `/proc/<pid>/maps` never returned
- `munmap` never released a file mapping's `InodePin` — `pin_mapping_inode` had no release half at all — and the pin table has 1024 slots, past which `is_pinned` answers true for *every* inode and ext2 defers every `unlink`'s block free onto a list that then never drains; `ext2probe`'s pinned-reclaim phase returned 0 % of deleted bytes against AArch64's 85 %, fixed with a predicate-taking `retain_mapped_inode_pins` called from `unmap_range` (a predicate, not an inode, because one file is mapped by several regions)
- amd64's ext2 block cache stayed at `akuma-ext2`'s 16 MB default — a value whose own comment says it is sized for `cargo test` — because `set_cache_cap_bytes` is called from the AArch64 mount path only, and this target mounts ext2 itself
- with the O(n²) restart gone, `find_free_va` still **sorted** its 4 400-region list on every single `mmap` call, which timed at 74 % of `rustc`'s in-kernel time
- four more O(n) walks over the same list — the first-fit scan, the `windows(2)` sorted check, `detach_eager_regions_in_range` (on **both** kernels) and `unmap_range`'s "does this range name a file?" — plus a linear `regions.iter().find()` on **every page fault**, which `[PSTATS]` counts and never times, so it was invisible to the instrument that found the rest
- sizing the ext2 cache from RAM (`min(RAM/8, FSCACHE_CEILING_MB)`) is correct where the heap grows and wrong on a target with a fixed `HEAP_SIZE`: at 6 GB of guest RAM it took 384 MB of a 512 MB heap and `execve` — which holds a whole image in one kernel-heap `Vec` — OOM'd reading the 158 MB `rust-lld`; the cap takes a `HEAP_SIZE / 4` term now (the underlying defect, that `execve` does not stream `PT_LOAD` segments, stays open)
- amd64's futex wait loop had no interrupt check at all, so a thread parked in an untimed `FUTEX_WAIT` never saw a group exit or a signal — the 1 s untimed-park backstop faithfully woke it every second to re-confirm it was stuck, and a `-j4` build stalled for 600 s in silence where it now reports an error in 2 s; `fd.rs`'s console/stdin read loop had the identical hole, which is how an interactive session hangs when its process is killed mid-keystroke
- two cores demand-faulting the same anonymous page each installed a frame, the second **replacing the first's contents with zeros** — the presence test and the map were two steps, where AArch64 serialises demand paging per page for exactly this reason; `rustc` died ~2 s into every `cargo` build at SMP≥2 (every "mysterious `#GP` in the allocator" was musl's `mallocng` catching its own corrupt metadata and executing `hlt`). Fixed with one `install_filled_page` critical section and a deliberate third `Raced` outcome, since reporting failure would turn a served fault into a `SIGSEGV` and reporting success would publish a frame the caller no longer owns
- every `sys_spawn` child was handed the **console's shared** `TerminalState` instead of a private one, so busybox's line editor left raw mode set and the next session inherited it: `^C` worked in the first ssh session after a reboot and in none after it, and `console::set_attached_pid` addressed the serial line's keystrokes to the newest session's shell; a process carrying its own `ProcessChannel` is a session now, whatever its fd table says
- `MAX_PIPES` was 64 and `std`'s `Command::spawn` makes its pipes before it execs, so `-j8` failed in 8 s as "could not exec the linker `cc`: Too many open files in system" — `ENFILE`, the machine ceiling, not the process; both justifications in the constant's own comment were wrong (a pipe's capacity is a limit, not an allocation, and from outside a refusal and a leak look identical), so the count is instrumented and the ceiling raised
- the `^C` probe's `tail` mode followed `/etc/passwd`, which is not in that image, so `tail` exited instantly, the shell ran the next command and the probe scored `KILLED` — a green reading of an interrupt that was never tested; it creates the file it follows now and refuses to score a trial whose job printed its post-job marker before the interrupt (`NO-JOB`, a third outcome)

### docs/archive/AKUMA_AMD64_BARE_METAL_SELFHOST.md
- `HEAP_SIZE` was a hardcoded 512 MiB on a 16 GB machine, and the ext2 block cache is `min(RAM/8, FSCACHE_CEILING_MB, HEAP_SIZE/4)`, so the heap quarter bound the cache to 128 MB on precisely the workload the code's own comment names (`rustc` reading rlibs); sized from RAM as a falling-back request, the completed build went 1398 s → 640 s and the link that had never once succeeded did
- `update-grub` executes every *executable* file in `/etc/grub.d/`, so backing up `45_akuma` with `cp` (which preserves mode 755) produced **two menu entries both titled `Akuma/amd64`** — re-creating the boot-entry ambiguity that had already cost an hour on 09-05; backups belong outside that directory
- `sys_wait4` returned a child as reaped but `reap_child_channel` kept the registry entry while its stdout held unread data, so the next `wait4(-1)` returned the same pid again indefinitely; herd's orphan sweep looped on it forever, pushing ~80 B per pass (one page per ~50 passes) until PID 1 ate all 16 GB and every exec segfaulted — a reaped-but-buffered entry is re-parented to `REAPED_PARENT` (`Pid::MAX`) so no `wait*` finds it again, covering glue's `wait4` and amd64's `sys_waitpid` through `reap_exec_process`
- herd made every service's stdout blocking, so it advanced only when *every* service had written, and its orphan sweep never ended on a repeated pid; stdout is `O_NONBLOCK` and drained to `EAGAIN` (≤ 64 × 4 KiB per service per pass), the sweep stops on a repeated pid, records a service once and caps at 256 reaps a tick — each half sufficient alone (A/B matrix D–H: `pmm` free 391,448 → 0 on the old pair, flat on any fixed one)
- orphans of a dead *thread* were never reparented: every thread has its own pid on Akuma, a child spawned from a kot tokio worker recorded *that* pid as its parent, and amd64's exit path moved only the leader's children (~64 MB/min gone); `run_process` captures every pid sharing the dying `tgid` before `thread::drain` and reparents each one's children, and `kill_process`/`kill_process_with_signal` do the same through `reparent_group_children_to`
- herd revived `restart = false` services: an exit that was not a scheduled restart landed in `Stopped`, meaning "not started yet", so `start_stopped_services` relaunched it with no delay (a service exiting 7 re-ran 72 times in 110 s); a new `ServiceState::Exited` stays down until `herd start` or a reboot and survives the 20 s reload
- amd64 dispatched Akuma-private `KILL` (`0x1000 + 302`) as `302 => 0` — "accepted as a no-op success" from when there was nothing to deliver a signal to — so `herd stop` and `herd disable` had never stopped a service on amd64 and a following `herd start` launched a second copy beside it; dispatched through the same path as Linux `kill` (`302 => to_glue_raw(nr::KILL, …)`), which also makes sshd's teardown SIGHUP real

### docs/archive/AKUMA_FROM_SCRATCH.md
- the staged toolchain was silently truncated — `libcore.rmeta` for `x86_64-unknown-none` at 209 KB where it should be 68 MB, `liballoc` and `libcompiler_builtins` missing, AppleDouble stubs throughout — and the failure names the wrong thing entirely ("only metadata stub found for `rlib` dependency `core`", on crate 3 of 137); reinstalled through `rustup` and rsynced whole
- three submodule worktrees on the box were **empty** while their objects were present, and `git submodule update --init` reported nothing to do because the recorded SHA already matched — `--force` is what checks the files out, and without `spleen` the kernel does not build at all, since `akuma-fbcon`'s build script bakes the BDF
- proc-macro crates build as musl **dylibs** needing `-lc`/`-lgcc_s`, and cargo does not apply `target.<triple>.rustflags` to host units, so nothing could carry the `-L`; the first fix — a shell wrapper named `ld.lld` — worked on Ubuntu and failed on the box, because **`execve` on this kernel does not understand `#!`** (busybox runs the same file only because a shell retries a non-ELF itself), so the libraries were moved onto the search path lld already has instead
- cargo discovers `.cargo/config.toml` from the **working directory**, so building the kernel from anywhere but its manifest directory silently drops `relocation-model=static`/`code-model=kernel` and the link dies with `relocation R_X86_64_32 cannot be used against symbol '_start'`, which reads as a code fault and is not one
- `hpbox.restage_disk()` is `rsync -aH --delete` from `root.img` onto the box's root partition, which would have deleted the checkout, the toolchain, the cargo cache **and `/boot/akuma-amd64`**; it excludes `/src`, `/root`, `/usr/local` and `/boot` now

### docs/archive/AMD64_MAC_BUILT_KERNEL_METAL_HANG.md
- `overlays/ryzen/cycle.py` could install a truncated kernel: `ship()` ran `cat > x.new && mv x.new x`, and when the local ssh timeout killed the client the remote `cat` saw EOF and exited 0, so `mv` renamed the partial file (8.8 of 10.5 MB); it now uploads to `.new`, checks the md5 and renames only on a match

### docs/archive/LINK_KERNEL_BIN_LAYOUT.md
- `scripts/link_kernel.sh` matched only `*/deps/akuma-*`, a path the 2026-09 nightly no longer links to, so `cargo build` wrote no `.bin` for any kernel (and `akuma.bin` went stale); it handles both layouts and any binary linked for the target
- A cargo-cached ELF is uplifted without relinking, so the wrapper never runs and the gate's aarch64 control kernel booted the middleware `.bin`; `mw_gate.sh` runs `mkbin.sh` on the ELF after every build
- `shanghai/build.rs` was amd64-only (no `BOOT_STACK_SIZE` branch), so Shanghai did not build for aarch64

## SSH (65 fixes, 25 docs)

### docs/archive/SSH_COMMAND_RUN_TWICE.md

- sshd answers a client's keepalive while a command runs
- The ssh client no longer runs a command again after a lost connection

### docs/archive/SSH_CLIENT_REKEY_FREEZE.md
- the SSH client ignored a server's KEXINIT in the pump or rejected it during channel setup. Both now share the initial exchange path, with automatic rekey and an absolute exchange deadline
- a full nonblocking TCP write spun in write_all. The client now queues ciphertext suffixes, polls for write readiness and bounds stalled writes
- stdout writes could block or lose a suffix while still granting channel credit. The client now drains a bounded output queue and credits delivered bytes
- the client drained stdin into an unbounded queue while the peer window was zero. It now stops reading at 64 KiB
- partial SSH packets reset client keepalive. The established transport now counts complete authenticated packets
- channel setup compared window adjustments with the server's channel ID. Both setup and the pump now apply adjustments addressed to the local channel
- redundant X25519 shared-secret zero octets produced noncanonical exchange hashes and derived keys. Both binaries use the shared canonical mpint encoding

### userspace/sshd/docs/PROCESS_PER_SESSION.md
- Every SSH session ran as one future inside a single `sshd` process, so `panic = "abort"` — which is process-wide, not future- or thread-scoped — meant *any* panic on *any* connection dropped every other live session with it. `PROTOCOL_UNDER_LOAD.md` fixed the one known trigger (a malformed pre-KEX packet) while explicitly noting the blast radius itself remained; this closes that. Each accepted connection is now served by its own `fork()`ed child, which inherits the socket through the fd-table copy (`FdTable::clone_deep_for_fork` → `socket_clone_ref`, refcounted on close by `remove_socket` — machinery that already existed and was already correct for this case). Zero kernel changes were needed: `docs/MISSING_SOCKET_MACHINERY.md` had concluded the handoff was unbuildable, having surveyed `sys_spawn`, `SCM_RIGHTS` and procfs but not `fork()`, where the fd is never handed over at all. Verified by SIGKILLing one live session under load — exactly one peer ended, three ran to completion, the server kept serving. Bounded by a new `max_sessions` (default 24) against the global `MAX_PROCESSES = 64`, since a fully-occupied session now costs two process slots. On by default (`fork-sessions`); `SSHD_FORK_SESSIONS=0` reverts to the cooperative executor for memory-constrained images

### docs/archive/SSH_TERMINAL_SIZE_FIX.md
- `TIOCGWINSZ`/`TIOCSWINSZ` in-kernel shell fix
- `TIOCGWINSZ`/`TIOCSWINSZ` userspace sshd fix (separate gap)

### userspace/sshd/docs/FLOW.md
- `bridge_process` idle loop called blocking `sleep_ms` with no `.await`, starving the executor and blocking other sessions
- `sshd`'s `TerminalState` was inherited by every `spawn_pty` child, cross-delivering stdin wakeups between sessions

### docs/archive/BOX_PTY_INTERACTIVE_SHELL.md
- `pty=true` fix for box/custom-sshd regressed the in-kernel `:2222` shell; needed the same fix applied there too

### docs/archive/SSH_ECHO_LATENCY_FIX.md
- SSH echo latency root-cause fix

### docs/archive/SSH_STAGGERING.md
- No-op waker in `block_on`

### docs/archive/SSH_STREAMING_ARCHITECTURE.md
- All SSH output arrived ~1 second after connection instead of progressively

### docs/archive/SSH_TERMINAL_KEY_TRANSLATION_FIX.md
- SSH terminal key translation root-cause fix

### docs/archive/USERSPACE_SSHD_FIX.md
- Userspace sshd failure on shared-kernel SMP mode

### userspace/sshd/docs/EXIT_STATUS_FIX.md
- `ssh host cmd` always returned exit code 255 regardless of the remote command's real exit status

### userspace/sshd/docs/INTERACTIVE_SHELL_BRIDGE_DRAIN_FIX.md
- Interactive-shell bridge lost command output (empty stdout on connection close)

### userspace/sshd/docs/PROTOCOL_UNDER_LOAD.md
- Unauthenticated remote crash: `process_unencrypted_packet`/`process_encrypted_packet` computed `packet_len - padding_len - 1` from client-controlled bytes with no check that `padding_len < packet_len`; a single malformed pre-KEX packet (no auth, no valid crypto needed for the unencrypted path) underflowed the subtraction and panicked the later slice bounds-check, and `panic = "abort"` took the whole shared `sshd` process down — dropping every other concurrently-open session with it, not just the offending connection. Verified live on `devbox-smoltcp` (SMP=4): a 10-byte crafted packet killed a bystander session alongside the attacker's, confirmed via `herd`'s exit/restart log and reproduced twice; fixed with the same `payload_len` bound the in-kernel SSH server's own encrypted-path already enforced (that server's unencrypted path, and both of userspace `sshd`'s paths, lacked it before this fix — see the doc for the in-kernel side, tracked separately as unfixed kernel work)

### docs/archive/SSHD_CHANNEL_WINDOW_NEVER_ADJUSTED.md
- sshd advertised a 1 MiB inbound SSH channel window at channel-open and never sent `SSH_MSG_CHANNEL_WINDOW_ADJUST`, so no session could ever carry more than 1 MiB of stdin — a transfer at exactly that size hung with no error until the client's own timeout fired; the same `0x100000` number as `MAX_BUFFER_SIZE` had coincidentally been hiding a second, independent stdin-overflow bug (`TRIM_FAT_EMBARASSING_DUPLICATIONS.md` Phase 0 item 5); fixed by sending the window adjustment (verified with 4 MiB through `cat` and 8 MiB through `sha256sum`, both byte-exact)

### userspace/sshd/docs/CLIENT_REAL_SERVER_INTEROP_FIX.md
- The `ssh` client's handshake-phase call sites (`CHANNEL_OPEN` confirmation wait, `expect_channel_reply` for `pty-req`/`exec`/`shell`, and `authenticate`'s auth-response waits) each read exactly one packet and treated any other message type as fatal, so a real-world server interleaving `SSH_MSG_GLOBAL_REQUEST` (OpenSSH's `hostkeys-00@openssh.com`), `SSH_MSG_CHANNEL_WINDOW_ADJUST`, or `SSH_MSG_USERAUTH_BANNER` (all legal per RFC 4253/4252 at those points) killed the connection with "expected X, got message type N" even though nothing was actually wrong; fixed by looping all three call sites on those message types the same way the client's own interactive `pump` loop already did, including applying `WINDOW_ADJUST`'s send-window credit instead of discarding it — verified against a real OpenSSH server and `late.sh`, which previously failed at each of the three message types in turn

### userspace/sshd/docs/SECURITY_IMPROVEMENTS.md
- `take_unencrypted_packet`/`take_encrypted_packet` indexed the message-type byte without checking `packet_len` was large enough for it to exist — a 5-byte packet panicked (`panic = "abort"` kills the whole process), reachable pre-auth by any TCP peer on the unencrypted path and post-auth by a malicious server on the encrypted one; fixed by rejecting `packet_len < 2` before either index
- The same two functions could compute `payload_len = packet_len - padding_len - 1 == 0` from a legitimate-looking length field and then slice `[6..5]` (`start > end`), an unconditional panic in Rust regardless of buffer contents; fixed by rejecting `payload_len < 1`
- The `Option`-returning packet parser conflated "not enough bytes yet" with "these bytes are fully buffered and permanently malformed (bad MAC, bad length)", so a caller that treated both as "keep waiting" spun forever re-parsing the same stuck bytes — a pre-auth hang for a MITM that corrupts one byte during the unencrypted phase; fixed with a three-state `TakePacket` enum (`Ready`/`Incomplete`/`Malformed`) so `Malformed` now disconnects instead of looping
- The ephemeral X25519 KEX secret and the persisted Ed25519 identity key both drew from `SimpleRng`, a 64-bit xorshift PRNG (fine for its original non-secret uses — KEXINIT cookie, anti-fingerprinting padding — but collapsing a 256-bit key's effective security to ~64 bits); fixed by pulling both from real hardware entropy (`getrandom()`) instead
- `Connection::input_buffer` had no size cap, so a peer claiming an enormous `packet_len` and trickling bytes (or never finishing) could grow it without bound — a memory-exhaustion DoS; fixed with `MAX_INPUT_BUFFER` (1 MiB), checked after every socket read on both the blocking handshake path and the non-blocking interactive pump
- `read_version_line` looped on pre-version banner lines (legal per RFC 4253 §4.2) with no cap on the *count* of lines, so a hostile peer that never sent a line starting with `SSH-` could hold the handshake open indefinitely; fixed with `MAX_BANNER_LINES = 100`
- `generate_and_save` (new identity key) and `add_known_host` (TOFU acceptance) discarded the `Result` of their `mkdir_p`/file-write calls, so a silent persistence failure meant a freshly generated identity key was reported saved when it wasn't (next connection silently generates a different key) or a TOFU-accepted host key was "forgotten" (next connection re-prompts as if the host key changed); fixed by checking the `Result` and warning with the path and errno on failure
- `sshd.conf`'s `disable_key_verification = true` bypassed `publickey` auth entirely for any client, reachable by one typo or one copy-pasted dev config in a binary nobody built with that in mind; fixed by gating it behind a new off-by-default Cargo feature (`insecure-disable-key-verification`) — without the feature the flag still parses but is ignored, with a loud warning naming why
- The interactive pump's `CHANNEL_DATA`/`CHANNEL_EXTENDED_DATA`/`CHANNEL_WINDOW_ADJUST`/`CHANNEL_REQUEST`/`CHANNEL_CLOSE` handling never checked the packet's `recipient channel` field against `LOCAL_CHANNEL`; fixed by validating it explicitly and skipping a mismatched frame instead of acting on it
- `zeroize` (zeroes `ed25519-dalek` key material on drop) was off for both `sshd` and the `ssh` client via a shared `default-features = false` on `akuma-ssh-crypto`, leaving the host key and identity/ephemeral KEX secrets able to linger in freed heap memory after use; fixed by re-enabling `zeroize` explicitly for both binaries while leaving the unrelated `fast` (speed-only) feature off

---

### docs/archive/AKUMA_AMD64_SSHD_SESSION_CHANNEL.md
- `sys_spawn` never received its flags word: the dispatch arm passed five arguments where `SPAWN_FLAG_PTY` is the sixth, so a `pty-req` was invisible to the kernel (`syscall_entry` had always carried it — it pushes `r9` precisely so a sixth argument survives)
- `fd::sys_openat` intercepted `/proc/<pid>/fd/0` ahead of the VFS and handed `sshd` the write end of the child's stdin pipe, so the client's keystrokes bypassed `write_to_process_stdin` entirely and `^C` reached the shell as a literal `0x03` byte
- `is_current_interrupted()` read `Process::channel` first and fell back to the per-thread registry, while `interrupt_thread` writes the registry alone — they were the same object only for as long as a session child had no channel, so once one had one, a `fork` child's `^C` flag was invisible and `sh -c 'sleep 60; echo X'` printed X
- fixing that reader made every syscall pay a `get_channel` (IRQ mask, spinlock, `BTreeMap`, `Arc` clone) and cost three bare-metal checks; the flag is a per-thread bit beside `PENDING_KILL` now, scrubbed with the rest of a slot's signal state so a recycled tid cannot inherit it, and the three sites that set the channel alone go through `interrupt_thread` so no writer can raise half an interrupt
- `uname -r` reported **`0.1.0`** on both kernels: `UTSNAME`'s release was `env!("CARGO_PKG_VERSION")`, which names the crate the macro is written in, so it silently stopped naming the kernel the day `src/syscall/` became a crate; the release is read from the workspace `Cargo.toml` by `build.rs` now, and the hand-maintained `VERSION_TRIPLE` (`0.0.8`, agreeing with nothing) is deleted

### docs/archive/AMD64_SSH_TERM_SIZE_NOT_PASSED.md
- glue's `TIOCSWINSZ` finds the child by matching a `ChildStdout` descriptor exactly, which amd64 does not have, so an ssh session's window size landed on **sshd's own** terminal state
- `console_ioctl` answered `TIOCGWINSZ` from literals (24×80) and never consulted a `TerminalState`, and a spawned child's fd 0 is claimed by that preamble before glue's arm sees it — so this break alone was sufficient to produce the symptom
- sshd read `pty-req`'s `TERM` string only to advance the offset and threw it away, so **nothing on either kernel ever learned the client's terminal type**; it is kept now through `wire::sanitize_term`, a whitelist, because the string arrives from a peer and ends up in a child's environment where ncurses builds a path out of it and an `=` would forge a second variable
- `libakuma::spawn_pty` had no `env` parameter at all — one of four spawn wrappers carrying four copies of the same marshalling, and the only one with no `envp`; they are four presets over one `spawn_full` now
- amd64's `sys_spawn` took `_envp` and ignored it, so **no environment reached any spawned child on this target** — anything reading `PATH`, `HOME`, `TERM` or `TZ` got nothing
- `register_exec_process` built a fresh `TerminalState` for every process including a `fork` child, so the size stopped at the login shell: `busybox stty size` forks and read a brand-new 24×80 where every Unix inherits the parent's terminal
- `ssh -tt host 'cmd'` sends `pty-req` and then `exec`, and `run_exec_session` spawned a plain pipe with no `set_terminal_size` and no environment — so the reproduction in this doc's own recipe ran down a path none of the other breaks were on

### docs/archive/AMD64_SSH_CLIENT_TOFU_PROMPT_CR.md
- the `ssh` client's host-key prompt broke only on `\n` and discarded `\r`, and a terminal in raw mode sends CR for Enter — so answering the TOFU prompt did nothing, forever, with the typed `yes` already consumed; the fix echoes what it accepts, which is what makes the prompt answerable at all

### docs/archive/SSHD_SESSION_WITHOUT_PATH.md
- `session_env` stopped being empty when `HOME` was added (2026-10-17), so the kernel's `DEFAULT_ENV` and its `PATH` no longer applied and exec sessions ran with no `PATH` at all: gcc's `make_relative_prefix` fell back to `../` and `posix_spawnp("cc1")` failed with `ENOENT`; the session always gets Alpine's `PATH`

### docs/archive/SSH_SESSIONS_HAD_NO_PTY.md
- The `linux-abi` spawn ignored `SPAWN_FLAG_PTY`, so `pty-req` sessions got pipes: `^C` did nothing and `tty` said `not a tty`; it makes a real pseudo-terminal

### docs/archive/SSH_PIPE_SESSIONS_LOST_STDERR.md
- The `linux-abi` spawn's pipe path `dup3`ed only fd 0 and fd 1, so a session child kept the spawner's fd 2 (the host console on Akuma): every diagnostic of `ssh host 'cmd'` vanished, and an interactive shell's prompt (ash writes it to stderr) never reached the client; fd 2 now shares the stdout pipe
- `libakuma/build.rs` reran only on `.git/HEAD` or the index, so `GIT_REV` (the rev in sshd's and herd's startup line) could name a stale commit after a soft reset, an empty commit, or in a worktree; it tracks the reflog, branch ref, `packed-refs` and common dir now, and `sshd --version` reports the rev without starting a server

### docs/archive/SSHD_DEAD_CLIENT_TEARDOWN.md
- A client that vanished mid-command left its server-side shell running for about two minutes

### userspace/sshd/docs/ISSUES_2026_11_16.md
- `handle_message` dispatched on the message number alone, so `CHANNEL_OPEN` and `CHANNEL_REQUEST exec` were served in every transport phase and an unauthenticated client (a version line and two plaintext packets, no key exchange) ran a command as root; `transport::message_allowed(phase, msg)` admits one message per phase and the connection protocol only once authenticated, anything else is a disconnect (S1; reproduced on a QEMU guest, the fixed build closes the connection and creates no file; every earlier build on both architectures was exposed)
- `packet_length` came off the wire and sized the input buffer before any check, so a client could make sshd buffer gigabytes; it is capped at `MAX_PACKET_LEN` (256 KiB) first (S2)
- a padding length that left no payload made `packet[1 .. packet_length - padding_length]` panic and took the session down; `transport::payload_len` rejects it (S3)
- a packet with a bad MAC was dropped and the connection kept waiting for data that would never verify; it is `PacketError::BadMac` and the connection closes (S4)
- the version line had no length cap, and a client that sent its version line and KEXINIT in one segment had the KEXINIT dropped; the line is capped at 255 bytes (RFC 4253 4.2) and the rest of the buffer is parsed (S5)
- `CHANNEL_REQUEST` answered `CHANNEL_SUCCESS` to every request type, so `subsystem sftp` was accepted and then nothing answered and `sftp`/`scp` hung forever; only `shell`, `exec`, `pty-req`, `env` and `window-change` are supported and the rest get `CHANNEL_FAILURE` (S6; verified live: `sftp` fails in 0.1 s)
- every `CHANNEL_OPEN` was confirmed whatever its type, so `ssh -W`/`-L` "succeeded" and hung; a non-`session` type gets `OPEN_UNKNOWN_CHANNEL_TYPE` and a second channel `OPEN_RESOURCE_SHORTAGE` (S7; verified live: `ssh -W` fails at once)
- the client's initial window and `WINDOW_ADJUST` were never read, so sshd could send more than the client allowed (RFC 4254 5.2); `remote_window` is tracked, stdout reads are sized by `transport::stdout_read_budget` (half the window when `\n` becomes `\r\n`) and the final drain waits for an adjust (S8)
- an `exec` command that was not UTF-8 ran `/bin/sh -c ""` and reported success; it reports why and exits 127 (S9)
- the log line carried the whole `exec` command line, which can hold secrets passed as arguments; it keeps the first 120 bytes, cut on a character boundary (S10)
- `--port 22x` silently served on the default, unknown flags and config keys were dropped without a word, and `--help` started a server; these print a warning with the default that applies (deliberately not fatal, so a remote-only box stays reachable) and `--help` prints usage and exits (S11)
- `SERVICE_REQUEST` accepted any service name; it must be `ssh-userauth` (S12)

## VFS & Filesystem (163 fixes, 56 docs)

### docs/archive/PATH_THROUGH_A_FILE_ENOENT.md
- `stat`, `open`, `access`, `readlink`, `chown`, `utimensat` and others answered `ENOENT` for a path that leads through a regular file, where Linux says `ENOTDIR`: the handlers asked `exists()` and returned a fixed errno; `fs::missing` gives the filesystem's reason.
- `statfs` succeeded for a path that is not there, with the numbers of the mount it would have been on; it refuses now.

### docs/archive/SYMLINKED_DIRECTORY_PATHS.md
- `open(link, O_DIRECTORY)` was `ENOTDIR` for a link to a directory, so listing through a link failed; the target decides now, for `O_CREAT` too.
- `lstat`, `readlink`, `mkdir`, `unlink`, `rename`, `link`, `chdir` and the other calls that leave a final link alone also failed on a link in the middle of the path, and `O_EXCL` succeeded on an existing file; `resolve_parent` follows all but the last component.

### docs/archive/EXT2_SYNC_WRITE_COST.md
- Every ext2 file write flushed its data and inode-table blocks to the device before returning (132 µs for an 80-byte append on the yoga7's NVMe against 1.3 µs on Linux), so a program logging to a file on the root crawled; `/dev/power` `ext2_flush_ms` defers data writes to a periodic flusher (off by default; `fsync`/`sync`/`reboot` still flush at once)

### docs/archive/EXT2_60_BYTE_SYMLINK.md
- A symlink whose target is exactly 60 bytes was stored inline, where the format allows 59; `e2fsck` calls it invalid and deletes it on repair.

### docs/archive/EXT2_DIRENT_OVERRUN_PANIC.md
- `add_dir_entry` trusted an on-disk `rec_len` that ran past the directory, so creating a file there indexed past the buffer and panicked the kernel inside the BKL, wedging every core (yoga7, Chromium scrolling); `add_dir_entry` and `remove_dir_entry` now check each entry and return `Corrupt`
- `write_file`, `create_dir` and `create_symlink` checked a name's existence under a read hold and added it under a later write hold, so two creators of one name both added it (`e2fsck`: duplicate entry); the check is now under the write hold and `add_dir_entry` refuses an existing name
- `rename`, `remove_file`, `remove_dir`, `chmod`, `chown`, `set_times` and `fallocate` resolved their path before taking the write hold, so an unlink racing a rename onto the same name removed the new entry and dropped a link of the freed (possibly reissued) old inode; all resolve under the write hold

### docs/archive/AKUMA_EXT2_CLEANUP.md
- §2.3: `read_inode` heap over-read (UB) — a rev-1 superblock's `inode_size` was taken off disk with no minimum check, so an image with `inode_size < 128` blitted a whole `Inode` out of a smaller allocation
- §2.3: mount divided by a disk-supplied `blocks_per_group`, panicking on a corrupt image that set it to 0
- §2.3: `1024 << block_size_log` shifted by a disk-supplied `u32` — debug builds panicked, release builds wrapped into a garbage block size that mistook every later byte on the disk
- §4.2a: orphaned-write-lock recovery never fired — it stored a bare tid and asked `is_thread_dead(tid)`, but tids are recycled 256-slot indices, so the answer usually described a live *new* occupant and a killed holder wedged the filesystem permanently
- §7: a thread killed holding a *read* lock wedged every future writer forever — the old design tracked one writer tid and nothing else, so no code path could notice
- §6.2: `rmdir` never zeroed the directory's own `hard_links` (it decremented only the parent's), so every removed directory left a freed inode whose record still claimed links — `e2fsck`: "in use, but has dtime set"

### docs/archive/STAT_AND_UNLINKAT_FIX.md
- Root cause 1: `stat()` returned `st_ino=0` for every file
- Root cause 2: `unlinkat()` ignored `dirfd` and flags
- Root cause 3: pipes broken in dash (missing `dup3` + `pipe2` stub)

### docs/archive/SYMLINK_ELF_LOAD_FIX.md
- Symlinked ELF binaries (e.g. `/bin/ls` → busybox) loaded before symlink resolution
- `busybox --install` returned "Operation not permitted"

### docs/archive/EXT2_FIRST_DATA_BLOCK_FIX.md
- ext2 `first_data_block` off-by-one

### docs/archive/GETDENTS64_DIR_CACHE_FIX.md
- getdents64 directory cache root-cause fix

### docs/archive/GIT_KERNEL_HANG.md
- git kernel hang root-cause fix

### docs/archive/GO_COMPILE_CRASH_DEBUGGING.md
- Go `compile` crash — kernel xattr code path bug

### docs/archive/WRITE_AT_SYSCALL.md
- `O_TRUNC` not honored in `sys_openat`

### docs/archive/CONCURRENT_WRITE_POSITION_RACE.md
- Two threads sharing a fd (`CLONE_FILES` — any pair of `pthread_create`d siblings) calling `write()` close together could corrupt each other's output: `sys_write` read a cloned `.position` under a lock, performed the actual disk I/O with the lock released, then wrote the advanced position back under the lock again — a TOCTOU gap that let two racing writes land at the same on-disk offset (measured: 136/800 64-byte blocks cross-thread-mixed under 4 racing threads); fixed via `SharedFdTable::reserve_write_pos`, which reads and advances the position in one lock hold before I/O starts (`O_APPEND`'s equivalent race via a fresh `file_size()` read is untouched, tracked as a known gap)

### docs/archive/EXT2_BLOCK_CACHE_DEFAULT_AND_CHUNKING.md
- The large ext2 block cache (`fs-cache`) was opt-in and no shipping build (including `release`/devbox) ever opted in, leaving a pathological 256KB/64-slot FIFO ring against a 1MB readahead; fixed by adding it to `default` features (2.7× faster `hello_std`, RAM floor for the `rustc` workload dropped from >2GB to 1GB)
- `ClockBlockCache`'s backing store was one contiguous `Vec<u8>` that geometrically doubled to a single 512MB realloc, ballooning the kernel heap to 1152MB and destabilizing sshd; fixed via chunked `Vec<Vec<u8>>` backing plus a lower cap formula (25%→12.5% RAM, 512MB→128MB max)

### docs/archive/TRIM_FAT_EMBARASSING_DUPLICATIONS.md
- ext2 thread hooks were read/written through a bare `static mut` with no synchronization — a genuine data race between the hook-registering thread and readers retrying a lock acquisition; fixed by reusing `akuma-exec`'s existing lock-free `OnceCopy<T>` cell (release store at `init_thread_hooks`, acquire load at each read) rather than inventing a second mechanism
- `test_openat`'s pre-test clean-slate step and its post-test teardown tracked different file lists — the symlink case's `link.txt`/`target.txt` were only in teardown's list, so a crashed run's leftover symlink inputs survived into the next boot's clean-slate step; fixed by one shared `LEFTOVERS` list used by both

### docs/archive/NCA_FD_NONBLOCK_TOCTOU.md
- `sys_close` cleared an fd's `cloexec` flag immediately after freeing its table slot but its `nonblock` flag only after the slot's resource-cleanup match arm ran; in that window a concurrent thread on the same shared fd table (`CLONE_THREAD`) could `alloc_fd` the exact same fd number for an unrelated new pipe, inherit the previous occupant's stale `nonblock` bit (or have its own legitimately-set flag wiped out by the closer's now-late clear) — real `cargo`/`rustc` spawns from cargo's multi-threaded jobserver hit this as a spurious `EAGAIN` on what should be a blocking child-error-pipe read (24/40 failures reproduced under 4 concurrent threads); fixed by clearing `nonblock` immediately alongside `cloexec` in `sys_close`/`sys_close_range`, copying `nonblock` onto `newfd` in `sys_dup3` (which shares the open-file-description on real Linux but didn't propagate the flag here), and defensively clearing both flags in `alloc_fd_from` before a freed fd number is ever reissued

### docs/archive/APK_OTMPFILE_DIR_FD.md
- `sys_openat` neither implemented `O_TMPFILE` nor rejected write-mode opens of directories, so apk-tools 3's atomic-write path (`openat(dirfd, ".", O_RDWR|O_TMPFILE)`) silently succeeded with a writable fd on the directory itself, and every subsequent `write()` failed `EISDIR` at the wrong syscall — `apk update`/`apk add` installed files but never wrote the database; fixed by answering `O_TMPFILE` with `EINVAL` (apk falls back to `.tmp`+`renameat`, which works) and write-mode opens of an existing directory with `EISDIR` at open() time (closes `DEVBOX_ISSUES.md` Issue 20)

### docs/archive/DEVFS_MISSING.md
- `/dev` had no real directory backing — `ls /dev` showed nothing, and `stat`/`newfstatat`/`statx` only recognized `/dev/null` and `/dev/zero` via two independently-hardcoded copies, so `/dev/random`, `/dev/urandom`, `/dev/dsp`, and every block device all `stat()`ed `ENOENT` despite `open()`ing successfully; fixed with a single device table (`crates/akuma-vfs/src/dev.rs`) wired into `list_dir`/`metadata`/`exists`, replacing the duplicated `sys_newfstatat`/`sys_statx` special-casing — boxes deliberately get no synthetic `/dev` entries at all (except `null`/`zero`/the rump tap)

### docs/archive/RAW_BLOCK_DEVICE_FD.md
- `open()` on a `/dev/vdX` block-device node returned `ENODEV` unconditionally since a raw block fd had no consumer; fixed with a `BlockDev` file-descriptor variant wired through `read`/`write`/`lseek`/`fstat`, with a write-open of a *mounted* device refused `EBUSY` (checked once at `open()` time via `device_is_mounted`) so a raw write can't go behind `Ext2Filesystem`'s block cache

### docs/archive/EXT2_PER_FD_INODE_READ_PATH.md
(The per-fd inode cache itself is a read-path optimization and is not counted; these are the four pre-existing defects that had to be fixed before an fd could hold an inode across calls, found by asking "what else can free an inode a reader still names?")
- `read_at_by_inode` did not refuse directories, so a `read(2)` on a directory fd walked directory blocks as file data instead of returning `EISDIR`
- `rename` freed its destination inode with no pin check, so an fd holding that inode was left naming a freed number — the same class the per-fd cache would have made reachable on every open file
- `truncate_inode` reads `direct_blocks` as block numbers, but a fast symlink stores its target *string* there; `remove_file` guarded against it and `rename` did not, so renaming a file over a symlink freed whatever blocks the target characters happened to spell
- `rename(a, a)` (the same path twice, or two hard links to one inode) unlinked the shared inode, dropped its last link, freed it, then re-added a directory entry pointing at the freed number — `mv a a` destroyed the file and left a dangling entry, where POSIX requires a successful no-op

### docs/archive/EXT2_PERFORMANCE_AUDIT.md
(2026-08-26 follow-up only. Fixes A, B and D-lite of that section are write-deferral/zero-fill optimizations with no defect attached and are not counted; these two are the defects found alongside them.)
- `write_dir_range`'s cross-block `rec_len` merge was latent-wrong when a dirent edit spanned a block boundary
- `add_dir_entry` / `remove_dir_entry` rewrote every block of the directory per call via `write_inode_data`, making filling or emptying a directory O(N²) in its size rather than O(1) per edit

### docs/archive/UTIMENSAT_STUB_TOUCH.md
- `utimensat` (`nr::UTIMENSAT`) was a bare `=> 0` stub that always reported success, so busybox `touch`'s ENOENT-then-create idiom never fired and `touch newfile` exited 0 while creating nothing — a stub whose success return actively suppressed the file creation; fixed with a real handler (`fs::sys_utimensat`) returning `ENOENT`/`EBADF`/`EFAULT`/`EINVAL` from the real dirfd/path/times validation, matching Linux's argument-before-path-lookup ordering
- `akuma_vfs::Filesystem` had no operation to set an inode's timestamps at all, so `touch -d`/`touch -t` silently changed nothing and a plain re-`touch` of an existing file never refreshed its mtime (`make` would never see a target as newer); fixed via `Filesystem::set_times(path, atime, mtime)` (each an `Option`, `None` meaning `UTIME_OMIT`) implemented in ext2 (mirroring `chmod`, deliberately not bumping mtime for an atime-only call) and the mtime half in memfs

### docs/archive/EXT2_UNLINK_INODE_BLOCK_LEAK.md
- `release_last_link` called `DeferredFrees::push` as a bare statement, discarding the `false` that means "no room, you must handle this", then zeroed `hard_links` and wrote the inode back anyway — leaving it allocated with no name and no queued free. `#[must_use]` on `push`, plus a forced drain-and-retry and `DEFERRED_FREE_SLOTS` 256 -> 4096, so the surplus is no longer abandoned
- `is_pinned` fell out of its `PROBE_LIMIT` loop to its conservative `true` on a table saturated with **tombstones** — `release` leaves `(inode, 0)` and nothing removed it — so it answered "pinned" for *every* inode with zero live pins and no overflow, freezing `drain_deferred_frees` at **0 frees in 4567 calls** and driving its queue to the bound. Fixed by `compact_tail`: clear a tombstone when the next slot is already empty (sound because linear-probe chains are contiguous and end at the first empty slot), CAS not store to close the insert race. Per-build disk growth +141 MB -> **0 MB** over six consecutive clean builds
- `acquire` recorded the first tombstone it walked past but only consulted it inside its `cur == 0` branch, so a 32-slot window with no empty slot reported overflow while holding a reusable slot — on a table 0.5 % live. `pin_ovf` 21 -> 0
- One lost pin set a single global overflow flag, which made `is_pinned` conservative for every inode at once; overflow is now accounted per hash region, so a lost pin confines its blast radius to ~1/64 of the table instead of stalling every deferred free

### docs/archive/AKUMA_AMD64_4B_PREREQUISITES.md
- Slice A: `O_DIRECTORY` was never read on this target, so `open(regular_file, O_DIRECTORY)` returned a working descriptor — `ENOTDIR` now, after `akuma_syscalls_abi::open_flags` gave the x86_64/aarch64 flag words a translation at `sys_openat`'s boundary (the two transpositions also silently defeated glue's `O_TMPFILE` refusal)
- Slice A: the `O_DIRECTORY` refusal sat above the existence probe, so `open("/no/such/path", O_DIRECTORY)` answered `ENOTDIR` instead of `ENOENT`
- Slice B: `fstat` on a directory descriptor answered `EBADF` (the `S_IFDIR` arm was unreachable for every ext2 directory), so musl's `fdopendir` failed and `/proc` renders were reported as zero-length directories
- Slice B: seven `read`/`pread`/`lseek` call sites flattened every filesystem error to `EIO`; all four `*at` arms' partial errno subsets now route through one `fs_error_to_errno` table
- Slice B: `getdents64` on a regular file answered `ENOENT` instead of `ENOTDIR`
- Slice B: `lseek(SEEK_END)` on a directory silently meant `SEEK_SET(0)`
- Slice B: `fstat` on a `/proc` render reports `S_IFREG | 0444` and its true size, matching `newfstatat`
- Slice C: `flock_release`'s `not_wired!` panic sat on `SharedFdTable::close_all`'s ordinary `File` teardown path — a vacuous no-op that could only fire on a bug elsewhere, and destroyed the evidence when it did

### docs/archive/AKUMA_AMD64_4B_FLIP.md
- `register_exec_process`'s default table was `with_stdio()`, so once the registered table became the descriptor authority `write(1, …)` routed into `sys_write_file` and every ring-3 test went silent
- synthetic `/proc` descriptors stored the bare rest (`1/statm`) as their path, so every `/proc` read became a failed `fs::read_at` once paths were classified by prefix

### docs/archive/AKUMA_AMD64_4B_FOLD_BATCH1.md
- glue's `fs.rs` arms sat behind `is_initialized()`, whose only setter was the AArch64 `fs::init()`, so every folded arm on amd64 answered `NotInitialized` flattened to `EIO` — `mount_root_on` calls the new `akuma_vfs_glue::fs::mark_initialized()`
- `sys_setsockopt` read the option value off the caller's stack with a raw `read_volatile` — a `CR4.SMAP` violation that killed the kernel in ring 0; it goes through `uaccess::read_val` now, the same omission fixed in `sys_accept` earlier

### docs/archive/AKUMA_AMD64_4B_FOLD_BATCH2A.md
- the console was recognised only as an *unbound* fd 0/1/2, so a process whose stdio was bound had `write(1, …)` fall through to `sys_write_file` and answer `EBADF` — `INIT=/bin/hello` printed none of the program's own output; `fd::console_end` answers both spellings
- registered processes get the `SharedFdTable::with_stdio` triple back: with 0/1/2 absent, glue's `alloc_fd_from(0)` hands the first `open` fd **0** and every later write to fd 1 lands in that file
- `O_APPEND` derived its position from the descriptor's own cursor, so two append descriptors on one file both started at the same offset and the second clobbered the first (`AAAC` where Linux gives `AAABC`)

### docs/archive/AKUMA_AMD64_4B_FOLD_BATCH2B.md
- the **shared** `ProcFilesystem::metadata` fell through to `is_dir: true` for `<pid>/<anything>`, so `stat("/proc/1/smaps")` reported a directory for a path the same filesystem's `exists` and `read_at` deny — and `sys_openat` then skipped its existence check and handed out a descriptor (AArch64 carried it too)
- `readlinkat("/proc/self/exe")` with no current process answered the fabricated target `/bin/unknown`; `ENOENT` now
- `/proc/<pid>/exe` pointed at `argv[0]` (`ls -l` showed `-> ls`), a symlink that opens nothing — `sys_spawn`/`sys_execve` register the resolved path

### docs/archive/AKUMA_AMD64_4B_FOLD_BATCH2C.md
- `sys_write_file` "accepted and dropped" every write to a synthetic `/proc` path; writes reach the mounted filesystem's `write_at` now

### docs/archive/AKUMA_AMD64_4B_FOLD_BATCH2D.md
- `openat`'s `mode` argument was taken as `_mode` and thrown away, so every file this target created got whatever `write_file` picked
- `openat(-5, "rel")` resolved the bogus negative `dirfd` against `/` instead of answering `EBADF`
- `path_from_user` read 256 bytes and answered `EFAULT` past it, against glue's 1024-byte bound
- the boot row (`make_test_process`) had no stdio triple, so the suite's first `open` returned fd **0** and every `fd >= FIRST_FILE_FD` check read a successful open as a failure
- `MAX_FDS` bounded `install` but not lookup, so an `open` past 256 succeeded and every later syscall on it answered `EBADF` (`fd: a full table is EMFILE` measured `got 0x100`)
- `amd64_ring3_check.py`'s kernel-heap witness had been dead since 2c: it read `/proc/meminfo`'s `Cached:`, which the mounted procfs defines as the file-page cache amd64 has none of, so it scored `0 -> 0 kB, drift +0` — the heap is rendered under `Slab:` now and the check fails when the row is absent

### docs/archive/AKUMA_AMD64_4B_FOLD_BATCH3A.md
- the untimed-park backstop lived in `crates/akuma-kernel-amd64/src/sched.rs` while `akuma-syscalls-glue` parks `schedule_blocking(u64::MAX)` in 22 places, so folding `read`/`write` onto the pipe arms would have turned a 1 Hz degradation into a silent unrecoverable hang — `park_indefinitely` + `set_untimed_park_backstop_us` moved into `akuma-threading`
- amd64 never registered a prefault hook, so every shared arm's fail-closed `validate_user_ptr` answered `EFAULT` for a page ring 3 had not touched — `apk` reported `v2 database format error` for a file the kernel had refused to read; `mm::prefault_user_range` is registered now
- the boot suite's `usermode` block had no process identity, so `spawn`/`busybox`/`execve`/`fork`/`redirect` all went `EBADF` the moment `read`/`write` resolved `current_process_shared()` first
- `rewinddir` never worked: a seek to 0 reset the entry index and left the first `dir_cache` snapshot in place for the life of the descriptor
- `lseek` on a console descriptor answered `EBADF` instead of `ESPIPE` — the guard fired before the table lookup and could not tell a console from a closed fd
- `getdents64` reported every `/dev` character node as `DT_REG`
- `EPOLLET` edges were never re-armed after a pipe or socket read, or a short socket write
- two `CLONE_FILES` siblings each read a stale file cursor and wrote over each other on disk; the position is reserved under one lock hold now
- glue's `/dev/urandom` read arm named `akuma_virtio::rng` outright, so it was `EIO` on any machine without virtio-rng — `dev_urandom_fill` is a hook, the shape `sys_getrandom` already had

### docs/archive/AKUMA_AMD64_4B_FOLD_BATCH3B.md
- `fstat` on a socket answered `EBADF` on **both** kernels (`fstat_fill` had no `Socket`/`UnixSocket`/`RumpSocket` arm); Linux's `S_IFSOCK | 0777` now, fixed in glue
- `newfstatat` did not implement `AT_EMPTY_PATH`: the `fstat`-spelled-as-`fstatat` form resolved `""` against `dirfd` and answered `ENOENT` for a pipe or socket
- `statx(2)` was `ENOSYS` on this target — it had no row in `akuma_syscalls_abi`'s table, which a modern `stat(1)` and Rust's `std::fs::metadata` both try first

### docs/archive/AKUMA_AMD64_4B_FOLD_BATCH3C.md
- `fcntl`'s `F_SETOWN`/`F_GETOWN`/`F_GETLK`/`F_SETLK`/`F_SETLKW` answered `EINVAL`; nginx's `ngx_spawn_process` treats a failing `F_SETOWN` as fatal before it forks
- `dup`/`dup2`/`dup3`/`F_DUPFD` allocated from `FIRST_FILE_FD` instead of Linux's lowest-free-including-0/1/2
- `faccessat` resolved every path from the root, ignoring `dirfd`
- `utimensat` answered `EFAULT` for the `path == NULL` (`futimens(fd)`) form and had no ns-range validation
- `akuma-syscalls-glue`'s own `SyscallHooks` table was never registered on this target — its AArch64 registrar does not build for x86_64 — so `utc_time_us()` always returned `None`: `touch`'s "now" was 1970 even with SNTP synced, and every absolute-deadline futex wait computed from a zero clock

### docs/archive/AKUMA_AMD64_C1_STEP4A_VFS_ADOPTION.md
- `sys_openat` did not follow symlinks at all — it handed the link's own path to `read_file`, so `ln -s` succeeded, `readlink` printed the target and `cat` through the link answered `ENOENT`

### docs/archive/AKUMA_AMD64_C2_SLICES_1_TO_4.md
- the amd64 `alloc_error_handler` answered an OOM with `halt()`, permanently removing a core that held the BKL — the bare-metal signature-B ssh lockout; it abandons the lock before halting now
- `fd.rs`'s write path grew its whole-file cache with `resize`'s doubling, so one large write needed ~3N of kernel heap; `try_reserve` with exact growth, and `ENOMEM` to ring 3
- the fork path bumped pipe references twice (`clone_deep_for_fork` after `inherit_fds`) and released once at close, so `yes | head -n 1` blocked forever
- `impl Drop for SharedFdTable` runs `close_all()`, which fired the real close hooks for **mirror** entries, so a dying child closed pipes it did not own — including the shell's stdio bridge onto `sshd`; a 30-grandchild fork loop killed the metal box with `[BKL] stuck` and `[TLB] stuck`
- the whole-file cache truncated implicitly at close by persisting an empty buffer, so `O_CREAT` without `O_TRUNC` destroyed the file

### docs/archive/AKUMA_AMD64_C2_SLICES_6_AND_7.md
- the reap called `pipe::free`, destroying a pipe whatever its end counts said — including under `sshd`'s still-open `/proc/<pid>/fd/0`, whose later `close` landed on a pipe that was gone (harmless only because pipe ids are never recycled); it is `pipe::close_write` now
- a spawned child's fd 2 was answered out of `Spawn::stdout_pipe`, so after `sh -c "echo O; echo E 1>&2" > file` the stderr line never appeared anywhere; fd 2 is a second *name* on fd 1's description now, which is what survives the redirect
- `fcntl`'s `F_DUPFD`/`F_DUPFD_CLOEXEC` were missing, and `busybox ash` forgives only `EBADF` — so `echo x > file` worked by accident while fd 1 was unbound and raised before `openredirect` the moment fd 1 became real
- `fstat` on a pipe or socket answered `EBADF`; `S_IFIFO`/`S_IFSOCK` now
- `lseek` on a bound 0/1/2 answered `EBADF` because its guard was `fd < 3` rather than `fd < 3 && !is_bound(fd)`; `ESPIPE` now, which musl's `FILE` layer treats as unbuffered where `EBADF` is fatal
- `sys_spawn`'s failure path dropped an unregistered `Arc<SharedFdTable>`, whose `close_all()` fired `not_wired!` panics; the two socket hooks are wired, so that mistake is a double close instead of a dead machine
- **`O_TRUNC` never truncated**: `akuma_ext2::write_at`'s first statement returns `Ok(0)` for an empty buffer before resolving the path, so `echo x > f` left the old tail behind the new head — silent data corruption in the commonest shell idiom there is
- `O_CREAT` never created a zero-length file, so `: > f` and `2> err` produced nothing
- `O_CREAT | O_EXCL` on an existing path silently succeeded, telling two callers of the same lock file that they both won
- nothing had ever wired a **descriptor** to `/dev`: `echo hi > /dev/null` was a write error and `cat /dev/null` was `ENOENT` (`ls > /dev/null` looked fine because busybox `ls` swallows the error); the four character nodes plus `/dev/tty` are served for real, with the device arm ordered ahead of the existence probe

### docs/archive/AKUMA_PIPES_EXTRACTION.md
- amd64's pipe had one `write_closed` flag and no reader count, so a full buffer and a reader-less pipe were the same observation and `write_pipe`'s retry loop spun forever: `busybox yes | busybox head -n 1` hung the shell. `write` answers `None` for a broken pipe now and the loop returns `EPIPE`
- `release(PipeRead)` freed the slot outright for a spawn-owned pipe, so subsequent writes by the child landed in a cleared buffer and reported success; the pipe is destroyed only when both end counts reach zero
- the crate's `read` woke a parked writer on a zero-byte read, which drains nothing and makes no room — the same rule `write` already applied to `Wrote(0)`

### docs/archive/AKUMA_AMD64_STREAMLINING.md
- `busybox ps` printed its header and no rows, `ls /proc` printed nothing and `top` said `can't change directory to '/proc'` — **with exit status 0 and no error anywhere** — because `/proc` was a real, empty ext2 directory on the image, so `openat` resolved it and `getdents64` succeeded with zero entries; `akuma-procfs` (shared, 17 host tests) is the formats half
- the `/proc/<pid>/stat` line emitted **41** fields where its own comment listed 44; `ps` counts to field 14 and stops, so anything reading `rss` or `policy` read a neighbour's value or ran off the end
- `comm` truncation sliced `&name[..15]`, which **panics the kernel** if byte 15 is inside a multi-byte character — reachable from any program that names itself in UTF-8
- `sys_spawn`/`sys_execve` parsed argv, handed it to the loader and dropped it, and it cannot be read back out of the child's stack later — so every process reported the name of whatever spawned it and a session showed a column of `sh`
- `busybox` stats `/proc/1/` **with a trailing slash**, which `strip_prefix("/proc/")` left as `"1/"` matching no arm; `procps_scan` treats a failed `stat` as "the process exited" and skipped every pid silently
- the syscall tracer printed paths for `open` and the `*at` family but not for `stat`/`lstat`/`access`/`chdir`, so an `ENOENT` from a first-arg-path syscall was a number with nothing attached
- `ls /proc` listed names whose `stat` then said `No such file or directory`, because the listing and the `open` handler had drifted apart

### docs/archive/AKUMA_AMD64_EXT2_CROSS_FILE_CORRUPTION.md
- concurrent `O_APPEND` writers lost writes (273/271/264 of 300 lines) because `sys_write` read the size and called `write_at` as two steps; `Filesystem::append` picks the offset inside the state write lock and writes under one hold
- no durability barrier at all on amd64: nothing sent SCSI `SYNCHRONIZE CACHE` to the USB disk and `reboot` flushed nothing, so a bridge acknowledging `WRITE(10)` from a volatile cache lost the bitmap update at `reboot -f` and the allocator re-issued blocks to a second file (170 cross-linked blocks, 65 distinct); `UsbDisk::flush` sends `SYNCHRONIZE CACHE (10)`, ext2 `sync` ends at `dev.flush()` and `perform_reset` flushes first (existing damage needs an offline `e2fsck`)
- `sync`/`syncfs`/`fsync`/`fdatasync` were not dispatched on amd64 (x86_64 162 had no `syscall_table!` row, so `busybox sync` got `ENOSYS`); real handlers and `Sync`/`Syncfs` rows added
- `free_block` accepted a second free of an already-free block and inflated the free counts; it refuses with `[E2-DFREE]`, and the in-kernel `audit()` (`/.ext2audit`) reports claimed-twice and claimed-but-free blocks

### docs/archive/AMD64_GIT_REPO_VANISH.md
- `Ext2Filesystem::truncate` shrink only moved `i_size` and freed nothing, leaking the blocks and leaving `e2fsck` `i_size should be`; `free_blocks_from` frees every data block past the new end through direct, singly- and doubly-indirect levels and every pointer block it empties
- after a shrink, re-extending reused the still-referenced blocks without zeroing, so bytes past the old cut read back as stale data where POSIX promises zeros; the surviving tail of the new last block is zeroed
- an extend that failed partway (ENOSPC) returned with `?` before writing the inode, leaving blocks allocated in the bitmap that no inode referenced; the allocations are rolled back and the inode and metadata written before the error returns
- an extend over a hole in the file's last partial block allocated it with `zero_leaf = false`, so the bytes before the old EOF read as whatever the block held before; now `true`

### docs/archive/AKUMA_PROC_ENUMERATION_HANG.md
- `/proc` listed every process that ever ran (9 556 entries after 15 minutes) because `mark_exited` was reached only from glue's `exit`/`exit_group` and the syscall-log map was pruned only when someone read `/proc/<pid>/syscalls`, so `ps`/`ls /proc` never finished on a long-running box and the heap leaked about 2 KB per process; `table::unregister_process` now calls `mark_exited`, the listing prunes expired logs, and a reused pid starts a fresh log

### docs/archive/HARD_LINKS.md
- `link(2)` was emulated by copying the file into a kernel `Vec`, so `link(a, b)` silently overwrote `b` (no `EEXIST`, `link`-as-lock had two winners), ignored `flags`, and `st_nlink` was a constant; a real `Filesystem::link` (ext2 under one write hold, overlay copy-up, `EXDEV`/`EMLINK`, `AT_EMPTY_PATH`) replaced it
- a cross-mount `rename` answered `NotSupported` -> `EIO`, which `mv` reports instead of falling back to copy-and-delete; it is `EXDEV` now (`resolve_same_mount`, shared with `link`)
- ext2's `rename` wrote `FT_REG_FILE` for every non-directory, so a renamed symlink or socket came back from `getdents64` as `DT_REG`; one `dirent_type()` helper serves `rename` and `link`
- directory `st_nlink` was the constant 2, which claims no subdirectories and is the value GNU `find`'s leaf optimisation acts on; ext2 reports the real count
- `akuma-tar` turned every hard-link entry into a relative symlink because `linkat` copied; it makes real links and keeps the symlink only as the `EPERM`/`EXDEV` fallback
- amd64's x86_64 `link` (86) had no `AT_FDCWD` shim and reached nothing; it routes to `linkat`

### docs/archive/AKUMA_PROC_TREE_UNIFICATION.md
- No directory listed `.`/`..` on either kernel, so an empty directory streamed zero `getdents64` records (`ls -la` printed `total 0`); `DOT_ENTRIES` now leads every filesystem's listing
- A thread directory listed `task`, so `.../task/<tid>/task` listed the group and `.../task/<tid>/task/<tid>` did not resolve (`find /proc` errored for every pid)
- `<pid>/fd` always listed `2` while `exists` asked the descriptor table, so a process that had closed stderr listed an entry `stat` refused
- `is_symlink`/`read_symlink` never learned the `task` alias, so `<tgid>/task/<tid>/exe` and `.../fd/<n>` were listed as symlinks and denied as symlinks
- `is_symlink` answered yes for nonexistent names (`123/fd/5` with no pid 123), so `lstat` of an absent fd reported a symlink rather than `ENOENT`
- `u32::from_str` accepted `+7` and `007`, so one pid directory was reachable under several names; only canonical numbers resolve now
- `<tgid>/task/<tgid>` had the inode of its own ancestor `<tgid>` (a hash of the aliased path), which `find` and `rg --follow` read as a filesystem loop; the thread view mixes the tgid into the hash
- A too-small `getdents64` buffer returned 0 (end of directory) instead of `EINVAL`, silently truncating the listing
- `/proc` root did not list `self`; it lists it as a symlink, for a caller that has a process
- `read_symlink` for `<pid>/fd/<n>` skipped the box rule; it is behind the same resolve as everything else

### docs/archive/AMD64_UNSAFE_REDUCTION_TRAP_MSR.md
- `sys_getdents64` cloned the fd's whole directory snapshot per call, so `ls /root` on a 145 k-entry directory (5.5 MiB of dirent data) re-allocated ~100 k `String`s per call under the VFS BKL and burned a core for minutes; a pure `getdents_step` fills by slice and the snapshot is moved into the fd once
- `proc.get_fd` deep-cloned the `FileDescriptor`, snapshot included, so every `getdents64` still paid a full clone (70 ms/call on the metal); `SharedFdTable::with_fd` borrows the live entry in place (a 4,038-call stream in 446 ms)
- Every `stat`/`open`/`exec` path component read the whole directory (`lookup_path` -> `read_inode_data` + `parse_directory`), 238 ms per `stat` in that directory; `Ext2Filesystem::find_in_dir` scans block by block and stops at the match (50 stats: 11.9 s -> 0.58 s)
- herd's `hda-capture` service (`restart = true`, exits at once) wrote a `dmesg-boot-<ts>.txt` into `/root` every ~3 s, 146,113 files and a 5.5 MiB directory in ten days, which is what turned every lookup into a linear scan; the script writes `/var/log/dmesg/hda-boot-*.txt` pruned to the newest 20 and the service is disabled

### docs/archive/EXT2_DIRENT_TYPE_WITHOUT_FILETYPE.md
- `add_dir_entry` and `create_dir`'s `.`/`..` wrote a dirent type into byte 7 on filesystems without `INCOMPAT_FILETYPE`, where that byte is the high half of `name_len` and must be 0, so e2fsck cleared 42,815 entries of the Infinity guest's disk; the type is written only when the superblock declares the feature
- `read_dir` took byte 7 alone as the type, and `DirEntry` has no "unknown", so a 0 read as "regular file": after e2fsck every directory the guest had made listed as a file and git saw them all as untracked; the byte is trusted only with the feature and nonzero, otherwise the inode decides

### docs/archive/EXT2_TRIPLE_INDIRECT_AND_LARGE_FILES.md
- the block map stopped at doubly indirect (`get_block_num`/`ensure_block` answered `NotSupported`, and truncate never freed `i_block[14]`), so no file passed 12 + 1024 + 1024² blocks, about 4 GiB at 4 KiB blocks, and a guest image on an Akuma host could not grow (`truncate` → `EIO`); triple indirection is mapped, allocated and freed
- `metadata`, `read_at`, `read_at_by_inode`, `read_dir` and `write_at` used `i_size_lo` alone, so past 4 GiB a size read modulo 2³² and a write extended only the low word; a regular file's size is 64 bits through `Inode::file_size`/`set_file_size`, and the first file past 2 GiB sets `RO_COMPAT_LARGE_FILE`

### docs/archive/INODE_PIN_CONGESTED_WINDOW.md
- `inode_pin::is_pinned` still answered `true` when it walked a full 32-slot window without finding the key, though `acquire` only ever records a pin inside that window and counts the rest as overflow. A run of tombstones held open by a live entry, which `compact_tail` cannot clear, made every inode homed there read pinned, and ext2 deferred each of their unlinks forever: 65 inodes and 4,327 blocks after one `cargo clean` on the Taoxichuan guest. A full window without the key now reads unpinned

### docs/archive/UNLINKED_FILE_SPACE_RETURNED_LATE.md
- ext2 finished an unlink deferred by a pin only at the next unlink, rename or inode allocation, though the pin itself goes at an `munmap`, a `close` or a reap, none of them a filesystem call: a file unlinked while open or mapped kept its blocks after the last `close`/`munmap` and after exit, until an unrelated file was deleted, and stayed half-deleted across a crash. The pin table counts last-pin releases (`unpin_epoch`), and every ext2 write hold and `statfs` drains when that count has moved

### docs/archive/ETXTBSY_TEXT_BUSY.md
- Nothing stopped a writer rewriting a file that was being executed (lazy text pages are read from the inode after `execve`): a child that rewrote its own binary died with SIGSEGV and a signature checked at exec described bytes that no longer ran; `text_busy` pins `(filesystem identity, inode)` per executor and ext2 and `openat` answer `ETXTBSY`
- `openat`'s `O_TRUNC` path discarded the result of `write_file` (`let _ =`), so a refused truncate would have reported success having done nothing
- The first `text_busy` table keyed on the inode number alone, so a binary running from one mount blocked writes to same-numbered files on every other mount (three unrelated `akuma-ext2` tests failed); keyed on `(identity, inode)`

### docs/archive/MKDIR_UNDER_REGULAR_FILE.md
- `lookup_parent` returned a regular file as the "parent" because `lookup_path_internal` only checks the components it walks through, so `mkdir`/create under a file succeeded and corrupted it; ext2 now answers `ENOTDIR` (test added)

### docs/archive/PROC_SELF_FD_PATH_PREFIX.md
- Bun's `mkdir('/proc/self/fd/N/<name>')` was sent to procfs, which answered `EIO` (Claude Code's Bash tool failed with `EIO: mkdir /tmp/claude-0/-root`); `/proc/self/fd/N/` and `/proc/<own pid>/fd/N/` prefixes are now expanded to the fd's path in path resolution, `mkdirat` and `unlinkat`

### docs/archive/AKUMA_MULTIARCH_ATTEMPT_0.md
- AArch64 `openat` ignored `O_EXCL` on a present file, `O_DIRECTORY` on a file, `O_CREAT` on a directory and `O_NOFOLLOW` on a symlink; it refuses as Linux does
- Writes through an `O_RDONLY` fd and reads through an `O_WRONLY` fd succeeded (`write`/`pwrite`/`read`/`pread` on AArch64, `pwrite`/`read`/`pread` on amd64); they are `EBADF`
- `pread`/`pwrite` on a pipe or socketpair answered `EBADF` instead of `ESPIPE`
- amd64 `lseek` on `/dev/null`, `/dev/zero` and `/dev/urandom` returned the offset asked for; Linux returns 0

### docs/archive/DEVFS_KVM_NODES_NOT_LISTED.md
- `/dev/kvm0` and `/dev/kvm` were opened by the kernel's own `openat` arm but never in the devfs table, so `ls /dev` and `stat` showed neither and the hypervisor looked unwired; `DevProbe` gained `kvm_ctl`/`kvm_api` and the table the two root-only nodes (boxes still see neither)

### docs/archive/MEMFD_FTRUNCATE_SPARSE.md
- `ftruncate` growing an ext2 file wrote zeros through every new block (455 ms per 1 MiB memfd); it now leaves a hole.
- memfds and `/dev/shm` lived on the ext2 disk; tmpfs files are now inodes of a RAM filesystem, `/dev/shm` is mounted on every Akuma kernel and there is one `memfd_create`.
- amd64 `[PSTATS]` recorded x86_64 syscall numbers and named them from the asm-generic table (`epoll_pwait` printed as `memfd_create`) and counted forwarded calls twice; it now records the aarch64 number once.

### docs/archive/EXT2_HTREE_INDEX_FLAG.md
- Akuma's ext2 added entries to directories Linux had converted to htrees by splitting `..` over the index root, while `EXT2_INDEX_FL` still said "indexed", so `e2fsck` and Linux read file-name bytes as the index (three corrupt directories on the yoga7 root); a directory Akuma edits now stops claiming an index.

## Boot & Drivers (202 fixes, 48 docs)

### docs/archive/SMU_SILENCE_BKL_FREEZE.md
- Waiting for a GPU power firmware that no longer answers froze every core for seconds: the wait held the big kernel lock. It runs without it now, and nobody asks again for 60 s.
- `gpu psp load` a second time in one boot silenced the power firmware until a reboot; it is refused, and `gpu up` starts only what is missing.
- `top` and `ps` showed 0 memory for every process: `/proc/<pid>/stat` and `status` printed constants instead of `statm`'s numbers.
- Five `box` manifest tests failed on an amd64 host, because they asked for the host's image and expected the arm64 one.

### docs/archive/AMDGPU_DRIVER_REVIEW_FIXES.md
- HIP kept one launch-configuration stack for the whole process, so two launching threads could run with each other's grid and compute wrong results; the stack and last error are per thread.
- A GPU page fault stayed latched and every later process failed with it; the fault is read AMD's way and cleared.
- `close("/dev/gpu0")` gave up ownership while the mappings stayed, so a second process could drive the same ring; ownership ends at exit.
- A shader that never ended, or a queue stopped by a fault, needed a reboot; `gpu queue` forces a queue reset, and a printed sequence brings the GPU back.
- `gpu queue` zeroed the ring while the old queue could still read it; it stops the queue first.
- The queue's 64-bit write pointer was published as two stores; it is one.
- `gpu gart` pointed the GPU at its page table before the writes were known to have arrived; it reads the table back first.

### docs/archive/AMDGPU_DRIVER_LOG.md
- GFX remained power-gated after PSP autoload; the userspace driver asks the SMU to send `EnableGfxImu`.
- GPU health reported an older SMU snapshot; it requests a fresh metrics table before reading it.
- A new shader at the previous code address could execute stale instructions; each dispatch starts with `ACQUIRE_MEM`.

### docs/archive/AMDGPU_LAUNCH_PATH_HANGS.md
- The GPU doorbell could beat posted BAR0 queue or argument writes; the submitter reads back through BAR0 before ringing.
- A process could mistake an earlier process's fence value for its own completion; the launcher seeds its fence sequence per process.
- HIP copy validation allowed accesses into alignment padding; it bounds copies by the requested allocation size.

### docs/archive/AMDGPU_GART_INVALIDATE_RANGE.md
- GART invalidations acknowledged without evicting most translations; the driver programs the full invalidation range.
- The cached GART mode could leave CPU-written control data stale; the mixed default keeps control pages uncached and caches the bulk arena.
- `gpu gart` ignored a third option; it now parses every supplied option.

### docs/archive/YOGA7_THERMAL_RUN.md
- `/proc/power` rendered into a 1 KiB stack buffer that the yoga7's lines already filled exactly: `smu_last=` was silently dropped and the new `smu_thermal=` cut mid-field; now a static 2 KiB buffer.

### docs/archive/MT7925_ADDBA_DROPPED_AS_CIPHER_MISMATCH.md
- MT7925 Block Ack never started: the RX parser dropped every frame with a cipher-mismatch flag, which on a keyed link is every unprotected management frame from the AP, ADDBA included; now passed up undecrypted, as mt76 does.
- The RX FCS check read RXD DW1 bit 27 (the band index) instead of DW3 bit 24.

### docs/archive/CPPC_PER_CORE_REQUEST.md
- amd64 CPPC: `set_epp` built one request from the serving core's capabilities and every core wrote it, so a write served on a compact core (HighestPerf 144) capped the full cores (196); each core now builds its request from its own `CppcCaps1`.
- amd64 CPPC: the BSP, whose boot task parks in `allow_tick` rather than `idle_loop`, never applied the EPP request (`cppc_cores=11`); `allow_tick`'s halt calls `cppc_apply_local` too.

### docs/archive/PCI_CONFIG_WORD_WRITE.md
- amd64 PCI config 16-bit writes were a dword read-modify-write through `0xCFC`, so writing Link Control (`aspm=`), Command or PMCSR wrote back the neighbouring half and cleared its write-1-to-clear status bits; `akuma_port::PciConfigPorts::{read_word, write_word}` now write the word alone.

### docs/archive/YOGA7_SLOW_REBOOT_USB_FLUSH.md
- yoga7 `reboot -f` froze the box ~55 s with Bluetooth up: `usb_flush` sent SYNCHRONIZE CACHE to a USB disk that did not exist because the xHCI driver took its initial `block_len` as "a disk is there"; `Xhci::disk()` now requires a slot and a READ CAPACITY answer.

### docs/archive/YOGA7_STUTTER_BLACKOUT.md
- With display stutter on, the yoga7's panel went dark (pipe 0 frozen on one line, no underflow flagged) because the boot firmware scans out with `HUBP_TTU_DISABLE` set, so the hub never woke DRAM from self-refresh for scanout; `dcn_wm=linux` now writes pipe 0's urgency registers (values read off the hardware under Pop, no Linux code) and clears `TTU_DISABLE`, and `/proc/power` reports `dcn_scanout=moving|stuck`.

### docs/archive/KERNEL_STACK_FRAMES.md
- The amd64 KVM VM task's direct-call chain (`vm_task -> machine::run -> serve -> Relay::poll -> shuttle`) needed 33.5 KiB on a 32 KiB kernel stack with no guard page, so a service guest's relay could write over the heap; the VM task, its vCPU workers and both wifi daemons now run on 128 KiB large stacks (`spawn_daemon_on_large`), and `scripts/check_stack_frames.py` holds every frame of 2 KiB or more to a budget

### docs/archive/OSS_VMIX_CLEANROOM.md
- Independent `/dev/dsp` opens interleaved samples into one shared physical queue, garbling concurrent playback; eight fixed software channels now convert and sum independently, with per-open OSS accounting, triggers, drain, reset and readiness

### docs/archive/OSS_CLEANROOM_REWRITE.md
- A shared OSS writer could fill a permanently disabled stream after another descriptor drained and closed; drains now enable output in software and HDA together, and late trigger-disable requests leave active playback running

### docs/archive/YOGA7_SLOW_BOOT_AND_CONSOLE_RESET.md
- AP bring-up waited a raw 1 000 000 LAPIC counts after INIT, 16 ms on QEMU but 667 ms per core on the yoga7's 24 MHz APIC (7.3 s of a 12-core boot); the waits are now 10 ms in the PIT-calibrated unit (`akuma_lapic_amd64::delay_us`)
- with no CMOS RTC (QEMU `microvm` without `rtc=on`) the status register floats to `0xFF` and `akuma_cmos_rtc::read` polled UIP a million times, each a VM exit: over a minute of a KVM boot; `0xFF` is now `Error::Absent` after one read

### docs/archive/YOGA_WIFI_ALL_CORES.md
- `akuma-net-nic`'s `FrameQueues` only ever `try_lock`ed a side (safe on one core), so on all 12 yoga7 cores every collision between the MT7925 daemon and netpoll silently dropped a frame; `brief()` now retries up to `BRIEF_TRIES` before dropping and `[mt7925] link:` reports `rxq/txq dropped` (6 of 68 721 over an hour)
- the MT7925 station never deauthenticated: `disconnect` left the AP to time it out and a `connect` while joined started a new join over the live association; it now sends `sta::deauth` (reason 3, new in `akuma-ieee80211`) before a rejoin and on disconnect

### docs/archive/AKUMA_WIFI_MT7925.md
- the MT7925 station installed the group key on the interface's own WTBL entry with MUAR 0 instead of 0x0e, so the card never decrypted broadcasts: unicast ssh worked while ARP went unanswered and clients saw `no route to host`; `join::key` addresses that entry with 0x0e as mt76 does (§ 13)
- a link lost without a deauthentication (an AP power cut) was never noticed, leaving `connected` stale and DHCP on the dead link; the station enables the firmware beacon filter once the keys are installed and runs the link-loss path (rejoin, DHCP reset) on the BSS 0 beacon-loss event (§ Beacon loss and command completion; unverified on the metal)
- the MCU reply wait dropped an unsolicited event whose header sequence matched the pending command, and accepted any generic UNI result as the reply; unsolicited events are kept, and a reply must match the event type and command ID
- `/dev/wifi0` kept one pending command and a later write silently replaced it, so a `connect` could be lost under a `scan`; one command slot is held until the daemon publishes the outcome, a second write gets `EBUSY`, and more than one command in a write is `EINVAL`
- a scan completion arriving after a timed-out sweep could be taken as the next sweep's, so stale results were shown as fresh; a timeout sends the firmware's scan cancellation, and results are labelled `fresh`, `cached` or `unverified` (`scan_result=` in the status)

### docs/archive/AMD64_BOOT_EPOCH.md
- The main amd64 kernel ignored the supplied `epoch=`; it now seeds the wall clock before init and permits SNTP correction.

### docs/archive/AKUMA_FIRECRACKER_KVM.md
(The Firecracker/KVM port. §3.1's `GICD_IROUTER` aliasing is counted under `GICD_IROUTER_ALIASING.md` below, the deep-dive it points at; §3.11 is explicitly "not a bug" (two hypervisors racing for host port 2222); §5.2 (nondeterministic `akuma_net::init` hang) and §5.3 (spinning DHCP settle loop) are open.)
- §3.2 `TPIDRRO_EL0` — KVM hands a vCPU the poison value `0x1de7ec7edbadc0de` where QEMU zeroes it, so `current_tid()` read it as a tid and halted the core before `threading` had installed a real one; zeroed with `msr tpidrro_el0, xzr` at both entry points (`boot.rs` for the BSP, `secondary_entry_shared` for PSCI-woken secondaries)
- §3.3 `ramfb::init` took a data abort (`EC=0x25`, `FAR=0x8000012008`) touching an fw_cfg selector register on a machine that maps nothing there — Firecracker has no fw_cfg device, and unlike QEMU's clean "file not found" the register access itself faults; fixed with a compile-time `AVAILABLE` gate on both public entry points of `src/fw_cfg.rs`
- §3.4 The kernel-text tripwire range was written with a stale `0x6000_0000` upper bound, so at `KERNEL_PHYS_BASE = 0x8030_0000` it inverted to `0x8030_0000..0x6000_0000` — permanently empty, making `kernel_text` always false and flooding every timer tick with `[IRQ POISON]`; five sites in `src/exceptions.rs` shared the literal
- §3.5 The same inverted range in `akuma-exec`'s scheduler fired `[SGI-S POISON]` on every context switch, and carried a **fourth** mirrored copy of the kernel load address — dead, never referenced, hidden by the module's `#![allow(dead_code)]`; deleted, and both sites now read one runtime window (`akuma_exec::mmu::is_kernel_text`, installed once via `set_kernel_text_window`)
- §3.6 Firecracker validates the virtio status handshake and QEMU does not, so a driver that jumped straight to `DRIVER_OK` left block init *looking* healthy while no request ever completed; fixed without forking the dependency by `SteppedMmioTransport` in `crates/akuma-virtio/src/transport.rs`, which overrides `set_status` alone to walk the status bits in order
- §3.7 `SCTLR_EL1.SA0` — KVM's reset value enables EL0 SP-alignment checking where QEMU's does not, killing every userspace binary deterministically at the same instruction; cleared as a single bit rather than by reconstructing `SCTLR_EL1`, which would hand-roll the architecturally RES1 fields. Whether the initial user SP is genuinely misaligned is left open
- §3.8 Firecracker attaches no entropy device unless the config says `"entropy": {}`, and without it three boot-suite tests fail on `getrandom` returning `EIO` — a runner-config omission that reads as a kernel bug because QEMU's runner always supplies one; `run.sh` now always attaches it (290/0/0)
- §3.9 The virtio-net header is 12 bytes under `VERSION_1`, not 10, and `virtio-drivers` 0.7.5 sized it by `MRG_RXBUF` — shifting every received frame two bytes left and presenting first as "ext2 mount hangs", then as "DHCP doesn't work"; fixed by bumping to 0.13.0, at a cost of ~9 mechanical retypings across `akuma-virtio`
- §3.10 On a 4 GB microVM Firecracker places the FDT around 6 GiB while `boot.rs` statically maps `[0, 3 GiB)`, so reading `x0` faulted before the kernel printed a word about memory — and `extend_boot_ram_identity_map` cannot help, since it needs the RAM size the FDT is being read to discover; fixed with `mmu::ensure_boot_identity_covers(dtb_ptr)` immediately before `detect_memory`
- §3.12 Removing `max_level_off` from `akuma-net`'s `log` dependency resurrected 25 previously-dead `log::` statements, several inside preemption-disabled sections, wedging a single-vCPU guest — a print is a lock acquisition, and one inside a section that disables preemption has nothing to yield to on a one-core machine
- §5.1 Inbound RX never reached the guest: Firecracker's virtio-net reads nothing off the host tap until the **total** capacity of posted receive descriptors reaches `MAX_BUFFER_SIZE` = 65562 bytes, so a single 2 KB buffer left every inbound frame dropped into `no_rx_avail_buffer` with no guest-visible error — TX correct on the wire, `DHCPOFFER` answered, no `DHCPREQUEST`, host ARP unanswered. `RX_BUFFER_LEN` is now 65568; verified end-to-end 2026-08-21 (DHCP lease + operator SSH session) per `AKUMA_FIRECRACKER_TERRAFORM.md` §10
- The `/dev/kvm` node's `destroy_vm` cleared the whole handle table, including the *new* process's system handle: a second Firecracker run failed with `EBADF`; handles are now reaped by dead owner only.
- A `/dev/kvm0` create after a Firecracker VM answered `EBUSY` until another `CREATE_VM` happened to reap the dead VM; `vm_live()` now reaps a dead owner itself.
- `KVM_RUN` never yielded: on a one-core host the Firecracker device thread the doorbell had woken never ran, so the guest waited forever; a `yield_now` between entries (IRQs masked for the switch, as `kvm0` does).
- The first `KVM_RUN` held the BKL released for the whole run, but the eventfd wake path needs it; the window is now only around `VMRUN`.
- The ryzen died on the fifth Firecracker run (`#PF` in `talc::free`): a ~6 KiB `Vcpu` + event snapshot moved by value through closures on a 32 KiB heap-allocated kernel stack with no guard page, the probable overflow corrupting the neighbouring heap chunk; the vCPU, CPUID table, FPU image and snapshot are heap-allocated once at `CREATE_VCPU` and `RUN` moves pointers (12/12 runs afterwards; cause probable, not proven).
- `sched_setaffinity` was a stub returning 0 and `sched_getaffinity` reported every online core whatever had been asked, so `taskset` lied and a VMM's vCPU thread could not be placed; threads carry an inherited core mask (`akuma_vm_spec::affinity`, a reserved `kvmcores=` core runs a thread only if it names it), `KVM_RUN` places vCPU `i` on the `i`-th core of the mask, and herd gets `cpus =`.
- `/proc/<pid>/stat` field 39 (`processor`) was a constant 0, so no placement could be observed; it reports the core the thread last ran on.
- Firecracker's `/dev/net/tun` frames were all ignored by the gateway: the generic `writev` made one `write` per iovec, so the 12-byte virtio-net header went out as its own runt frame and the real frame arrived header-less; `writev`/`readv` on the tap are one frame each.

### docs/archive/GICD_IROUTER_ALIASING.md
- `GICD_IROUTER` writes landed on the **redistributor**: the distributor was mapped as a single 4 KiB page while `GICD_IROUTER` lives at offset `0x6000`, making `DEV_GIC_DIST_VA + 0x6000` exactly `DEV_GICR_SGI_VA`. Latent on QEMU only because its `GICD_IROUTER` resets to 0, which targets core 0 — the value the code wanted — and would corrupt redistributor state for real at INTID >= 128. Fixed by giving each device a *span* rather than a page in `akuma_primitives::addr`, plus a `const` no-overlap assertion (`DEV_WINDOW_NO_OVERLAP`) and two host tests; the predecessor test compared base addresses only, which is why a 64 KiB device declared as one page went unnoticed

### docs/archive/QEMU_HVF_ISV_BUG.md
- Root cause 1: GICv2 MMIO programming model (`isv` assertion)
- Root cause 2: physical timer (CNTP) trapped under HVF
- Root cause 3: IC IVAU on a not-yet-mapped user VA
- Root cause 4: post-indexed (writeback) MMIO store on the extreme profile

### docs/archive/LLAMA_CPP_AKUMA_VS_ALPINE_PERFORMANCE_GAP.md
- GICv2 `isv=0` assertion crash under HVF — fixed by a GICv3 driver
- Futex debug logging left on by default, producing log spam under load

### docs/archive/BOOT_STACK_BUG.md
- Boot stack collided with kernel/heap memory; moved to a fixed address 32MB above the kernel base

### docs/archive/DEVICE_MMIO_VA_CONFLICT.md
- UART MMIO clobbering by the heap fixed via L3 device page-table entries

### docs/archive/DYNAMIC_DTB.md
- RAM under-detected at large `MEMORY` sizes (DTB placement/overlap)

### docs/archive/TRIM_FAT_EMBARASSING_DUPLICATIONS.md
- `rng.rs`: `copy_len` was clamped to the caller's requested remaining length rather than `to_read` (the actual descriptor-completion length), and a `copy_len == 0` completion spun the outer loop forever since `bytes_read` never advanced; fixed by clamping to `to_read` and rejecting zero-length completions
- `rng.rs`: `VirtqAvail`/`VirtqUsed`'s `idx`/`flags`/`*_event` fields were read/written as plain `u16`s with no synchronization between producer and consumer; fixed by making them `AtomicU16` with a release store on publish and an acquire load on completion (the pre-notify `fence(SeqCst)` kept, since it orders against a Device-memory MMIO store the atomics don't cover)

### docs/archive/AKUMA_BOOT_EXTRACTION.md
- The `devbox-smoltcp` boot's `sshd.conf` carried `start_delay_ms = 10000`, tuning inherited from the rump profile's DHCP-handshake wait, but under smoltcp the network stack is already up synchronously before `herd` even starts, so the delay was pure dead time on every boot; set to `0` in `overlays/devbox/rootfs/etc/herd/enabled/sshd.conf` (the rump case still needs the 10s value, kept in `bootstrap/etc/herd/core2/sshd-rump.conf`)


### docs/archive/AKUMA_AMD64_ON_HP_500_502NJ.md
- the multiboot2 trampoline carried "which loader booted us" in `%edx`, and enabling long mode reads EFER with `rdmsr`, which returns `EDX:EAX` — so every GRUB boot fell through to the PVH `kmain` and read GRUB's information block as an `hvm_start_info`; the marker lives in memory (`__boot_protocol`) now
- the multiboot2 framebuffer tag's `reserved` field is a `u16`, so the colour fields begin at offset 32 and reading them at 31 gave `blue_size == 0` — a format that fails validation on a board whose only console is that framebuffer
- the boot stack was 64 KiB growing into the page tables with no guard page (256 KiB now)
- `sysretq` is `#UD` without `EFER.SCE`, which the bare-metal entry never set — the first ring-3 entry died one instruction in, after every other test had passed
- `mem::init` chose the RAM region *containing the kernel*, which is right on a VMM and wrong under UEFI: the firmware reports dozens of fragments and this box's kernel region is 7 MiB on a 16 GiB machine, so the boot failed with "heap does not fit"; regions are sorted and merged first and the one with the most room wins
- a boot loader's modules are reported as ordinary available memory, so a kernel seeding its allocator from the map alone hands out the pages holding **its own root filesystem** — and the heap started at `_kernel_end`, which is a favourite place for a loader to drop one
- `Console::scroll` redrew every cell on every scroll: nearly seven million uncached writes per line of output at 3840x2160, which would have looked like a hang for minutes
- `PHYSMAP_LIMIT` said 1 GiB, describing a `boot.s` that had since grown to four page directories, and capped the PMM at 1 GiB on **every** target including VMMs
- an absent x86 I/O port reads `0xFF`, not zero, so polling a 16550 this board does not have yielded an endless stream of `0xFF` and filled the screen with replacement glyphs — a *phantom* keyboard; `serial::init` probes the scratch register now, and the multiboot2 entry calls it (it never had)
- `libakuma::Stat` was asm-generic's `struct stat` on **every** target: 128 bytes against x86_64's 144, so `sys_fstat` wrote over the caller's saved callee-saved registers and `%rbx`/`%r14` came back **zero** (herd died on a null dereference nothing about which pointed at `fstat`), and `st_mode` was read from the wrong word
- the amd64 kernel had no `uptime` syscall (Akuma-private 319), which `herd`'s entire supervision loop is keyed on
- `paws`' `uname -a` reported `aarch64` from a hardcoded string
- `/proc/net/dev` writes literal zeros for every counter, so `busybox ifconfig` printed `RX packets:0 TX packets:0` for a NIC moving thousands of frames a second — a diagnostic that reads the same whatever happens, and the only network output the bare-metal boot produced; `netprobe` prints link/rx/tx/dhcp/polls from inside the netpoll daemon instead
- the Realtek receive path bumped **no counter at all** (`rx_counters()` read a flat zero on the only target with the chip), there was no `TX_FRAMES_SENT` beside the drop count, and `is_dhcp_configured()` answers `true` when DHCP is *disabled* — right for its callers and a lie in a diagnostic
- `kmain_mb2` called `cycle_forever()` after `init` returned, which abandons the BKL and loops without yielding — so the netpoll daemon stopped the instant a short `init` exited and the box fell off the network while a colour band said the CPU was fine
- three GRUB entries meant `grub-reboot`'s `next_entry` was consumed by the boot and the wrong kernel came up anyway; there is one entry now
- `lapic::start_timer` loaded a flat, uncalibrated `100_000`, which is ~1.6 ms on a 1 GHz APIC guest and ~16 ms on this machine's 100 MHz bus — and `net::uptime_us` hands that to smoltcp, which measures every DHCP retransmit, TCP retransmit and connect timeout against it; `calibrate()` measures the LAPIC against PIT channel 2
- on the bare-metal path the timer delivered **nothing at all**: `lapic::smoke_test`, `sched::smoke_test` and `usermode::preempt_test` each end in `cli`, so `init` ran with `IF` clear, `TICKS` froze, DHCP sent one DISCOVER and never retried and a TCP connection never retransmitted — "connects once, then dies" from the far end. The PVH path got away with it by accident, because `sync_via_sntp` does its own `sti` and never puts it back
- the new calibration then measured **1199 counts where the answer was 626 088** on QEMU `microvm`, which has no PIT: port `0x61` floats high, so the channel-2 output read as already expired and the wait loop fell through on its first iteration — and it passed a plausibility band and set `CALIBRATED`. `pit_present()` probes the gate bit now, and a machine with no PIT keeps the uncalibrated count and says so
- the RTL8169 stopped receiving after exactly `RING_LEN` = 16 frames: `ISR` latches independently of `IMR`, so keeping `INT_RDU` out of the mask (a dry ring is not worth an interrupt) left the stall bit set with nothing to write it back on a polled path — `take_rx_frame` acknowledges `ISR` every lap now

### docs/archive/AKUMA_AMD64_USB_XHCI.md
- a faulted xHCI bring-up wedged the box **across reboots**: a controller left running keeps writing its rings into `.bss` at 2 MiB, where the next kernel is loaded. `quiesce_all` clears `BUS_MASTER` on every xHCI right after the PCI scan, `perform_reset` halts the controller (the success path had no halt at all), and the smoke test is gated on `usb`/`root=/dev/sda1` rather than on the controller merely being present
- `enumerate` built Configure Endpoint with `add_flag(1)`, i.e. claiming EP0, which belongs to Address Device — QEMU answers `TRB Error`, a completion code naming the TRB and not the flag, on the last command before the disk works
- the boot verdict counted failures without naming them (`200 passed, 2 FAILED`) on a framebuffer console with no scrollback, on a machine that would not start sshd *because* the suite failed
- `sys_syslog` clamped every `dmesg` read to its 4096-byte staging buffer while `SIZE_BUFFER` advertised the real 64 KiB ring, so fifteen sixteenths of the log was unreachable with nothing reporting a short read
- `run_shell = passed && have_fs` let a failing USB driver withhold `sshd` — the only way to read the breadcrumbs saying why it failed
- `DISK=none`, and any PVH boot with no virtio transports, died in `akuma_virtio::probe` walking a window that keeps AArch64's defaults when nothing announces one
- `find_and_reset_port` took the **first** connected port and broke out of the scan, so on this box it chose a USB 2.0 port in `Polling` and never reached the disk on port 20 — and the log line that would have separated the two defects was the one the `break` threw away
- it then tried to rescue that port with `PORTSC.WPR`, a SuperSpeed-only Warm Port Reset that is **reserved** on a USB 2.0 port: the write is ignored and the bring-up spends a second timing out. `reset_port` picks the reset the port's protocol accepts now, off a host-tested `ProtocolMap`
- `recover()` was not class-standard recovery; it is Reset Endpoint → BOT Mass Storage Reset → `CLEAR_FEATURE(ENDPOINT_HALT)` on both bulk endpoints → Set TR Dequeue Pointer for both rings, with exactly one retry
- amd64's `smp-shared` feature forwarded only `akuma-exec/smp-shared` and none of the `no-bkl-*` carve-outs, so **every `read(2)`/`openat` on this kernel held the BKL straight through ext2 into the xHCI transfer loop** — `sshd`'s read of `authorized_keys` parked on a stalled CBW for its full budget with three cores queued behind it; `execve`'s image and interpreter reads got their own scoped drop
- the glue's `ep_state` computed `(dw0 >> 2) & 0x7` where xHCI puts EP State in bits **[2:0]**, so `halted` was unreachable and the entire controller-side half of the recovery never executed once on real silicon — every genuine halt took the "device slow, plain retry" path, which cannot clear a device halt (`ls` → `EIO` for the rest of the session)
- `SET_TR_DEQUEUE` was **15**, which is Stop Endpoint (16 is Set TR Dequeue), from the driver's first commit — so every "dequeue move" was a Stop Endpoint on a Stopped endpoint (`cc=0x13 CONTEXT_STATE_ERROR`) and the retry's doorbell restarted the ring **at the stalled TRB**. The test that missed it asserted the builder against its own constant; the whole `ty` table is pinned as literals now
- a timed-out TD was retried **behind itself**: a transfer ring is strictly ordered, so the retry sat behind the dead TD and the device's late answer landed in the *shared* bounce buffer — a 13-byte CSW arriving as a short, successful data phase, which `read_bytes` copied out in full because it checked only `status == Passed` and never the byte count. That is a filesystem block with `USBS…` at the front going into the ext2 cache
- the driver's budgets were TSC ticks against an assumed 1 GHz, so the one-second transfer budget was **0.31 s** on this 3192 MHz box, against a drive that needs seconds to come off standby; `lapic::calibrate` reads the TSC across the same PIT gate and the budgets are real time now
- the firmware routes the keyboard to the xHCI for pre-OS use, and `BIOS handoff` + `HCRST` (needed for the root disk) end its SMM PS/2 emulation, so the lights went out and `kbd.rs` had nothing to read (the i8042 status byte sat at a constant `0x7c`); `xhci::init_keyboard` drives it natively (second slot, own rings, interrupt-IN endpoint, `EndpointConfig.interval`/`max_esit_payload`, `interrupt_interval`), verified on the metal 2026-10-01

### docs/archive/AKUMA_FIRECRACKER_AMD64.md
- one `cfg(target_os = "none")` gate in `akuma-cpu` was emitting AArch64 instructions into x86_64 codegen and took **39 crates** down with it — the gate `REDUCING_PLATFORM_DEPENDENCY.md` had listed under "what is already right, and must not be regressed"
- `boot.s` set `EFER.LME` and not `EFER.NXE`, which makes bit 63 of a PTE a **reserved** bit rather than no-execute: a kernel that then enforces W^X gets a reserved-bit fault on every access instead
- the legacy 8259s power up unmasked with vectors overlapping the CPU exception range, so the first `sti` invited a spurious IRQ decoding as a `#GP` with a garbage error code
- module-level `global_asm!` blocks are concatenated, so a block inherited the previous file's section and the link failed with `BSS section '.bss' cannot have non-zero bytes` — naming the wrong file
- the ring-3 entry passed under QEMU and `#GP`'d immediately on a real Ryzen (a GDT/`sysret` layout constraint QEMU does not enforce)
- `LEAVE_RING3` was never cleared, so the *next* process returned to the kernel after its first syscall and reported that syscall's return as its exit status
- `MAX_TASKS` was 8 against a boot that creates nine tasks, and slots are never recycled, so `spawn` returned `None` and only the ELF test failed
- `akuma_primitives::preempt::current_tid` carried the same non-discriminating `target_os = "none"` gate and went live the moment this target linked a driver taking a `PreemptGuard` — the AArch64 body reads `tpidrro_el0()`, which on x86 is the `akuma-cpu` stub
- `phys.rs`, `lapic.rs` and the higher-half write-up all said the LAPIC at `0xFEE0_0000` was "inside the first GiB" and therefore aliased in the physmap; it is 3.98 GiB, `PHYSMAP_LIMIT` was 1 GiB, and the alias never existed
- `libakuma`'s `getcwd` and `chdir` each open-coded an `svc` instead of calling the crate's own `syscall()`, which would have made them two more places to port
- Akuma's private syscall numbers (300+) are free under asm-generic and **not** free on x86_64 — 300 is `getcpu`, 313 is `finit_module` — so reusing them would have dispatched a shell's keystroke poll into the module loader
- `rdrand` is not universal: QEMU's default `microvm` CPU model does not expose it and executing it took a `#UD` immediately after "net: stack up"; it is CPUID-checked with a SplitMix64 fallback that warns, because the next consumer is `sshd`'s key exchange
- `sockaddr_in` parsing was hand-rolled here — the family check, the big-endian port, the octet order — where `akuma_net::socket::SockAddrIn` has been right for as long as the AArch64 kernel has served sockets, and that decode is exactly where the `0x1F90`-vs-`0x901F` byte-order bug lives
- `net::settle()` bounded itself with `uptime_us()`, which is LAPIC ticks, and `lapic::init()` runs thirty lines **after** `net::init` — so the counter was 0 for the whole loop, the boot spun `poll()` forever and smoltcp kept re-sending DHCP DISCOVER
- `akuma-net-nic`'s RX/TX frame arenas are `.bss` statics, and on amd64 `.bss` is linked in the kernel-image window — a *different alias of RAM* from the physmap `virt_to_phys` knew about, so every descriptor address handed to the device was wrong (`virtio: bogus descriptor`)
- `net::smoke_test` asserted the stack was up unconditionally, so a legitimately NIC-less boot (`DISK=none`, Firecracker without `FC_NET=1`) reported `1 FAILED`
- the loader gave every program a 2-page user stack with no guard page and no growth, so `sshd`'s key exchange `#PF`'d within a few calls of `main` (`cr2 == rsp`)
- `flock` (x86_64 73) was in no table, and `apk` `flock()`s its database before doing anything else and treats failure as fatal — `ERROR: Unable to lock database` at status 99, before any network
- musl's resolver in this `apk` build uses `sendmsg`/`recvmsg` (46/47) rather than `sendto`/`recvfrom`, which had never been wired, so a DNS reply arrived, `poll` reported it ready, and `recvmsg` answered `ENOSYS` in a tight loop forever
- `read(2)` past 64 KiB answered `EINVAL` instead of a short read, so `apk` never got past reading its own `/etc/apk/repositories` and reported `OK: 0 distinct packages available` with **zero** network syscalls
- `timeout` silently breaks Firecracker on a terminal — a symptom indistinguishable from a kernel that does not boot, and reproducible only interactively

### docs/archive/AMD64_RTL8169_SILENT_STALL.md
- the RTL8169 stall watch's two arms were both disarmed by the first received frame (`rx_seen` retires `blind`, each frame clears `rx_backpressure`), so a receiver that took a few frames and stopped left the box deaf for the whole boot with the kick/re-init ladder unreachable; a third `Silent` arm, with the arming decision moved into host-tested `akuma-net-rtl8169::stall`

### docs/archive/AKUMA_AMD64_HDA_REWRITE.md
- PCI no-snoop was left enabled by firmware (`DEVC` bit 11) and `TCSEL` never cleared, so the controller's DMA read the ring from stale RAM and the DAC was fed zeros while every register read back correctly (`LPIB` frozen at 0, dismissed for days as "unimplemented on this silicon"); cleared as Linux's Intel init does, with `clflush` around every device-visible span and a DMA position buffer as a second position source
- HDA verb words were hand-written hex with the NID one nibble too high (`0x0220_2011` is verb 0 to widget 0x22), so sets were ignored and GETs of the phantom read 0, presented as "amp unmuted / bind OK"; replaced by spec verb encoders with known-answer tests, and a host test over a fake ALC662 asserts no verb is ever addressed to a widget the graph lacks
- `SDnFMT` was written at +0x14 (reserved; real +0x12) and `SDnLVI` at +0x10 (`FIFOS`, read-only; real +0x0C), so the format kept its reset value and the ring worked only because one BDL entry needs LVI 0
- `SET_PIN_VREF` was `0x701`, which is *connection select*, so the "VREF" level selected a connection index that does not exist and read back clamped
- 24-bit audio was converted twice — `wavplay` already sends 16-bit and the kernel then treated it as 24-bit — giving noise on the rare path where DMA delivered
- `/dev/dsp` `SPEED`/`SETFMT`/`CHANNELS` were accepted and discarded, and the glue's new ioctl arms were nested inside the `FIONBIO` arm and could never run, so `wavplay` played at whatever the beep bring-up left
- GCAP was decoded wrongly (`BSS` is bits 7:3, `NSDO` 2:1), and the crate's own host tests had never compiled (fakes missing `w32`, `reset` taking `Fn` where the test needed `FnMut`), which is how the offset and verb bugs survived — the box had no host toolchain and treated "cannot run here" as a fact about the tests
- the driver stopped at the last real sample and truncated the tail, because the position register runs ahead of the converter — found by the QEMU recording oracle (44,100 frames, 0 mismatches after the fix); 100 ms of trailing silence on close
- a killed player left the cyclic free-running ring looping the last ~370 ms, because only `close` stopped the stream and process exit does not call `close`; zeroing consumed spans could not fix it (it runs in the write loop, and no writer means no observer), so `release_fd_entry` calls `runtime().dsp_close` for `FileDescriptor::DevDsp`, wired to `akuma_virtio::audio::stop` in both kernel tables

### docs/archive/AKUMA_AMD64_ON_RYZEN_LAPTOP.md
- the kernel refused a framebuffer above a stale 4 GiB `MAPPED_LIMIT` and halted on EGA text, so the first metal boot was a black screen; the limit is lifted, and a framebuffer failure or `nofb` boots headless instead of halting
- under UEFI the PMM handed out the region holding the kernel's first 6 MiB as free frames, because the firmware splits the image's range across regions; `mem::usable_of` carves every reserved span out of every region it overlaps
- the RTL8852CE firmware download never started (`TXMDA_STUCK`) because the root port above the card arrived with Bus Master off and so forwarded none of its DMA; `pci::enable_bridges_above` sets it, as Linux's `pci_enable_bridge` does
- the join's address-CAM entries kept the recording's address hashes after the station address and BSSID were substituted, so the card's address match dropped every frame sent to the station; `script::fix_addr_cam` recomputes both hashes before each such command
- the TX address-info entry carried the WD page's bus address instead of the frame's, so the chip would have transmitted the descriptor as the frame
- `USE_RATE` was set on every TX frame, forcing EAPOL and data to a CCK rate; it is set for management frames only
- `TID_INDICATE` was never set on EAPOL frames, which the recording sets
- `wp_offset` was 0 on protected data where Linux uses 1 (room for the security header the chip writes)
- join frames used mac id 1 where the recording and `rtw89_core_sta_add` use the interface's mac id 0
- EAPOL message 4 was still queued when `JOIN4` installed the keys, so the chip sent it under the new pairwise key or not at all and the AP resent message 3; the station waits for message 4's release report first
- join retries power-cycled the card and could never come back, since it refuses a second firmware download in one boot (`FWDL_SECURITY_FAIL`); retries and rejoins reuse the running card
- `flush_transmit` rebuilt the queue by value, a 24 KiB temporary on a 32 KiB kernel stack, after which no new process could start; it resets two indices
- the stack's no-lease fallback on the wifi link was QEMU's `10.0.2.15`, misleading every log line; the link carries a link-local `169.254.65.77/16` until DHCP answers
- the stack's transmits waited for the station daemon's timed lap and were dropped; `FrameQueues::on_transmit` rings a doorbell, rung after `NETWORK` is released (ringing it inside the critical section wedged the box)
- a blocking `connect`/`recv` relaxed with a bare `allow_tick` and no yield, so on `nosmp` the station daemon lapped twice in 10 s while the SYN-ACKs sat in the card's ring and every outbound connect timed out; the wifi link's relax now yields first
- the card decrypted frames but nothing checked the CCMP packet number was new, so a recorded protected frame could be replayed; `ccmp::Replay` tracks the highest PN per key and TID
- large TLS uploads died with `bad record mac` because the TX channel had 8 WD pages and recycled one when the ring read index passed it, before the chip's DMA read of it, while the stack hands up to 16 frames per lap; `PAGES` is 32
- the PS/2 keyboard driver dropped every 0xE0-extended key on purpose, so arrows, Home/End, Delete and PgUp/PgDn did nothing in rio; they emit the USB keymap's escape sequences through a lock-free byte queue
- the polled i8042 driver raced between cores on ports `0x60`/`0x64` and a plain spinlock around it hung even a single-core boot when a holder was preempted; `kbd.rs` uses the bounded give-up lock from `serial.rs`

### docs/archive/AKUMA_AMD64_LAPIC_ONESHOT_STALE.md
- `lapic::arm_deadline` put a core's timer in one-shot mode for the `hlt` and `restore_periodic` undid it only after the halt returned, but the idle loop can be preempted from inside the very interrupt that ends the halt, so the core kept running on a timer that had fired once and never would again; the next thread to `allow_tick` read the expired count as "the periodic tick serves it sooner", armed nothing and halted for ever (an unkillable `hget` stuck in `connect`, core 1's tick counter frozen); `on_tick` now restores periodic mode and `arm_deadline` repairs a stale one-shot first
- `finish_connect_wait` ended on `Established | Closed | Closing | TimeWait` only, so a server that completed the handshake and closed before the waiter looked (`CloseWait` and beyond) turned a connection that had come up into a 10 s `ETIMEDOUT`; `connect_completed` names every post-handshake state and `connect_outcome` treats them as success

### docs/archive/AKUMA_AMD64_TOUCHPAD_I2C_HID.md
- the ryzen touchpad's DesignWare I2C block (`AMDI0010`) read `0xFFFFFFFF` everywhere because it is runtime-suspended and nothing here runs ACPI; `akuma_dwi2c::aoac` performs the DSDT's `_PS0` (`DSAD`) as plain MMIO and `i2c::wake` runs it, bounded, before the alive-check
- the HID report-descriptor parser let constant padding items keep the previous item's usage, so the first contact's tip switch appeared at bits 1, 2 and 3; `PtpLayout` skips `HIO_CONST` items
- finger identity was the report's array order, so a finger changed slot when an earlier one lifted; the decoder keys slots by contact id
- `SET_REPORT(feature)` replaces the whole report and Surface Switch and Button Switch share one, so writing them separately cleared the first and the pad reported the button but no contacts; `enable_ptp_mode` builds one payload per report id
- polling an interrupt-less I2C-HID pad every 100 ms idle only ever read the lift-off frame of a tap, because the pad holds just its latest report; idle polling is 16 ms
- `Move` is an absolute pad position, so the console pointer followed wherever fingers rested and two-finger scrolling dragged it onto herdr's right pane; the policy emits `Lift` when a stroke ends and the console bridge moves the pointer relatively (anchor, 3/2 gain, clamped)

### docs/archive/AKUMA_YOGA7_TOUCHPAD.md
- yoga7's touchpad never came up because the driver was gated on ryzen's Goodix `GXTP5100` name and hard-coded its slave address `0x5d` and HID-descriptor register `0x0001`; yoga7's is a Synaptics `SYNA2BA6` at `0x2c`, register `0x20`. `akuma_i2c_hid::acpi::KNOWN_PADS` names the pads, the pad's own `Device ()` in the AML supplies the address, and the driver probes each candidate address and both registers for a valid descriptor

### docs/archive/NETWORKING_AUDIT.md
- RTL8169 `resync_rx_cursor` scanned from cursor+1, so it skipped the completed frame under the cursor and reordered delivery (confirmed by a failing `FakeChip` test, and a candidate for the healthy-receiver `mpc=0` stall arms); the scan starts at the cursor
- the RTL8169 transmit path had no error handling and no wedge recovery (every recovery arm needed receive silence), so a chip that received but never drained TX was a permanent silent outage; `stall::tx_decide` rings the doorbell on a full-and-quiet ring and escalates to a full re-init, and `tx_frames_completed` makes the counters honest
- `init` armed `IMR` although nothing owns the interrupt line, an un-acked level-triggered storm waiting on any platform that unmasks the pin; the polled default is `IMR = 0`
- `init` set `CR_RE | CR_TE` before writing `TCR`, `RCR` and the multicast table, so the receiver was live under reset defaults; the config block now comes first and the enables last
- `kick_receiver` misordered in-flight frames rather than losing one (the cursor reset to 0 with unconsumed `OWN=0` frames ahead of it) and never waited for the receiver to stop before rewriting `RDSAR`; both halves fixed
- the memory trait's `rx_buf_read`/`tx_buf_write` clamped silently, so a consumer with tighter buffers would hand up a truncated frame as valid or acknowledge a truncated transmit; both refuse
- `THPDS` was pointed at physical address 0 with `TE` armed, so any errant high-priority doorbell write would DMA from page 0; the unused ring is aliased onto the normal ring
- `probe` could be called twice and the second call silently aliased the rings over the same `.bss`; a `CLAIMED` compare-exchange guard enforces the once-only contract

### docs/archive/AMD64_PHYSMAP_SELFTEST_LAST_PDE.md
- `physmap: reaches PHYSMAP_LIMIT` failed on every multiboot2 boot with tests because `Console::new` returned the 97,920 B cell grid by value through three constructor layers, overflowing the 256 KiB boot stack (297,976 B peak) through `__ap_pml4` into the tail of `__pd0`; the `akuma-fbcon` constructor chain is `#[inline(always)]` so the grid is built in the caller's destination (peak 147,968 B)

### docs/archive/WATCHDOG_FEED_BUCKET.md
- The AMD FCH watchdog was fed only when `tick % 100 == 0`, which `idlesleep`'s tick credits could step over, so a steady wake pattern (`powersaved`'s own 1 s sleep) reset a healthy idle box after `wdt` seconds; `pet` decides by which 100-tick bucket the count is in (a 600 s feed gap in five of seven replayed wake patterns before, ~1 s after)
- The touchpad did not count as activity (`idle_ms=` only saw the keyboard), so a finger on the pad did not undim the console; a finger down or a click now calls `input::note_input`
- `powersaved` cached the brightness it last wrote, so a dim changed by anything else left its restore unwritten; it re-syncs from the `dim=` in the `/proc/power` it already reads each lap

### docs/archive/AKUMA_KVM_DEV_CYCLE.md
- The firmware on the ryzen rejected its CMOS after every Akuma run because `kvm.rs`'s `crumb()` wrote a step number to CMOS byte `0x7F` around **every `VMRUN` of every guest** (`kvm/linux/machine.rs`), thousands of writes per `kvm0` boot, deterministic and persistent; breadcrumbs now live in a RAM static (`LAST_CRUMB`, shown on the `kvmctl` status line). Found and fixed by goose-glm inside Akuma in one 21-minute session; verified by a clean reboot with a guest still running (`0x7F` untouched, classic checksum OK).
- The SNTP write-back to the RTC (`clock.rs` `write_rtc_from_sntp`: SET window, hard-coded century `0x32`, status B) was the kernel's only other hand on firmware-owned CMOS and a reset in its window halts the clock with a half-written date; the kernel now makes zero writes to ports `0x70`/`0x71` (`akuma-cmos-rtc::write` stays, host-tested, with no caller), and the rehearsal guests' I/O map also intercepts `0x70`-`0x77`.

### docs/archive/FIRECRACKER_GUEST_HANG.md
- `lapic::arm_deadline`/`arm_oneshot_in_us`/`arm_idle_shot` wrote the one-shot's count and only then set `ONESHOT`, and `net_blocking_relax` → `allow_tick` called them with `IF` set (the BKL release restores the flags it was taken under): a tick landing between the two (a whole VM exit wide under SVM) found the flag clear, did not restore the periodic tick, and the `sti; hlt` after it slept on a spent one-shot with no timer left — a guest hang that read as a Firecracker/NIC wedge; the three arm functions now run with interrupts off
- A `poll(2)`/`ppoll(2)` that timed out returned 0 without writing its scan back, so a caller reusing its array (busybox `nc -u -w 2`) kept the previous call's `POLLIN`, read a socket with nothing to say and looped on a 10 s `ETIMEDOUT` forever; the timeout path now stores the zeroed `revents`, pinned by `epollops` `poll_timeout_clears_revents`

### docs/archive/HVF_BOOT_TEST_STAGE2_FAULT.md
- `test_safe_user_access_fault` copied across `kernel_va_end()` into a stretch the boot map covers with no RAM behind it, so under HVF the stage-2 fault (`ISV=0`) aborted QEMU and the boot suite never finished; the test builds its own stage-1 cliff now (166 PASS)

### docs/archive/AMD64_LAPIC_PERIODIC_SWITCH_QEMU_LIVELOCK.md
- `start_timer` wrote the periodic LVT before the new count, leaving a periodic timer with count 1 that livelocked QEMU's main loop (every amd64 TCG guest stopped answering after 30-600 s); the count is zeroed first

### docs/archive/AKUMA_MULTIARCH_ATTEMPT_0.md
- The multiboot2 path applied the `idlesleep` policy only inside `start_secondaries`' closure, which the full-suite boot never runs; both entries apply the command-line policies

### docs/archive/KIOSK_HERDR_POINTER.md
- the kiosk applied `mouse0`'s absolute finger position as the pointer position, so each new stroke dragged the pointer back; `akuma_touchpad::stroke` makes it relative (anchor per stroke, gain 3/2), shared with the console bridge
- in a herdr pane the kiosk got no pointer because the console bridge drained the pad into herdr's mouse reports; `akuma_touchpad::route` sends events over the fb0 owner's region to `mouse0` as `ABS` records
- the herdr launcher split a pane in a restored, hidden tab and the kiosk drew over the visible one; `Region::Hidden` plus a `tab.get` poll, and the launcher fills the rightmost pane of the tab on screen
- a `mouse0` read also popped the pad queue the console bridge pops, so the kiosk won the race and saw raw finger motion meant for herdr; while the bridge runs `mouse0` returns only routed records
- the kiosk kept drawing its cursor after the pointer left its pane, beside the console's marker; the router sends a `LEAVE` record and the kiosk hides its cursor

### docs/archive/AKUMA_YOGA7_MORE_IMPROVEMENTS.md
- The yoga7 reported no battery or AC state (`/proc/power` `source=none`), so herdr's power entry never showed; the battery is now read from the EC's memory-mapped mirror page (`akuma_power::ecmm`).

### docs/archive/AKUMA_KERNEL_AMIS.md
- Both ENA CREATE queue commands start at byte 4; the writer put them at byte 16 (the second offset error after CREATE_CQ), and the TX completion stride is eight bytes.
- Tokio AMI shell: every PATH-lookup exec died with SIGSEGV (`cr2=0`) because the `ami` feature lacked `fold-regpreserve`; it is now part of `ami`.
- ENA register-write tracing ran synchronously to COM1 inside the network critical section on every doorbell; it now stops when device init finishes.
- Tokio socket waits ran 64 pump-and-park laps before re-sampling readiness and the interruption hook always returned false; one lap per readiness check, Akuma's blocking-syscall interruption check.
- ENA TX reclaim required completion slot == request id, so out-of-order completion set the fatal flag (`[ena] rx stopped: Fatal`); reclaim now validates the id against the outstanding set across wrap.
- The ENA glue's `Ok(Some(0))` (dropped frame) arm came after `Ok(Some(len))` and never matched; dropped frames reached smoltcp as empty frames.
- Staged EC2 roots had no `/tmp`.
- amd64 kernel heap: a flat 512 MiB request on every machine under 8 GiB took 538 of 979 MiB on a 1 GiB instance, and `cargo build -j2` lost both rustc jobs to SIGSEGV; the request is now a quarter of RAM below 2 GiB (`akuma_mem_policy::amd64_heap_request`).

### docs/archive/YOGA7_STUTTER_DCFCLK_FLICKER.md
- `HUBP_UNDERFLOW_STATUS` is bits 28-30; Akuma tested only bit 28, so `dcn_underflow=` missed most underflows. The whole three-bit field counts now.
- `clear_underflow` wrote `HUBP_UNDERFLOW_CLEAR` as 1 and never back to 0, which held the status at 0; the clear is now a pulse (1, then 0).

## Signals & Exceptions (62 fixes, 26 docs)

### docs/archive/FORK_ENTRY_INTERRUPT_WINDOW.md
- amd64 `enter_user_mode{,_forked}` loaded the user's `rsp` with interrupts on, so a tick before `sysretq` pushed its frame onto user memory and the core double-faulted (yoga7 dead twice under Goose); both stubs start with `cli`, and so does Taoxichuan's `enter_user`.

### docs/archive/KERNEL_STACK_GUARD_PAGES.md
- amd64 kernel stacks were heap blocks with nothing below them, so an overflow wrote over the neighbour in silence; the page below each stack is now taken out of the physmap (`akuma_boot_amd64::paging::guard_page`).
- A double fault ran on the stack that caused it, so one caused by the stack was a triple fault and a silent reset; `#DF` has an interrupt stack of its own on every core.
- `CR4.MCE` was never set, so a machine check on a secondary core shut the CPU down with nothing printed; every core sets it, `#MC` has its own stack and prints the error banks, and errors left from before a boot are reported.

### docs/archive/SIGCHLD_WAIT_MASK_WAKE.md
- `pselect6`, `ppoll` and `epoll_pwait` discarded their temporary signal masks, so make slept through child exits with SIGCHLD pending but blocked; apply the mask throughout the wait, wake according to it and restore through the handler frame on EINTR.
- Process-directed caught signals raised the unconditional interrupt flag even while blocked, so an explicit blocked SIGCHLD interrupted unrelated pipe reads; both the pending wake and flag now respect the effective per-thread mask.

### docs/archive/SIGNAL_RESTART_AND_ENTRY_EINTR.md
- An `SA_RESTART` handler never ran while its thread was blocked (`alarm()` around a blocking `read`/`recv` hung forever); the wait now ends, the syscall return enters the handler and re-issues a call on `signal(7)`'s restartable list (`akuma_syscalls::interrupt::restarts_after_handler`), on amd64 and AArch64.
- glue's prologue answered `EINTR` to every syscall off a denylist while the interrupt bit was up (`close`, `fstat`, `lseek`, `dup`, `fcntl` ...); now only calls that wait (`interruptible_at_entry`).
- AArch64's `SA_RESTART` rewind in `deliver_signal_frame` re-ran the call with its `-EINTR` result in `x0` (`nanosleep(-4)` slept forever) and rewound restored contexts on the `rt_sigreturn` path; removed.
- `nanosleep`/`clock_nanosleep` never wrote `rem`, so an interrupted `sleep(3)` returned stack garbage; written on `EINTR`.

### docs/archive/KILL_GROUP_SIGNAL_ONE_THREAD.md
- `kill` of a process with a user `SIGTERM` handler ran the handler on every thread and gave every parked thread a spurious `EINTR` (llama-server: "second interrupt" x20, never exited); `pend_signal_to_group` now pends a caught signal on one thread, chosen by `akuma_syscalls_signal::group_handler_thread`.

### docs/archive/CTRL_C_SIGINT_DELIVERY.md
- Ctrl-C never interrupted a foreground child over `ssh -tt` (repro: `tail -f`): **no line discipline in the tree generated `SIGINT` at all**. Fixed in the kernel as a process-group broadcast; the first attempt — patching sshd to target `foreground_pgid` as a single pid — was wrong and is recorded as such

### docs/archive/GIT_CLONE_STALE_ITIMER_SIGALRM.md
- `ITIMER_DEADLINE`/`ITIMER_INTERVAL` lived outside `scrub_thread_slot`'s per-slot reset discipline, so an armed-and-abandoned itimer (e.g. busybox `wget -T`) outlived its process and fired an instant, unconditional SIGALRM against the next unrelated process to reuse that thread slot, killing `git-remote-https` before it even resolved DNS; now scrubbed to `(0, 0)` on every slot claim like the rest of the per-slot registers
- `check_itimers`'s Ctrl-C-style force-interrupt path fired regardless of `SA_RESTART`, kicking a periodic alarm-based heartbeat (libcurl's low-speed-limit timer) out of an in-progress blocking `write()` to the SSH exec-channel pipe and causing `git clone` of large repos to intermittently `exit(130)` mid-checkout; now gated on the new `SignalAction::wants_itimer_force_interrupt`, which still force-interrupts handler-less (`SIG_DFL`) alarms

### docs/archive/SIGNAL_HELL.md
- Thread-group kill/exit_group failures — cause A: fake TIDs the state array couldn't represent
- Thread-group kill/exit_group failures — cause B: tests asserting behavior the code never had (+ a `!0u64`→`0u64` cleanup-mask bug)
- Pending signal bitmask failures (4 tests)
- STP instruction decoder — `stp_xzr_misroute_decode` (not a scale bug; decoder never doubled anything)
- Thread safety — `fake_thread_ids_safe`
- crush bug: `exit_group(0)` reported as `-9`
- crush goroutine stall — caused by debug-log UART contention, not a real hang

### docs/archive/SIGCHLD_DELIVERY_FIX.md
- SIGCHLD was never delivered to the shell, hanging the `wait` builtin

### docs/archive/SIGNAL_DELIVERY.md
- `SA_RESTART`/ELR-backup bug — ELR wrongly rewound for syscalls that had already completed successfully (e.g. `FUTEX_WAKE`)

### docs/archive/NIGHTLY_CARGO_HVF_SIGILL.md
- The `EC=0x0` (undefined-instruction) exception handler hard-killed the process instead of delivering SIGILL, so OpenSSL's ARM-feature-probe idiom (deliberately executing an unsupported instruction inside a SIGILL handler) could never recover, crashing nightly `cargo` under HVF at a fixed PC (`SM3SS1`, FEAT_SM3); fixed by routing `EC=0x0` through `try_deliver_signal` like the other fatal-fault arms

### docs/archive/PTHREAD_KILL_EINTR_DELIVERY_STARVATION.md
- `PENDING_SIGNALS` is cleared at the moment of delivery and was the only bit `current_thread_has_pending_interrupt` read, so `rt_sigreturn`'s immediate re-delivery of the next queued signal always cleared it before a blocked syscall's wait loop was scheduled to notice — under a signal source fast enough to keep the deliver→handler→`rt_sigreturn`→deliver chain saturated, `pthread_kill` could never interrupt the blocking syscall it targeted; fixed (necessary but, on its own, not sufficient) via a separate per-thread `DELIVERED_SIGNALS` mask, set once at the `try_deliver_signal` chokepoint and consulted alongside the pending bit
- Even with that mask, a signal-woken thread rejoined the back of the round-robin run queue, and signal delivery had unbounded priority over resuming the syscall it interrupted (each handler return re-delivered the next pending signal immediately), so under a 10ms-cadence signal sender the interrupted syscall was starved indefinitely rather than merely raced; fixed via `SIGNAL_WAKE_PREEMPT` (runs a signal-woken thread on the next switch) plus `SIGFRAME_ACTIVE` (bounds delivery to one handler per unit of userspace progress, consulted by `rt_sigreturn`)


### docs/archive/ERET_ELR_CLOBBER_ENTER_USER_MODE.md
- `enter_user_mode`'s `asm!` ran the whole EL0-return sequence with IRQs enabled — `leave_kernel()` restores the caller's DAIF immediately above it — so an IRQ between `msr elr_el1` and the `eret` replaced the user PC in `ELR_EL1` with the kernel PC it interrupted, and the later `msr spsr_el1` then repaired SPSR but not ELR; the `eret` dropped to EL0 at a kernel text address, presenting as an intermittent `rustc` SIGSEGV with `FAR == ELR` and every corruption tripwire clean. Fixed with `msr daifset, #2` as the block's first instruction (the sibling SVC epilogue always had it); the wider window instead `eret`s to **EL1** with DAIF masked, an uninterruptible loop in the register-restore tail

### docs/archive/AKUMA_AMD64_SIGNAL_DELIVERY.md
- no amd64 code ever looked at the pending set: `kill(2)` was not dispatched, `rt_sigaction` was a literal `=> 0`, and `deliver_signal` returns `true` whether or not it reached a thread — so `kill` would have reported success and done nothing; `crates/akuma-kernel-amd64/src/signal.rs` is the x86_64 counterpart to `try_deliver_signal`, with one return path serving both entering a handler and `rt_sigreturn`
- `set_tid_address` answered a literal `1`, and musl seeds `pthread_self()->tid` from it, so **every self-signal in every program** addressed thread slot 1
- `gettid` answered the *pid* for a main thread, putting `gettid()` and the tid `clone` hands a child in two different namespaces on one target
- `Process::thread_id` was `None` for everything `register_exec_process` built — `init`, everything `sshd` spawns and every `execve`d image — and `deliver_signal` collects its targets from exactly that field, so nothing was pended for precisely the half that could not be signalled
- `deliver_signal` had no stale-slot guard where both its neighbours do, so a signal to a zombie named a recycled thread slot that may be running something else
- glue's dispatch prologue read `is_current_interrupted()` on every syscall and stamped the caller `exited / exit_code = 130 / Zombie(130)` — **marking a live process dead** — on a flag `deliver_signal` raises for every signal, not only `SIGINT`; it returns `EINTR` and nothing else now
- `^C` on the console delivered a literal `0x03` byte: the pump calls `write_to_process_stdin`, whose ISIG branch makes it a `SIGINT` broadcast to the foreground group

### docs/archive/AKUMA_AMD64_FAULT_SIGNALS.md
- every segfault was reported to the parent as a **clean exit 139**: `kill_current_from_fault(128 + SIGSEGV)` is what a shell prints, where `encode_wait_status` wants a negative code for `WIFSIGNALED` — so `waitpid`-based supervision could not tell a crash from a program that chose to exit 139
- a fault could not reach a handler at all, so every `sigsetjmp`-guarded probe, Rust's stack-overflow reporter, Go's `sigpanic` and any JIT guard page was killed anyway
- the exception stub saved ten registers — right for a *serviced* fault, not enough to *deliver* one: a handler is handed `uc_mcontext` and `rt_sigreturn` puts it back, so `rbx`/`r12`-`r15` (already reused by the dispatcher's own Rust frames) would have returned into garbage; all fifteen are saved as `TrapRegs` now
- a signal could not reach a compute-bound program at all until delivery was added to the LAPIC tick — with the opposite alignment arithmetic to the exception stubs (no error code means no padding push) and gated on `from_user`, which is what proves the interrupted code holds no BKL

### docs/archive/AKUMA_AMD64_TRAP_ENTRY_DIRECTION_FLAG.md
- the hand-written amd64 trap entry stubs (`#PF`/`#GP` via `fixable_exception_entry!`, timer, `#DB`, `#UD`, TLB shootdown) never executed `cld`, so a fault delivered mid-`std; rep movsb` (musl's `memmove`) ran every kernel `memcpy`/`memset` **backwards** into the neighbouring allocation — the mechanism behind two photographed bare-metal deaths; one `cld` per stub, a `trap_entry_df_seen` tripwire in each dispatcher, and a boot-suite case that takes a `#PF` with `DF=1`

### docs/archive/AKUMA_AMD64_UD_CRASH_CONTAINMENT.md
- vector 6 (`#UD`) was still a generated `x86-interrupt` handler that can only `fatal()`, so a ring-3 illegal instruction (OpenBLAS's runtime SIMD dispatch in Alpine's `llama-server`) halted the whole machine; now a `global_asm!` stub that delivers `SIGILL` or kills just the process, ring 0 unchanged
- `fchdir` was missing two layers deep on amd64 — no `akuma-syscalls-abi` row, and with the row still `ENOSYS` because `usermode.rs`'s dispatch has no catch-all forward to glue — so `apk` post-install hooks died; row plus dispatch arm
- amd64 `sys_execve` had no `#!` handling (`Exec format error` for any script); split into an outer pointer copy and a recursive `do_execve` on AArch64's host-tested `parse_shebang`/`shebang_hop`

### docs/archive/AKUMA_AMD64_SIGKILL_NATIVE_PATH.md
- amd64 `kill(2)` took the AArch64 hard-kill path (cross-core termination of a thread that may be inside the BKL), so a Chromium-tree `kill -9` wedged the box, cost 2 s per threaded kill and leaked thread rows; `sys_kill` decodes the pid and pends every signal, SIGKILL included, through `pend_signal_to_group`, and `tkill`/`tgkill` follow
- a sibling's fatal signal told the leader through `deliver_signal`, which for SIGKILL re-entered `kill_thread_group` and hard-terminated the leader from a parker's core; the notification pends too
- a signal death read as an exit code: bit 30 is set in every negative word, so `GROUP_EXIT_STATUS` `-9` became `exit_group(0xf7)` and a SIGTERMed group exited 241; the sign is tested first
- every untimed `AF_UNIX` park in `unixsock.rs` (`accept`, the send paths, the receive, the pipe read) skipped `should_interrupt_blocking_syscall`, so a pended signal woke the thread and it parked again (invisible on AArch64 behind the 2 s grace kill); six sites return `EINTR` before parking, on both kernels
- a thread in a syscall-free compute loop was never reached by `exit_group` (it leaves only at syscall entry or return, not on the tick); `deliver_pending_on_tick` answers `Exit` when the group is exiting

### docs/archive/AMD64_FORK_VS_THREADS_SEGV.md
- A signal delivered at a LAPIC tick or a fault (an arbitrary instruction) resumed the interrupted code without its `rcx` and `r11`, because `Regs` omitted them on the reasoning that `syscall` destroys them, which only holds for a syscall-return delivery; both are carried now
- `rt_sigreturn` returned through `sysretq`, which loads `RIP` from `RCX` and `RFLAGS` from `R11`, so the interrupted code resumed with `RCX` = its own address (Go's `memmove` keeps its pointer in `CX`: `crush` died at startup in `memmove`/`copystack` in a git repo); `.Lsig_return` returns through `iretq`, as Linux does
- No FPU/SSE/AVX state was saved across a signal handler, so Go's `SIGCHLD` handler clobbered `X0`-`X14` of whatever it interrupted; the file is saved and restored around the handler, and a ring-3 probe fails before and passes after

### docs/archive/AMD64_METAL_CONTROL_RUN.md
- Emulating a trapped `MRS` with `rt == 31` on AArch64 wrote word 31 of the trap frame (`sp_el0`) instead of discarding the result as `XZR`, as the read side already did

### docs/archive/SIGNAL_FATAL_DEFAULT_LINUX.md
- `signal_is_fatal_default` omitted `SIGUSR1`/`SIGUSR2`, `SIGSTKFLT`, `SIGIO`, `SIGPWR` and every real-time signal, so `kill -USR2 $$` was dropped on every Akuma kernel; it is Linux's table now (one copy, `akuma_syscalls_signal::fatal_by_default`)
- `sys_tkill` took an unattributable target (thread mid-creation or teardown) to have the `Default` disposition instead of dropping the signal, which is what made the table change kill the in-VM `rustc` build with `signal: 10`
- `sys_tkill`'s default action ran `sys_exit_group` on the **caller**, so a fatal signal aimed at another process killed the sender; it ends the target's group, pended and woken, and the decision is `tkill_action`, host-tested exhaustively
- glue's dispatch prologue answered `rt_sigprocmask` (and `rt_sigaction`, `rt_sigpending`, `rt_sigreturn`, `sigaltstack`) with `EINTR` while the interrupt bit was set, so musl's `fork` child never restored its mask and `pidfdprobe` hung at smp=4; those calls never answer `EINTR` nor consume the bit
- `test_tkill_blocked_fatal_is_pended` sent a blocked SIGTERM to a kernel thread and asserted it was pended, which the new rule drops, so the main kernel panicked at boot on every run; replaced by `test_tkill_to_a_kernel_thread_is_dropped`

### docs/archive/BUN_GC_FUTEX_HANG_2026_11_10.md
- amd64 `FUTEX_WAIT` restarted after a signal whose handler had `SA_RESTART`, so JSC's GC thread-suspend signal never ran its handler and Bun hung ~10 s in; a deliverable pending signal now ends the wait with `EINTR`

### docs/archive/AKUMA_PAUSE_IGNORES_GROUP_EXIT.md
- `suspend_until_signal` (`pause`, `rt_sigsuspend`) never read the deferred kill request a group exit posts, so a sleeper outlived its group in a freed address space; it returns `EINTR`

### docs/archive/HOOKED_IRQ_SIGNAL_DELIVERY.md
- AArch64 delivered pending signals only on syscall return, so a thread in a compute loop never ran a handler or died of `SIGTERM`; the hooked IRQ return delivers

### docs/archive/AKUMA_MULTIARCH_ATTEMPT_0.md
- Every group `SIGKILL` cost 2 s on AArch64: each thread's `kill_thread_group` grace-waited for siblings in their own grace waits; `claim_group_exit` makes the first caller do the teardown
- amd64 `kill` could return `EINTR` without sending (glue's dispatch prologue), orphaning a child; signal senders are exempt from the gate

### docs/archive/DENVER_SCALA_CLI_CRASHES.md
- The fault-signal `rt_sigreturn` resumed through `sysretq`, which loads `rcx`/`r11` with `rip`/`rflags` (`0x246`), so HotSpot read `0x246` as an object reference after a null-check or safepoint SIGSEGV in compiled code; the exit now leaves by `iretq` with the interrupted `rcx`/`r11`.

## Misc / Cross-cutting (104 fixes, 31 docs)

### docs/archive/QEMU_KVM_ACCEL.md
- `/dev/kvm`'s idle vCPU parked for up to a tick and nothing woke it when the VMM posted an interrupt, so each of a guest's disk completions waited ~10 ms; `SIGNAL_MSI`, `IRQ_LINE` and `INTERRUPT` now kick the idle vCPU's thread and core (`kick_idle`).
- An offered LAPIC vector was acknowledged (IRR to ISR) only after the exit, but the guest runs its handler inside the entry, so a `SIGNAL_MSI` for the same vector posted meanwhile was cleared by the late acknowledge and lost; it is acknowledged at injection and `Lapic::unacknowledge` restores it if the guest did not take it.

### docs/archive/AKUMA_KVM.md
(The SVM phases — trivial guest, permission maps + AP hook, the 12-probe consistency ladder, the long-mode metal PASS, the two-level translation phase — are capability, not fixes; the ladder is an instrument, not a defect. These are the two defects the phases surfaced.)
- `#VMEXIT` leaves GIF clear, and the seed's exit path never re-enabled it: after the trivial guest's PASS the host got no interrupts, the timer went silent and the watchdog reset the metal ~1 min later — a PASS that killed the box. `stgi` now runs in the same `asm!` block as `vmrun` (`f9f04d0e`)
- `cr4::PAE` was `1 << 6` — bit 6 is `MCE`, PAE is bit 5 — so a long-mode guest (CR0.PG, EFER.LME/LMA set) failed §15.5.1's `LME & PG & !PAE` consistency check and VMRUN returned VMEXIT_INVALID on both QEMU/KVM and the metal; the crate's own validator had passed the state because it tested the same wrong constant, and the unit tests could not see a transposed literal because they used the symbolic name. Fixed to `1 << 5` (`bbaa81d1`), and every CR0/CR4/EFER bit constant the crate carries is now pinned numerically by `bit_constants_are_vol3_encodings` — the validator *reasons through* these constants, so a symbolic test can never catch this class of error

### docs/archive/AKUMA_KVM_LINUX_GUEST.md
(The Linux phases — the PVH loader, the PIT/PIC models, virtual-interrupt delivery, the MOV decoder, the virtio-blk device, the ACPI tables — are capability, not fixes; `tsc_early_khz` replaces a calibration that cannot work through trapped port reads, a design decision, not a defect. These are the defects the phases surfaced. The `RDPMC` `#UD` at guest reboot is worked around with `nmi_watchdog=0` and its cause is not understood, so it is not counted.)
- `PVH_NOTE_TYPE` was 9 (`XEN_ELFNOTE_LOADER`) where the entry note is 18 (`PHYS32_ENTRY`), and the note walker stepped by unpadded sizes, so a real kernel's PVH entry was never found; the synthetic-image tests built their note from the same constant and passed
- `hvm_start_info` was written at version-0 offsets (cmdline `+0x10`, memmap `+0x20`, 48 bytes), so Linux saw no command line and no memory map; the rung-5 guest read the same wrong offsets and passed. The v1 layout is cmdline `+0x18`, rsdp `+0x20`, memmap `+0x28`, 56 bytes, now pinned by reading the blobs back with `akuma-ryzen-amd64`'s `StartInfo` parser
- `kvm::late` ran before `lapic::init` on the multiboot2 path, so the host had no tick: a guest that spun produced no exit and the wall-clock budget, which is checked on exits, never fired; found only by the nested-SVM rehearsal because TCG's host timer was already running
- the ACPI FADT first set `HW_REDUCED_ACPI`, which tells Linux there is no legacy PIC or PIT: it dropped both (`nr_irqs: 8, preallocated irqs: 0`), never created IRQ 5, and the virtio device's interrupt came back disabled (`virtio-mmio LNRO0005:00: error -ENXIO: IRQ index 0 not found`); the FADT is now full-hardware with a PM1 block
- the UART model never raised the transmit-empty interrupt, so a `16450` driver that owns the console stalled after one character (init's output stopped at `G`); the model now raises THRE on `IER` enable and per character, clears it on an `IIR` read and gates it with `OUT2`

### docs/archive/AKUMA_ENTRY_EXTRACTION.md
(The `akuma-entry` split itself is a refactor and is not counted; these are the two defects it surfaced. The `with_boot_identity_fdt` change — mapping and range-checking the DTB pointer instead of vouching for it by comment — is a hardening with no observed failure, and is not counted either.)
- `scripts/cloc_akuma.py` marked a crate as carrying `#![forbid(unsafe_code)]` when **any** file in it did, so a module-level ban on one file reported the whole crate as enforced: `akuma-kernel-glue` showed `forbid` on the strength of `console.rs` while still holding boot assembly and three `unsafe` sites. Since the script regenerates `docs/reference/crate-safety.md`, the miscount landed in the docs as authoritative. Detection now requires the file to be a crate root, so a module-level ban understates the crate rather than overstating it
- `RUMP_TESTS_HOOK`'s call site read `if !DISABLE_ALL_TESTS && let Some(f) = HOOK.get() { f() }`, but the hook's `OnceCopy` static and `rust_start`'s registration carry the identical cfg — so there was no absent state to handle, and any drift between the two would have skipped the **entire rump regression suite** silently. Converted to `Registered::require()`, which panics naming the missing `init`; `BOOT_TEST_HOOKS` had the same shape spelled as a hand-rolled `.expect()`

### docs/archive/SRC_BOOT_ENTRY_UNSAFE_CLEANUP.md
(The `src/` boot-entry `unsafe` reduction and the boot suite's hand-rolled-pinning cleanup are refactors and are not counted; this is the defect the new lexer tests found. The 70 remaining test `unsafe` sites are the suite's subject matter, not debt.)
- `scripts/cloc_akuma.py`'s lexer counted `r#unsafe` — the raw-identifier escape, the one spelling of those six letters that is **not** the keyword — as an `unsafe` site: the scanner saw `r`, then a bare `#`, then `unsafe`. Nothing in the tree writes it today; fixed because the failure is silent and inflates a number the docs quote as authoritative

### docs/archive/AKUMA_EXEC_SPLIT_AGAIN.md
(The `akuma-exec` crate split itself is a refactor and is not counted; these are the defects it surfaced and fixed along the way. The `akuma-bkl` dead-`RawRwSpinlock` deletion is a removal with no bug attached; the `akuma-ext2` generation bug it points at was **open** when this was written and is now fixed and counted under VFS & Filesystem, in `AKUMA_EXT2_CLEANUP.md`'s own subsection.)
- `test_utimensat`'s "unreadable `times` pointer" was the hardcoded constant `0xdead_0000` (3.48 GiB); RAM starts at `0x4000_0000`, so from `MEMORY=4096` upward that address sits inside the kernel RAM identity map, the copy succeeds and the case returns 0 — panicking the whole boot suite on exactly the 6-16 GB configurations self-hosting uses, while passing at 2048. Not a kernel hole: the fixture sets `BYPASS_VALIDATION` (the boot suite has no user address space, so its `cstr` buffers *are* kernel addresses), so `validate_user_range` short-circuits and only the copy trampoline — which fires on unmapped addresses only — can raise `EFAULT`. The address now derives from `mmu::kernel_va_end()`, which scales with detected RAM, plus a twelfth case asserting it is genuinely unmapped so a future mapping reports the precondition rather than a confusing `utimensat` failure
- `akuma-pmm`'s zero-and-clean loop hardcoded `CACHE_LINE_SIZE = 64` as its `dc cvac` step, in three byte-identical copies, which **under-cleans** on any core whose `CTR_EL0.DminLine` is below 64 bytes — the loop strides past lines it never cleans, so a device or another core reading the frame outside this core's cache sees stale data instead of the zeros just written; the single surviving copy steps by the runtime `DminLine` (the architectural minimum, so it can only ever over-clean)
- `map_segment_eager`'s page-span expression `(vaddr + memsz + PAGE_SIZE - 1) & !(PAGE_SIZE - 1)` returned **1** page for a zero-length `PT_LOAD` at an unaligned `vaddr` and **0** at an aligned one — the same empty segment mapped a frame or not depending only on its alignment; `akuma_mmap::span::segment_span` returns 0 both ways
- `scripts/verify_trim.py --tier 4` (the redis memtest) died with `UnboundLocalError: cannot access local variable 'port'` before booting anything — `wait_for_marker(log_path, port=port, proc=qemu)` read `port` one line before its assignment and named `qemu` where the local is `vm`; the tier is opt-in rather than part of `--tier all`, which is how it stayed broken unnoticed

### docs/archive/AKUMA_FIRECRACKER_TERRAFORM.md
(Host-side tooling for the AWS metal Firecracker host, `../akuma-terraform`. §9's eight bugs; the §10 Akuma-side results are verifications of fixes counted elsewhere, not new fixes, and §7's traps are AWS behaviours rather than bugs in this project.)
- Alpine's `vmlinuz-virt` is an EFI zboot PE wrapper (`MZ` + `zimg`, payload offset at 8) since `CONFIG_EFI_ZBOOT`, not a raw ARM64 `Image`, so offset 56 held payload (measured `0x818223cd`) and Firecracker rejected it with `InvalidImageMagicNumber`; the dump now inflates the gzip payload at 51832 first
- The FDT dump filtered console lines to the base64 alphabet *before* stripping `\r`, and every CRLF-terminated line failed the character class — discarding the whole blob and producing an empty decode indistinguishable from a guest that never dumped
- The FDT header-magic check compared a host-endian word (`od -tx4` → `0xedfe0dd0`) against big-endian `0xd00dfeed` and failed on a correct blob; compare bytewise (`od -An -tx1`)
- `dnsmasq` could not reopen its own `/var/tmp` log under `fs.protected_regular = 2` — it creates the file as root then `fchown`s it to `nobody`, so run 1 succeeded and every later run exited 3, failing `akuma-fc-net.service` and leaving tap0 up with no DHCP, no NAT and no ssh forward on **every reboot but the first**; log and pid moved to `/var/log` and `/run`, which are not sticky
- Stage 50's bare `rustup target add aarch64-unknown-none` ran from `/`, outside the cargo project, so it resolved to the default toolchain (stable) while the tree pins `channel = "nightly"` — the bare-metal std landed on the toolchain the kernel build never uses and 15 no_std crates failed at once with `E0463: can't find crate for core`, while `rustup target list --installed` showed it present; both toolchains now get it explicitly
- `bin/push-akuma.sh` passed `--info=progress2` to what is **openrsync** on macOS 15, which has no `--info` and exits with a usage dump; compounded because `--delete` had already removed the previous tree, so the failed push left *no* source on the host and the next build failed with `overlays/devbox-firecracker/build.sh: No such file or directory`. Switched to `--stats`, and a `--from git` transport (the host clones from GitHub, 1.8 s) is now the default over an operator uplink measured at 53 KB/s
- `bin/package-rootfs.sh` expanded `"${ARGS[@]}"` on an empty array under `set -u`, which is an unbound-variable error on bash 3.2 (macOS `/bin/bash`), so the no-argument invocation — the usual one — died before reaching the builder; now `${ARGS[@]+"${ARGS[@]}"}`
- Stages `60-akuma-image.sh` / `62-ecr-image.sh` were never staged to `/opt/akuma/bin` on the running host, and `build-image.sh` checked only after uploading 45 MB over the slow link — 13 minutes to reach `command not found`; scp'd into place, and the prerequisite belongs before the upload rather than after (the `user_data` change that stages them remains unapplied in terraform state)

### docs/archive/DEVBOX_ISSUES.md
(Issue 5 only. Issue 2's fix is counted under `TERM_POLL_INPUT_PREEMPTION_FIX.md` and Issue 3's under `UART_SMP_INTERLEAVE_FIX.md`, the deep-dives it points at; Issues 4 and 6 are open, Issue 1 did not reproduce. Issue 5's `busybox --install -s` link-target half is counted under `BUILTIN_SSH_REMOVAL.md` above — the bullet here is the invocation-coverage half it did not cover. The 2026-12-02 "Last blocker" section adds the second bullet.)
- The busybox applet-symlink step ran only for `--full-busybox`, and no image-build path other than a devbox `bootstrap.sh` rebuild invoked it, so freshly built or refreshed images (`disk_selfhost.img`, and `devbox.img` in Issue 1's "while debugging" note) shipped a `/bin` where every applet but the handful written by a bare `ln -sf` loop was missing — `wc`, `head`, `ps` and the rest answering "not found" while `/bin/busybox wc` worked; the step is now default-on whenever `OVERLAY_DIR` is empty, installs the full roster driven by `busybox --list`, and is mirrored by `overlays/devbox/bootstrap.sh` step 4, never clobbering a real binary the image ships (verified 2026-08-12: zero dangling symlinks under `/bin`)
- `prctl(PR_SET_KEEPCAPS)` was accepted and ignored and capabilities were `uid == 0`, so util-linux `setpriv` (uid dropped before gid, as on Linux with the kept `CAP_SETGID`) got `EPERM` from `setresgid` and exited 127, and the redis:alpine entrypoint never reached `redis-server`; `akuma_isolation::creds` models keepcaps, `execve` clears it, `PR_GET_KEEPCAPS` reports it

### docs/archive/EXTREME_SIZE_BUILD_FIX.md
- `mod file_page_cache;` was declared under a `#[cfg(feature = "sc-framebuffer")]`
  that belonged to the following `mod fw_cfg;` (inserted between attribute and
  module by `6f01fe7`), breaking every non-`sc-framebuffer` profile with 15 ×
  `E0433` while ~15 call sites in `fs.rs`/`pmm.rs`/`vfs/mod.rs`/`main.rs`/
  `exceptions.rs` stayed unconditional — `extreme-size` had not compiled since
- The same stray gate silently un-gated `fw_cfg` for `release`/`size`, which had
  been carrying it unconditionally since `27fdf90` intended the opposite;
  re-gating restores that profile's size intent
- `sys_spawn_ext` / `sys_set_box_stack` called `super::container::caller_box_and_pid()`
  unconditionally, but `mod container` is `sc-containers`-gated and both syscalls
  are dispatched regardless (2 × `E0433` on `extreme-size`); helper moved ungated
  to `syscall/mod.rs` rather than stubbed, since a `(0, 0)` stub would make every
  caller look like host/box 0 and defeat `can_access_box`

### docs/archive/KERNEL_SPLIT_BUGS.md
- neatvi showed garbage characters at end of newlines
- Running `hello` from neatvi crashed the kernel
- Second `bun run` crashed with OOM in the anonymous page-fault handler
- Intermittent bun CLONE_VM worker crash during `bun run`
- akuma-net extraction: main smoltcp polling loop was missed
- akuma-net extraction: missing explicit `String` type annotation broke build
- HTTPS `curl` returned "Read error"
- Bug 13: IrqGuard DAIF save/restore regression

### docs/archive/BUILTIN_SSH_REMOVAL.md
- `scripts/populate_disk.sh`'s `busybox --install -s /mnt/disk/bin` linked every applet to the path busybox was *invoked* as (the populate container's mount point), dangling 295 of 304 `/bin` symlinks in the guest (`/bin/head -> /mnt/disk/bin/busybox`); replaced with `busybox --list` + relative `ln -sf`
- The `[TESTS] low-mem … skipping boot self-test suite` message printed with no `cfg` guard, so every `no-tests`/`size` image — which never compiled a suite at all — falsely claimed at boot that it had skipped one; now gated on the same condition as the suite itself

### docs/archive/IDENTITY_CACHE_SMP_REVIEW.md
(Harness fixes only. Of the doc's two identity-cache findings, **Finding A — the syscall epilogue reusing the prologue's `Process` across an open-ended dispatch — was fixed 2026-08-29** and is counted under `AKUMA_EXTRACT_SYSCALLS.md`, not here. Finding B, `identity_get`'s ACTIVE check not covering slot recycling, remains **open**: both were found by inspection, and an SMP=4 audit build instrumented to observe the first counted zero occurrences, so no kernel change was made. The added `IDENTITY_AUDIT` counters are instrumentation, not a fix.)
- `scripts/forktest_smp_matrix.py` reported 14/14 FAIL at SMP=2 and SMP=4 on a healthy kernel: five of the seven configs passed no `-duration`, and `forktest_parent` defaults that flag to 0 = "run until all children finish", so those runs could never complete inside the harness's own `duration + 30` s timeout
- The harness's reader thread returned at the boot marker, leaving nothing draining QEMU's stdout: every per-test log stopped at boot (so the `[PANIC]`/`WILD-DA`/`[SGI-S POISON]`/`[WATCHDOG]` grep could only ever match boot output, and reported "no crash" for a run it could not see), and once the 64 KB pipe filled QEMU blocked on write and the VM stalled — turning a 14 s `combined_light` into a 50 s "timeout". Closing the log under that still-running thread also raised `ValueError: I/O operation on closed file`
- Readiness was decided by matching `"Started sshd"` in console text, which an unlocked UART tears across herd's separate `print()` calls (`[herd] Started ` + another core's `[syscall] bind(...)` + `sshd (pid= 2)`) — 4 of 7 SMP=4 boots, 0 of 7 at SMP=2; replaced with an SSH-banner probe, since a bare `connect()` is not readiness either (QEMU's user-mode hostfwd accepts before the guest listens)

### docs/archive/ERROR_HANDLING_AUDIT.md
- `wait4`/`waitid` discarded `write_user_val`'s error and reaped the zombie on the next line, so an unmapped `status_ptr` destroyed the child's exit status irrecoverably while `wait4` still returned the pid as though it had reported it; fixed to report-then-reap and return `EFAULT` when the report fails, at all five sites (Linux-compatible)
- `unmap_page`/`update_page_flags` and both `_no_flush` variants returned a `Result` no implementation could ever populate with `Err`, which had taught three test call sites to grow vacuous `is_ok()`/`is_err()` assertions proving nothing; fixed by returning `()` from all four and replacing the vacuous assertions with `read_l3_page_entry` read-backs that prove the PTE actually changed
- `spawn_worker_demo` printed the number of workers *attempted*, unconditionally, for a loop explicitly allowed to fail — a partial spawn reported as a full one in the line `cores_that_ran_workers()`'s boot self-test is read against; fixed to count successes
- `rx_frame`/`tx_frame`/`tx_discard` handed out `&'static mut [u8]` into a `static mut` NIC buffer, so two calls with the same slot were instant aliasing UB no caller could discharge; fixed by returning `*mut [u8]` like the raw-pointer `rx_buf`/`tx_buf` accessors already in the same files


### docs/archive/AKUMA_MMU_TARGET_ARCH_GATE_FIX.md
- `akuma-mmu` had 19 `target_os = "none"` gates around AArch64-only bodies — `TTBR0_EL1` reads, 3-level block-descriptor page-table edits, and three `asm!` blocks containing `adrp`/`:lo12:`/`msr ttbr0_el1` — and none was conjoined with `target_arch`, so `x86_64-unknown-none` picked every one of them

### docs/archive/AKUMA_THREADING_GATE_FIX.md
- `akuma-threading`'s five `asm!`/`global_asm!` sites had **one** `cfg` between them, and that one was `target_os = "none"` alone, so an x86_64 build would have tried to assemble AArch64 instructions

### docs/archive/AKUMA_USER_ACCESS_GATE_FIX.md
- `akuma-user-access`'s `global_asm!` copy loop, its `extern` block and the two functions calling straight into it were ungated for architecture; the x86_64 stub is `unimplemented!()` rather than a synthetic `EFAULT`, so a caller cannot read "not built here" as "the address was bad"

### docs/archive/AKUMA_ELF_ARCH_NEUTRAL.md
- `akuma-elf`'s `e_machine` check was `!= EM_AARCH64` unconditionally, so the moment the crate compiled for x86_64 it would have refused **every** binary with `WrongArchitecture` — a correct-looking error for a bug entirely in the kernel

### docs/archive/REDUCING_PLATFORM_DEPENDENCY.md
- §1.5: `akuma-mmap` held the PTE permission vocabulary (`flags`/`user_flags`) as literal AArch64 descriptor bits in the crate that is meant not to know that — its *code* was portable and its *data* was not, and `cargo check --target x86_64-unknown-none` passes, so amd64 could have adopted it and got silently wrong answers (the two architectures' masks share zero bits, and AArch64's `AP_MASK` lands on x86's Dirty and PAT); what lives there now is the opaque `Prot` token

### docs/archive/AMD64_TRASHCAN_ISSUES.md
- `execve` on amd64 never closed `FD_CLOEXEC` descriptors — `Process::close_cloexec_fds` is shared code whose single caller is glue's `sys_execve`, the AArch64 path — so the write end of git's notify pipe survived into the exec'd image, the read never returned EOF and `git clone` over HTTPS blocked in `read(7)` forever; fixed at the POSIX point of no return (after `install_image` commits, never before) with a `close_cloexec_fds_releasing` that drops the references and not merely the names
- `resolve_host` returned `ENOENT` for an IP literal: `akuma_net::dns` has short-circuited `localhost` and a dotted quad twice over, and amd64's separate `resolve_a` client had neither, so `meow` could not reach a LAN inference server that `busybox wget` reached perfectly — only `no_std` callers can see it, since musl resolves for itself. One host-tested `resolve_literal` now, called by all three sites
- `poll_input_event` had a local amd64 copy that looped on the **serial port** for anything that was not a pipe, where an ssh session's keystrokes never are, and dropped `timeout_us` on the floor — which is a TUI's frame tick; every full-screen program (`meow`, `nca`, `paws`) was dead over ssh while `busybox sh` was fine, because it reads with `read(2)`. Arm 313 folds onto glue whenever the process has a channel
- the rest of the terminal family — `set_terminal_attributes`, `get_terminal_attributes`, `set_cursor_position`, `hide_cursor`/`show_cursor`, `clear_screen`, `get_cpu_stats` — was `ENOSYS` on amd64 although glue's `term.rs` implements all seven, so a reachable TUI still could not position its cursor: `meow`'s footer printed once per 50 ms frame down the screen, and without raw mode the kernel echoed line-buffered input over the layout
- `embedded-tls` failed every handshake with `api.z.ai` as `DecodeError`, reproducible on a laptop with no Akuma in the path: the server's **informational** `supported_groups` list contains `41` (`curveSM2`), `NamedGroup::parse` returns `InvalidData` for anything outside its ten, and the extension macro turns that into a fatal decode — after `secp256r1` had already been agreed, where RFC 8446 requires unknown values to be ignored. Fixed in the `netoneko/embedded-tls` fork's `akuma-0.19` branch (skip unrecognized code points, with a test pinning that the buffer still ends past the whole list), consumed through `userspace/Cargo.toml`'s `[patch.crates-io]` — the root one has no `embedded-tls` in its lockfile, so a patch there does nothing
- all three TLS consumers printed the same flat "TLS handshake failed" for failures demanding completely different fixes (`InsufficientSpace`, `InvalidCipherSuite`, `DecodeError`), which is the single biggest reason the above cost a session; `libakuma_tls::tls_error_name` maps every variant and unpacks the two alert-carrying ones
- the RTL8169 stall watchdog was given a chip-evidence test whose cost was never asked about — `snapshot()` is eleven MMIO reads, on a receive-poll loop that laps thousands of times a second under the BKL — and the box booted into it unreachable, twice: the retry moved the reads behind the `quiet` window, which is true on *every* lap once it passes on an idle link. `MPC` is deleted from the poll path; `INT_RDU` already arrives in the `ISR` harvested every lap and is the better signal. Every gate was green on both dark kernels, and neither fast-lane target runs this driver (both virtio)

### docs/archive/AKUMA_KVM_AKUMA_GUEST.md
(The phases — Akuma booting under its own hypervisor, two vCPUs, a NIC, ssh into the guest, Gentoo — are capability, not fixes; the UDP-reply stall found in phase 12 is counted under `UDP_REPLY_WAIT_TIMER_STORM.md`, and the guest-timer-rate fix under `AKUMA_KVM_LINUX_GUEST.md`. These are the defects the phases surfaced.)
- The `PAUSE` intercept exit did not advance RIP (`ExitCode::{Pause,Hlt}`'s doc comment claimed the hardware does), so the SMP guest re-executed the same `PAUSE` forever: 1.5 M exits, no interrupts, a quiet console; the arm steps over it and the comment is corrected.
- The Akuma guest *scans* for the ACPI RSDP (the kernel ignores `hvm_start_info.rsdp_paddr`), so the first SMP run reported `acpi: none found` although the table was valid; the table page now sits at `0xE0000`, the BIOS window's first address.
- A stepped-over `HLT` left the interrupt shadow set: `sti; hlt; cli` intercepts `HLT` inside the one-instruction shadow `STI` opens, the handler advanced RIP but left the bit in the VMCB, and the next entry delivered nothing; every place the hypervisor completes an instruction now clears it.
- The host's Gentoo box re-set the hostname to `localhost` from its OpenRC `conf.d/hostname`, so the herd oneshot that names a guest was not enough; the guests are `akuma-kvm`/`akuma-gentoo` and the host `akuma-ryzen`, split by hostname service.

### docs/archive/TAOXICHUAN_BUGS_FOUND_2026_10_30.md
(Shared-crate fixes only; the doc's six Taoxichuan fixes are counted in `TAOXICHUAN_BUG_FIX_LIST.md`.)
- `SIG_UNBLOCK` in `akuma-syscalls-signal` left a stray SIGKILL/SIGSTOP bit in the mask forever (`cur & !(set & !UNBLOCKABLE)` instead of `cur & !set`), found by the differential test against the glue formula it replaced
- `akuma-pmm`'s CoW share-count table was a `BTreeMap` (a heap node per shared frame, so forking a 100k-page process made 100k allocations under the lock); it is a lazily-chunked flat table, differential-tested against the old map

### docs/archive/KVM_GUEST_DISK_856_MIB_RACE.md
- the host reported a 1 GiB `kvm0` guest disk as 856 MiB: `boot_dev.sh` stopped `vm-dev` but left its conf enabled while it copied and rewrote the 1 GiB image, and herd's ~20 s reload tick started the enabled-but-stopped service mid-rewrite; the script now disables the service first and enables and starts it only after the image and confs are in place

### docs/archive/AUDIT_SURFACE_METHODOLOGY.md
- `scripts/cloc_akuma.py`'s `#[cfg]` scanner never closed a gated span on the *last* field, variant or match arm (no `;`, no braces of its own), so it swallowed the code after it: `akuma-ext2`'s `#[cfg(test)] counters` field took 30 production lines and `akuma-net-nic`'s `#[cfg(test)] Scripted` variant the 200-line production `impl ExternalDevice`; spans now end at their list's `,` and at the enclosing bracket, and a `;` inside `[T; N]` no longer ends an item (159 lines back to production)

### docs/archive/TAOXICHUAN_CLEANUP_PLAN.md
(Akuma's half only; the plan's Taoxichuan fixes are counted in `TAOXICHUAN_BUG_FIX_LIST.md`.)
- `akuma-amd64`'s self-test build (without `no-tests`) had not compiled since the stage-1 boot-kit extraction (`43edbffc`): the physmap self-test named constants that moved to `akuma-boot-amd64`, and four imports and two functions (`kvm::api::check_shared_memory`, `Vcpu::get_regs`) were dead; fixed with the analysis-row trims (`a4cd34b2`)

### docs/archive/AKUMA_SAFE_GUEST_ENTRY.md
- The rehearsal guests' nested page tables gave a 2 MiB leaf around each 4 KiB guest page, mapping 511 pages of host memory into the guest
- The rehearsal permission maps passed nearly every port and MSR through, and their `run` did no `VMLOAD`/`VMSAVE`, so a guest `wrmsr LSTAR` or `swapgs` would have written the host's live registers
- Guest ASIDs were not unique (`ASID + i`, `id + 1`), so two VMs on one core could use each other's TLB entries
- The `/dev/kvm` nested page table's lifetime rested on a convention; the table owns its frames and guests hold it through an `Arc`

### docs/archive/AKUMA_FEATURE_AUDIT.md
- amd64 mounted the shared `/proc` without `sc-sysv-ipc` forwarded to `akuma-vfs-glue`, so it had the SysV queue syscalls but no `/proc/sysvipc/msg`

### docs/archive/DENVER_BRANCH_FIXES.md
- `akuma-exec`'s `/proc/<pid>/maps` leaf walk (moved there by the denver loop) called `UserAddressSpace::for_each_user_leaf`, which only the amd64 struct has, so the default AArch64 kernel failed with E0599; the walk is gated to x86_64 with an AArch64 stub returning region rows only

### docs/archive/SECURITY_AUDIT_2026_11_16.md
(The audit's open findings are not counted: `dac=1` and the `net.allow=` ingress filter are opt-in and off by default, so H1 and H5 stay partly open; M1, M3 to M6 and M8 are open. The fixes below are the ones that landed, each as verified in its commit and in the audit's Status section.)
- sshd's X25519 server secret and the KEXINIT cookie were consecutive outputs of one xorshift64 generator, so the cleartext cookie revealed the secret and with it every session key; both come from `getrandom` now and the connection is refused if there is no entropy (C1; AArch64 QEMU: three OpenSSH public-key logins on the rebuilt sshd, the refusal path was not exercised)
- sshd's Ed25519 host key came from an 8-byte seed, and from the constant `0xDEAD_BEEF_CAFE_BABE` when `getrandom` failed, so every such machine shared one key; it is generated from 32 bytes of `getrandom` and sshd refuses to start without them (C2; keys generated earlier are not rotated and must be regenerated)
- `getrandom` handed out raw device bytes with no pool, and AArch64 without virtio-rng (a Nitro instance) returned `EIO` and gave every process the same sixteen-byte `AT_RANDOM`, so one stack canary; one lock-free ChaCha20 pool in `akuma-primitives` (RFC 8439 vector pinned) is seeded from the registered source and `RNDR`, mixed with a fresh read per call, ratcheted after each and refuses while unseeded (C3; AArch64 QEMU: `/dev/urandom` differs per read)
- amd64 without `RDRAND` returned `weak_fill` (SplitMix64 of a counter and the TSC) as a successful `getrandom`; it fails closed now (C3; built, not booted on amd64)
- smoltcp's `random_seed` was the uptime and ephemeral ports counted up from 49152, so TCP sequence numbers and DNS source ports were predictable; both come from the pool (M2)
- the AArch64 net RNG hook panicked when no RNG was present; it no longer does
- `reboot`, `mount`/`umount2`/`mount_in_ns` and the raw block-device open checked box membership only, so any uid in the host box could reset the machine, mount filesystems and write `/dev/vda`; one gate, `caller_is_host_root` (box 0 and uid 0), covers them (H2; AArch64 QEMU: root keeps clock and mount, uid 1000 is refused `date -s`, `mount`, `/dev/vda` and `reboot -f`)
- `clock_settime`, `adjtimex` steps and amd64 `settimeofday` checked nothing, not even the box, so a boxed process could move the host clock; they use the same gate (M9; AArch64 QEMU: `date -s` refused for uid 1000)
- amd64 `reboot` had no gate at all, so any boxed process could reset the machine; it uses the same gate (built, not booted on amd64)
- the amd64 hardware nodes `/dev/kvm0`, `/dev/kvm`, `/dev/power`, `/dev/wifi0` and `/dev/net/tun` had no check at the open site; a boxed process gets none of them and a non-root uid gets `EACCES` (H2; built, not booted on amd64)
- `copy_from_user_str` discarded the per-page validation result, and on AArch64 the kernel's RAM is mapped EL1-only below `USER_VA_LIMIT` and the byte read runs at EL1, so a path argument could name a kernel address and be read back through `symlinkat`/`readlink`; a failed validation is `EFAULT` on AArch64 (boot suite and path syscalls checked; the exploit probe itself was not run)
- caller-chosen lengths sized `vec![0u8; n]`, and a capacity overflow or allocation failure halts a `panic = "abort"` kernel, so any unprivileged process could halt the machine: `spawn_ext` cwd/stdin lengths and `read` on ttys, pipes, child stdout, unix sockets, the tap, `/dev/zero` and `/dev/urandom`, `pwrite`, `getdents64`, `sendmsg`, `resolve_host`, `register_box`, `mount_in_ns`, `poll_input_event` and `sched_getaffinity` are now capped and fallible (`fs::user_bounce`), served short or in 64 KiB chunks (`dd` from `/dev/zero` and `/dev/urandom`, pipes and `getdents` checked on AArch64 QEMU; the halt was not reproduced first)
- `sendmsg`'s iovec length sum wrapped; it is bounded in the same change
- `BYPASS_VALIDATION`, which lets a boot self-test pass a kernel address as a user pointer, stayed live for the whole uptime, and a slot left on by an abnormal exit from a hand-paired window stayed on; `seal_bypass()` is one-way, `load()` is false for every thread after it and both kernels call it immediately before init (M7; AArch64 boot suite unchanged)
- every process had the same layout on every boot; with the kernel entropy pool a position-independent program slides up to 64 MiB, a computed stack top down up to 16 MiB and the `mmap` area up to 1 GiB, and on AArch64 the area starts above the kernel hole first so the slide is not swallowed (H3; on by default once a kernel enables it before init, `aslr=0` turns it off, no entropy means no slide; AArch64 QEMU: addresses differ per run, rustc, cargo, git and a fork burst run clean; non-PIE programs, the brk heap relative to its image, the amd64 stack top and the kernel are not randomized; amd64 built, not booted)
- the dynamic linker (libc for every dynamically linked program) stayed at `0x3000_0000` because fork found its pages by scanning from that literal; the loader reports where it put the linker, `ProcessMemory` records `interp_base` (set at exec, inherited across fork), fork scans from the record and the base slides up to 128 MiB (H3; AArch64 QEMU: a fork inside a fork in a dynamic program runs libc correctly; amd64 built, not booted)
- `bind()` to a port below 1024 needed no privilege; it needs uid 0 and is `EACCES` otherwise (H5; AArch64 QEMU: uid 1000 cannot bind 80 and can bind 8081, root can bind both; amd64 built, not booted)
- the cloud metadata address `169.254.169.254` was reachable by every process, so a compromised service or a boxed program could fetch the instance's IAM credentials; `connect`/`sendto`/`sendmsg` to it need uid 0 in the host box (H4; AArch64 QEMU: uid 1000 refused, root allowed; amd64 built, not booted)
- the image scripts ran `apk add --root` on a fresh root with `--allow-untrusted`, so package signatures were never checked; they pass `--keys-dir /etc/apk/keys` (the Alpine keys of the build container) and the AWS image installs those keys so `apk` in the guest verifies too (H6; the exact `apk add --keys-dir` command was run in an arm64 Alpine container, the whole image build was not run)
- the AWS image could be captured with an sshd host key, so every instance launched from it shared one; the build deletes any host key from the tree and one is generated per instance on first boot (H4; the image was not built)
- the AWS image had no per-instance launch key, so a public AMI would carry the builder's; `/sbin/instance-key`, a herd oneshot, fetches the launch public key from the metadata service (IMDSv2 with curl, v1 through busybox `wget`) and adds it to `authorized_keys` (ed25519 only, added never substituted, written beside the old file and renamed) (H4; tested against a stand-in metadata service in a container and inside an Akuma guest, not against real EC2 or MMDS, and the image with the service in it was not built)
- `akuma-slot-table::with_active_mut` handed out `&mut Process` while `active_ref` and `ref_if_current` handed out `&T` borrows that outlive their IRQ mask and live on other cores, so every `with_process` write aliased them; it is gone, `with_process`/`with_current_process` take `FnOnce(&Process)` and the ten fields they wrote (`parent_pid`, `pgid`, `thread_id`, `delegate_pid`, `grabbed_by`, `robust_list_head`/`len`, `channel`, `cwd`, `root`) are atomics or sit inside a lock (nine kernel configurations build, AArch64 boot suite unchanged, cwd, job control, wait and pipes checked over ssh)
- the amd64 GRUB (multiboot2) boot path started init without sealing the self-test pointer bypass, without ASLR and ignoring `dac=1`, because all three sat beside the PVH path's `run_init` only, so on the ryzen every address was identical across runs; they are `boot::before_init`, called by both paths (built, not yet re-run on the ryzen)
- amd64 clamped a read of `/dev/zero` or `/dev/urandom` to one 64 KiB chunk, so `dd bs=1M count=8` wrote 512 KiB; they are served whole, in chunks, like a regular file (built, not yet booted)
- `--features no-tests` did not compile on amd64: a doubled `cfg` sat on one test function and none on `proc_consistency_check` (built for the default, `headless` and `no-tests` sets)

### docs/archive/DENVER_BUILD_BREAKAGE.md
- `akuma-syscalls-glue`'s `box_access` import was used only by `akuma-native`'s box syscalls, so every platform kernel (which builds glue without that feature) failed on the workspace's denied `unused_imports`, and that one error hid the rest; the import carries the same `cfg` as its use
- `Process::auxv` (`procfs-diag`) was assigned through the shared `&Process` that `with_process` hands out, so the tokio kernels' init and exec retention did not compile; it is a `Spinlock<Option<..>>` with its clone, init and two readers updated
- glue's no-smoltcp `sendto`/`recvfrom` unwrapped the `UserAddr` and passed the `u64` to `unix_send_user`/`unix_recv_user`, which take the typed address, so the rump devbox build did not compile; found by the first run of `scripts/premerge_build.sh`

### docs/archive/MKDISK_BUSYBOX_LINK_COUNT.md
- `amd64/mkdisk.sh` gave BusyBox's ~400 applet names with `debugfs ln`, which does not raise `i_links_count`, so one inode carried 400 names and a count of 1, so apk's first BusyBox replacement freed the inode under every other name; it now counts the links.

### docs/archive/AKUMA_KERNEL_WASM_CORE_FORBID.md
- The wasm kernel's `net::send` on a datagram socket took a second `&mut` to the socket it already held to allocate an ephemeral port (undefined behaviour the old cell hid); the port is now bound through the held borrow.
- The wasm kernel's `fs::openat` held a borrow of the disk in a `match` scrutinee across arms that borrowed it again; the value is now bound first.

## Console & Terminal (67 fixes, 25 docs)

### docs/archive/SUPER_V_PASTE_ESCAPE_ORDER.md
- The amd64 i8042 decoder's `getb()` returned the queued tail of a key sequence before the first byte `has_byte()` had kept in `pending`, so Super+V reached herdr as `[118;9u` then a lone `ESC` and the `super+v` binding never matched; `getb()` now returns `pending` first

### docs/archive/YOGA7_SLOW_BOOT_AND_CONSOLE_RESET.md
- the framebuffer console's RIS (`ESC c`) left mouse reporting, SGR mouse, synchronized output and the saved cursor set, and DECSTR (`CSI ! p`) was dropped, so `reset` after a crashed TUI left the touchpad typing reports into the shell; RIS now clears every program mode and DECSTR is a soft reset

### docs/archive/YOGA7_ALPINE_PURGE_AND_HELIX_VIM.md
- a console `write` past 64 KiB failed `EFAULT` instead of being a short write, so herdr's full repaint of a 1920x1200 truecolor tab failed every present and the panel froze on the last good frame
- the console arm of `sys_write` drew with the BKL held, so another core's shell stalled 18 s behind a 64 KiB console write; output now runs with the BKL dropped per 256-byte chunk and a `CONSOLE_WRITER` lock keeps one `write` unbroken

### docs/archive/VEC_AUDIT.md
- `crates/akuma-terminal`'s canonical-mode `canon_buffer` grew one byte per keystroke with no cap and was drained only by a line terminator, so a peer writing to a tty in canonical mode and never sending `\n` grew kernel heap without limit. Capped at `MAX_CANON = 4095` (Linux N_TTY's own ceiling), dropping — and deliberately not echoing — input beyond it, while the `\n`/VEOF paths stay uncapped so a full line can always still be terminated

### docs/archive/TERM_POLL_INPUT_PREEMPTION_FIX.md
- The blocking stdin read (`sys_poll_input_event`, mirrored by `sys_read`'s `Stdin` arm) took `term_state_lock` and its nested `input_waker` spinlock with **preemption disabled but IRQs enabled**, so the post-wake re-acquire could sit in that state for as long as the holder took to become schedulable — 94 seconds in the captured incident — and the preemption watchdog declared the whole VM stuck; all 6 sites now use a per-attempt `try_lock()` retry that holds the preemption guard only on success, bounding the spin regardless of who the holder is
- `sys_poll_input_event` registered and cleared the input waker once per loop iteration; now registered once before the loop and cleared on every exit path (success, timeout, `EINTR`), which `schedule_blocking`'s sticky-wake already tolerates
- `TerminalState::push_input`/`read_input` locked `input_buffer` then `input_waker` with no preemption guard and no IRQ masking at all, unlike every other producer/consumer of that lock — dead code today, so not part of the live wedge, but a latent trap for whoever wires them up; brought to the same discipline

### docs/archive/UART_SMP_INTERLEAVE_FIX.md
- `console::emit` masked IRQs only on the calling core (`irq::with_irqs_disabled`), and DAIF is per-core rather than a lock, so under `smp-shared` two cores could be inside the byte loop hitting the shared PL011 data register at once, interleaving unrelated log lines byte by byte; now a `Spinlock<()>` with an owner-core-ID reentrancy guard (so a panic mid-`emit` on the same core cannot deadlock the panic handler), default-on for `release` and off for the single-core `size`/`extreme-size` profiles

### docs/archive/PIPE_TTY_FIX.md
- Pipe TTY processing root-cause fix

### docs/archive/RICH_TERMINAL_INTERFACE_OVER_SSH.md
- `sys_poll_input_event` deadlock — acquired a spinlock already held in the same call path

### docs/archive/STDCHECK_DEBUG.md
- Layout struct corruption during a function call (workaround applied)

### docs/archive/ALLOC_PRINT_AUDIT.md
(§7 remediation pass only. §1-§6 are the read-only survey that found these and contributed no fixes of their own. The branch's 59 `safe_print!` conversions are excluded as consistency debt, per the audit's own "none of this is a correctness bug".)
- `pmm::dp_counters_line()` returned an `alloc::format!`-built `String` and was called from `log_memory_stats_on_crash`, i.e. from inside the sync-EL1 crash handler — the one place in the kernel whose whole design (`StaticWriter`, "no heap allocation" comment block) exists to avoid the allocator. A fault taken while a core already held the TALC heap lock (a fault inside `alloc`/`dealloc`, or heap corruption — exactly the conditions that produce such a fault) would re-enter that lock and hang the crash handler, losing every diagnostic line after it. The only heap violation ever found inside the crash-handler call tree; fixed by taking `&mut dyn core::fmt::Write` and rendering into the handler's own stack buffer
- `akuma-exec::process::stats::dump()` built the entire `[PSTATS]` line on the heap — a `String` grown in a per-syscall loop, then a second `format!` for the whole line — and handed it straight to `print_str`, on a periodic sweep gated only by `PROCESS_SYSCALL_STATS_ENABLED`, a diagnostics feature meant to stay safe under the memory pressure a heap-free console exists for; now formats into a fixed 224 B stack buffer plus one `safe_print!`
- `memory_monitor`'s `DOUBLE-FREE=` marker was built with `alloc::format!`/`String::new()` and folded into an otherwise heap-free stack buffer — a monitor reporting a PMM/allocator health signal via a path that itself required a healthy heap; now appended conditionally straight into the existing buffer
- `file_page_cache::stats_line()` returned an `alloc::format!` `String` consumed by a single `safe_print!("{}", …)` on the memory-monitor tick; converted to write into the caller's buffer
- `syscall::mem::dontneed_audit_line()` — same shape, same tick, same fix
- Boot self-test `test_poll_bkl_drop` called `ppoll(NULL, 0, NULL, …)` expecting an early return, but that is precisely how musl implements `pause()`; once the "`nfds == 0` is not nothing-to-do" fix landed, `sys_ppoll` blocked on it forever and the self-test suite never reached SSH — hanging every SMP=4 boot at that test. Stale test, not a kernel defect; now passes a zero `timespec`
- `scripts/lockprobe.py` filtered kernel symbols to `0x40100000..0x40400000`, but `.bss` outgrew 3 MB and `KERNEL_LOCK` moved to ~`0x404ce0b8`, so the probe aborted with a misleading `KERNEL_LOCK not found — wrong ELF?` — silently disabling every automatic BKL-storm capture in `j4_selfhost_campaign.py`

### docs/archive/SERIAL_TRACE_TRAFFIC_AUDIT.md
- Three per-event kernel traces (`[IA-DP] file region:` demand-page, `[pipe]` lifecycle, `[mmap]`/`[mprotect]`) printed unconditionally, saturating the single shared UART under a parallel `-j4` build (~270 KB/s, a 115200-baud line ~20x over-saturated) and serializing every logging core on the console lock — turning an in-VM self-host build from "never completes in over an hour" into a 2m21s green run once gated; `DEMAND_PAGE_LOG_ENABLED`, the flag meant to gate the largest of the three, was dead — defined and documented but with zero readers anywhere in the tree — so fixing it required wiring a live check, not flipping an existing one

### docs/archive/TTY_SHENANIGANS.md
- `isatty(0)` (the `TCGETS` path of `sys_ioctl`) decided tty-ness from the process's I/O *channel* rather than the fd table, so a `cat file | less` pipeline child — fd 0 `dup2`'d to a `PipeRead` but still inheriting the shell's terminal channel — reported itself as a tty, making busybox `less` take its no-FILE-argument tty branch and print a usage banner instead of paging the pipe; fixed by gating on the fd table entry for fd 0/1/2 first (only `Stdin`/`Stdout`/`Stderr` are a tty), keeping the channel check as a second gate for the sshd exec-channel case
- Akuma had no `/dev/tty`, so a pager reading keystrokes from the controlling terminal (never from stdin, which for `git log | less` is the pipe carrying the paged content) fell back to reading stdin instead and hung forever with typed keys draining into the pipe; fixed with a `FileDescriptor::DevTty` variant resolved per-syscall via the caller's channel, plus a static `/dev/tty` device-table node so `stat`/`ls` see it
- Adding `/dev/tty` support deleted the fd-table type gate from the `isatty` fix above, reopening the exact `cat file | less` usage-banner regression; fixed by restoring a single fd-table type match (`Stdin | Stdout | Stderr | DevTty` pass, else `ENOTTY`) that covers both the original tty fds and the new `/dev/tty` fd
- The same regression left `sys_ioctl`'s terminal-ioctl gate as a bare `fd > 2` cutoff, which unconditionally rejected the newly-introduced `/dev/tty` fd (never 0/1/2) for every terminal ioctl — breaking `crossterm`'s raw-mode setup (`tcgetattr`/`tcsetattr` issued directly on an opened `/dev/tty` fd) with a `reader source not set` panic in Helix; fixed by the same fd-table type match above rather than a numeric cutoff
- The `/dev/tty` work also dropped the `FIONREAD` arm for `Stdin`, so `ioctl(FIONREAD)` on stdin or `/dev/tty` always reported zero buffered bytes regardless of actual pending input; restored, and extended to cover `DevTty` for the same reason as the ioctl gate
- Round 4: `box run` handed the box's process the *caller's* `TerminalState` instead of one scoped to the box, so terminal mode changes made inside a box leaked across the box boundary onto the caller's terminal

### docs/archive/CONSOLE_LOG_COST.md
- The `syscall/mod.rs` epilogue's `[EFAULT]` diagnostic cost ~250 µs per call (~2,400 ns/byte of console output, one `write_volatile` VM exit per byte with no buffering) on every EFAULT-returning syscall — 99.94% of the syscall's own cost and userspace-drivable by looping a bad-address call, degrading the whole VM since console writes serialise across cores; fixed by turning it off (`SYSCALL_ERRNO_DIAG_ENABLED = false`), 249,806 ns → 150 ns
- The errno-diag gate had narrowed to `result == EFAULT` only — a workaround for an `EINVAL` flood from `readlinkat` probes during cargo builds — silently making its `ENOSYS`/`EINVAL` arms and the whole `mmap`-`EINVAL` decode its own comment called load-bearing unreachable dead code; fixed by widening the gate to `EFAULT || ENOSYS || EINVAL` so the code handles what it claims to
- `madvise_dontneed_range`'s first pass took `lazy_region_lookup_for_pid` — a process-table walk, IRQ mask and `lazy_regions.lock()` — once **per page** of a `MADV_DONTNEED` range, to consult a map that never changed; fixed by taking the lock once for the whole range (30.1× → 4.8× median vs `getpid`, loaded host)
- A guest `cargo build`'s serial console was unreadable: seven ungated per-call trace families userspace can drive (`execve` argv, `[TERM]`, the four `[signal]`/`[sigreturn]` delivery lines, `[KTG]`, `[pipe] DESTROY`, the execve PATH-probe miss, `[FS] read_file`) were **91.9% of the log** (12.8× reduction A/B on identical work); the `[FS] read_file` arm was its own bug — a `path.contains("git")` substring filter that silently matched every path under a `github.com` checkout — and the `[TERM]`/`[KTG]` rate-limit budgets were not gates, so their gate check moved before the counter fetch; gated behind existing subsystem flags plus one new `SIGNAL_TRACE_ENABLED`

### docs/archive/SYSCALL_TRACE_AUDIT.md
- `akuma-syscalls-time`'s `[clock-diag]` performed two user-memory reads plus a ~130-byte two-line `log::warn!` on every `clock_gettime(clock_id > 0x1000_0000)` call from userspace — the worst single instance found, since it also read user memory before printing; gated behind the `akuma-syscalls-time/debug-info` feature, off by default
- 25 previously-ungated print sites across `src/syscall/` (`aio.rs`, `msgqueue.rs`, `mem.rs`, `fs.rs`, `timerfd.rs`, `pidfd.rs`, `proc.rs`, `net.rs`, `pipe.rs`, `mod.rs`), each reachable in an unprivileged userspace loop, gated behind existing subsystem flags (`SYSCALL_DEBUG_INFO_ENABLED`, `MEM_SYSCALL_TRACE_ENABLED`, `SYSCALL_DEBUG_NET_ENABLED`, `PIPE_TRACE_ENABLED`) with no new knobs added
- `akuma-exec`'s per-thread-recycle trace ran unconditionally on every thread recycle, which a `-j4` build triggers constantly; gated behind `lifecycle_trace_on()`, folded to `cfg!(feature = "debug-info") && config().syscall_debug_info_enabled` so the compile-time half is checked first and the whole call site can fold away (measured −4,460 bytes `.text` / −1,688 bytes `.rodata` on `release`)
- Three `syscall/aio.rs` stubs (`io_submit`/`io_cancel`/`io_getevents`) computed an IRQ-masked `AIO_CONTEXTS.lock().contains_key(&ctx)` probe on every call, outside their debug gate, purely to choose which string to print, even though all three unconditionally return 0; moved inside the gate, so the stubs are now bare `return 0`
- The generic `[SC]` prologue trace formatted `args[0..3]` for every syscall number not on a hand-maintained "noise" list, but the list was never updated when new argument-less `FastPath::Leaf` syscalls (`AKUMA_GET_VERSION`, the uid/gid additions) were added, so it would have printed stale register contents for exactly the calls the entry-vector change stops restoring `x0`–`x5` for; fixed by deriving `debug_io_suppressed` from `takes_no_args(nr) || <noise list>` so the predicate can't drift from the contract again
- `scripts/mem_suite.py`'s no-silent-pass guard treated a dropped ssh round-trip identically to a dead probe and failed the whole suite on a `SILENT (rc=0)` result that reran clean by hand; fixed by retrying once, and only on `SILENT` — a `FAIL` line or bad exit code is never retried


### docs/archive/AKUMA_AMD64_CONSOLE_PROCESSCHANNEL.md
- the console was always cooked: `read_console` ran the canonical line discipline unconditionally, `console_ioctl` took `TCSETS` as a no-op and answered `TCGETS` from compiled-in literals, so a raw-mode request was recorded nowhere
- every amd64 process already had a channel and it was the **wrong** one — the per-thread *exit* channel, whose `ProcessChannel::new()` defaults `is_terminal` to true — so `open("/dev/tty")` succeeded and the read parked forever; the two channels are kept apart by role now
- `poll` on a *bound* console descriptor went to `poll_console_state` and registered no poller, so a parked `poll` woke at the next 10 ms tick instead of on the keystroke

### docs/archive/AMD64_CONSOLE_NONBLOCK_READ.md
- `read_console` had no `O_NONBLOCK` test at all, and `fd::sys_read`'s preamble claims a bound `Stdin` before glue's arm (which does have one) is ever reached — so the `ssh` client's pump parked inside the kernel on its **first** `read(0)` and never serviced its socket: remote echo, prompts and keepalives all stopped, which reads as a dead terminal rather than a blocked read

### docs/archive/AKUMA_AMD64_PTY.md
- the first `/dev/ptmx` boot stalled with the shell at its prompt because `with_pair` handed out every waiter after every operation, including the one that had just registered, so a blocked reader woke itself and spun and a `poll` registration never stuck; `PtyPair::take_wakes` releases waiters only when something observable changed
- `SET_TERMINAL_ATTRIBUTES` (307) ignored its `fd` and always changed the console's `TerminalState`, so the Akuma `ssh` client's raw mode never reached a pty slave (input buffered until Enter, arrows echoed `^[[A`) and a process whose stdin was a slave got `ENOSYS`; it acts on the pair's termios via `pty::set_raw_mode`
- rio's fb platform held a lone ESC until the next byte (which decoded as Alt+key), sent Enter as LF and gave Escape no text, so Esc/Enter/`1` did nothing inside `ssh late.sh`; ESC is flushed as Escape after 400 ms and Enter sends `\r`

### docs/archive/AKUMA_AMD64_RIO_FBDEV_BUILD.md
- the rio fb event loop drained its redraw queue with `while let Some = pop_front()` while rio requests the next redraw from inside the handler, so after the first frame every key and `AboutToWait` was starved; it drains a `mem::take` snapshot
- a `VMIN=0` console read never returned and froze the loop inside the kernel; the tty fd carries `O_NONBLOCK` and poll runs in 33 ms slices
- an `ESC [` split across reads decoded as Alt+`[`; the decoder waits for the CSI/SS3 final byte
- rio-vt panicked on the clipboard without X11; a nop clipboard is used under musl
- rio's pty had no shell because the box has no `/etc/passwd` or `$SHELL`; `shell = { program = "/bin/sh" }` in the config
- with no `/dev/ptmx` rio's `forkpty`/`openpty` failed and rioterm silently substituted a dead context that rendered and took keys with no shell behind it; a musl-only pipe-pty fallback (own session, AF_UNIX socketpair, relay thread playing a cooked line discipline) covers it until the kernel got real ptys
- the fb platform sent `KeyboardInput` before `ModifiersChanged`, so every key carried the previous key's modifiers and Ctrl+D sent nothing; it sends `ModifiersChanged` first
- emoji rendered as tofu because with fontconfig gated out `cascade_discover` returns `None` on musl and the box had no emoji font; `font-noto-emoji` is staged and `[fonts] symbol-map` routes the emoji blocks to it (not yet looked at on the panel)

### docs/archive/AKUMA_AMD64_WGPU_KERNEL_WORK.md
- the USB keyboard driver (`akuma_usb::hid`) and the PS/2 driver dropped Alt, so Alt+D arrived as `d`; Alt+key now emits `ESC` first (meta sends escape)
- an exited, unreaped process reported `State: R (running)` in `/proc` on amd64 because the exit epilogue never set `ProcessState::Zombie`, which made an unreaped zombie look like a shell hung in its own exit
- the console read ignored `VMIN=0`/`VTIME` and blocked forever; it returns 0 at once or after `VTIME` tenths
- glue's `TCGETS`/`TCSETS` wrote `c_cc` one byte early (at `c_line`); they match Linux and amd64's own arm

### docs/archive/AKUMA_TEAHOUSE_CONSOLE_EXPERIMENT.md
- with `init=/bin/herd` the console gave no output and no echo at all, because herd's services were spawned on pipe channels and herd never reads fd 0; `SPAWN_FLAG_CONSOLE` gives a `console = true` service the console channel and shared `TerminalState`
- `kbd.rs` and the USB keymap sent Backspace as `0x08` where the line discipline's VERASE is `0x7f`
- `stty size` said 24 80 (the default `TerminalState`, not the grid) and `TIOCSWINSZ` on the console was dropped; `run_init` copies the framebuffer grid in and the size is kept
- `ssh late.sh` drew every `│ ─ ●` as three boxes (UTF-8 drawn byte by byte), popups overwrote leftovers (no erase/insert/repeat) and everything was monochrome; `akuma-fbcon` decodes UTF-8, tracks per-cell colour and implements the editing and scroll-region sequences
- `no-tests` did not build for amd64 because a commit had inserted `suite_emit` between `self_tests` and its `#[cfg(not(feature = "no-tests"))]`
- the boot splash cat never changed colour because its daemon is starved during the synchronous xHCI and DHCP waits; `splash::pulse()` runs from those loops on a TSC clock and the frame interval went 50 to 150 ms

### docs/archive/TTY_CTRL_C_JOB_CONTROL.md
- `^C` could not interrupt a job-control shell's foreground job (`sleep 100` from `sh -i`, over ssh, on both kernels) because `kill_process_group` always spared the group leader, which there is the job itself; `TerminalState` records the session shell's group and spares the leader only while the foreground group is that one

### docs/archive/FBCON_DOUBLE_BUFFER.md
- The amd64 framebuffer console drew straight into scanout and ignored `CSI ? 2026` synchronized output, so Claude Code's TUI flickered (and a dim step flashed the whole screen); a RAM back buffer is now presented per flush and `?2026` frames are honored

### docs/archive/CLOSED_STDIN_NEVER_POLLED_READABLE.md
- A closed, empty stdin polled as not readable, though `read` returns 0, so a shell on the `server` image waited forever
- `close_stdin` set the flag without waking pollers

### docs/archive/AMD64_FB_BACK_BUFFER_DEADLOCK.md
- `fb_enable_double_buffer` allocated the 34 MB back buffer under `CONSOLE.lock()`, and the allocator's first `[HEAP]` print took the same lock: the trashcan's 4K boot deadlocked; it allocates outside the lock

### docs/archive/AKUMA_MULTIARCH_ATTEMPT_0.md
- amd64 `setpgid` outside a pty session was a no-op, so `^C` on the serial console reached an empty foreground group; the shared spawn gives each child a group and amd64 uses glue's `setpgid`/`getpgid`

## Containers (88 fixes, 18 docs)

### docs/archive/CLOSED_CONTAINER_ZOMBIES.md
- Closing the descriptor of a child's output also dropped the record of whose child it is, so a container that outlived its `box` could never be reaped; the record stays until a `wait*`.

### docs/archive/BOX_OUTPUT_LOST_OVER_SSH.md
- foreground `box run`/`open`/`use -i` handed the program the caller's kernel channel through `reattach`, which over ssh is sshd's (its sessions are `fork` + pipes or a pty), so all output went to herd's `sshd.log`; the program now inherits descriptors 0-2 (`SPAWN_STDIO_INHERIT`)
- `box grab` lost output the same way; a helper process that owns a channel is reattached and `box` copies to its own descriptors
- an `O_APPEND` write went by path even when the descriptor came from another mount namespace, so `box run … >> file` created and filled a file inside the container; it goes by inode there (`Filesystem::append_by_inode`)
- `poll` on a channel terminal ignored a line the discipline had completed and only partly handed out, so ash's `read` in a grabbed container answered one line late
- `reattach` counted a zombie as the current holder, so every later `box grab` was refused as already attached
- `paws` ran `sh`/`dash` through `spawn` + `reattach` and lost their output; it uses `spawn_inherit`

### docs/archive/BOX_DOCKER_COMPAT.md
- `bootstrap/bin/tar` was never deployed by `userspace/build.sh`, so `/bin/tar` was a busybox applet whose hardlinks go through `link()` — which `sys_linkat` implements as a full file copy that also loses the mode — turning a 1.9 MB busybox layer into 467.7 MB of `0644` copies that a shell's `PATH` search then refused with "Permission denied"; fixed by linking in `akuma_tar`, which applies the archived mode bits (layer store 467.7 MB → 4.1 MB)
- `spawn.rs` registered a spawned process's per-tid exit channel by re-reading `p.channel`, which a concurrent `reattach` had already retargeted at the caller — so a container adopted the *shell's* channel as its identity and its `sys_exit` closed the SSH session; the spawn now registers the channel it created
- a boxed process could mount into its own namespace (and unmount anything but `/`), i.e. mount *over* any path including its own `/proc`; `sys_mount` and `sys_umount2` are now box-0-only, so a namespace is composed entirely from outside before the box runs
- a box's root could be redirected under live processes holding paths resolved against the old one; `replace_pristine_root` now refuses unless `/` is still the birth jail, and re-rooting a box that already has processes is `EPERM`
- tar extraction accepted entries whose paths escaped the target directory (absolute or containing `..`) and had no ceiling on gzip output; escaping entries are now refused and counted (`box pull` fails the layer), and the gzip path caps decompressed output at 512 MB
- an OCI image ships an empty `/proc` and expects something mounted there, so `ps` failed and even `ls /` complained; `box run` now mounts a procfs into the box's namespace from box 0 before the container starts

### docs/archive/TRIM_FAT_DEAD_CODE.md
- `process::kill_box` killed only processes with a matching `box_id` and unregistered that one box, leaving nested child boxes' `BoxInfo` registry entries orphaned and pointing at a dead parent; now snapshots the registry and cascade-kills descendant boxes leaf-to-root via `box_access::cascade_kill_order` before unregistering

### docs/archive/BOX_CONTAINERS.md
- Arguments were not passed to containerized processes

### docs/archive/BOX_ISOLATION_SECURITY_FIXES.md
- `sys_register_box` accepted any box id, name and `root_dir` from any caller — a boxed process could mint a box rooted at `/` (which gets no `SubdirFs`, so its empty namespace falls back to the global mount table) or overwrite box 0's registry entry; now gated on the new `can_register_box`
- `parent_box_id` was hardcoded `None` at registration, so no box ever recorded a parent and every ancestry rule in `box_mod::access`/`hierarchy` was permanently blind; a new box is now recorded as a child of the caller's box, and re-registration preserves the existing parent
- `validate_nested_root` used a bare `starts_with`, accepting a sibling subtree (`/containers/box10` as a "child" of `/containers/box1`) as well as unresolved `..` and relative paths; now matches on a path-component boundary and rejects both
- `sys_spawn_ext` passed `box_id` through unchecked, so a boxed process could spawn a child directly into a sibling's (or any) box — inheriting that box's `box_id`, mount namespace and network routing; now gated on `can_access_box`
- `sys_kill_box` ran no permission check at all: any process could kill every process in any other box; now gated on `can_kill_box`
- `sys_kill_box` removed the victim box's namespace **before** attempting the kill, so a call that then failed (e.g. box 0, which `kill_box` refuses) still stranded a live box without its mounts; the namespace is now dropped only after the kill succeeds
- `sys_set_box_stack` let any process mark any box as rump, routing that box's AF_INET syscalls at a `rump_server` the caller controls; now gated on `can_access_box`
- `sys_umount2` let a boxed process unmount `/` — its own `SubdirFs` jail root — leaving an empty namespace that falls back to the global mount table, i.e. the whole host filesystem, read and write; now refused
- `SubdirFs` concatenated `prefix + path` with no `..` sanitization, contrary to the safety requirement in `BOX_CONTAINERS.md`; `.`/`..` are now resolved and clamped at the virtual root (canonical paths still take the allocation-free stack-buffer path)
- `sys_mount` / `sys_umount2` / `sys_mount_in_ns` did not canonicalize their target, though `MountNamespace` compares mount points literally — an un-normalized target registered a mount point no lookup could match and side-stepped the duplicate check protecting the box root

### docs/archive/BOX_RUN_OVERLAYFS.md
- `box pull` had always extracted layers with busybox tar (`bootstrap/bin/tar` was never deployed by `userspace/build.sh`), and busybox tar creates hard links via `link()`, which `sys_linkat` implements as a full `read_file`+`write_file` copy that also drops the mode bits — so the busybox image's 410 hardlinks to one binary became 410 real `0644` copies (467.7 MB extracted from a 1.9 MB layer), and every copied binary then failed a `PATH` search's `access(X_OK)` check with `EACCES`; fixed by shipping Akuma's own `tar` and applying the archived mode bits on extraction (layer store dropped to 4.1 MB)

### docs/archive/REATTACH_STALE_CHANNEL_HANG.md
- `sys_read`'s stdin loop and `sys_poll_input_event`'s blocking branch each fetched the process's `Arc<ProcessChannel>` once before entering their blocking wait and kept reusing it across every park/wake cycle; `sys_reattach` repoints `Process::channel` to a new `Arc`, so a process already parked in a blocking read at grab time woke correctly but kept checking the old, abandoned channel forever — typed input into a `box grab`bed session never reached the target even though the syscall reported success; fixed by re-resolving `current_channel()` on every loop iteration instead of caching it once
- nothing stopped a second `box grab` on the same pid from silently stealing the channel out from under a still-active first grab, and the first grabber had no way to notice; added `Process::grabbed_by` and a `force`/`-d` flag on `sys_reattach` (mirroring `screen -r`/`-d`) so an unheld target still succeeds, an already-held target fails with a new `EBUSY` errno, and `-d` detaches the previous holder first
- `box grab`'s `waitpid` loop could never tell that its target had exited, because `reattach` does not reparent the grabbed pid — `wait4`/`waitpid` on a non-child pid returns the same "nothing to report" as "still running"; fixed by falling back to a `kill(pid, 0)` liveness probe when `waitpid` reports nothing
- reattaching to a full-screen app left it looking frozen or misdrawn because nothing told it its terminal had effectively changed; `sys_reattach` now copies the caller's `term_width`/`term_height` onto the target's `TerminalState` and sends `SIGWINCH` on every successful reattach, matching `screen`/`tmux`'s attach behavior
- `-d`-detaching a previous holder was a raw crate-internal force-stop (`kill_process_with_signal` manipulating process state directly, no disposition-aware signal path, no terminal cleanup) instead of a real kill, so the displaced client's terminal was left in whatever raw/alt-screen state the grabbed app had put it in; fixed by moving the detach to the syscall boundary, writing a terminal-reset escape sequence into the previous holder's channel while the connection is still up, then delivering a real `SIGTERM` through `sys_kill` so the previous holder runs its normal `exit_group` teardown

### docs/archive/BOX0_ONLY_AUDIT.md
- kernel log reads, clears and the unread-size query were open to any boxed process on amd64; they require host root
- `sethostname`/`setdomainname` and binding a shared-smoltcp privileged port were allowed from a box; both require host root on both architectures
- AF_UNIX abstract names were one global namespace, so a box could connect to or squat another's; they are scoped to the box that created the socket
- AF_UNIX pathname sockets were resolved against the global tree; they resolve through the caller's VFS view and are keyed by mount id and pinned inode
- process-targeted limit, priority and scheduling calls reached processes outside the caller's box; they apply box visibility
- `/proc/mounts` listed the global mount table inside a namespace that has its own root; it skips the table then
- a private mount namespace shares the smoltcp stack, so its sockets could reach host loopback services; sockets created there cannot initiate IPv4 loopback traffic, and inherited sockets keep their creating box's policy, unconnected ones included
- a uid-0 process that dropped its capabilities kept uid 0's DAC overrides (and the check was skipped when global DAC enforcement was off); it loses the overrides, keeps ordinary owner access, and the check applies across fork and exec

---

### docs/archive/AKUMA_AMD64_BOX_SPAWN_EXT.md
- `run_registered_process` — the first ring-3 entry of every `spawn_ext`-created process — called `enter_user_mode_checked` **directly** instead of the registered `ExecRuntime::enter_user` hook, and that function is AArch64's raw `eret` with a `panic!` stub for every other target, so the first real `spawn_ext` on amd64 hit "enter_user_mode_checked on a host build" verbatim
- `spawn_ext`'s spawn primitive is one-phase (the closure *is* the child, already running), so there is no parent-side window in which `bind_child_task` could seed `UserCtx::proc_slot` the way fork's two-phase primitive allows — `enter_ring3` then refused with `[proc] ring-3 entry with no slot` and hung; the child binds itself as its own first action now
- the fix for that called `bind_child_task` from inside `with_process`'s callback, i.e. a lock-taking hook underneath `PROCESS_TABLE`'s exclusive lock, where fork's own call is safe only because its child is not yet registered at all; the plain field write stays inside the short hold and the hook moved out, reached through `lookup_process_shared`
- `bind_child_task`'s `ChildKind::Process` arm seeded only `proc_slot`, leaving `UserCtx::thread_slot` whatever the previous occupant of that task slot had left — harmless for every two-phase caller and not for this one, where `enter_ring3` read a stale slot and branched into the **thread-exit teardown path** for a process that had not run an instruction (guest gone, triple fault); it seeds both explicitly now, stating that a process is never a thread
- `userspace/box` compiled AArch64's syscall numbers unconditionally, so on amd64 `box run` reported `overlay mount failed: errno 22` from a number that means something else entirely on this architecture
- `box`'s OCI platform selector was a hardcoded `["arm64", "aarch64"]`, so **every `box pull` on amd64 had been silently fetching the ARM64 layer of every image** — caught by two pulls of the same image producing different config digests, which a content-addressed digest cannot do; split per `target_arch`, with `["amd64", "x86_64"]` because registries use Docker Hub's platform string
- `ExecRuntime::resolve_file_id`/`read_at_by_inode` were still `not_wired!` panics justified by "no mount table to give an id from", which stopped being true when C1 step 4a gave this target the same global mount table — nothing had exercised the panic until `box run` loaded a >1 MiB binary through the demand-paged loader; both forward to the unmodified `akuma-vfs-glue` functions now, and `box run` fails gracefully where it used to panic the kernel (the fault path's own `lazy_regions` gap behind it is recorded as a separate, open porting task)

### docs/archive/AKUMA_AMD64_SC_CONTAINERS_MOUNT.md
- `mount(2)`/`umount2(2)` answered `ENOSYS` on amd64 although `akuma-syscalls-glue`'s `container.rs` implements both: the family needed `syscall_table!` rows, dispatch arms, and the `akuma-vfs-glue/sc-containers` feature forward that amd64's own manifest had never defined (the root manifest does it for the AArch64 binary), without which the crate does not compile as a whole

### docs/archive/AKUMA_AMD64_BOXES_AUDIT.md
- amd64's `get_box_namespace` hook answered `None` and `set`/`clear_spawn_namespace` were no-ops, so `spawn_ext(box_id != 0)` gave the child the caller's namespace and resolved its entry against the host mounts (no jail at all); wired to `akuma_vfs_glue`'s registry, with `resolve_symlinks` no longer the identity
- `spawn_ext` loading a binary over `HEAP_SLURP_MAX` took the deferred path, which needs lazy-region faults that amd64's `#PF` handler does not serve, and reset the machine; `set_eager_path_loads()` plus `load_elf_with_stack_eager_from_path` use the windowed eager load `execve` already uses
- `Process` carried an inline 8 KiB `ProcessSyscallStats` that `spawn_ext` held by value three or four times, overflowing amd64's 32 KiB kernel stack (`[STACK CANARY]` then a `talc` free fault — the "second `spawn_ext` crashes"); the tables are one boxed slice
- the x86 arm of `spawn_user_thread_fn_internal` never ran `prepare_task_slot`, so `TSS.rsp0` was 0 and any ring-3 trap in a `spawn_ext` child triple-faulted (previously blamed on the lazy-region fault); it now goes through `spawn_user_closure_initializing`, the path fork takes
- amd64's private `waitpid` matched on `parent_pid` while `spawn_ext` children carry a `spawner_pid`, so `box use -i` and `box run` polled forever; `is_child_of`
- `reattach` repointed only the target's `channel` field, so a short command's output written to its birth channel and a grabbed shell's earlier children were lost; `ProcessChannel::forward_to` forwards the old channel and moves what it buffered, clearing A→B→A cycles
- a killed `box grab` left the container writing a tick a second into a channel nobody read, and amd64's one-process cooperative sshd drained it forever so no later connection was accepted; writes to an `exited` channel are discarded
- `box close`/`--rm` killed nothing because `kill_box` marked threads TERMINATED from another core, which this kernel cannot honour; `set_box_member_killer` registers `kill(2)`'s own path (pend `SIGKILL`) and must not wait, since the first version stalled sshd for most of a minute
- `box grab` with no pid took the lowest-slot process (a transient `sleep`) and `box show`/`grab` scanned 64 of 512 thread slots; it prefers the box's recorded primary and scans all slots
- `box run --name X` under a live `X` re-registered, failed at the overlay and then `kill_box`ed the first container's id, and a closed name could never be reused because its zombie counted as live to the re-root guard; `run` refuses a live name and the guard ignores zombies
- `libakuma::print_hex` printed a leading NUL (`ID=\0d07`)
- `spawn_ext` surfaced an ELF load failure (a dynamically linked busybox in a jail with no interpreter) as a bare `ENOMEM` with no reason anywhere, which cost a day of misdiagnosis on the metal; it logs `[syscall] spawn_ext: box=N path: reason`, and `box grab` says what it saw when it finds nothing

### docs/archive/BOX_BUILD.md
- overlay refused every directory rename with `NotSupported` -> `EIO`, upper-only directories included, so `mv dir newname` failed in every container; a directory any lower layer has is `EXDEV` (so `mv` falls back to copy-and-delete) and upper-only directories rename in place
- overlay `rmdir` of a directory whose upper copy held only whiteouts was `ENOTEMPTY`, so `rm -rf` of any image directory failed (`can't remove '/etc/apk/keys'`); a merged-empty view clears the whiteouts and removes it
- ext2 `rename` of a directory to another parent left `..` pointing at the old parent and both parents' link counts stale; it repoints `..` and moves the link between the counts
- ext2 `rename` onto a non-empty directory "succeeded" by dropping the destination's entry, orphaning everything under it (leaked inodes and blocks); `ENOTEMPTY`/`ENOTDIR`/`EISDIR`/`EINVAL` as on Linux, and an empty destination directory is replaced through the shared `rmdir` teardown
- `SubdirFs`, the upper layer of every container, did not forward `truncate`, `fallocate`, `set_times`, `append` or `create_socket_node` (trait default `NotSupported` -> `EIO`), so `ftruncate(2)` failed in every `box run` container and `apk add curl` died with "Failed to create usr/bin/curl: I/O error"; forwarded, and the confinement test's recorder now records them
- `images::path_exists` followed symlinks, so an Alpine `CMD ["cat"]` (`/bin/cat -> /bin/busybox`, absolute target) was "not found" from the host and `box run` failed to spawn; it uses `lstat`
- the container's `resolv.conf` was a verbatim copy of the host's, which on a systemd host names `127.0.0.53`, a resolver that does not exist inside the container (`apk add` "temporary error"); loopback nameservers are dropped as Docker does and `8.8.8.8`/`1.1.1.1` used when none remain
- the containerd image name in `box save` was not `docker.io/library/...`, so `docker load` loaded an image that could not be addressed by name
- `fsx::now_secs` called a private syscall amd64 lacks, so `created` was year 586524 and Docker refused to parse the image
- a `box run` child's uid read as 4294967292 in about five spawns in six on amd64: `reattach` sends `SIGWINCH`, `pend_signal_to_group` raised the per-thread interrupt bit for every signal and glue's prologue turned it into `EINTR` on the child's first syscall (`getuid`), which busybox's `check_suid` took for the real uid; `process::signal::signal_can_act` no longer raises the bit for an ignored signal with default-ignore action and no handler
- `paths::sanitize_name` dropped any registry host containing a `.`, so every tag for a registry shared the store directory of the image it was made from and `box rmi` of the registry-qualified tag deleted `app:1`; only Docker Hub's spellings collapse now

### docs/archive/AMD64_BOX_SPAWN_EXT_REGRESSION.md
- every amd64 `box run` answered `failed to spawn /bin/busybox` (12 box-suite checks): gating glue's `execve`/`SPAWN`/`SPAWN_EXT` behind a new `exec` feature turned it on only for AArch64, on the premise that both x86 kernels load with their own loaders, but amd64's box spawns still go through glue's; `crates/akuma-kernel-amd64/Cargo.toml` enables `exec`

### docs/archive/MSGQUEUE_BOX_TEARDOWN.md
- `cleanup_box_queues` had no caller, so SysV message queues outlived their box and a same-named restart inherited them; `sys_kill_box` calls it

### userspace/box/docs/ISSUES_2026_11_16.md
- tar created each entry at `<root>/<entry path>` with ordinary path resolution, so an earlier entry that made a parent a symlink redirected later ones: a layer holding `etc -> /etc` and then `etc/passwd` replaced the host's `/etc/passwd` as root during `box pull`; `format::resolve_in_root` resolves every parent inside the root with chroot semantics (`..` stops at the root, an absolute link is re-rooted, more than 40 hops is refused), a symlink at the final component is replaced rather than followed, and hardlink targets resolve the same way (B1; reproduced on a QEMU guest, the fixed tar lands the file under the extraction root and leaves the host's `/tmp/outside` empty)
- manifest layer and config digests were joined into store paths unchecked, so a digest of `../../..` made the "already present" check succeed and stacked a host directory under the container root; `manifest::check_digests` requires canonical `sha256:<64 lowercase hex>` straight after `fetch_manifest` (B2; a pure function with host tests, a full `box pull` was not run)
- the container name is a directory under `/var/lib/box/containers` and `--rm` runs `remove_tree` on it, so `--name ../../..` removed a host directory tree; `paths::valid_container_name` enforces Docker's rule (`[a-zA-Z0-9][a-zA-Z0-9_.-]*`, at most 128 bytes) in `box run` and `box commit` (B3)
- `sanitize_name` kept `.` and `..`, so `box rmi ..` removed the image store's parent, all of `/var/lib/box`; a leading `.` becomes `_` and an empty name becomes `_` (B4)
- a failed `open` or `write` during extraction was printed and ignored, so `tar` exited 0 and `box pull` cached the half-written layer as content-addressed and complete (a full disk was enough); failures are counted in `Stats::failed`, `tar` exits 1, `box pull` fails the layer and clears its staging directory, and short writes are retried (B5; verified live)
- after one failed write in the streaming path tar `break`s out of the copy loop before counting the bytes it had read, skips the wrong amount of padding and fails the next header's checksum, so the rest of the archive was silently dropped; an archive of `plain.txt`, `plain.txt/x` and `good.txt` left only `plain.txt` with exit 0, and the new tar extracts both files, reports `failed 1` and exits 1 (B6; verified live)
- layer downloads used a fixed `/tmp/oci-layer-<i>.tar.gz` and staging directories were reused, so two pulls collided and a failed pull left debris for the next; temp names carry the pid and are unlinked on error and staging is cleared before extraction and after a failure (B7)
- `fetch_config` read at most 64 KiB, so a larger image config failed to parse; it reads to EOF (B8)
- `/proc/boxes` was read with a single 2 KiB `read`, so a long list was cut short; it is read to EOF (B9)
- `box grab` built the pid from the digits only, so `12a3` meant pid 123 (another process) and a string with no digits fell back to the box's main process; anything but a positive decimal number is an error (B10)
- `box cp` followed symlinks, lost modes, held whole files in memory and exited 0 on failure; it uses `lstat`, recreates symlinks, keeps modes, streams through `fsx::copy_file`, counts failures and exits 1 on any (B11)
- the deprecated `waitpid` folded a signal death into status 0, so `box run img cmd && next` carried on after a crash; `box run`, `open`, `use` and `grab` use `waitpid_status` with the shell convention (128 plus the signal) (B12)

### docs/archive/BWRAP_ON_BOXES.md
- `mkdir` of an existing directory on a read-only mount answered `EROFS` because `create_dir` tested the mount's read-only flag before whether the name existed, which broke `bwrap --dev /dev` over `--ro-bind / /` (Linux answers `EEXIST`); the name is looked up first
- `ProcFilesystem::write_file`/`write_at` matched the path before canonicalising `self/`, so a write to `/proc/self/setgroups` (or `oom_score_adj`) was `ENOENT` while the read of the same path worked; both write paths canonicalise as `read_at` did

### docs/archive/BWRAP_013_OPENAT2.md
- `openat2` did not exist, so bubblewrap 0.13 (built with no fallback) opened no bind source (`ENOSYS`); it now resolves `RESOLVE_BENEATH`/`IN_ROOT`/`NO_SYMLINKS`/`NO_MAGICLINKS` with a scoped component walk (`akuma_vfs::resolve_scoped`).
- `mount_setattr` did not exist, so bubblewrap 0.13's read-only binds failed; it now applies `MOUNT_ATTR_RDONLY` to one mount or, with `AT_RECURSIVE`, the tree below it, in the caller's namespace.

## Files scanned with zero counted fixes (reference docs, open issues, reverted attempts, or pure duplicates of a fix counted elsewhere)

Also scanned 2026-12-25 (merging `llama-perf-sched`: the microphone, AVX-512 state, select with no fds, the core-aware scheduler, per-core CPPC, powersaved policies, the idle-tick BKL convoy, the model-load fault paths, procfs threads, signal restart, zero-length I/O, MT7925 HT20 and Block Ack). Counted above: EXT2_SYNC_WRITE_COST (VFS & Filesystem, 1), MT7925_ADDBA_DROPPED_AS_CIPHER_MISMATCH (Boot & Drivers, 2); already counted on the branch: AMD64_AVX512_STATE, SELECT_NFDS0_NO_SLEEP, KILL_GROUP_SIGNAL_ONE_THREAD, CPPC_PER_CORE_REQUEST, IDLE_TICK_BKL_CONVOY, SIGNAL_RESTART_AND_ENTRY_EINTR, ZERO_LENGTH_IO_EFAULT, PROC_THREADS_LISTED_AS_PROCESSES. No counted fix: AKUMA_MICROPHONE (a feature; its bugs never shipped), AKUMA_SCHED_CORE_AWARE (a placement policy), LLAMA_SLOWDOWN_THEORIES and WIFI_THROUGHPUT_THEORIES (read-only theories). The model-load fault paths (`787237f3`) and MT7925 HT20 (`74504723`) are performance and capability, not fixes; `49381f7c` brought three stack frames back under budget.

Also scanned 2026-12-24 (merging `yoga7-vm-boxes`: Linux, NetBSD, FreeBSD and OpenBSD as herd VM boxes, QEMU's `-accel kvm` on `/dev/kvm`, the amd64 wake targeting, the slirp socket bugs). Counted above: YOGA7_VM_BOXES (Memory & Virtual Memory, 6), SCHED_WAKE_TARGETING (Scheduler, 2), MSG_ERRQUEUE_ATE_DATAGRAMS (Networking, 3), QEMU_KVM_ACCEL (Misc / Cross-cutting, 2: the idle-vCPU kick and the late-acknowledge lost MSI). QEMU_KVM_ACCEL's other content is capability (split irqchip, runtime memslots, vCPU state, the I/O APIC EOI exit, `GET_TSC_KHZ`); its atomic `SET_GSI_ROUTING` was written that way from the start, not fixed. Its § 6 open items (the guest LAPIC timer served at the host tick, `kvm0`'s run loop acknowledging after the exit, EXITINTINFO not re-injected) are open. No counted fix: QEMU_ON_AKUMA's new section (a run log; the `/var/tmp` note is a workaround). Commits `49836ef9`, `0f3a4303` and `f4086ca9` are counted through YOGA7_VM_BOXES; `7f37efb4` and `8483baab` are features.

Also scanned 2026-12-23 (merging `deploy-to-aws` and `yoga7-stutter-dcfclk`: the EC2 AMIs, ENA, Denver and Taoxichuan on two vCPUs, the yoga7 display clock). Counted above: AWS_ENA_EC2_ISSUES (Networking, 4), AKUMA_KERNEL_AMIS (Boot & Drivers, 8), YOGA7_STUTTER_DCFCLK_FLICKER (Boot & Drivers, 2). No counted fix: OPENCODE_ISSUES (a diagnosis of the missing io_uring family; its workarounds are on-box, not code), QEMU_ON_AKUMA (a run log; the `TMPDIR` change is a workaround), AWS_ENA_DRIVER (a status update), and YOGA7_STUTTER_BLACKOUT and POWER_EXPERIMENT_YOGA7 (measurements added). Uncounted, commit message only: `ee18889d` (ENA `write_submission` call sites fixed after a by-ref change, in code no kernel linked yet).

Also scanned 2026-12-20 (closing `post-hanukkah-cleanup`: Bluetooth, named pipes, the yoga7 power experiment and its fabric clock, the display stutter blackout). Counted above: AKUMA_NAMED_PIPES (Syscall / ABI, 1), PCI_CONFIG_WORD_WRITE and YOGA7_SLOW_REBOOT_USB_FLUSH (Boot & Drivers, 1 each), YOGA7_STUTTER_BLACKOUT (Boot & Drivers, 1), WIFI_QUEUE_SIZES (Networking, 1), POWER_EXPERIMENT_YOGA7 (Userspace Apps, 1: powersaved's burst-held fabric ceiling). No counted fix: AKUMA_BLUETOOTH is a feature (its open items are open), PCIE_IDLE_RESEARCH is research, POWER_EXPERIMENT_SOL_BRIEF is an agent brief, and POWER_EXPERIMENT_YOGA7's other findings are measurements (`idlemwait` stays broken, the 14:11 reset is unexplained). Uncounted, commit message only: the ssh client's idle pump woke ~870 times a second (`42fc7e1c`, described in `389bd0cd`) and klogd rewrote and synced its ring copy every 2 s whether or not anything was logged, so the NVMe drive never idled (`4ea51eeb`).

Also scanned 2026-12-12 (`smoltcp-0.14`, merged to `main`). No counted fix: SMOLTCP_0_14_UPGRADE is a dependency upgrade (smoltcp 0.12.0 to 0.14.0); the TCP and DHCP fixes it brings are upstream's, and the faster transmit it measured on yoga7 is a consequence of them, not an Akuma fix.

Also scanned 2026-12-11 (`oss-cleanroom`, merged to `main`). No counted fix: ACCEPTANCE_PLAYBOOKS and ACCEPTANCE_01..13 are the retired `acceptance/` playbooks, moved; APK_TOOLS_CRATE_BUILD_NOTES, APK_TOOLS_CRATE_REMOVAL, TCC_PORT_REMOVAL, LLAMA_CPP_PORT, LLAMA_CPP_AMD64_BUILD and LLAMA_CPP_PORT_REMOVAL record ports and their removal (the llama.cpp removal found AVX-512 advertised but not enabled, FUTURE_WORK Y7, open); AKUMA_MEDIA_ECOSYSTEM is a narrative over fixes counted in their own docs; SOUND_SOURCE_PROVENANCE is a provenance record; UNNECESSARY_LOCKS_AUDIT is a read-only audit of candidates; YOGA_CHROMIUM_HANG_HYPOTHESES is the analysis whose hypothesis 1 is counted under SOUND_DSP_LOCK_HELD_ACROSS_YIELD. The branch's other archive edits are path updates from moving `acceptance/`, `probes/` and `devtools/`.

Also scanned 2026-12-04 (`minor-adjustments`, yoga7). No counted fix: YOGA7_HX_ALLOC_FAILURES is **open** by its own header (hx aborts on small allocations; the kernel gained a bounded log of memory-syscall refusals to find the cause, which is a diagnostic, not a fix).

Also scanned 2026-12-05 (`minor-adjustments`, yoga7). No counted fix: AKUMA_YOGA7_MORE_IMPROVEMENTS §1 adds a second EC layout (`akuma_power::ecmm`, the Yoga Slim 7's header-indexed mirror page) as new capability, the way AKUMA_ACPI_POWER added the first; §2 is a confirmation, §3 is open.

Also scanned 2026-11-13 (closing `akuma-multiarch-attempt-0`: one kernel package for both architectures, the shared mm/fd/exec/signal paths, the hooked scheduler, safe guest entry and the amd64 `unsafe` cleanup; 165 archive docs added or edited). AKUMA_MULTIARCH_ATTEMPT_0 is the branch's running log; its inline fixes are counted under ten categories and every fix with its own archive doc is counted there instead. No counted fix: AKUMA_ONE_MUNMAP and AKUMA_ONE_VA_PLACER (convergence steps whose divergences are placement policy, pinned); AMD64_RING0_PREEMPTION and HOOKED_EL1_PREEMPTION's preemption itself (capabilities; the latter's TTBR0 publication is counted); FPCACHE_UNDERSIZED_AT_LOW_RAM (open by its own header); SGI_SCHEDULER_RESIDUE (dead-code removal, behaviours measured and accepted); AMD64_KERNEL_UNSAFE_AUDIT (`unsafe` reduction; the `deliver_pending` `&mut UserCtx` alias it removed was not UB in practice, and the `sysretq` canonical-`rip` refusal is hardening); the archived proposals B12_AARCH64_SLOT_TABLE, B15_TOKIO_KERNEL_KIT, B21_TOKIO_KERNEL_AARCH64, INSTALL_SCRIPT, INSTALL_SCRIPT_QWEN_EXPERIMENT, LIBAKUMA_LINUX_COMPAT and LINUX_COMPAT_PUSH. Not counted, open by the log's own text: an amd64 `ssh host cmd` session prints nothing on stderr, and `altstackexec`'s two AArch64 rungs. The three test-harness bugs behind the amd64 RAM-floor measurement (`a4f3051e`) and W5a's thread-probe flake are test fixes, uncounted.

Also scanned 2026-11-10 (the Claude Code on Akuma work, `claude-fixes`). Counted above: CHILD_OF_EXITED_THREAD_UNREAPABLE, BUN_GC_FUTEX_HANG_2026_11_10, MKDIR_UNDER_REGULAR_FILE, PROC_SELF_FD_PATH_PREFIX (split under VFS and Syscall) and FBCON_DOUBLE_BUFFER. No counted fix: CLAUDE_COMPATIBILITY_ISSUES is the litter-side report whose items are counted under MKDIR_UNDER_REGULAR_FILE and PROC_SELF_FD_PATH_PREFIX; AMD64_CLAUDE_LOGIN_INPUT_STUCK now points at its root cause, counted under CHILD_OF_EXITED_THREAD_UNREAPABLE; AKUMA_ARCH_CONVERGENCE_RESEARCH is research; TAOXICHUAN_JVM_ATTEMPT_2026_11_09 is an experiment whose third blocker is undiagnosed and landed nothing. Fix commit with no doc to cite, not counted: `1e2fbdf0` (the duplicate `shootdown_entry` that broke the amd64 link).

Also scanned 2026-10-20 (the amd64 metal, signal-return and `/proc` work, 16 archive docs added or edited). Counted above: AARCH64_SMP_HOOKS_RACE, AMD64_TLB_STUCK_MMAP_REGIONS, AMD64_FORK_VS_THREADS_SEGV, AKUMA_STALE_TID_ZOMBIE_SLOT, AMD64_PHYSMAP_SELFTEST_LAST_PDE, AMD64_UNSAFE_REDUCTION_TRAP_MSR, AMD64_MAC_BUILT_KERNEL_METAL_HANG (its one fix is the `cycle.py` truncated install; the hang itself is unexplained and not counted), AKUMA_PROC_TREE_UNIFICATION, AMD64_METAL_CONTROL_RUN (its one `MRS rt == 31` fix; the run record itself is not a fix), and POST_AMD64_CODE_AUDIT (its one fix, the shared `akuma-dns` client). AMD64_UNSAFE_REDUCTION_TRAP_MSR's `ls /root` investigation and its round-3 frame-ownership fixes carry six more bullets, split under VFS and Memory. Three fixes had been recorded only in `docs/reference/` docs (poll.md, power.md, tty.md); reference docs hold current state, not history, so their incident records were moved to EPOLL_ONESHOT_AND_NESTED_SPIN, WATCHDOG_FEED_BUCKET and TTY_CTRL_C_JOB_CONTROL and are counted there. Fix commits on the branch with no doc to cite are not counted: sshd's missing `HOME` (`ac41e664`), the stale `uname` SHA in worktrees (`5a577983`), the Tokyo Night prompt's unbracketed SGR escapes (`c7d2a8e7`). Five runbooks that were investigation logs or handoffs rather than procedures were moved into `docs/archive/` under conventional names (THREAD_SPAWN_SEGV_INVESTIGATION, CARGO_CANNOT_REACH_CRATES_IO, AMD64_J4_BUILD_CRASH_HUNT, AMD64_EXT2_CORRUPTION_HANDOFF, AKUMA_AMD64_HDA_AUDIO_BRIEF). Each is the maintained summary of fixes already counted under their archive originals, so none gets a bullet of its own: THREAD_SPAWN_SEGV_INVESTIGATION under MPROTECT_TLB_ASID_BUG, CLONE_TIDFLAGS_THREAD_LIST_LOCK, THREAD_STATES_RACES_TID_GENERATIONS and TRAMPOLINE_STALE_PROCESS_RELR (its `NO-TRAPFRAME` hardening is already a bullet); CARGO_CANNOT_REACH_CRATES_IO (the `sys_pselect6` `exceptfds` fix) under CARGO_CRATES_IO_CONNECT_FAIL; AMD64_J4_BUILD_CRASH_HUNT (the `execve` `EIO`) under AKUMA_AMD64_TARGETED_SHOOTDOWN; AMD64_EXT2_CORRUPTION_HANDOFF under AKUMA_AMD64_EXT2_CROSS_FILE_CORRUPTION; AKUMA_AMD64_HDA_AUDIO_BRIEF (its six HDA defects) under AKUMA_AMD64_HDA_REWRITE. No counted fix: AARCH64_CLAUDE_BUN_SEGV, AMD64_CLAUDE_LOGIN_INPUT_STUCK and AMD64_CRUSH_ORPHANS_AFTER_PTY_CLOSE are **open** by their own headers (reproduced, not root-caused; the third is a hypothesis only); CLONE_AUDIT is an audit with no defect attached; AKUMA_TTY_EXTRACTION is a behaviour-preserving extraction whose step 2 is open; AKUMA_AMD64_PIPE_TABLE_UNIFICATION took a two-line edit and is already named here.

Also scanned 2026-10-06 (the amd64 console, pty, shared-writable-page and ext2-durability work, 11 archive docs added and 3 more edited). GOOSE_TOKEN_AUDIT carries no counted fix: it is a read-only measurement of goose's own logs (cache-hit rate, tool-result bulk) and records nothing changed. AKUMA_AMD64_BARE_METAL_SELFHOST gained a dated correction (the 3-in-4 `-j4` failure rate is superseded; 7 of 10 clean runs, 3 `EIO` at `execve`), not a fix; the `EIO` is explained and fixed under AKUMA_AMD64_TARGETED_SHOOTDOWN. AKUMA_SELF_HOSTING_AMD64 and SSH_THREADING_BUG changed only cross-reference file names after three docs lost their year suffix (AMD64_THREE_CRASHES, CONTEXT_SWITCH_FIX, SSH_PERFORMANCE_FIX), already reflected in their entries. AKUMA_AMD64_USB_XHCI gained a keyboard section, now one more bullet in its subsection. Fixes recorded in more than one doc are counted once, under the doc that documents the fix: the `MAP_SHARED` incoherence and the worker-thread fork bug are in AKUMA_AMD64_SHARED_WRITABLE_PAGES (AKUMA_AMD64_AGENT_STAGING_AND_ACCOUNTING § 15 only points at them); the real ptys and `O_APPEND` atomicity listed in AKUMA_AMD64_WGPU_KERNEL_WORK and AKUMA_AMD64_RIO_FBDEV_BUILD are counted under AKUMA_AMD64_PTY and AKUMA_AMD64_EXT2_CROSS_FILE_CORRUPTION. Not counted, open by their own text: the cross-link damage already on the box's disk (needs an offline `e2fsck`), the cause of the vanishing `.git` in AMD64_GIT_REPO_VANISH (the symptom did not reproduce; only the `ftruncate` defects the stress found are counted), the `read(2)`-sees-mapping-stores and `PROT_READ` `MAP_SHARED` gaps, `opencode --version`, `RUSAGE_CHILDREN`, and the metal `[BKL] stuck` lines. Kot-mesh contamination and Kimi quota handling in AKUMA_TEAHOUSE_CONSOLE_EXPERIMENT are operational findings, not fixes.

Also scanned 2026-09-30 (the `even-more-cats` branch, 12 archive docs touched, ahead of closing it). Issues in the kot agent and the teahouse litter are out of scope for this pass: the on-box agent swarm's failure analysis (AKUMA_AMD64_BARE_METAL_SELFHOST §7, AKUMA_SELF_HOSTING_AMD64's timeline additions) records why the experiment failed, not a fix, and AKUMA_AMD64_HDA_REWRITE's swarm-process incidents (a second herd started by hand, a switched checkout) are not counted; its driver bugs are. Two docs carry no counted fix. AMD64_SPAWN_SELFTEST_SMP_RACE is **root-caused, not yet fixed** (the `spawn:` fd-table self-test assumes the child has not run yet, which only holds on one core; the kernel is fine and the proposed fix is a child that blocks on stdin). FIRECRACKER_BKL_TICKET_SILENT_WEDGE is **open, not root-caused**; CONNECT_TIMEOUT_LOCK_INVERSION is its leading hypothesis, not a proven cause, and carries the fix counted under SMP & Locking. AKUMA_AMD64_KOT_REPLICA_WEDGE is still a pointer to the fixes counted under AKUMA_AMD64_EPOLLET_REARM_KOT_WEDGE. Two already-listed docs were re-diffed: AKUMA_AMD64_BARE_METAL_SELFHOST gained five fixes (bulleted above) and AKUMA_AMD64_BKL_NETWORKING gained a reversal of its first bullet, not a new fix; AKUMA_SELF_HOSTING_AMD64 gained only narrative.

Also scanned 2026-09-24 (55 commits, 19 archive docs touched — the litter on the metal, the kot mesh and the teahouse — ahead of merging). Seven of those docs carry no counted fix. Four are **open** by their own headers: AMD64_PROXY_ARP_UNREACHABLE (two Akuma boxes cannot reach each other across proxy-ARP; a workaround, no cause), AMD64_SPAWN_EXT_WORKDIR_CRASH (herd's `workdir` goes through `SPAWN_EXT` and triple-faults the kernel for an unboxed service), AMD64_SPAWNED_THREAD_NEVER_RUNS (a `clone`d thread dies at its first `write(2)`; what landed are meow-side mitigations, and the main-thread wedge it mentions was cured by building meow with `linux-net`, not by a kernel change) and HERD_DUPLICATE_SERVICE_PROCESSES (herd starts a service again while it is still running). Two are pure pointers to fixes counted elsewhere: AKUMA_AMD64_KOT_REPLICA_WEDGE is the handoff whose resolution — `accept4` and the `EPOLLET` re-arm — is counted under AKUMA_AMD64_EPOLLET_REARM_KOT_WEDGE, and AKUMA_AMD64_CLOCK_GETTIME_SWITCH_FRAME_GP is a forensic reconstruction whose own correction names the direction-flag leak counted under AKUMA_AMD64_TRAP_ENTRY_DIRECTION_FLAG. **Update 2026-10-14:** AMD64_SPAWN_EXT_WORKDIR_CRASH no longer reproduces and HERD_DUPLICATE_SERVICE_PROCESSES did not reproduce on the ryzen metal (each doc's own header says so); neither gets a bullet, because their likely fixes are documented and counted elsewhere (AKUMA_AMD64_BOXES_AUDIT for the `spawn_ext` faults, the 2026-09-24 herd/reap work for the duplicates). AMD64_TRASHCAN_ISSUES gained only §9, herd not restarting a killed `sshd`, which is open; the sshd `builtin-paws` fallback recorded there is a mitigation, not a fix. Two already-listed docs were re-checked for content added here: AKUMA_SELF_HOSTING_AMD64's 2026-09-20 sections add two RTL8169 receive-path fixes (the `blind` arm and `resync_rx_cursor`, bulleted above) and otherwise cross-reference AKUMA_AMD64_UD_CRASH_CONTAINMENT and AMD64_RTL8169_SILENT_STALL, counted there; the `llama-server` OpenBLAS item is a build recipe, not a defect. AKUMA_AMD64_NO_SLOT_RECYCLER and AKUMA_AMD64_BKL_NETWORKING, both parked in the 2026-09-19 paragraph below, have since landed fixes and now have subsections of their own.

Also scanned 2026-09-19 (the `amd64-cleanup-and-improvements` branch — the bare-metal self-host and the workstation work, 63 commits, 15 archive docs touched — ahead of merging it). Two of those docs carry no counted fix. AKUMA_AMD64_NO_SLOT_RECYCLER is **Status: open, not started** by its own header: an audit of the four gaps that follow from amd64 claiming TERMINATED thread slots directly (no `TERMINATED → FREE` transition, so no recycler runs), written because the `[SWITCH FREED-CR3]` fix worked *around* it — that fix's own carve-out is counted under AKUMA_AMD64_SWITCH_FREED_CR3_UAF above, and this doc's appendix (nothing reaps an orphaned zombie when pid 1 is `sshd`) proposes two candidate fixes and lands neither. AKUMA_AMD64_BKL_NETWORKING is a read of the call path answering "does networking take the BKL?" (yes, unconditionally, and more than AArch64 does — this target has no per-syscall opt-out bitmap); its §4 numbering hazard is explicitly "currently latent, not live" and the A/B it prescribes is left unrun. Two already-listed docs were re-checked for content added here: CTRL_C_SIGINT_DELIVERY gained a 2026-09-18 section, but it is a pointer — the session-terminal-state defect it describes is counted under AKUMA_AMD64_SELFHOST_BUILD_SLOWNESS §16, where the traces, the A/B and the fix are, and the `[ISIG-MISS]` tripwire it adds here is an instrument rather than a fix; AKUMA_SELF_HOSTING_AMD64 gained ~240 lines of walk-so-far timeline covering 09-18/09-19, every entry of which cross-references a fix counted under one of the eleven new subsections above, so its own count is unchanged. **Two of the parked docs above are no longer zero-fix:** AKUMA_AMD64_NO_SLOT_RECYCLER closed three of its four gaps on 2026-09-20 (three bullets under Scheduler & Process Management) and AKUMA_AMD64_BKL_NETWORKING landed three fixes the same day (under SMP & Locking); the text above is kept as the record of what they were when this paragraph was written.

Also scanned 2026-09-13 (the `i-am-about-to-regret-this-joke-down-the-line` branch — the amd64 port, 284 commits, 92 archive docs — ahead of closing it). Thirteen of those docs carry no counted fix. Seven are port records with no defect attached: AKUMA_MMU_TLB_TARGET_VOCABULARY (a `TlbTarget`/`TlbFlush` vocabulary that changes no behaviour on the day it lands), AKUMA_MMU_X86_ADDRESS_SPACE, AKUMA_THREADING_X86_SWITCH and AKUMA_USER_ACCESS_X86_FIXUP's own half (new x86_64 arms for types that had none — the two real defects that pass surfaced there are counted above under Memory & Virtual Memory), AKUMA_USER_SPACE_LEDGER (a frame-ledger extraction with 14 host tests, no defect), AKUMA_AMD64_TEST_GATING (a `no-tests` feature so `cloc` stops reporting `crates/akuma-kernel-amd64/src` as 0.0% test — no behaviour changed) and AMD64_CRATE_REUSE_AUDIT (by its own header, "process, not a defect. Nothing shipped broken"). Four are folds whose substance is a deletion: AKUMA_AMD64_EXECVE_RETURNS (a second `sysret` path so `execve` returns into the new image; `run_process` becomes one entry and one exit), AKUMA_AMD64_PIPE_TABLE_UNIFICATION (two instances of one `PipeTable` become one — the duplicate id space was a *scheduled* defect, live only once `close` folded, and it never did), AKUMA_AMD64_SPAWN_ROW_STDIO (`Spawn::stdout_pipe` deleted as a second copy of a fact the fd table already held) and AKUMA_AMD64_RING3_SEAM_SLICE4 (the fork memory pass gets an architecture hook; the AArch64 lift is byte-for-byte behaviour-preserving). Two are 5b slices that moved a structure without fixing one: AKUMA_AMD64_STEP5B_SLICE2_LIFECYCLE and AKUMA_AMD64_STEP5B_SLICE3_PROCFS (both record what *nearly* broke — a blank `ps`, a deleted `init_entry()` — caught before landing). FIRECRACKER_PORT moved from `proposals/` to `docs/archive/` on this branch and is the design record for a port carried out elsewhere; its one bug, the `GICD_IROUTER` aliasing, is counted under GICD_IROUTER_ALIASING. Five already-listed docs were re-checked for content added here: AKUMA_EXTRACT_MMAP gained only a supersession note (its PTE-permission vocabulary moved back down to `akuma_mmu::types`, counted under REDUCING_PLATFORM_DEPENDENCY above), AKUMA_FIRECRACKER_KVM, AKUMA_FIRECRACKER_TERRAFORM and GICD_IROUTER_ALIASING gained only path updates for that move, and DEVBOX_ISSUES gained **Issues 28 and 29** (`box grab` reportedly broken again; `dmesg` readable from inside a box) which are both **Status: OPEN**, so its count is unchanged.

Also scanned 2026-09-02 (the `oof-part-2` branch — `akuma-exec` -> `#![forbid(unsafe_code)]`, ahead of merging it). AKUMA_EXEC_FORBID_UNSAFE is the campaign's completion write-up — narrative pointing at fixes counted elsewhere, no bullet of its own. AKUMA_EXEC_USER_ACCESS_EXTRACTION and AKUMA_SLOT_TABLE_EXTRACTION are pure crate-extraction records ("a file move plus a fail-closed hook: behaviour-preserving" / a generic `SlotTable<T, N>` primitive with the identity cache's representation collapsed but semantics preserved) — no defect attached, counted nowhere. AKUMA_KERNEL_HOOKS is an inventory of the tree's 21 boot-registered hook cells; its one landed change — the `RUMP_TESTS_HOOK`/`BOOT_TEST_HOOKS` conversions to `Registered::require()` — is already counted under AKUMA_ENTRY_EXTRACTION (the extraction that prompted the audit), and its `transmute`-hooks finding is "recorded, not done in this pass". The two docs on this branch that *did* surface defects have their own subsections under SMP & Locking above: AKUMA_EXEC_AUDIT (five soundness fixes — a `transmute` round-trip, four `&self -> &mut` / plain-field-written-cross-core sites made atomic or moved inside their lock) and AKUMA_EXEC_ADDRESS_SPACE_MERGE (the last two casts, plus a `CowRemap` self-deadlock the merge exposed). ASID_EXHAUSTION_TIGHT_THREAD_LOOP is **Status: OPEN** — `pthread_create` fails at ~251 serial iterations because ASIDs leak from address spaces whose `Drop` never ran, against `MAX_ASID = 256` — counted nowhere. SELFHOST_KERNEL_HEAP_LEAK was **since fixed on 2026-09-03** and now has its own subsection under Memory & Virtual Memory above.

Also scanned 2026-09-01 (the `oof` branch — the `src/` -> `crates/` extraction campaign, 40 commits — ahead of merging it). Fourteen crate-extraction records are pure refactors with no defect attached and are counted nowhere: AKUMA_ALLOC_EXTRACTION, AKUMA_CONFIG_EXTRACTION, AKUMA_EXCEPTIONS_EXTRACTION, AKUMA_FDT_EXTRACTION, AKUMA_FPCACHE_EXTRACTION, AKUMA_GIC_CONSOLIDATION (a three-file consolidation that deleted a dead GICv2 backend and two byte-identical MMIO copies — removals, not fixes), AKUMA_SMP_SHARED_SPLIT, AKUMA_SYSCALLS_GLUE_EXTRACTION, AKUMA_UART_EXTRACTION, AKUMA_VFS_GLUE_EXTRACTION, INLINE_ASM_CLEANUP (218 `asm!` sites to 35, mechanical), SRC_SYSCALL_EXTRACTION, and FRAMEBUFFER_REMOVED (a removal). The three docs on this branch that *did* surface defects have their own subsections above: AKUMA_ENTRY_EXTRACTION and SRC_BOOT_ENTRY_UNSAFE_CLEANUP (Misc / Cross-cutting) and SYSCALL_UNSAFE_CLEANUP (SMP & Locking). SELFHOST_KERNEL_HEAP_LEAK was open at the time — the kernel heap climbs 13 MB to 760 MB across in-guest clean builds and OOM-kills `rustc`, A/B'd as pre-existing on both arms 2026-09-01 — and was **since fixed on 2026-09-03**; it now has its own subsection under Memory & Virtual Memory above. Two already-listed docs were re-checked for content added on this branch: AKUMA_FIRECRACKER_KVM gained §5.5 (`--no-net` parks in an early non-returning branch of `run_async_main`, so every test section after network init silently does not run) which is a **documentation-only finding, explicitly not a regression and with no fix landed**, so it adds no bullet; DEVBOX_ISSUES gained Issue 27 (SIGILL spam on every `cargo` start) which is **Status: OPEN**. EPOLL_MULTI_POLLER_PIPE_FLAKE gained a real §9 fix and its subsection above was corrected — §6, previously recorded as the fix, is now known not to have been the root cause.

Also scanned 2026-08-30 (the `akuma-exec` split branch, ahead of closing it): AKUMA_EXT2_CLEANUP was parked here as a plan with nothing implemented. **That is no longer true** — all five steps landed 2026-08-30/31 and it now has its own subsection under VFS & Filesystem with six bullets. AKUMA_EXEC_SPLIT_AGAIN's own crate-split content is a refactor and is not counted — only the four defects it surfaced along the way are, under Misc / Cross-cutting above.

Also scanned 2026-08-27 (the `obviously-more-fixes` branch, ahead of closing it for the syscalls-refactor branch): AKUMA_SYSCALL_PERFORMANCE_AUDIT (the `getpid` floor taken 410 ns → 150 ns by a per-thread identity cache — an optimization with no defect attached, counted the same way LTO_RELEASE_PROFILE and BKL_RUSTC_SCALING_BASELINE are; its four deferred follow-ups are open, and the SMP>1 soak it defers is IDENTITY_CACHE_SMP_REVIEW, whose Finding A was since fixed 2026-08-29 and is counted under AKUMA_EXTRACT_SYSCALLS, leaving only its Finding B open), EXT2_READ_PATH_STAGE_PROFILE ("instrument landed, no behaviour changed" by its own status line — the `read-profile` feature and two probes, nothing on the read path modified), EXT2_WRITEBACK_DESIGN (in-flight design record; its finding F-1 is fixed by FPCACHE_MOUNT_IDENTITY, counted there, and its D-9 capacity half and §237 "what is still open" list remain open), USER_COPY_BYTE_LOOP (widening the user-copy byte loop — a measured optimization, no defect; its own header retracts the "~17 µs of fixed cost" claim as inferred rather than measured), and USER_MANAGEMENT_AND_BOXES ("Design investigation. Nothing here is implemented."). USER_COPY_FOLD gained only a cross-reference note pointing at USER_COPY_BYTE_LOOP — no change to its existing count. (ERROR_HANDLING_AUDIT, mentioned below as carrying fix shapes rather than fixes, **since gained four real fixes on 2026-08-30** and now has its own subsection under Misc / Cross-cutting. ASID_EXHAUSTION_TIGHT_THREAD_LOOP is root-caused and measured but **Status: OPEN** — `pthread_create` fails at ~251 serial iterations in a tight loop because ASIDs leak from address spaces whose `Drop` never ran, against `MAX_ASID = 256`; not fixed, counted nowhere.)

Also re-scanned 2026-08-25 (the `more-fixes` branch, ahead of merging it): BENCHMARK_PERFOMANCE_ATTEMPT_1 (a benchmark record; its one actionable finding — nginx's lost epoll wakeup — is open and lives in NGINX_LOST_WAKEUP), MOUNT_MISSING_SYSCALLS ("nothing in this doc is implemented by this session" by its own status line; §7 is a build list), NGINX_LOST_WAKEUP (**open**: nginx's `epoll_wait` misses readiness wakes and is rescued by the 10 ms `backstop_us`, so requests cost ~17 ms; hypothesis with strong circumstantial support, no fix), HTTPD_ACCEPT_HANG (**open**: `httpd` stops answering while the process is still alive and logs no error; observed 2-3 times, not reliably reproduced, failing stage not established), REDIS_BENCHMARK_HOST_CONTENTION_LIVELOCK (resolved, but the `while(1)` is in `redis-benchmark`'s own `writeHandler` — "the guest is not involved in the hang at all", so no fix landed in this codebase), REDIS_ROUND_TRIP_STAGE_TRACE (read entirely out of already-checked-in logs — no new boot, no new build; its §4 "688 µs" framing is retired by LONG_ROAD_TO_REDIS_PART_2 §9, counted there), and SYSCALL_LAYER_AUDIT (the duplication audit that *found* the `dup`/`dup3`/`fcntl` refcount gap; the fix is counted under LONG_ROAD_TO_REDIS_PART_2, not duplicated here). VEC_AUDIT's findings #1 (`map_user_page`'s per-call page-table frame list) and #2 (`SOCKET_TABLE`) are `Vec`-to-fixed-array conversions with no bug attached and are not counted; its #3 is the `irq.rs` deadlock, counted under IRQ_HANDLER_TABLE_DEADLOCK; only its terminal `canon_buffer` fix is counted (Console & Terminal, above).

Also re-scanned 2026-08-07: DEVELOPMENT_PRACTICES_REVIEW_AND_ASSESSMENT (pure meta-analysis of process/git history, zero concrete bug-fix content) and BKL_RUSTC_SCALING_BASELINE (re-verified still accurate as perf-not-bugs; its inconclusive `big.rs`-failure investigation is fully resolved later by SMP_SHARED_ONCPU_GATE.md and STALE_THREAD_SLOT_KILL.md, counted there).

Also re-scanned 2026-08-09: CRUSH_MISSING_SYSCALLS, C_STUBS, NEEDLE_SERVER, QJS, and TOP_CORE_COLUMN_PLAN each picked up a one-line "removed as part of a codebase trimming effort" note pointing at TRIM_FAT_PART_3.md; STDCHECK_DEBUG picked up the same note but keeps its existing 1-fix count (Console & Terminal, above) — the note doesn't touch its fix content. None of these notes describe a fix on their own.

Also re-scanned 2026-08-15 (completing the `TRIM_FAT_EMBARASSING_DUPLICATIONS.md` cross-reference audit): AKUMA_PRIMITIVES_EXTRACTION (pure crate-extraction record for `akuma-primitives` — every "finding" is dead code removed or a design question resolved as "not a divergence," none is a fixed defect) and LTO_RELEASE_PROFILE (a measurement-driven config decision — `[profile.release]` `lto = "thin"` — not a bugfix). COW_PILE_AUDIT, USER_COPY_FOLD and PMM_EXTRACT were the other three `TRIM_FAT_EMBARASSING_DUPLICATIONS.md` cross-references; their fixes are counted above under their own doc subsections.

Also re-scanned 2026-08-15 (the whole branch's unaudited archive docs, ahead of closing it): CARGO_HEAP_NULL_RC (the task brief for the cargo-null-`Rc` hunt; explicitly defers its fix to MADV_DONTNEED_SHARED_FRAME, counted there — "not duplicated here, so this file cannot drift from it"), HOST_TESTS_AUDIT (a boot-test-to-host-test movability survey; every finding is a scaffolding recommendation, none a landed fix), LINUX_COMPATIBILITY_ISSUES ("this list is a byproduct, not an audit" — a register of known ABI divergences, explicitly open except the one `mremap` fix, which is counted under USER_COPY_FOLD.md), REPR_C_SIGFRAME_STATX (Phase 7's `#[repr(C)]` hardening pass — behaviour-preserving by its own claim; its two Linux-layout divergences are found and *deliberately not fixed*, and its narrowing behaviour changes are inherited from the already-counted USER_COPY_FOLD.md AP-bit fix, not new here), SMP_FORK_EXEC_CORRUPTION_FIX (a restored 2026-07-21/31 dossier; every fix in it — the `demote_range_to_ro` DSB barrier, `LifecycleGuard`'s active preemption-disable, the BKL ticket-leak self-heal, `COW_FAULT_LOCK`'s non-fix — is a duplicate mention already counted under SMP_SHARED.md, BKL_PROCESS_CARVE_OUT.md, or COW_PILE_AUDIT.md's F3), TRIM_FAT_REMOVAL_FEASIBILITY (feasibility/scoping analysis for the in-kernel SSH/shell/editor and `libakuma` removals — no landed fix of its own; the removal it scoped is counted under BUILTIN_SSH_REMOVAL.md), UNSAFE_AUDIT (the audit that spawned USER_COPY_FOLD.md, REPR_C_SIGFRAME_STATX.md and the RNG driver fixes — every "DONE"/"FIXED" marker in it points at one of those, none is new), and ZERO_PAGE_ICE_FIX (the umbrella summary of the self-host `[0,0,0,0]` ICE hunt; its two named root causes are counted under PREFAULT_INODE_STUB_ZERO_PAGES.md and SELFHOST_ZERO_PAGE_HUNT.md §14–§15, and the "two real bugs found and fixed" it lists verbatim are counted under SELFHOST_ZERO_PAGE_HUNT.md §8–§9).

Also re-scanned 2026-08-12: CARGO_CRATES_IO_CONNECT_FAIL (root cause isolated, "fix not yet chosen" — five options, none landed; **fixed 2026-08-20, now counted under Networking**), MINIMAL_DEV_BUSYBOX_APPLETS (an applet-coverage survey; its three verification findings — `utimensat` hardcoded to `0`, `getgroups` undispatched, no `/etc/passwd` on the devbox overlay — carry "fix shape" proposals, not fixes), TRIM_FAT_HAND_ROLLED_JSON (an audit of hand-rolled JSON across the tree; the bugs it reproduces in `herd` and `meow` are unfixed), HERD_PLUS_BOX (a proposed restructuring, explicitly not implemented — it will be renamed `TRIM_FAT_HERD_PLUS_BOX` and re-scanned when it lands), and userspace/box/BOX_RUN (current-state reference; the one fix it mentions is BOX_DOCKER_COMPAT's session-closing bug, counted there). AKUMA_SELF_HOSTING gained only a quick-start section — no change to its count. The same pass found three docs that had never been counted at all, all now listed above: DEVBOX_ISSUES (Misc), and the two deep-dives its Issues 2 and 3 point at, TERM_POLL_INPUT_PREEMPTION_FIX and UART_SMP_INTERLEAVE_FIX (both Console &amp; Terminal).

Also re-scanned 2026-08-21 (the `improve-portability` branch's archive docs, ahead of closing it — the list had not been touched in the branch's 19 commits): PORTING_POSSIBILITIES (the options survey that preceded the Firecracker port — every entry is a candidate weighed and either taken or dropped, none a landed fix; the port it chose is counted under AKUMA_FIRECRACKER_KVM.md above). DEVBOX_ISSUES gained **Issue 25** (`fw_cfg`'s base address is a hardcoded VA, not a reading) which is explicitly **OPEN** and design debt rather than a bug, so that file's count is unchanged; its §3.3 relative — the fw_cfg *fault* the Firecracker boot took — is counted under AKUMA_FIRECRACKER_KVM.md, not here. RUMP_SYSPROXY gained one landed fix (the `box use` bare-hex resolution gotcha) and is bumped by 1 above. The branch's other new docs are out of scope for this file by kind, not by emptiness: `docs/archive/FIRECRACKER_PORT.md` is an in-flight proposal, `docs/reference/firecracker/{README,memory-map,disk-and-volumes,fdt/README}.md` and `docs/runbooks/{run-on-firecracker,dump-firecracker-fdt}.md` are current-state reference and procedure, and `overlays/devbox-firecracker{,-aws}/README.md` are component READMEs.

docs/archive: 4MB_STABLE_AGENT, AI_DEBUGGING, ARCHITECTURE, BKL_DRIVERS_CARVE_OUT, BKL_PHASE7B_PPOLL_CARVE_OUT (piece 2 reverted after A/B caught real corruption), BKL_PHASE7D_THREAD_CONTEXTS (dead/unreachable code removed, not a live bug), BKL_PHASE7F_OPTOUT_LIST, BKL_RUSTC_SCALING_BASELINE, BOX_SUBDIR_FS_LIMITATIONS, C_STUBS, CGI, COMMAND_CHAINING_SSH_BUGS, CONCURRENCY, CONTAINERS_STAGE_1_PLAN, CONTAINERS_STAGE_2_PLAN, CP_MV_IMPLEMENTATION_PLAN, CRUSH_MISSING_SYSCALLS (all gaps, none marked fixed), CWD, DEAD_CODE_ANALYSIS, DEAD_CODE_SWEEP_FINDINGS (findings only, explicitly "nothing here is fixed. No source was edited"), DEV_RANDOM, DEV_ZERO, DOCKER, EMBASSY_REMOVAL, ERRORS_TO_CHECK, EXTREME_STACK_TRIMMING (perf, not bugs), FORKTEST_GO_HANG_FIX (its one fix — the `sys_waitid` ECHILD-on-non-child parentage check — is the exact same 2026-07-22 investigation already counted under SMP_SHARED.md's "forktest_parent (Go) hang" entry), FRANKENLIBC_EVAL, FREEZE_INSTRUMENTATION_PLAN, HEAP_AND_MEMORY_IMPROVEMENTS, HERD, HERD_ADD_AND_PATH_VALIDATION, HIJACK_VS_KERNEL_PROXY (analysis/validation only), IMPLEMENTATION_PLAN (rump phases, milestones only), INTERACTIVE_IO, J4_HANG_LIVE_AUTOPSY (verbatim session record; its 3 fixes are counted once under KTG_STALE_TID_EXIT_STAMP_J4_HANG.md), KILL_COMMAND, LARGE_BINARY_LOAD_PERFORMANCE, LINE_COUNT_ANALYSIS (line-count/dead-code statistics and cross-kernel comparison, not a bugfix), LOCK_REFERENCE, LOOPBACK_TIMEOUT_FIX_PLAN (plan, not landed), MEMORY_LAYOUT (duplicate of AKUMA_SELF_HOSTING §3), MULTIKERNEL, MULTITASKING, MUSL_COMPATIBILITY, NAMESPACES, NATIVE_STACK_INTERNET, NEEDLE_SERVER, NETWORKING_PERFORMANCE_AND_THREAD_SAFETY_ANALYSIS, ON_DEMAND_ELF_LOADER, OOM_BEHAVIOR, OOM_RECOVERY_OPTIONS, PAWS_PLAN, PAWS_TO_SSH_SHELL_PLAN, PHASE01_BUILDRUMP, PHASE1_COMPLETION_BASELINE, PHASE1_NETWORK_LOCK_FOUNDATION, PHASE2_RUMPUSER, PHASE3_KERNEL_TAP, PLAN_SIGSEGV_COMPILE_FIX, POSSIBLE_MEMORY_LEAK, POST_EXIT_PMM_RECLAIM, PROCESS_MEMORY_CLEANUP, PROCFS, PROPER_EXECVE_PLAN, QJS, refactor_plan, RSA_FEATURE_GATE, RUMP_LATENCY_SLEEP_FIX (hypothesis disproven, patches reverted), RUMP_PLUS_HERD, SCHEDULING_TIMING_ISSUES (open/critical, not fixed), SCRATCH, SEPARATE_SHELL_BINARY, SHARED_FD_TABLES, SHELL_ENVIRONMENT_VARIABLES, SHELL_LIMITATIONS, SIGNAL_DELIVERY_FORKTEST_EVIDENCE (summary of fixes counted elsewhere), SMOLTCP_MIGRATION_SUMMARY (duplicate summary), SMP_SHARED_M5_FAULT_LOCK_PLAN, SSH, SSH_PERFORMANCE_FIX, SSH_THREADING_BUG (superseded, duplicate), STRATEGY_A_IMMEDIATE_TUNING, STRATEGY_B_SMOLTCP_MIGRATION (duplicate), STRATEGY_C_IRQ_WAKEUPS, SYSCALL_BLOCKING, SYSCALL_ERRNO_COMPLIANCE_CHANGES, SYSCALL_HARDENING, TCC_LOW_MEMORY, TCP_SEQUENCE_UNDERFLOW_PANIC, TERMINAL_SYSCALLS (duplicate reference), TLS_DOWNLOAD_PERFORMANCE, TLS_INFRASTRUCTURE, TOP_CORE_COLUMN_PLAN, TRIM_FAT_PART_1, TRIM_FAT_PART_2, TRIM_FAT_PART_3 (pure component-removal log, no bugfix content — same shape as TRIM_FAT_PART_2), TWO_VMS_AGENT_DEMO, UNIFIED_CONTEXT_ARCHITECTURE (duplicate of FAR_0x5/THREADING_RACE_CONDITIONS fixes), UNIFIED_PROCESS_ABI, UNSAFE_POINTERS_AND_ATOMICITY, USERSPACE_MEMORY_MODEL, USERSPACE_SOCKET_API, VFS_LOCK_OPTIMIZATION_PLAN, WAIT_QUEUES, MEOW.

userspace: apk-tools/BUILD_NOTES, apk-tools/PIE_LOADER, box/OCI_IMAGE_PULL, box/TESTING (duplicate of libakuma-tls TLS fix), crush/IMPLEMENTATION_DETAILS, forktest/IMPLEMENTATION_PLAN, herd/CORE_AWARE_SCHEDULING, httpd/TIMESTAMPS, libakuma/ALLOCATOR_OPTIONS, libakuma/MKDIR_P_IMPROVEMENTS, libakuma/SYSCALLS, libakuma/TERMINAL_SYSCALLS, meow/CONFIG, meow/HOTKEYS, meow/SHELL, meow/TESTING, scratch/LARGE_FILE_CHECKOUT_OPTIMIZATION, scratch/SIDEBAND_PARSER_FIX (duplicate of docs/archive/SIDEBAND_PARSER_FIX.md), sshd/LIMITATIONS, sshd/MIGRATION_SUMMARY, tar/IMPLEMENTATION_PLAN, tar/STREAMING_EXTRACTION, tcc/DISTRIBUTION_PLAN, tcc/IMPLEMENTATION_DETAILS, tcc/IMPLEMENTATION_PLAN, tcc/LIBTCC1.

Also scanned 2026-10-08 (the ryzen laptop, wifi and Chromium work, 4 archive docs added and 1 edited). AKUMA_ACPI_POWER carries no counted fix: it adds `/proc/power` and the DSDT lookup as new capability, and its battery decode is unread on the laptop. Not counted, open by their own text: `init=` following no symlinks, the still-missing x86_64 syscalls (`sendfile`, `get_mempolicy`, `rt_tgsigqueueinfo`, `landlock_create_ruleset`, `inotify_init`), the cross-core `now_us()` underflow in the station daemon, and the symlink dirent file type written wrongly by `apk`. (Chromium's whole-image `execve`, the crashpad `posix_spawn` `ENOENT` and `int3` arriving as SIGSEGV were open when first scanned and are counted above as Fixes 8, 12 and 9 of AKUMA_AMD64_CHROMIUM_KERNEL_WORK, added 2026-10-08.) The 16-core wedge listed in AKUMA_AMD64_ON_RYZEN_LAPTOP is counted once, under AKUMA_AMD64_SMP_WIDTH, which documents the fix. The whole-file-heap section folded into AKUMA_AMD64_CHROMIUM_KERNEL_WORK only restates fixes already counted (the `fd.rs` whole-file cache, the OOM handler's BKL release, the `Slab:` witness); its `execve` whole-image read is Fix 8, counted above.

Also scanned 2026-10-16 (closing `ugh`, 55 commits ahead of main, 17 archive docs added or edited). Counted above: AKUMA_GENTOO, AKUMA_GENTOO_PORTAGE_CRASH, AKUMA_PROC_ENUMERATION_HANG, HARD_LINKS, UNIX_PERMISSIONS, BOX_BUILD, NETWORKING_AUDIT and AKUMA_AMD64_TOUCHPAD_I2C_HID, plus one new bullet each for AKUMA_AMD64_BOXES_AUDIT and AKUMA_SELF_HOSTING_AMD64. Still uncounted: AMD64_SPAWN_EXT_WORKDIR_CRASH and HERD_DUPLICATE_SERVICE_PROCESSES, listed open above, were re-run on the ryzen metal on 2026-10-14 and no longer reproduce; each attributes the cure to a fix counted elsewhere (AKUMA_AMD64_BOXES_AUDIT's `spawn_ext` faults; AKUMA_AMD64_BARE_METAL_SELFHOST §6 item 6) and says so is inferred, not proven. AKUMA_ACPI_POWER gained the energy ledger and the idle wake budget, which are capability, not fixes. The 2026-10-14 corrections in AKUMA_AMD64_SELFHOST_BUILD_SLOWNESS, AKUMA_AMD64_BARE_METAL_SELFHOST and AKUMA_AMD64_LAPIC_ONESHOT_STALE point at fixes already counted in those subsections and add none.

Also scanned 2026-10-21 (the `kvm-part-0` branch — the SVM hypervisor phases on the ryzen metal, phase 0 through the two-level translation phase). Counted above: AKUMA_KVM, two fixes (the GIF-left-clear watchdog reset `f9f04d0e` cured with `stgi`; the `cr4::PAE` transposition, `1<<6` for `1<<5`, found by the ladder's `cr4=0x40` tell and fixed in `bbaa81d1`). The branch's other archive docs carry no counted fix: AMD64_KVMTEST_METAL_DMESG and AMD64_KVMTEST_PHASE3_LONGMODE_METAL_DMESG are boot logs, AMD64_KVM_REBOOT_NOTE_FIRST_GUEST is the reboot plan behind the GIF fix above, and AKUMA_FDTABLE_EXTRACTION plus AKUMA_MMU_SAFE_FACADE (`06accb83`, `eee578df`) are behaviour-preserving extractions with host tests, the same no-defect shape as the 2026-09-13 port records. The handoff pair (CRUSH_TO_CLAUDE / CLAUDE_TO_CRUSH) and the rung-4 NPT transcription (constants pinned by test, no defect) are records, not fixes.

Also scanned 2026-10-22 (the `kvm-linux-rung` branch — the Linux guest under the SVM hypervisor, phases 5 through 8). Counted above: AKUMA_KVM_LINUX_GUEST, five fixes (the PVH note type and its unpadded walk; the version-0 `hvm_start_info` layout; `kvm::late` before the host tick; FADT `HW_REDUCED_ACPI` deleting the guest's PIC; the missing UART THRE interrupt). The `/proc/<tid>/maps` change (`7fec263c`) is a fix already counted under its own doc. The rung-6 metal dmesg (AMD64_KVMTEST_PHASE6_LINUX_METAL_DMESG) is a boot log, not a fix; the `RDPMC` `#UD` at guest reboot is an open question with a workaround (`nmi_watchdog=0`), not a counted fix. AMD64_KVMTEST_PHASE8_VIRTIO_METAL_DMESG is a boot log, and AMD64_WIFI_JOIN_LATENCY records an open, unexplained delay — neither is a counted fix.

Also scanned 2026-10-23 (the `kvm-part-1` branch — the SVM hypervisor, `kvm0` guests under herd, the `/dev/kvm` node, affinity, `/dev/net/tun`, the goose-glm dev cycle, 114 commits — ahead of merging it to `main`). Counted above: AKUMA_FIRECRACKER_KVM gained eight (the `/dev/kvm` node's handle-table, `EBUSY`, yield and BKL-window bugs, the 5th-run heap corruption, the `sched_setaffinity` stub, the constant `processor` field, the per-iovec `writev` on the tap), AKUMA_KVM_DEV_CYCLE (the CMOS corruption: two writers) is new under Boot & Drivers, AKUMA_KVM_AKUMA_GUEST (four) under Misc / Cross-cutting, and KVM_BKL_EXIT_HANDLING_AND_BULK_WEDGE (one) and KVM_CPU_ACCOUNTING (two) under SMP & Locking. Carry no counted fix: AKUMA_IPV6 (a scoping note — a missing feature, not a defect), AKUMA_KVM_NETBSD_GUEST (a capability; its "not obvious" list is traps — one VM at a time, `console=com` required — not defects), KVM_OUTBOUND_NETWORKING (a feature, off by default, with one open item), AMD64_KVM_REBOOT_NOTE_PERMISSION_MAPS and the two `docs/handoff/` files (hand-off notes). KVM_BKL_EXIT_HANDLING_AND_BULK_WEDGE's second half, the ~63 MB relay wedge and the relay slot that is never freed after it, is **open and pre-existing**, so adds no bullet; the `/dev/net/tun` guest wedge in AKUMA_FIRECRACKER_KVM is **open** (theories ranked in the doc). Fix-shaped commits with no archive doc to cite, named rather than left silent: `b0c82641` (`akuma-mmu` host build, ranged-walk flag only read on the kernel target — a build break, no runtime defect) and `158ed98d` (a clippy sweep). `AKUMA_FDTABLE_EXTRACTION` and `AKUMA_MMU_SAFE_FACADE` stay behaviour-preserving extractions, `CLONE_AUDIT` an audit with its findings counted elsewhere; the already-listed AKUMA_KVM, AKUMA_KVM_LINUX_GUEST, KVM_RELAY_SYN_STALL and UDP_REPLY_WAIT_TIMER_STORM gained nothing new on this branch since their last update.

Also scanned 2026-10-24 (the Firecracker guest hang on `kvm-part-1`: 5 code commits, 1 archive doc). Counted above: FIRECRACKER_GUEST_HANG, two fixes. It **resolves** the `/dev/net/tun` guest wedge that AKUMA_FIRECRACKER_KVM and the 2026-10-23 paragraph above call open — that wedge was the first of the two counted fixes, not a tap or virtio-net defect, so AKUMA_FIRECRACKER_KVM gains no bullet. UDP_REPLY_WAIT_TIMER_STORM gained a correction (its second `recvfrom` was the second fix) and no bullet. Fix-shaped commits with no archive doc to cite, named rather than left silent: the `num_buffers = 1` in `tun::read_frame` (a correct but unrelated hardening of the receive header, not a counted defect) and the `evring`/`strace_pid` instrumentation (diagnostic aids, no defect).

Also scanned 2026-11-02 (closing `rust-org-il-experiment`, 536 commits and about 70 archive docs, most of them the Taoxichuan experiment and its cleanup). Counted above: DUP_LOST_O_NONBLOCK, TAOXICHUAN_B9_MADVISE_PIDFD_SIGSUSPEND (two shared-glue fixes), AKUMA_VIRTIO_IN_TREE, AMD64_BOX_SPAWN_EXT_REGRESSION, KVM_GUEST_DISK_856_MIB_RACE, AUDIT_SURFACE_METHODOLOGY, TAOXICHUAN_CLEANUP_PLAN (its one amd64 fix), KVM_GUEST_RAM_CAP_LIFTED, and the two shared-crate bullets of TAOXICHUAN_BUGS_FOUND_2026_10_30. **Every Taoxichuan-only fix moved to `TAOXICHUAN_BUG_FIX_LIST.md`**, including the six that were counted here under TAOXICHUAN_BUGS_FOUND_2026_10_30 and the TAOXICHUAN_SMP fixes (`dac8a275`, the AP's `IA32_APIC_BASE` enable; `5108b5e5`, which this paragraph used to name, is TAOXICHUAN_CARGO_STALL_REGRESSION's pipe-EOF fix and is counted there). No counted fix, open by their own text: AKUMA_RYZEN_HERD_STOP_GUEST_RESET (the ryzen reset on `herd stop goose-glm`, seen once), AMD64_THREADPROBE_EXIT_ZERO_FLAKE (logged as a flake by decision), GOOSE_SERVE_IDLE_SPIN, HOST_KVM_BKL_WEDGE_UNDER_GUEST_LOAD. No fix, measurement or record: AKUMA_SYSCALLS_TOKIO_DEP_ANALYSIS, CLONE_AUDIT_2026_11_01 and CLONE_AND_MUT_BUDGETS (the audit's findings are not done), LINE_COUNT_ANALYSIS_POST_AMD64, RUST_ORG_IL_TALK, GOOSE_GLM_SERVE_ON_RYZEN (setup; its traps are workarounds), MINIMAL_SELF_HOSTING_EXPERIMENT (the brief). The branch's edits to AKUMA_FIRECRACKER_AMD64, AKUMA_FIRECRACKER_KVM, AKUMA_KVM_DEV_CYCLE and AMD64_J4_BUILD_CRASH_HUNT add no fix. AKUMA_AMD64_SCHED_CRATE's one fix is Taoxichuan's (the trace build's idle-lap dump) and is counted there. No doc to cite: `d6ee7d97` (`akuma-threading`'s x86 fresh-thread trampoline never released the outgoing thread's `ON_CPU` gate, so the first switch to a never-run thread could leave its predecessor unschedulable; named only as a bisect row in TAOXICHUAN_CARGO_STALL_REGRESSION).

Also scanned 2026-11-03 (the Infinity run on Taoxichuan and what it left open). Counted above: EXT2_DIRENT_TYPE_WITHOUT_FILETYPE, KVM_GUEST_4GIB_PVH_HANDOFF, UNIX_SOCKET_READ_WRITE_BYPASSED_RECORDS, SSHD_SESSION_WITHOUT_PATH and the one shared-glue bullet of TAOXICHUAN_PROT_NONE_AND_SHARED_FILE_PAGES. The rest of INFINITY_ON_TAOXICHUAN, TAOXICHUAN_EXEC_ARGV_LIMIT, TAOXICHUAN_EXEC_SHEBANG and TAOXICHUAN_LAZY_MMAP are Taoxichuan's and are counted there. KVM_GUEST_RAM_CAP_LIFTED's new paragraph corrects two of its statements and points at KVM_GUEST_4GIB_PVH_HANDOFF, where those fixes are counted. The edits to MINIMAL_SELF_HOSTING_EXPERIMENT_AGENT_LOG, TAOXICHUAN_CLEANUP_PLAN, TAOXICHUAN_FIXED_POINT and RUST_ORG_IL_TALK add no fix. A second pass the same day (shared mappings, the lazy image, the ext2 cap) counts EXT2_TRIPLE_INDIRECT_AND_LARGE_FILES and the one glue bullet of TAOXICHUAN_SHARED_MAPPINGS_AND_LAZY_IMAGE; the rest of that doc is Taoxichuan's. The dated notes added to TAOXICHUAN_PROT_NONE_AND_SHARED_FILE_PAGES, TAOXICHUAN_LAZY_MMAP and INFINITY_ON_TAOXICHUAN point at those two docs and add no fix. The ENOSPC inconsistencies EXT2_TRIPLE_INDIRECT_AND_LARGE_FILES records are open. A third pass counts INODE_PIN_CONGESTED_WINDOW (`akuma-primitives`, so every kernel); the partial build measurement added to TAOXICHUAN_SHARED_MAPPINGS_AND_LAZY_IMAGE and the dated note in TAOXICHUAN_PROT_NONE_AND_SHARED_FILE_PAGES add no fix. A fourth pass counts the ext2 drain of UNLINKED_FILE_SPACE_RETURNED_LATE; its Taoxichuan pin range is Taoxichuan's, counted there.

Also scanned 2026-11-08 (closing `post-release-improvements`, 136 commits, the Shanghai middleware work, the unsafe-reduction rounds and the ETXTBSY and signal fixes). Counted above: COW_FRESHFRAME_STAGING, ETXTBSY_TEXT_BUSY, HVF_BOOT_TEST_STAGE2_FAULT, LINK_KERNEL_BIN_LAYOUT and SIGNAL_FATAL_DEFAULT_LINUX. The tokio kernels' fixes from the same branch (TAOXICHUAN_BKL_NESTED_TICKET_DEADLOCK, TAOXICHUAN_KILL_SIBLINGS_ON_CPU_RACE, TAOXICHUAN_LOADER_SHARED_SEGMENT_PAGE, INFINITY_ON_TAOXICHUAN's stack growth, TAOXICHUAN_B21_AARCH64's build break) are in `TAOXICHUAN_BUG_FIX_LIST.md`. No counted fix: NEWTYPE_AUDIT, VEC_SENSITIVE_LAYERS_AUDIT, UNSAFE_KERNEL_AUDIT, UNSAFE_CONTEXT_TABLE_DESIGN, UNSAFE_OWNERSHIP_TYPES_DESIGN, UNSAFE_FORBID_THREE_CRATES_PLAN and GLM_BRIEF_UNSAFE_CPU_STEP (audits, designs and a brief); UNSAFE_KERNEL_CPU_STEP (a refactor; the seven missing `unsafe` blocks in a model's aarch64-only change were fixed in the merge, before they built anywhere); BUILDING_KERNEL_WITH_LOCAL_AI_PAIN_AND_SUFFERING (an experiment log; its harness fixes are rig changes); RTW89_WIFI_DORMANCY_AUDIT (root cause of the ryzen link drops; the Pop fix is host configuration and the Akuma fixes are planned, not landed, so the `u64` underflow in the `[rtw] link:` gap line stays open); AKUMA_KVM_DEV_CYCLE's new Ports section (a port-allocation note). Fix-shaped commits with no archive doc, uncounted: `0fdf7a7f` (two `akuma-primitives` test fixtures shared a table and raced), `72ff4d3e` (`check_addr_params` truncated at the first `cfg(test)`), `c662d795` (follow-up inside COW_FRESHFRAME_STAGING), `616f704d` (clippy), the `install.sh` and ssh-client `-y` commits (tooling), and the `shanghai` gate commits (rig).

Also scanned 2026-11-16 (closing `ouch`, 29 commits ahead of main, 27 of them not merges: the pre-AMI security audit and its fixes, the userspace review of sshd, box and tar, herd and wifi, the unsafe-site reduction and the shared file offset; 4 archive docs added and 4 per-binary review reports). Counted above: SECURITY_AUDIT_2026_11_16 (Misc / Cross-cutting, 25 bullets), FORKED_DESCRIPTORS_DID_NOT_SHARE_AN_OFFSET (Syscall / ABI), and the four `ISSUES_2026_11_16` reports, sshd under SSH, box and tar under Containers, herd and wifi under Userspace Apps. The sshd review's C1 and C2 are not in that report (it lists them as the audit's) and are counted once, under SECURITY_AUDIT_2026_11_16. No counted fix: UNSAFE_SITE_REDUCTION (a refactor, 367 to 329 `unsafe` sites and the `Pod` rule; the `with_active_mut` aliasing it leaves alone is counted under SECURITY_AUDIT_2026_11_16, and the unaligned canary reads in `talc_dealloc`/`talc_realloc` and the unaligned trailing canary write in `talc_alloc` are dead behind `ENABLE_CANARIES = false`, so no live defect) and TYPE_SYSTEM_SAFETY_REPORT (ranked proposals; its Defects A and B, the AArch64 path read of kernel memory and the unbounded user length reaching `vec!`, are counted under SECURITY_AUDIT_2026_11_16, and its other findings, such as `mremap::plan` not bounding `new_size`, are open). Not counted because they are opt-in and off by default: `dac=1` on the boot line, which turns on mode-bit enforcement before init, and `net.allow=`, which installs the ingress filter; the audit leaves H1 and H5 partly open, and the privileged-port and metadata-address checks from the same commit are counted. Open by their own text: box's B13 (`read_in_container` follows symlinks when it reads the image's `/etc/passwd`), wifi's W6 (a hand-written `passphrase =` value is trimmed; documented, not changed), the audit's H1 remainder, M1, M3 to M6 and M8, the `akuma_switch` functions whose obligations are doc-only, and sshd's missing re-keying and one-channel limit. Fix-shaped commit with no archive doc to cite, not counted: `d1a91089` (`open("file/x", O_CREAT)` with a regular file as the parent returned a descriptor and failed at the first write, so it is `ENOTDIR` at the open, and a failed create fails the open instead of dropping `write_file`'s result; box's review report records the divergence as not fixed and was written before the fix, and a trailing slash on a regular file still resolves to the file). Docs-only and merge commits carry no fix.

Also scanned 2026-11-17 (merging `ec2-setup-review` into `ouch`, the T-series type-safety work): counted above: TYPE_SAFETY_DEFECTS_2026_11_17 (six defects found by the sweep, split across Memory, SMP and Scheduler; the same fixes were previously recorded only in `docs/reference/safety-types.md`). No counted fix: AWS_ENA_DRIVER (a decision and plan; `crates/akuma-net-ena` is not connected to the kernel, so the commit `ena: track ring phase across wraps` is new code in an unused crate, named here as uncounted), TYPE_SYSTEM_SAFETY_REPORT, NEWTYPE_AUDIT and UNSAFE_OWNERSHIP_TYPES_DESIGN (proposals and a design, with in-place corrections), and the `IrqSpinlock` migration of ~30 locks (hardening of locks the audit found no live hang in, except `KEYS`, counted above).

Also scanned 2026-11-18 (`more-improvements`: real bubblewrap and codex's sandbox on private mount namespaces, the three platform kernels building again, herd, the seccomp and mmap-pilot merges). Counted above: CLOCK_GETTIME_EINTR_ON_SIGNAL (Syscall / ABI), DEVFS_KVM_NODES_NOT_LISTED (VFS), BWRAP_ON_BOXES (Containers: two defects among the features it records), DENVER_BUILD_BREAKAGE (Misc: the three shared-crate fixes; the three in the tokio-kernel crates are in `TAOXICHUAN_BUG_FIX_LIST.md`), and GETPPID_RETURNED_THREAD_PID and SECCOMP, listed already. No counted fix at that scan: BOX0_ONLY_AUDIT (an audit then; its follow-up fixes are counted since 2026-11-20), MMAPLAZY_PROPERTY_TEST_PILOT (the method found no defect; a deliberately broken kernel was the control), EXT3_EXT4_IMPLEMENTATION (a feature record). Fix-shaped commits with no archive doc to cite, so uncounted: `62a4d766` herd (`enable` copied instead of linking, so an edited config did nothing until a disable and enable; `start` ran the previous config; no `reload`; recorded in `userspace/herd/README.md`'s roadmap) and `e6fbd10c` (that roadmap). The signalfd, private-namespace, procfs (`ns`, `mountinfo`, `fdinfo`, `uid_map`), netlink, `capset` and per-mount `st_dev` commits add missing features and are not bugs.

Also scanned 2026-11-20 (`ecosystem-demo-stage1`, 39 commits: the box-0 policy follow-up, the merge gate, the ecosystem demo stages 1-2, Denver box wiring). Counted above: BOX0_ONLY_AUDIT's follow-up (Containers, 8 bullets), AKUMA_ECOSYSTEM_DEMO (the `getcpu` arm; Syscall / ABI) and EXEC_FROM_THREAD_DETACH (Scheduler). The tokio kernels' fixes (TOKIO_KERNELS_LOOPBACK_STARVATION, DENVER_BOX_WIRING) are in `TAOXICHUAN_BUG_FIX_LIST.md`. No counted fix: AKUMA_NESTED_BOXES, KERNEL_CONVERGENCE (proposals), DENVER_CODEX_TOOLS (a feature), MERGE_GATE_FIRST_RUN (findings; its fixes are the two tokio docs and the budget ratchet, `7ffa9165`, stale numbers rather than a defect). Fix-shaped commits with no archive doc, uncounted: `97b60eae` (sshd spun at ~3700 syscalls/s when idle in the cooperative loop; it blocks in `poll`; recorded as E5 in `proposals/FUTURE_WORK.md`), the demo image builder's JKS `cacerts` generation (a rig change), and the clippy rot fixes of `aadd4a76`/`4b508eb1`/`99300fe0` (the hook had never been installed; recorded in MERGE_GATE_FIRST_RUN). Also: DENVER_SCALA_CLI_CRASHES (2026-11-20, Scheduler & Process Management 3, Signals & Exceptions 1): the tokio kernels' execve from a non-leader thread, the first-run guard, the caller's stale root, and the fault-signal sigreturn's `rcx`/`r11`. Also scanned 2026-11-22 (the merge of C2, C3, C4, C7): counted AMD64_SOCKET_WAIT_STARVATION (Networking, 1) and AMD64_BOOT_EPOCH (Boot & Drivers, 1); AARCH64_TOKIO_SOCKET_PARK is in `TAOXICHUAN_BUG_FIX_LIST.md`. Uncounted: the C3 spawn-ring change (48 to 256 slots, a capacity limit with no archive doc; `2b6c71d3`) and the gateprobe stage/sent/served/echoed counters (a rig change).

Also scanned 2026-11-22 (the ecosystem demo's agent trials, `demo-trial-run`): counted TOKIO_EXEC_LEADER_SLOT_REUSE (Scheduler & Process Management, 1). AKUMA_ECOSYSTEM_DEMO_AGENT_TRIAL is a findings write-up and AKUMA_ECOSYSTEM_DEMO's stage-3 section a status note: no counted fix. The trial's rig changes (`ECO_HEADROOM_MB`, the apk relock, `agents.py`, `rework.py`, `judge.py`, `scalarun.py`) are not fixes.

Also scanned 2026-12-18 (`post-hanukkah-cleanup`: codex's code-mode host, the bluetooth `/dev/dsp` tap, Super+V paste). Counted above: PIPE_EPOLLOUT_EDGE_NEVER_REARMED (Networking, 2), SUPER_V_PASTE_ESCAPE_ORDER (Console & Terminal, 1) and one more bullet for CODEX_CODE_MODE_HOST_KEEPALIVE (Syscall / ABI, the amd64 `sched_*` getters), whose main subject is now fixed by the first. The bluetooth tap (`4bb0f6a5`) is a feature, not a fix.

Also scanned 2026-11-23 (`investigate-codex-code-mode-host`): counted GATE_AND_HOOK_TAKE_EVERY_CORE (Toolchain & Self-Hosting, 3: gate pinning, wpa dev opt-level, KVM for the Denver JVM gate); counted CODEX_CODE_MODE_HOST_KEEPALIVE (Syscall / ABI, 1: the `getrandom` zero-length `EFAULT`). The doc's main subject, the HTTP/2 keep-alive loss of code-mode sessions on the main kernel, is open and uncounted. `6fc768ca` (copy for the bootstrap page) is not a fix.

Also scanned 2026-12-01 (`kiosk-rs-fb`: kiosk-rs on `/dev/fb0` through wgpu, `/dev/input/kbd0`, fb0 regions and the herdr pointer, kami retired, yoga7 wifi on all cores, the Rust line counter). Counted above: NETLINK_POLL_SPIN (Syscall / ABI, 1), KIOSK_HERDR_POINTER (Boot & Drivers, 5) and YOGA_WIFI_ALL_CORES (Boot & Drivers, 2; the daemon stall and the AP's silence after a rejoin are open and uncounted). No counted fix: KIOSK_RS_WGPU_FRAMEBUFFER (a feature; its open items are flaky connectivity and ASCII art), AKUMA_YOGA7_POWER_WIFI_USERSPACE_REVIEW (a review; it proposes changes and makes none), KAMI and KAMI_HANDOFF_ROUND4/5 (kami's README and handoffs, moved into the archive when kami was removed). The kiosk's frame pacing (`f2e91c62`: the fake vblank timed from frame start, 42 -> 61 fps; the raster pool's spin) and `cc30fdc8`'s damage-only presents are performance work in the kiosk-rs and akuma-cli-wgpu submodules, recorded in `proposals/KIOSK_SPEEDUPS.md`, and not counted.

Also scanned 2026-12-01 (`yoga7-power-wifi`, merged into main as `94563890`: MT7925 beacon loss, the wifi command slot and reconnect policy, powersaved's device I/O). Counted above: AKUMA_YOGA7_POWER_WIFI_USERSPACE_REVIEW (Userspace Apps & Libraries, 7; its proposals landed, so the "no counted fix" in the paragraph above is superseded) and AKUMA_WIFI_MT7925 (Boot & Drivers, 4). The station's reconnect backoff and alternate-BSSID retries are a new policy, not a fix, and are not counted. The merge's one conflict (`mt7925_sta.rs`, main's deauth-before-rejoin and heartbeat over the branch's command slot) introduced no fix of its own.

Also scanned 2026-12-08 (closing `minor-adjustments`, 66 commits: Firefox in the yoga7 kiosk, bubblewrap 0.13, MicroPython with TLS, the unsafe-boundary rounds, yoga7 power, wifi and console). Counted above: SENDFILE_MISSING (1), SENDMMSG_MISSING (2), FIREFOX_MEMFD_SEALS (2), FIREFOX_PIPE2_NONBLOCK (2), GLYCIN_FD0_SO_PEERPIDFD (2), FIREFOX_FORKSERVER_CLONE_STACK (2), PDEATHSIG_IGNORED (1), FD_TABLE_SHOOTDOWN_DEADLOCK (1), UNSAFE_BOUNDARIES (1, the `OnceCopy` race), FIREFOX_KIOSK_PIPE_LEAKS (4), MEMFD_FTRUNCATE_SPARSE (3), EXT2_HTREE_INDEX_FLAG (1), AKUMA_YOGA7_MORE_IMPROVEMENTS (1, battery; its backlight and copy/paste sections are a check and a feature), MKDISK_BUSYBOX_LINK_COUNT (1), AKUMA_KERNEL_WASM_CORE_FORBID (2), BWRAP_013_OPENAT2 (2). Already counted before this pass: YOGA7_SLOW_BOOT_AND_CONSOLE_RESET, YOGA7_WIFI_PREFER_5GHZ, PYTHON_PIP_XATTR_ENOSYS, YOGA7_ALPINE_PURGE_AND_HELIX_VIM. MICROPYTHON_TLS_ON_AKUMA (1, the wasm kernel's `posix_spawn` clone; its `sendmmsg` is SENDMMSG_MISSING's). Zero fixes: FIREFOX_ON_AKUMA and CHROMIUM_ON_AKUMA (indexes of fixes counted elsewhere), AKUMA_NET_NIC_FORBID (unsafe removal, no bug), UNSAFE_PAGETABLE_LIFETIME_RESEARCH and WASM_KERNEL_TCC_RESEARCH (research), YOGA7_HX_ALLOC_FAILURES (open; only logging changed). Fix commits with no archive doc, uncounted: `8902cacd` (`SO_PEERPIDFD` without `sc-pidfd` broke the tokio runtime's build; the branch's own regression), `4ebe640e` (amd64 console write past 64 KiB answered `EFAULT`, now a short write), `2516c754` (fbcon: RIS clears every program mode), `2ddd5d20` (a shared address-space view keeps its page-table tree alive), `cdd84c01` (aarch64 self-tests read a terminated thread's slot after reuse), `c8b77cdf` (clippy).

Also scanned 2026-12-15 (`merge-2026-12-15`: `wifi-fixes-2`, `linux-tid`, `servo-boa`, `wasm-port-timeline`, `python-compat`). Counted above: WIFI_RX_STALL (Networking, 7), EXT2_DIRENT_OVERRUN_PANIC (VFS & Filesystem, 3), KERNEL_STACK_FRAMES (Boot & Drivers, 1) and DEVBOX_ISSUES' `PR_SET_KEEPCAPS` section (Misc, 1). No counted fix: SERVO_ON_BOA (the write-up), SERVO_KIOSK_YOGA7 (`linux-tid` is a feature over a deliberate tid design; its two wrong turns never landed), SERVO_ON_BOA_AKUMA and SERVO_BOA_RUSTPYTHON (results; the `mozjs_boa` shim fixes are in the servo fork). Fix commits with no doc, uncounted: `f4ad394f` (`amd64/mkdisk.sh` 404s on stale Alpine pins), `348ae172` (the amd64 `server` image did not build) and `edc109c8` (a fuzz test's size constant).

Also scanned 2026-12-26 (merging `lfm3-yoga`: the llama decode gap, the exit leak, SIGCHLD wait masks, the yoga7 thermal run, 2 MiB pages, anonfault/filefault default on). Counted above: LLAMA_DECODE_GAP_KVM_AND_AFFINITY (SMP & Locking, 2); already counted on the branch: AMD64_EXIT_GROUP_MEMBERS_LEAK, SIGCHLD_WAIT_MASK_WAKE, YOGA7_THERMAL_RUN, IDLE_TICK_BKL_CONVOY. No counted fix: AMD64_2MIB_PAGES_EVALUATION (measured, not built). The idle-mwait wake without an IPI (`72b32b53`), `/proc/bkl` and `/proc/cpuinfo` topology are capability and measurement, not fixes; the `orphans never reaped` item (FUTURE_WORK O3) turned out not to be a bug (`orphanprobe` passes).

Also scanned 2026-12-28. The claimed-RAM fork fix is already counted under CLAIMED_RAM_FORK_COW. LFM3_DECODE_SKIPPING_THEORY and LFM3_DECODE_TOKEN_CATALOGUE are research records. The Q6_K fallback, guess-table replacement, and server conversation-memory cap are fixes in the external llama.cpp tooling, and the server benchmark's wait reductions are in external meow tooling. No archive incident to count for the duplicate herd default supervisor guard, the denied SMU write returning `EPERM`, acceptance of upstream Clang's `hip-` bundle prefix, or the batch, undeferred and idle doorbell timing changes.
