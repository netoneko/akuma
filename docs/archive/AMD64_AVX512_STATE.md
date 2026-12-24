# amd64: AVX-512 advertised but not enabled, so ggml's `zen4` backend died with `#UD`

**Date:** 2026-12-24
**Scope:** `crates/akuma-fpu-amd64`, `crates/akuma-sched-amd64/src/{fx,machine,platform}.rs`,
`crates/akuma-kernel-amd64/src/{smp,boot,signal,sched,cpuinfo}.rs`, `crates/akuma-kvm-amd64/src/api/vcpu.rs`,
`crates/akuma-tokio-kernel-amd64/src/{child,faultsig}.rs`, `userspace/probes/amd64/avx512probe/`.
**Status:** fixed and verified on the yoga7 metal (2026-12-24, kernel `d9733f62`, see Verify). The boot gate and
`check_stack_frames.py` have not run (no QEMU or `llvm-objdump` on the yoga7), and the kernel that booted was built
with the yoga's unpinned rustc. Y7's own check passes: stock `llama-server` with every ggml backend present picks `zen4` and answers (Verify).

## Symptom

On the yoga7 (Ryzen AI 7 445, Zen 5), measured 2026-12-24 under Akuma `0.0.10`:

- `/proc/cpuinfo` lists `avx512f` (it passes cpuid through) and cpuid leaf 7 reports AVX-512F, BW and VL.
- `xgetbv(0)` returns `XCR0 = 0x7`: x87, SSE, AVX only. Leaf `0xD`.0 `EAX = 0x2e7` says the part could save opmask,
  `ZMM_Hi256` and `Hi16_ZMM` (bits 5-7) and PKRU.
