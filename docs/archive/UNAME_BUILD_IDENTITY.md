# `uname` named a removed feature, and the kernels disagreed (2026-12-09)

**Stability: A**: fixed and verified on the wasm kernel (live output) and in every kernel binary the merge gate built.

## Symptom

Tagging `v0.0.10`, the user asked what `uname` says, and every kernel said something different and partly wrong:

| Kernel | `uname -a` before |
|---|---|
| main kernel, amd64 | `Akuma akuma 0.0.9 2ddd5d20-release-smp-shared x86_64` |
| main kernel, AArch64 | `Akuma akuma 0.0.9 <sha>-release-smp-shared aarch64` |
| wasm kernel (live.akuma.sh) | `Akuma akuma 0.0.9 ee66efe0-release-wasm64 aarch64` |
| Denver (Taoxichuan, Shanghai alike) | `Linux denver 0.1.0-8dc2dbcc-denver 8dc2dbcc-release x86_64` |

The tag itself was cut with the workspace still at `0.0.9`: nothing tied the release in `Cargo.toml` to the tag.

## Cause

Three separate things, all in the build identity:

1. **The profile suffix was made up from features.** `akuma-syscalls-glue/build.rs` named the build
   `release-smp-shared` when `bkl-smp` was on, `release` otherwise, and `extreme-size` at opt-level `z`. `smp-shared` was
   removed on 2026-11-11 (every build is SMP), so every main kernel advertised a feature that no longer exists; the tokio
   kernels, built without `bkl-smp`, said `release`; and nothing looked at cargo's profile, so a debug build said
   `release` too. The wasm kernel did not use that derivation at all: its `build.rs` hard-coded `release-wasm64`.
2. **The tokio kernels had their own release.** `akuma-tokio-kernel`'s `entry!` passed the platform crate's
   `CARGO_PKG_VERSION` (`0.1.0` for all three), and the kernels registered `<version>-<sha>-<name>` as the release and
   `Linux` as the system name ([`TAOXICHUAN_UNAME_SAYS_AKUMA.md`](TAOXICHUAN_UNAME_SAYS_AKUMA.md)), so the commit
   appeared twice and the release was not Akuma's.
3. **A probe could never match.** `denver/probe-faultname.sh` checked the rig with `case "$out" in 0.1.0-*-denver)`, a
   whole-string pattern against a `uname -a` line that starts with the system name, so the identity step could only fail.

## Fix

- `akuma-build-identity` emits `AKUMA_BUILD_ID` beside `AKUMA_GIT_SHA` and `AKUMA_KERNEL_VERSION`: the commit for a
  release build, `<sha>-<profile>` otherwise (`<sha>-debug`, `<sha>-extreme-size`). `profile_suffix(PROFILE, OPT_LEVEL)` is
  one host-tested function. Glue's own derivation and the wasm kernel's hard-code are deleted; `version::BUILD_ID`,
  glue's `UTSNAME`, the wasm `UTSNAME` and the wasm boot banner read it.
- The tokio kernels register `Akuma`, their package name as the node, glue's `RELEASE` and `BUILD_ID`. `Identity` and
  `Kernel::new` lost their `version`; the banners print `RELEASE` and `BUILD_ID`. Taoxichuan, Shanghai and Denver moved
  to the workspace version, `0.0.10`. This reverses the 2026-11-01 decision to answer `Linux` on those three, at the
  user's call: a program that branches on `uname -s` = `Linux` takes its non-Linux path there, as it always has on
  the main kernels.
- The scripts that matched the old string moved to the new one: `denver/probe-faultname.sh` (`Akuma denver *`),
  `denver/probe-getcpu.sh`, `denver/bookkeep.sh`, `scripts/kvm/goose/akuma_trial.sh` and `qwen_install_trial.py`.
- The workspace, `akuma-kernel-amd64` and the three platform crates are at `0.0.10`, and `v0.0.10` was re-cut on the
  merge.

Every kernel now answers `Akuma <node> <workspace version> <commit> <machine>`:

```
Akuma akuma 0.0.10 <commit> aarch64        main kernel (x86_64 on amd64), and the wasm kernel
Akuma taoxichuan 0.0.10 <commit> x86_64    Taoxichuan; shanghai and denver likewise
```

## Verified

- `akuma-build-identity` host tests: a release build is the bare commit, debug and extreme-size say so, a build with no
  profile is not called a release (6 pass).
- Wasm kernel, built from `d988af62` and booted in headless Chrome (`unkernel/poc/akuma/run-chrome.py`):
  `busybox uname -a` is `Akuma akuma 0.0.10 d988af62 aarch64 Linux` (the trailing `Linux` is busybox's own
  operating-system field); `-s`/`-n`/`-r`/`-v` are `Akuma`/`akuma`/`0.0.10`/`d988af62`; the boot banner is
  `Akuma 0.0.10 (d988af62), the wasm64 kernel: ...`.

- Merge gate (`scripts/gate.py --with-jvm`, branch head `1217737f`): PASS, every build and boot, the Denver JVM boot
  included. All 17 kernels it built carry `Akuma`, `0.0.10` and the bare `1217737f`, and none carries
  `release-smp-shared`, a `-release` suffix or a `0.1.0-` release.

## Background

- [`UNAME.md`](UNAME.md): the 2026-08-04 fix that made `release` and `version` build-derived.
- [`TAOXICHUAN_UNAME_SAYS_AKUMA.md`](TAOXICHUAN_UNAME_SAYS_AKUMA.md): the per-kernel identity this unifies.

## Release field changed (2026-12-09)

The same day, `uname -r` became `6.6.6-akuma-0.0.10` on every kernel by default (the `linux-compat` feature), because
glibc refuses to start under a release below its minimum Linux version:
[UNAME_LINUX_COMPAT_RELEASE](UNAME_LINUX_COMPAT_RELEASE.md). The rest of the identity above is unchanged.
