# Wasm: Akuma on unkernel

Current-state architecture of `crates/akuma-kernel-wasm`, the machine half that runs Akuma as a wasm64 module
on [unkernel](https://github.com/pithings/unkernel)'s software CPU. Proof of concept.

> **Stability: C (active risk).** One CPU, 16 processes scheduled round-robin without kernel stacks, a writable in-memory
> file system seeded from a boot archive. It runs static aarch64 programs, including ones that `fork`, pipe and
> `execve`, and Alpine's static `apk` installing a local package. No network, no dynamic linking. Treat every section under "Not done" as the real specification of
> what is missing.

## What it is

unkernel is Linux compiled to wasm; user space is unmodified aarch64 ELF, executed by **kwemu**, an EL0-only
software CPU linked into the kernel (`include/kw_emu.h` in the unkernel checkout, ABI 4). This crate replaces
Linux in that picture: Akuma is the kernel, kwemu is the CPU, and the same JS host (a console and a clock) runs
both. Akuma already speaks the Linux aarch64 syscall ABI and runs the same musl binaries, so no program changes.

There is no exception level, MMU or interrupt controller on this machine. `kw_run` replaces `eret` plus the
exception vector: it returns an event (`SVC`, page fault, budget, illegal instruction ...) and the loop in
`process.rs` is the vector. The kernel maintains the user page tables, in RISC-V **Sv48** layout (whatever the
guest ISA), that kwemu walks itself, and sets A/D bits on the fault kwemu raises (it never writes a PTE).

## Why wasm64

Akuma's address vocabulary (`VirtAddr`, `usize` in `akuma-mmap`, `akuma-mmu`, the syscall glue) is `usize` for a
*guest* virtual address. An aarch64 user address is 48 bits; on `wasm32` it does not fit, and
`akuma-primitives` already declares `usize` constants above 4 GiB. With memory64 `usize` is 64 bits and the
shared crates build unchanged. kwemu is itself a wasm64 object, and unkernel's own kernel is wasm64 (lowered to
memory32 afterwards for browsers without memory64; the lowering keeps i64 pointers, so a Rust wasm64 module
lowers the same way).

Verified 2026-11-25 with `cargo check -Zbuild-std=core,alloc --target wasm64-unknown-unknown`: `akuma-pod`,
`akuma-user-walk`, `akuma-syscalls-linux`, `akuma-syscalls-abi`, `akuma-fdtable`, `akuma-params`,
`akuma-primitives`, `akuma-vfs`, `akuma-ext2`, `akuma-syscalls`, `akuma-syscalls-mem`, `akuma-mmap`,
`akuma-user-space`, `akuma-cow`, `akuma-elf-exec` all compile. `akuma-elf` does not (it names `akuma-mmu`'s
per-architecture `UserAddressSpace`).

## Layout

`crates/akuma-kernel-wasm`, empty on every target but `wasm64`:

| Module | Owns |
|---|---|
| `kw` | The FFI to kwemu and the one place its storage is touched: `Regs`/`Event` (layouts asserted against the header), a safe `Cpu` (`run`, `set_pgd`, `flush_range`, `clear_reservation`). |
| `mem` | Guest "physical" RAM: a region of linear memory (`phys_base = 0`), bump frames, bounds-checked accessors. Safe functions over one stated check. |
| `sv48` | `AddressSpace`: Sv48 PTEs, demand-paged reservations, the fault path (populate / accessed / dirty), `copy_in`/`copy_out` by walking the tables. |
| `process` | One process's state (`Process`, `State`, `Wait`) and the loader (`akuma_elf_exec::program` + `stack::build_stack`), the `ProcessInfo` page at `0x1000` that native Akuma programs read their pid from. |
| `kernel` | The process table (16 slots), the round-robin scheduler and the `kw_run` event loop, `fork` (eager copy), `wait4`, `execve` (from the archive), `kill`, descriptor install/close/`dup3`. |
| `pipe` | 16 static 4 KiB pipes with reader/writer counts: `pipe2`, `read`, `write`, `dup`. |
| `tmpfs` | The file system: 4096 inodes in a static table (each with its name and parent: a directory is the inodes whose `parent` it is, so no hard links), file data in 4 KiB frames (12 direct, one indirect, one double-indirect; holes read as zeros), archive-backed files read in place until first written. No heap. |
| `rootfs` | The boot image: a ustar archive the host hands over (`akuma_rootfs_buf`), imported into the tmpfs at boot (directories made on demand, symlinks and hard links kept, `prefix` names joined). |
| `fs` | The file syscalls over the tmpfs: path resolution with symlinks (`walk`, 8 links deep), working directory, 64 descriptors per process; `openat` (`O_CREAT/EXCL/TRUNC/APPEND/DIRECTORY/NOFOLLOW/CLOEXEC`), `read`/`write`/`pread`/`pwrite`/`readv`, `lseek`, `ftruncate`, `fstat`/`newfstatat`, `getdents64`, `getcwd`/`chdir`/`fchdir`, `mkdirat`, `unlinkat`, `renameat(2)`, `symlinkat`, `readlinkat`, `fchmod(at)`, `fchown(at)`, `utimensat`, `statfs`, `umask`. |
| `syscall` | The dispatcher: numbers from `akuma-syscalls-linux::nr`. No call sleeps; one that cannot finish blocks by restart (below). |
| `host` | The two imports (`env.host_write`, `env.host_now_ns`). |