- One `vpxord zmm0, zmm0, zmm0` in a forked child: `[Fault] #UD invalid opcode (ring 3, no handler)`, the child
  dies with SIGSEGV (no SIGILL handler installed: `idt.rs`'s fallback).
- gym's `speed` run with ggml's `libggml-cpu-zen4.so` loaded died at once, exit 139, 0 output rows, the same `#UD`
  in the kernel log (gym `docs/runs/20261224T172519Z-avx512-zen4-repro-17876.md`). This is the 2026-12-11 failure
  of Alpine's `llama-server` ([`LLAMA_CPP_PORT_REMOVAL.md`](LLAMA_CPP_PORT_REMOVAL.md)), still there.

## Cause

`smp::enable_xsave` set `XCR0` to a constant `0b111`, and every save area (`FxArea`) was 832 bytes, the AVX image.
ggml, like other runtime-dispatching libraries, picks a code path from cpuid leaf 7 without asking `xgetbv`; with
AVX-512 state off in `XCR0`, the first `zmm` or `k` instruction is `#UD`. The kernel advertised what it had not
enabled.

## Fix

- **`XCR0` from cpuid.** `akuma_fpu_amd64::choose_xcr0`: `XCR0_AVX`, plus `XCR0_AVX512` (bits 5-7, which the SDM
  allows only all together) when leaf 7 has AVX-512F and leaf `0xD`.0 `EAX` has all three components. PKRU stays
  off. After `xsetbv`, leaf `0xD`.0 `EBX` is the image size for the value set; `fits` refuses anything over
  `XSAVE_MAX_SIZE` and the BSP then falls back to AVX only. APs copy the BSP's `XCR0` (`enable_xsave_ap`) instead
  of deciding again.
- **The image size is a boot fact, not a constant.** The standard (non-compacted) layout differs by vendor: on this
  Zen 5, opmask is at 832, `ZMM_Hi256` at 896, `Hi16_ZMM` at 1408, 2,432 bytes in all; Intel keeps MPX's two slots
  and ends at 2,688. `akuma_sched_amd64::set_xsave(xcr0, len)` records both, `xsave`/`xrstor` take `xcr0()` as
  their mask, and `image_len()` is what a frame carries.
- **Areas are `FxBuf<N>`.** `FxArea` (2,688, the widest standard layout) for slots and the heap; `FxAreaAvx` (832)
  for taoxichuan, which saves with `fxsave` and never enables AVX-512, so its frames and stack use are unchanged.
  A save or restore through an area smaller than `image_len()` panics instead of overrunning it.
- **No 2.6 KB on a kernel stack.** The first build put `FxArea`s on 32 KiB, guard-less kernel stacks:
  `signal::build_frame` 2,352 → 3,456 bytes of frame, `sys_rt_sigreturn` 3,072, KVM `run_inner` 2,288 → 4,032,
  `Vcpu::new` 2,944 (GNU objdump prologue `sub`s; `llvm-objdump` is not on the yoga, so `check_stack_frames.py`
  did not run there). Now signal delivery and `rt_sigreturn` use a per-slot `Machine::sig_fx` (not `Machine::fx`:
  a switch during the user copy saves the live registers over `fx`); the vCPU keeps host and guest areas in one
  heap `Box<[FxArea; 2]>`, reset in place; `prepare_task_slot` resets `fx` in place. All four functions measured
  under 1 KiB afterwards, smaller than before the change.
- **Signal frames.** Both kernels write and read `image_len()` bytes at `fpstate` (`uaccess::{write,read}_bytes`),
  and the alternate-stack footprint is computed from it. `sanitize` masks `XSTATE_BV` with the `XCR0` in force.
  A frame on an AVX-512 machine is about 3 KiB (2,432 + 64 + `rt_sigframe` + 24), still under the boot suite's
  4 KiB footprint check, but above musl's 2 KiB `MINSIGSTKSZ`: a handler on so small an alternate stack is
  declined, as it would overflow on Linux.

Costs: `.data` grew by about 1.4 MB (512 slots × the larger `fx`, plus `sig_fx`); each context switch on an
AVX-512 machine saves up to 2,432 bytes instead of 832; not measured.

## Verify

On the yoga7, booted with the new kernel:

```sh
gcc -static -O2 -mavx512f -pthread -o avx512probe userspace/probes/amd64/avx512probe/avx512probe.c
./avx512probe            # expect XCR0=0xe7, xsave size=2432, then PASS (exit 0)
```

On the old kernel it reports `FAIL 1: AVX-512F advertised but XCR0 leaves its state off` (exit 1), measured
2026-12-24. Then the original workload: gym's `speed` with `GYM_CPU_BACKEND=.../libggml-cpu-zen4.so` must complete,
and stock `llama-server` with every ggml backend present must answer (Y7's closing check). The self-test kernel's
signal checks include `signal: the FPU image is the size the save writes`.

**Measured on the yoga7, 2026-12-24**, booting `d9733f62` (`no-tests,yoga7`, built on the yoga with rustc
`1.101.0-nightly (ea137335b 2026-10-05)`, not the pinned `nightly-2026-09-19`; written to the ESP from Akuma with
`mount -t vfat`, the first real-ESP write by `akuma-vfat`, read back identical after a remount):

- `avx512probe`: `XCR0=0xe7 xsave size=2432`, then `PASS` with its defaults (24 threads × 200 rounds) and with
  48 threads × 20,000 rounds (15.6 s on 12 CPUs, so threads were preempted mid-spin), plus 100 signals whose
  handler overwrote every `zmm` and `k` register. No `#UD`, `#GP` or panic in the kernel log.
- gym's `speed` with ggml's `zen4` backend, which died at once before: completes. Interleaved against the `haswell`
  (AVX2) backend on this kernel, Qwen3.5-0.8B Q4_K_M, prefill is 23-44 % faster at 1, 4, 8 and 12 threads and decode
  within ±4 % (gym `docs/akuma.md` § AVX-512).
- Y7's check: stock `llama-server` 1.1.1 (Alpine, `/root/llama-root`) run from the directory holding every
  `libggml-cpu-*.so` logged `loaded CPU backend from …/libggml-cpu-zen4.so`, reached `listening` about 3 s after
  start and answered `/completion` ("The capital of France is" → " the capital of which countries?…", prompt
  45 tok/s, generation 33 tok/s, 4 threads).

## Open

- The boot gate (`scripts/gate.py`, QEMU/Firecracker under TCG, AVX-only) on the workstation, since the yoga has
  no QEMU, and a pinned-toolchain build of the branch booted on the yoga.
- An apparent `llama-server` load stall seen first was the test harness: its waits were Perl's
  `select(undef,undef,undef,0.5)`, which returned at once on Akuma, so the server was killed ~2 s into loading
  ([`SELECT_NFDS0_NO_SLEEP.md`](SELECT_NFDS0_NO_SLEEP.md), fixed on its own branch).
- `check_stack_frames.py` on the workstation's images, to confirm the frame numbers above with `llvm-objdump`.
- No `_fpstate.sw_reserved` magic (`FP_XSTATE_MAGIC1/2`) in signal frames, as before; a program that walks the
  extended state through it would not find the AVX-512 components' size there.
- KVM guests still see no XSAVE (`cpuid::filter`); their `zmm` state is only what the host's `xsave` carries.

## Background

- [`LLAMA_CPP_PORT_REMOVAL.md`](LLAMA_CPP_PORT_REMOVAL.md): the 2026-12-11 `#UD` in Alpine's `llama-server`.
- [`AKUMA_AMD64_UD_CRASH_CONTAINMENT.md`](AKUMA_AMD64_UD_CRASH_CONTAINMENT.md): why a ring-3 `#UD` kills only the process.
- [`AKUMA_GENTOO_PORTAGE_CRASH.md`](AKUMA_GENTOO_PORTAGE_CRASH.md): the same mistake one leaf-7 bit earlier (AVX).
