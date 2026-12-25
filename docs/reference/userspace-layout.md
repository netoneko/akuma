# Userspace Layout

**Grade: B** (verify behaviour) — accurate as of 2026-09-04; drifts whenever a
member is added/removed from `userspace/` without this doc being updated.

Current-state index of `userspace/` top-level members (musl libc ELF binaries
and libraries, built by [`userspace/build.sh`](../../userspace/build.sh) via
`userspace/Cargo.toml`). For build mechanics see
[`build-system.md`](build-system.md#userspace-build); for docs on individual
binaries see [`../userspace/`](../userspace/) (covers the ones with dedicated
pages — not every member has one).

### Binaries, not scripts

New resident services are **dedicated binaries in `userspace/`, supervised by
herd** — not shell scripts. This is a design choice, made twice on purpose:
`klogd` replaced `etc/ryzen/klog.sh` (a busybox loop that cost three process
spawns every 5 s on a box whose characteristic bug was "a spawn went
missing"), and `powersaved` was born a binary rather than growing out of one.
A script that "just" loops accumulates parsing, quoting and restart semantics
that only work by luck, cannot be host-tested, and rot in an overlay
directory nobody treats as code. A binary gets the house split for free:
pure policy in a `--lib` half with host tests, effects in a thin `main`,
config as argv, and one file on `/bin` that herd restarts by the same rules
as every other service. The `.sh` files still living under
`overlays/*/rootfs/etc/` predate the rule and are the migration backlog, not
the pattern to copy.

| Member | Purpose |
|---|---|
| `libakuma` | Core Rust syscall wrapper library — foundation for all native userspace binaries |
| `libakuma-tls` | TLS 1.3 client connections for userspace programs |
| `herd` | Process supervisor — background services, auto-restart, config in `/etc/herd/` |
| `klogd` | Kernel-log daemon (amd64/ryzen): the `syslog(2)` ring to `/var/log/ryzen/klog-N.{dmesg,all}` every 2 s, atomic-rename so a hang leaves the last complete copy. Replaced the `klog.sh` busybox loop — the first of the "binaries, not scripts" conversions |
| `powersaved` | Power-saving daemon (amd64): `/proc/power`'s `idle_ms=` once a second, the idle-dim staircase written to `/dev/power` as `dim=<pct>`; a keystroke restores 100 %; caps CPPC (`cppc_max=`) on the charger and runs the fans at full from 97 °C. Also builds `powerbar`, herdr's status-bar line (battery, package watts, hottest core, fans), and `powerstat`. Pure policy host-tested in the `--lib` half. [`../../userspace/powersaved/README.md`](../../userspace/powersaved/README.md) |
| `vol` | The speaker volume (amd64): `vol`, `vol 60`, `vol +10`, `vol pcm 80`, through the kernel mixer's `/dev/mixer` (OSS `SOUND_MIXER_*` ioctls; needs a `sound` kernel). Argument parsing and output are host-tested (`cargo test -p vol --lib --no-default-features`). yoga7's `cycle.py` ships it at `/bin/vol`. |
| `copypaste` | `wl-copy`, `wl-paste`, `herdr-paste` (amd64): a file-backed userland clipboard for the console, which has no compositor. herdr and hx use it through `WAYLAND_DISPLAY=akuma-console`, and Super+V in herdr pastes. [`../../userspace/copypaste/README.md`](../../userspace/copypaste/README.md) |
| `wifi` | Wifi manager (amd64): known networks in `/etc/wifi/<network>`, the kernel's `/dev/wifi0`, `wifi auto` as a herd service. No supplicant — the kernel does WPA2. [`../userspace/wifi.md`](../userspace/wifi.md) |
| `box` | Container manager: `box run` (Docker images on an overlay root), `box pull`, `box build` (Dockerfiles; `commit`/`save`/`tag`/`rmi`), `box open/close/ps/inspect` |
| `meow` | In `devtools/` (submodule). AI coding assistant — LLM chat client with filesystem/network tool calling |
| ~~`nca`~~ | **Retired 2026-11-09** in favor of goose: `userspace/nca` and the `native-cli-ai` submodule are gone. History: `docs/archive/NCA_*.md` |
| `sshd` | Userspace SSH server, plus a companion SSH client (`ssh`, a second `[[bin]]` in the same package) |
| `paws` | Minimal first-party shell (pure `libakuma`, 8 RO-mapped pages vs busybox's 265). Today it is **`sshd`'s rescue shell**: `sshd`'s default `emergency-paws` feature retries `/bin/paws` once when the configured shell cannot be spawned, and amd64 images build `sshd` with `builtin-paws`, which runs paws *inside* `sshd` when exec itself is broken, so a box with a bad disk can still be rebooted over ssh. `amd64/run-firecracker.sh` defaults `INIT=/bin/paws`. **Not busybox/ash compatible** — hand-rolled parser, fixed builtin list, no `exec`/`printf`/`test`, unreliable pipes and redirection; do not point shell scripts at it. It began as the login shell for the 4 MB `extreme` image (removed 2026-11-11); the page counts are in [`../archive/FPCACHE_UNDERSIZED_AT_LOW_RAM.md`](../archive/FPCACHE_UNDERSIZED_AT_LOW_RAM.md) |
| `httpd` | HTTP server |
| `tar` | Tar extraction and header **writing**. A **library** (`akuma_tar`) that `box` links for layer extraction (`extract`) and layer creation (`write`), plus a thin `/bin/tar` CLI. Header parsing/encoding (`format.rs`, `write.rs`) is host-testable |
| `scratch` | In `devtools/`. Minimal Git client (Git Smart HTTP) — was removed then reverted; see `docs/archive/TRIM_FAT_PART_2.md`'s "Removed: scratch" section, which predates the revert |
| ~~`llama.cpp`~~ | **Removed 2026-12-11** in favour of Alpine's `llama.cpp` package (edge/community: `apk add llama-server llama-cli`). The amd64 kernel enables AVX-512 state where the CPU has it ([`../archive/AMD64_AVX512_STATE.md`](../archive/AMD64_AVX512_STATE.md)), so every ggml backend may stay installed. History: [`../archive/LLAMA_CPP_PORT_REMOVAL.md`](../archive/LLAMA_CPP_PORT_REMOVAL.md) |
| `rumpkernel` | NetBSD rump kernel port — real network stack (DHCP/HTTP/HTTPS) |
| `wavplay` | Streams a WAV file to `/dev/dsp` (VirtIO-sound); fixed-footprint, file-backed |
| `wavrec` | Records `/dev/dsp` to a WAV (`-r`, `-c`, `-d`, `-p` to `ppoll` first); prints frames, peak and a zero-crossing frequency |
| `forktest` | Go fork/clone stress-testing harness; `forktest/c_stress/` holds pure-C musl-static control binaries (mmap/fault/futex/thread-spawn probes) used to disambiguate kernel bugs from Go-runtime bugs |
| `hiss` | New/WIP crate, not yet a `userspace/Cargo.toml` workspace member — audio-related, reuses `wavplay`'s playback logic |
| `echo2`, `elftest`, `hello`, `stackstress`, `termtest`, `allocstress` | Small repro/stress/example programs (echo loop, ELF-load + subprocess-spawn check, long-running argv/streaming test, exception-stack-overflow stress, terminal-attribute test, allocator-stress test) |
| `nettest` | Guest-side **network** client probes for the delayed-first-byte hunt (`docs/archive/SOCKET_DELAYED_FIRST_BYTE_HANG.md`): `nettest` (libcurl), `nettest-std` (`std::net` + `poll(2)` + sync rustls) and `nettest-reqwest` (tokio + hyper + reqwest — nca's stack). Not a workspace member; musl `std` binaries built by `nettest/rust/build-musl.sh` into `bootstrap/bin` |
| `ncaprobe` | Guest-side **async-subprocess / epoll / tty** probes for the child-process hang (`docs/archive/TOKIO_PIPE_EPOLL_HANG.md`): `tokio`, `eofedge`, `epoll`, `cross`, `fds`, `waitid`, `raw`. Like `nettest`, a musl `std` binary (built by `ncaprobe/build-musl.sh`) rather than a `libakuma` one — the point is to exercise the real `pipe2`+`posix_spawn`+`epoll`+`pidfd` path, and to run the **same binary** under Docker on Linux as an A/B control |
| `tokioprobe` | The smallest "does tokio work on this kernel" check, instead of running goose: a multi-thread tokio runtime that runs `uname -a` through `tokio::process` and fetches `https://akuma.sh/` with reqwest + rustls, each step timeout-bounded, ending in `RESULT PASS`/`RESULT FAIL`. A static musl `std` binary like `ncaprobe` (own workspace, `build-musl.sh`; `ARCH=x86_64` for amd64/Taoxichuan). [`../../userspace/probes/tokioprobe/README.md`](../../userspace/probes/tokioprobe/README.md) |
| `fpcprobe`, `shareprobe` | Premature-free race probes (`docs/archive/MAPPED_PAGE_PREMATURE_FREE_FIX.md`): file-page-cache invalidate/evict-vs-mmap races with pattern verification (`fpcprobe`, pass `norename` to exclude the fd path-identity bug), and fork/CoW share-without-inc races over 2-page anon regions (`shareprobe`). Verdict lines `ALL PASS` / `CORRUPTION events=N`; a `0xFEEDFACE…` qword in a report is quarantine poison naming its frame |
| `ext2probe` | ext2 file-op throughput benchmark (`docs/archive/EXT2_PERFORMANCE_AUDIT.md`): times create/seq-write/seq-read/list-dir before and after a large synthetic create-then-mass-delete tree (`rm -rf`-shaped), to test whether ordinary fs ops regress afterward. `ext2probe [stress_files_per_dir] [stress_dirs]` (default 200×16 = 3200 files). Verdict line `REGRESSION` / `NO REGRESSION` (>=20% slower on any op) |
| `futexprobe` | C-only. `futex_op_cost` — per-op cost of `futex(2)`, six arms that all return **without parking** (so it measures decode + waiter-table work, not the scheduler). Built for both kernels from one source, like `ext2probe/c/read_syscall_cost.c`. Before/after gate for `src/syscall/sync.rs` and `crates/akuma-syscalls-sync` changes; driver `scripts/benchmarks/futex_op_ab.py`, arm runner `scripts/benchmarks/futex_ab_run.sh` |
| `epollprobe` | C-only. `epoll_op_cost` — per-op cost of the epoll/poll/select family, seven arms that all return **without parking** (so it measures the readiness map, the interest-list walk, the edge decision and the fd-set marshalling, not the scheduler). Built for both kernels from one source, and it emits `futex_op_cost`'s line format on purpose so the arm-agnostic driver `scripts/benchmarks/futex_op_ab.py` runs it unchanged (`--exe`). Before/after gate for `src/syscall/poll.rs` and `crates/akuma-syscalls-poll` changes; arm runner `scripts/benchmarks/epoll_ab_run.sh`. The *correctness* half is `epollops` in `userspace/probes/forktest/c_stress/`, run by `scripts/epoll_suite.py` |
| `memprobe` | C-only. `mem_op_cost` — per-op cost of the memory family, nine arms that all return **without faulting** (an arm that demand-pages measures the fault path and the PMM, whose variance swamps a decode change). Emits `futex_op_cost`'s line format so the arm-agnostic driver `scripts/benchmarks/futex_op_ab.py` runs it unchanged (`--exe`). Takes a third argument, `hostile` (default 1): `0` skips the two arms that a **pre-2026-08-29 kernel cannot survive** — `mmap(len=-1)` and `madvise(len=-1)` were unbounded kernel loops, so a baseline A/B arm must be able to opt out. Before/after gate for `src/syscall/mem.rs`, `crates/akuma-syscalls-mem` and `crates/akuma-mmap`; arm runner `scripts/benchmarks/mem_ab_run.sh`. Ships a second binary, `mem_fault_cost`, whose arms all **do** fault or allocate — `plan()`'s lazy-vs-eager outcomes, demand paging (translation faults), `brk` growth, and CoW (permission faults) — each reported as a **bracket** (two page counts subtracted, so mmap/munmap/fork/exit cancel). The two are split on purpose: the PMM's variance would swamp a decode measurement. `build.sh --push-lima fc` puts the **same static binary** on an aarch64 Linux VM, which is how the Akuma-vs-Linux column in `syscalls/mem.md` is produced — identical code, only the kernel differs (report ratios, not ns: the two run under different hypervisors). The *correctness* half is the ten probes in `userspace/probes/forktest/c_stress/`, run by `scripts/mem_suite.py` |

### Building probes for the Taoxichuan (amd64 guest) — verified 2026-10-27

- **Rust probes** (`nettest/rust/{connect,stdlib,reqwest,unixsock}`): `cargo build --release --target x86_64-unknown-linux-musl`; no Docker (see `userspace/probes/nettest/README.md`). Only the libcurl `nettest` uses a container.
- **C probes on the Mac:** `x86_64-linux-musl-gcc` is installed beside the aarch64 one; `memprobe/c/build.sh` and `ext2probe/c/build.sh` build both architectures (x86_64 into `x86_64/`); `futexprobe` and `epollprobe` scripts are aarch64-only today.
- **C probes on the Akuma box itself:** `gcc` (Alpine 15.2.0, native x86_64 musl), `tcc` and `make` are installed. `. /etc/akuma-dev.env; gcc -static -O2 -o X X.c` works (a 151 KB static probe compiled and ran 2026-10-27). **Without the env file `gcc` fails with `cannot execute 'cc1'`.** `linux-headers` (7.0.0-r1) was installed on the box 2026-10-27 at the owner's request, ahead of the cargo work and possibly git; `/usr/include/linux/futex.h` and `fb.h` exist. A fresh box needs `apk add linux-headers` once (with `. /etc/akuma-dev.env` sourced).

### `userspace/probes/` — kernel probes

Everything that tests or measures the kernel rather than being part of the system: the
probes and stress programs in the table above (`forktest`, `nettest`, `ncaprobe`,
`tokioprobe`, the `*probe` crates and C programs, `echo2`, `hello`, `allocstress`,
`stackstress`, `elftest`, `termtest`), plus `abiprobe`, `jitprobe`, `seccomp_probe`,
`vfatprobe` and `embed-tls-host` (which runs `libakuma-tls`'s handshake on the development
host, to tell a TLS bug from a guest-socket bug). The Rust ones that use `libakuma` are
`userspace/` workspace members as `probes/<name>`; the musl `std` ones are their own
workspaces with a `build-musl.sh`. Moved here 2026-12-11.

### `userspace/devtools/` — developer tools

Not shipped as part of the system. `cloc/` (`akuma-cloc`, the Rust line counter) is the only
member of the folder's own Cargo workspace of host programs: build it with
`--manifest-path userspace/devtools/Cargo.toml --target <host triple>` (without `--target`,
`userspace/.cargo/config.toml` selects musl). `scratch/`, the minimal git client, runs on
Akuma and is built by the `userspace/` workspace (`devtools/Cargo.toml` excludes it). `meow/`
(submodule) is its own workspace, built by `userspace/build.sh --meow-only`. `cloc` —
see
[`../../userspace/devtools/README.md`](../../userspace/devtools/README.md) and
[`crate-safety.md`](crate-safety.md) § "Not enforceable, and why".

### `userspace/probes/amd64/` — a different world

Not in the table above and not a workspace member. `userspace/probes/amd64/<name>/<name>.rs`
holds single-file guest programs for the **amd64** bring-up target: `#![no_std]`,
raw Linux x86_64 syscalls, no `libakuma`, no musl, no `Cargo.toml`. Each is
compiled straight by `rustc --target x86_64-unknown-none` from `crates/akuma-kernel-amd64/build.rs`,
linked with `userspace/probes/amd64/user.ld` at `0x40_0000`, and embedded in the amd64
kernel image with `include_bytes!` — that target has no disk driver, so there is
nowhere to put a file it could open by path.

`hello` is the ELF loader's probe. See
[`../../userspace/probes/amd64/README.md`](../../userspace/probes/amd64/README.md) for how to
add one, and `docs/archive/AKUMA_FIRECRACKER_AMD64.md` §3.18 for why it exists.

Removed members (documented in `docs/archive/`, kept for historical
reference): `quickjs`, `needle-server`, `crush`, `stdcheck`, `top`, `stp_test`,
`sqld`, `doom`, `xbps` — see `docs/archive/TRIM_FAT_PART_2.md` and
`docs/archive/TRIM_FAT_PART_3.md`.