The module exports `akuma_image_buf`, `akuma_args_buf`, `akuma_rootfs_buf` (optional), `akuma_run`, `akuma_trace`; the host (unkernel's
`poc/akuma/host.mjs`) writes the ELF and the arguments, calls `akuma_run`, gets the exit status.

Reused from the tree: `akuma-elf-exec` (placement facts, the auxv vocabulary, the stack builder),
`akuma-syscalls-linux` (numbers), `akuma-primitives` (`PhysAddr`, `VirtAddr`). New here: everything that touches a
page table or `kw_run`.

## Build and run

The unkernel side builds kwemu and the host page; the script drives both (checkout at `../unkernel`, branch
`akuma-poc`; needs Zig 0.16 and Chrome with memory64, 133 or later):

```bash
(cd ../unkernel && poc/akuma/build.sh test)       # 13 guests in headless Chrome
(cd ../unkernel && poc/akuma/build.sh apk-demo)   # Alpine's static apk installs a package (fetches 2 files once), ~4 min cold
(cd ../unkernel && poc/akuma/build.sh run akuma-echo2)
# The kernel alone (KWEMU_LIB_DIR = a directory with libkwemu.a):
KWEMU_LIB_DIR=... cargo rustc --release -Zbuild-std=core --target wasm64-unknown-unknown \
    -p akuma-kernel-wasm --crate-type cdylib
```

## Verify

`poc/akuma/build.sh test` runs, each to its exit status and an expected line: `pipetest` (`pipe`, `fork`, `dup2`, `execve` of `/bin/echoargs`, `wait4` statuses, 20 KB through a 4 KiB pipe so both ends block, `kill`, `ECHILD`, fork isolation; all frames are back at exit), `fstest` (stdio, `stat`, `readdir`, `lseek`, `ENOENT`, a 16 KB read from the archive; then write across pages, `O_EXCL`/`O_APPEND`, `ftruncate` and holes, `rename`, symlinks, `chdir`/`getcwd`, `rmdir`, copy-up of an archive file), musl `hello` (exit 42, TLS, argv,
envp), Akuma's own `userspace/hello` and `echo2` (`aarch64-unknown-none`, libakuma), and unkernel's eight CPU
guests (integer, crypto, atomics, LSE, FP, three SIMD) through *this* kernel's page tables and syscalls.
`?trace` on the page (`run-chrome.py --trace`) prints every syscall and fault.

Gates the crate passes: `cargo clippy -Zbuild-std=core --target wasm64-unknown-unknown -p akuma-kernel-wasm -- -D
warnings`; `scripts/check_unsafe_budget.py` (18 sites), `check_budgets.py` (`mut` see `mut-budget.json`), `check_addr_params.py`.
It is not in `default-members`, `scripts/gate.py` and `premerge_build.sh`; a wasm gate is future work.

## Invariants

- Guest addresses are never host pointers. `VirtAddr` here is a guest address; no function turns one into a pointer.
- Every access to guest RAM goes through `mem::{read64, write64, read_bytes, write_bytes, with_bytes}`, which check
  the region. PTE accesses are volatile: kwemu reads the same memory.
