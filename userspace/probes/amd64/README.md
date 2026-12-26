# userspace/probes/amd64

Guest programs for the amd64 bring-up target (`amd64/`, package `akuma-amd64`).

These are **not** members of the `userspace/` cargo workspace and have no
`Cargo.toml`. Each is a single `.rs` file compiled straight by `rustc` from
`crates/akuma-kernel-amd64/build.rs`, linked with `user.ld`, and embedded in the kernel image with
`include_bytes!` — because the amd64 kernel has no disk driver yet, so there is
nowhere to *put* a binary it could open by path.

```
userspace/probes/amd64/user.ld                    shared link script: ET_EXEC at 0x40_0000, page-aligned segments
userspace/probes/amd64/hello/hello.rs             the ELF loader's probe
userspace/probes/amd64/fdprobe/fdprobe.rs         the descriptor table's probe
userspace/probes/amd64/threadprobe/threadprobe.rs clone(CLONE_VM)+futex, raw — a boot check
userspace/probes/amd64/killprobe/killprobe.rs     a threaded process for the boot suite to SIGKILL
userspace/probes/amd64/isoprobe/isoprobe.rs       can one process read another's memory? fork+exec real processes; `scripts/run_isolation_probe.sh` runs it as init and reads the verdict
userspace/probes/amd64/sigregs/sigregs.rs         do rcx/r11 and the SSE/AVX file survive a tick-time and a fault-time signal? — a boot check
userspace/probes/amd64/ruststd/ruststd.rs         **the odd one out** — see below
userspace/probes/amd64/run_all/run_all.c         C, not built by build.rs: runs a list of probes as `init` with framed banners (musl-static, built by hand — see its header)
userspace/probes/amd64/qemuprobe/qemuprobe.c     C, not built by build.rs: the /dev/kvm calls QEMU makes, with QEMU's arguments, and a small guest through each exit and interrupt path (`x86_64-linux-musl-gcc -static -O2 -pthread -o qemuprobe qemuprobe.c`; runs on Linux KVM as the reference and on Akuma, docs/archive/QEMU_KVM_ACCEL.md)
userspace/probes/amd64/wakelat/wakelat.c         C, not built by build.rs: how late a thread pinned to a core wakes from a 1 ms sleep and from an eventfd written on core 0 (`wakelat CORE`; docs/archive/QEMU_KVM_ACCEL.md § 6)
userspace/probes/amd64/avx512probe/avx512probe.c C, not built by build.rs: is AVX-512 state on (`XCR0`), and do zmm0-31 and k0-7 survive yields, preemption and a clobbering signal handler? (`gcc -static -O2 -mavx512f -pthread -o avx512probe avx512probe.c`; docs/archive/AMD64_AVX512_STATE.md)
userspace/probes/amd64/slirpsock/slirpsock.c     C, not built by build.rs: the socket calls libslirp (QEMU's user network) makes that Akuma got wrong, `MSG_ERRQUEUE` and zero-length `send`/`recv` (docs/archive/MSG_ERRQUEUE_ATE_DATAGRAMS.md)
userspace/probes/amd64/gpuprobe/gpuprobe.c       C, not built by build.rs: `/dev/gpu0` for the userspace GPU driver - INFO, the register BAR, the IP discovery table at the top of VRAM, and the refusals (`x86_64-linux-musl-gcc -static -O2 -o gpuprobe gpuprobe.c`; proposals/AMDGPU_COMPUTE.md phase 1)
userspace/probes/amd64/gpupeek/gpupeek.c         C, not built by build.rs: read GPU registers through `/dev/gpu0` (BAR5 mapped `PROT_READ`, never writes) - `gpupeek psp` prints the PSP mailbox, `gpupeek <dword>...` any register (`x86_64-linux-musl-gcc -static -O2 -o gpupeek gpupeek.c`; docs/archive/AMDGPU_DRIVER_LOG.md)
```

## `ruststd` is not like the others

It is an ordinary Rust binary — `println!`, `Vec`, `std::thread` — for
`x86_64-unknown-linux-musl`, linked static-PIE against a **real musl** and a
real `std`. Everything above is `#![no_std]` against `x86_64-unknown-none`.

That difference is its whole purpose. The code that decides whether `rustc` can
run here executes *before `main`* — `__libc_start_main`, the static-PIE
self-relocation, `__init_tp`, `std::rt::init` — and no hand-rolled probe
reproduces it. It is what found that `clone`, not futex, was the wall
(`docs/archive/AKUMA_AMD64_RUST_STD.md`).

Consequences, all of them deliberate:

- **`mkdisk.sh` builds it, not `build.rs`**, and it is staged onto the disk
  rather than `include_bytes!`d — 600 KiB is a guest program, not a self-test
  fixture. Run it with `INIT=/bin/ruststd`.
- **It is best-effort.** The build host is Apple Silicon, so `cc` is Apple clang
  and cannot emit ELF; `x86_64-linux-musl-gcc` (Homebrew `musl-cross`) can. A
  tree without it still gets a bootable image, minus this probe.
- **It prints as well as exiting.** The convention below — report through the
  exit status — assumes the program finishes. This one exists to find out where
  it *stops*, so each stage announces itself first and the status counts the
  stages that completed.

`threadprobe` is the raw counterpart, and follows every convention below: when
both fail, the difference between them is the diagnosis — `threadprobe` failing
means the syscalls are wrong, only `ruststd` failing means musl wants something
`threadprobe` does not ask for.

The rest of `userspace/` is a different world: those link against `libakuma` and
musl, target `aarch64-unknown-linux-musl`, and are built by `userspace/build.sh`
onto an ext2 image. Nothing here shares code with them yet. When the amd64 target
grows a filesystem, that is the direction to converge — not the other way.

## Why `x86_64-unknown-none` and not `x86_64-unknown-linux-musl`

The programs make raw Linux syscalls and link nothing. `-none` needs no musl
sysroot on the build host, which matters because the kernel is cross-built from
an Apple Silicon machine; the resulting ELF is an ordinary static ELF64 either
way. The moment one of these wants a libc, that choice has to be revisited.

## Adding one

Write `userspace/probes/amd64/<name>/<name>.rs`, then add
`build_user_program(&dir, "<name>")` to `crates/akuma-kernel-amd64/build.rs`. The build script
exports the path as `USER_<NAME>_ELF`; the kernel reads it with
`include_bytes!(env!("USER_<NAME>_ELF"))`.

A program reports what it checked through its **exit status**, not through
`write`: the kernel's self-test compares that status against a value computed in
`crates/akuma-kernel-amd64/src/usermode.rs`, so a wrong load fails the boot instead of scrolling
past. See the table at the top of `hello/hello.rs`.
