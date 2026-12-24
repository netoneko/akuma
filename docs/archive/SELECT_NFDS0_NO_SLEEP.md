# `select(0, NULL, NULL, NULL, &tv)` returned at once instead of sleeping

**Date:** 2026-12-24
**Scope:** `crates/akuma-syscalls-glue/src/poll.rs` (`pselect6_timeout_us`). Every kernel that serves `select` goes
through it: the main kernel's aarch64 `pselect6` (72) and amd64 `select` (23) and `pselect6` (270), and the amd64
tokio kernels (taoxichuan, shanghai, denver), whose x86_64 `select` 23 and `pselect6` fall through to
`akuma-syscalls-glue-amd64::dispatch`. All five build clean with the change.
**Status:** fixed and verified on the yoga7 metal (2026-12-24, see Verify); both kernels build clean under clippy
`-D warnings`. The aarch64 boot-suite check below has not run (no QEMU on the yoga7).

## Symptom

On the yoga7 (amd64, Akuma `0.0.10`), while checking whether stock `llama-server` could load Qwen3.5-0.8B, every
wait loop of the form `perl -e 'select(undef,undef,undef,0.5)'` between health checks returned in about 5 ms. A
"60 s" wait was about 2 s, the server was killed while still loading (log at `load_model`), and it looked like a hang.
It was not: waited for properly (`sleep`, or polling the log), the server loads in 3 to 17 s and serves completions.

A static C probe on the same machine:

```
select(0,NULL..,300ms)      r=0 took 0.000s
select(0,empty set,300ms)   r=0 took 0.000s
pselect6(0,NULL..,300ms)    r=0 took 0.000s
poll(NULL,0,300)            r=0 took 0.300s
ppoll(NULL,0,300ms)         r=0 took 0.300s
```

## Cause

`pselect6_timeout_us` began with `if nfds == 0 { return Ok(0); }`. Linux sleeps out the timeout, or until a signal,
or forever with a NULL timeout; `select` with no descriptors is the portable sub-second sleep (Perl's 4-argument
`select`, older C programs, some event loops' idle path). `ppoll` had had the same shortcut and lost it when musl's
`pause()` (`ppoll(NULL, 0, NULL)`) turned out to return at once; the amd64 kernel's `sys_select` doc comment listed
the `select` side as a known divergence.

## Fix

The early return is gone. The wait loop already handles an empty set: no interests, nothing ready, park to the
deadline, `TimedOut` writes 0-byte sets and returns 0; a signal returns `EINTR`; a NULL timeout blocks.

The aarch64 boot suite's `poll-bkl-drop` probe called `pselect6(0, NULL, NULL, NULL, NULL)`, which now blocks; it
passes a zero timeout, as its `ppoll` line already did, and a new check requires `pselect6(0, …, 30 ms)` to return 0
after at least 25 ms.

## Verify

Boot the aarch64 self-test kernel: `[Test] poll-bkl-drop` must pass. On amd64 metal, the probe above (any static C
program doing `select(0, NULL, NULL, NULL, &tv)`) must report about 0.300 s for the three `select` rows.

**Measured on the yoga7, 2026-12-24**, booting `8bdce2d6` (this branch merged into `amd64-avx512-state`,
`no-tests,yoga7`, built with the yoga's unpinned rustc `1.101.0-nightly (ea137335b 2026-10-05)`):

```
select(0,NULL..,300ms)      r=0 took 0.300s
select(0,empty set,300ms)   r=0 took 0.300s
pselect6(0,NULL..,300ms)    r=0 took 0.300s
poll(NULL,0,300)            r=0 took 0.300s
ppoll(NULL,0,300ms)         r=0 took 0.300s
```

and `time perl -e 'select(undef,undef,undef,0.5)'` takes 0.53 s real.

## Background

- [`CARGO_CANNOT_REACH_CRATES_IO.md`](CARGO_CANNOT_REACH_CRATES_IO.md): the last `select` divergence (`exceptfds`).
- [`AMD64_AVX512_STATE.md`](AMD64_AVX512_STATE.md): the work during which this was found.