- Any PTE change that could be cached is followed by `Cpu::flush_range`; every trap return calls
  `clear_reservation` (as `eret` does).
- All state is `static` or on the stack. There is no allocator (`-Zbuild-std=core`), so no path allocates.
- **Blocking is a restart.** A call that cannot finish sets the process `Blocked(Wait)`; `dispatch` rewinds `pc` onto the
  `SVC` and leaves `x0..x5` alone; `Kernel::wake` re-checks the condition each round and the instruction runs again.
  That is correct only for a call with no effect before it blocks: `read`/`write` on a pipe block only when they moved
  nothing (a partial `write` returns its count), `wait4` only with no zombie child. A new blocking call must keep to it.
- Frames are recycled (`mem::free_frame`); a process's memory is freed on `exit`, `execve` and `munmap`; file data is freed on the last `unlink`+`close`.
- `fork` is an eager copy (no copy-on-write) and only `clone(SIGCHLD)` is accepted; `dup` and `fork` copy an open file's offset
  instead of sharing it; permissions are not enforced (everyone is root); there are no signal handlers (a signal ends the target unless it is `SIGCHLD`/`SIGCONT`/
  `SIGURG`/`SIGWINCH`); `nanosleep` adds to a clock skew instead of waiting.

## Not done (work list, in order)

1. **Pluggable address space.** `akuma-mmu`'s `UserAddressSpace` is selected per `target_arch` and the callers reach
   TTBR0 and raw PTEs directly; the wasm backend (`sv48`) is a parallel implementation. Making it a second backend
   behind the same surface lets `akuma-mmap`, `akuma-user-space` and `akuma-cow` (fork) serve it. **L.**
2. **User access.** `akuma-user-access` and `akuma-mmu::read_current_user_val` dereference the live TTBR0 mapping;
   the wasm path needs the software walk (`akuma-user-walk::Walk` is the policy) in every copy, string and prefault
   path. A tree-wide inventory of direct dereferences is a prerequisite. **L.**
3. **Blocking, the rest.** Restart (above) serves pipes and `wait4`; futex, `poll`/`epoll`, timers and stdin still need wait records
   with state across the wait (Codex's census: 29 wait sites, only the pre-effect ones restart safely). Akuma's dispatcher parks (`schedule_blocking`: pipes, stdin, futex, poll, child waits) and its
   threads switch stacks in asm. Wasm cannot; unkernel's Linux uses JSPI (`wasm_switch_to`, a suspending import)
   for exactly this. Either run the existing runtime on JSPI task stacks, or give syscalls explicit continuations
   ("return to the scheduler"). `akuma-syscalls-glue::handle_syscall` cannot be called from the loop until then. **L.**
4. **File-backed `mmap`, `ext2`.** The tmpfs is volatile and 4096 inodes; `akuma-vfs` over an `akuma_ext2::BlockDevice` needs a
   heap (a wasm global allocator first). `mmap` of a file is not served (apk reads its database with `read`). **M.**
5. **The JIT.** kwemu built with `-Dkwemu-jit=true` imports `unkernel.kw_host_jit_*` and owns 1024 slots of the
   module's function table; the PoC host does not provide them (the interpreter tier only). **M.**
6. **Threads, signal handlers, `vfork`/`CLONE_VM`, copy-on-write `fork`,** and file-backed or shared `mmap`. **L.**
7. **A browser matrix.** Chrome only; others need unkernel's `memory64` lowering. **S.**

Risks, ranked: (1) the `usize` guest-address assumption, fine on wasm64 but a hazard for any future wasm32 build;
(2) the blocking model (3 above) decides whether Akuma's runtime is reused or rewritten; (3) a missed direct user
dereference corrupts the kernel silently; (4) kwemu's ABI is unkernel's to change (`KW_ABI_VERSION`), and the
crate checks it at boot.

## Background

- Research that shaped this: Codex's read-only audit of the Akuma side (portability map, user-mode seam, blocking
  model) and the unkernel-side survey in `poc/akuma/README.md` of the unkernel checkout, 2026-11-25.
- Related: [`boot.md`](boot.md), [`memory.md`](memory.md), `taoxichuan/README.md` (the other "minimal composition"
  kernel, which places programs through the same `akuma-elf-exec`).

## License

GPL-2.0-or-later, as kwemu, which the module links (`crates/akuma-kernel-wasm/LICENSE`).
