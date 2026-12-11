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
`akuma-user-space`, `akuma-cow`, `akuma-elf-exec` all compile. So do `akuma-pagetable`, `akuma-pmm` and
`akuma-mmu`, which has a wasm64 half (`src/sv48.rs`, `akuma_mmu::sv48`) and supplies this kernel's `UserAddressSpace`.

## Layout

Two crates (2026-11-26):

- **`crates/akuma-kernel-wasm-core`**: the kernel: everything below except `kw` and `mem`, about 4,300 lines. It has no
  machine: the CPU is a `machine::Cpu` (run a slice, instruction count, clear the exclusive monitor, and `akuma_mmu::Mmu`
  for the page-table root and TLB), the console, clocks and network a `host::Host` table, guest RAM whatever `akuma-pmm`
  was given. `machine::Regs` is the EL0 register file in `kw_regs`'s layout. It builds on every target: its address
  space is `akuma_mmu::sv48`, always built on wasm64 and elsewhere behind `akuma-mmu`'s `sv48` feature, which this
  crate turns on. BSD-2-Clause: it links nothing of kwemu's.
- **`crates/akuma-kernel-wasm`**: the machine half, empty on every target but `wasm64`, about 450 lines: `kw` (kwemu as `machine::Cpu`), `host` (the JS
  imports as `host::Host`), `mem` (guest RAM from `memory.grow`), `heap` (the allocator), and the `akuma_*` exports.

| Module | Owns |
|---|---|
| `kw` (machine half) | The FFI to kwemu and the one place its storage is touched: `Regs`/`Event` (layouts asserted against the header), a safe `Cpu` (`run`, `set_pgd`, `flush_range`, `clear_reservation`). |
| `mem` (machine half) | Guest "physical" RAM: a region of linear memory (`phys_base = 0`) handed to `akuma-pmm`, plus the single-threaded `Global` cell. |
| (`akuma-mmu`) | `UserAddressSpace`, the crate's wasm64 half: Sv48 leaves on `akuma_pagetable::walk` with `sv48::Layout`, demand-paged reservations, the fault path (populate / accessed / dirty), user copies through `akuma-user-walk`. `kw::Cpu` implements its `Mmu` trait. |
| `process` | One process's state (`Process`, `State`, `Wait`) and the loader (`akuma_elf_exec::program` + `stack::build_stack`), the `ProcessInfo` page at `0x1000` that native Akuma programs read their pid from. |
| `kernel` | The process table (16 slots), the round-robin scheduler and the `kw_run` event loop, `fork` (eager copy), `wait4`, `execve` (from the archive), `kill`, descriptor install/close/`dup3`. |
| `pipe` | The pipe syscalls (`pipe2`, `read`, `write`, `dup`) over `akuma_pipes::PipeTable` (64 KiB pipes, end counts, `SIGPIPE`/`EPIPE`, short writes); the table's waiter tokens are unused because a blocked call restarts on `kernel::bump`. |
| `rootfs` | Host-facing ustar buffer, wasm frame backend for `akuma-rootfs`, and synthetic device setup using `akuma-vfs::dev`. |
| `fs` | File syscalls and user-memory copies over `akuma-rootfs`. The filesystem crate owns inodes, paths and file data. |
| `elf` (in `process::load`) | Dynamic linking: a `PT_INTERP` image has its interpreter read from the root filesystem (`kernel::interp_for`: in place from the archive, else gathered into a 4 MiB scratch), mapped at `INTERP_BASE` with `AT_BASE`, and started at the interpreter's entry; `AT_ENTRY` stays the program's. All placement facts come from `akuma-elf-exec`. |
| `eventfd` | `eventfd2`: 16 counters a process can read, write and poll (c-ares wakes its resolver with one). |
| `net` | AF_INET sockets: 32 static slots in `akuma-net::socket_table::SocketTable`, with a 16 KiB receive ring (stream) or 4 datagram slots (UDP); `socket`/`connect`/`bind`/`sendto`/`recvfrom`/`sendmsg`/`recvmsg`/`getsockopt`/`setsockopt`/`getsockname`/`getpeername`/`shutdown`, `FIONBIO`/`FIONREAD`, `O_NONBLOCK`. The `sockaddr_in` wire format is `akuma_syscalls_net::sockaddr`'s and `sendmsg`/`recvmsg` read `akuma_syscalls_linux::net::MsgHdr`/`io::IoVec`. There is no stack: the host is the NIC (`host_net_*` imports out, `akuma_net_*` exports in). No `listen`/`accept`. This machine is 10.0.2.15, the gateway 10.0.2.2, the resolver 10.0.2.3. |
| `poll` | `ppoll`, `pselect6`, `nanosleep`, `clock_nanosleep`: timed waits with the deadline kept in `Process::sleep_until` across restarts. Readiness is `akuma_syscalls_poll`'s map (`readiness`, `pollfd`, `fdset`), the one the other kernels use, so a hung-up pipe or dead socket reads the same here; the kernel only says what kind of thing each descriptor is (`FdState`). |
| `tty` | The console as a terminal, for an interactive host: one `akuma_tty::pty::PtyPair` (the pty engine the other kernels run) with the **host as the master side**. Typed bytes (`akuma_tty_input`) are master writes, so the N_TTY discipline does editing, echo, `ICRNL` and `ISIG`; console writes are slave writes (`ONLCR`) drained to `host_write(1)`. `TCGETS`/`TCSETS*`/`TIOCGWINSZ`/`TIOCSWINSZ`/`FIONREAD`/`TCFLSH` are the pair's; `VMIN`/`VTIME` are its read decisions, with the deadline in `Process::sleep_until`. Readiness is `FdState::Pty`. `/dev/tty` and `/dev/console` open as the console while it is a terminal. Off unless the host calls `akuma_tty_open`. |
| `procfs` | `/proc`: `akuma_procfs::tree`'s parser and listings over a `ProcModel` of the process table (one box, numbered 1, so the host-only entries are absent), its `stat`/`status`/`cmdline` renderers, and this machine's `uptime`, `meminfo`, `loadavg`, `stat`, `cpuinfo`, `mounts`. A path is ours when absolute under `/proc`, relative from `/`, or relative to `/proc` itself (cwd or a root descriptor, as `top` uses). Files are rendered per `read` into a stack buffer (`Fd::Proc`, `Fd::ProcDir`); `fd/<n>`, `self` and `exe` are readlink targets. `ps`, `top`, `free`, `uptime` and `tty` (`ttyname`: `fstat` of the console is `/dev/console`'s node) work. |
| `signal` | Pending and blocked words per process, delivery at each return to user mode, `rt_sigreturn`, `rt_sigprocmask`, `rt_sigpending`, `rt_sigsuspend`, and `ITIMER_REAL` (`setitimer`/`getitimer`: a per-process deadline the scheduler checks each pass and counts in its idle wait; `SIGALRM` on expiry). |
| `syscall` | The dispatcher: numbers from `akuma-syscalls-linux::nr`. No call sleeps; one that cannot finish blocks by restart (below). |
| `host` | The imports: `host_write`, `host_now_ns` (monotonic), `host_wall_ns` (`CLOCK_REALTIME`), `host_net_{connect,send,close,udp}`. |

The module exports `akuma_image_buf`, `akuma_args_buf`, `akuma_rootfs_buf` (optional), `akuma_trace`, `akuma_start`,
`akuma_step`, `akuma_status`, `akuma_wake_at`, the `akuma_net_*` family and, for an interactive console,
`akuma_tty_open(rows, cols)` (before `akuma_start`), `akuma_tty_in_buf`, `akuma_tty_input(n)` (returns how many bytes
it took; the host offers the rest after a step) and `akuma_tty_resize`. The host (unkernel's `poc/akuma/host.mjs`)
writes the ELF and the arguments, calls `akuma_start`, then `akuma_step` in a loop: 1 = more to do, 2 = idle (wait for
a backend event or `akuma_wake_at`, then step again), 0 = pid 1 exited (`akuma_status`). The kernel therefore never
blocks the JS event loop, which is what lets timers and the network make progress. Network backends are JS objects
(`host.mjs`: `wsNet` for a WebSocket-to-TCP proxy plus DNS over HTTPS, `loopbackNet` for tests).

Reused from the tree: `akuma-elf-exec` (placement facts, the auxv vocabulary, the stack builder),
`akuma-syscalls-linux` (numbers, `MsgHdr`/`IoVec`), `akuma-pipes` (pipe table), `akuma-tty` (the console's line discipline, termios and winsize wire images), `akuma-syscalls-signal` (the `rt_sigaction` table and its exec reset, `rt_sigprocmask`'s algebra, `tkill_action`, `next_deliverable`, `Action`'s handler mask and restart rule), `akuma-sigframe-aarch64` (the handler's frame), `akuma-syscalls-poll` (readiness, pollfd, fdset), `akuma-syscalls-net` (sockaddr), `akuma-primitives` (`PhysAddr`, `VirtAddr`). New here: everything that touches a
page table or `kw_run`.

## Build and run

The unkernel side builds kwemu and the host page; the script drives both (checkout at `../unkernel`, branch
`akuma-poc`; needs Zig 0.16 and Chrome with memory64, 133 or later):

```bash
(cd ../unkernel && poc/akuma/build.sh test)       # every guest in its case list (16), in headless Chrome
(cd ../unkernel && poc/akuma/build.sh apk-demo)   # Alpine's static apk installs a package (fetches 2 files once), ~4 min cold
(cd ../unkernel && poc/akuma/build.sh run akuma-echo2)
(cd ../unkernel && poc/akuma/run-node.mjs --shell)   # an interactive busybox sh on this terminal (exit or ^D ends it)
(cd ../unkernel && poc/akuma/serve.py vendor/build/akuma-poc/site)  # and open http://127.0.0.1:8765/shell.html (xterm.js)
# The kernel alone (KWEMU_LIB_DIR = a directory with libkwemu.a):
KWEMU_LIB_DIR=... cargo rustc --release -Zbuild-std=core,alloc --target wasm64-unknown-unknown \
    -p akuma-kernel-wasm --crate-type cdylib
```

## Verify

`poc/akuma/build.sh test` runs, each to its exit status and an expected line: `nettest` (a timed `nanosleep`, a `getaddrinfo` over UDP to the fake resolver, a blocking `connect` + GET, a non-blocking `connect` + `poll` + 100 KB body, a refused port, a `poll` timeout), `dyntest` (a dynamic program: Alpine's `ld-musl` as interpreter, `DT_NEEDED` `libfoo.so`, GOT relocations, `dlopen`/`dlsym` of `libbar.so`), `sigtest` (handlers and `rt_sigreturn` with FP state kept, `SA_SIGINFO`, blocked-then-pending, `SIG_IGN`, a pipe `read` interrupted with `EINTR` and restarted under `SA_RESTART`, `nanosleep` never restarted, `sigsuspend`, `SIGCHLD`, `SA_RESETHAND`, default `SIGTERM`/`SIGKILL`), `pipetest` (`pipe`, `fork`, `dup2`, `execve` of `/bin/echoargs`, `wait4` statuses, 20 KB through a 4 KiB pipe so both ends block, `kill`, `ECHILD`, fork isolation; all frames are back at exit), `fstest` (stdio, `stat`, `readdir`, `lseek`, `ENOENT`, a 16 KB read from the archive; then write across pages, `O_EXCL`/`O_APPEND`, `ftruncate` and holes, `rename`, symlinks, `chdir`/`getcwd`, `rmdir`, copy-up of an archive file), musl `hello` (exit 42, TLS, argv,
envp), Akuma's own `userspace/probes/hello` and `echo2` (`aarch64-unknown-none`, libakuma), and unkernel's eight CPU
guests (integer, crypto, atomics, LSE, FP, three SIMD) through *this* kernel's page tables and syscalls.
`?trace` on the page (`run-chrome.py --trace`) prints every syscall and fault.

The console terminal is gated by `build.sh test`'s last case: `shell.html` in headless Chrome, typed by `--keys`
(`isatty`, ^C during `sleep` reaching the shell's handler as `$?` = 130, the exit status). By hand: `run-node.mjs --shell`
under a terminal; `stty size` prints the host's size, backspace edits, `cat` echoes lines and ^D ends it, ^C on a half-typed
line gives a fresh prompt.

Host tests: `cargo test -p akuma-kernel-wasm-core --target <host>` (in the pre-commit hook's per-crate loop) boots the
kernel on a fake `machine::Cpu` over a real `akuma-pmm` on a host arena (`tests/common/mod.rs`). A program is one Rust
function per instruction slot, indexed by `pc`, each doing what its `SVC` would, so a restart re-runs the same slot.
They cover ELF load, `write`, `exit_group`, `clone` + `wait4`'s copied-out status, the `posix_spawn` clone on its
own stack (`spawn_clone.rs`), a thread's create/exit/join through `CLONE_CHILD_CLEARTID` and `FUTEX_WAIT` (`threads.rs`), and a pipe `read` that blocks and restarts. A new syscall gets one there before the browser.

Gates the crate passes: `cargo clippy -Zbuild-std=core,alloc --target wasm64-unknown-unknown -p akuma-kernel-wasm -- -D
warnings`; `scripts/check_unsafe_budget.py` (23 sites: the host imports), `check_budgets.py` (`mut` see `mut-budget.json`), `check_addr_params.py`.
It is not in `default-members`, `scripts/gate.py` and `premerge_build.sh`; a wasm gate is future work.

## Invariants

- Guest addresses are never host pointers. `VirtAddr` here is a guest address; no function turns one into a pointer.
- Every access to guest RAM goes through `mem::{read64, write64, read_bytes, write_bytes, with_bytes}`, which check
  the region. PTE accesses are volatile: kwemu reads the same memory.
- Any PTE change that could be cached is followed by `Cpu::flush_range`; every trap return calls
  `clear_reservation` (as `eret` does).
- Kernel state is `static` or on the stack and the kernel's own paths allocate nothing. There is a heap (`heap`: `linked_list_allocator` over an 8 MiB static arena, `-Zbuild-std=core,alloc`) for one reason: the tree's alloc-based crates (`akuma-pipes`, `akuma-fdtable`, `akuma-syscalls-poll`, `akuma-vfs`, ...) all build for wasm64 with it and are reused instead of rewritten. `talc` (what the other kernels use) does not build for wasm64.
- **Blocking is a restart.** A call that cannot finish sets the process `Blocked(Wait)`; `dispatch` rewinds `pc` onto the
  `SVC` and leaves `x0..x5` alone; `Kernel::wake` re-checks the condition each round and the instruction runs again.
  That is correct only for a call with no effect before it blocks: `read`/`write` on a pipe block only when they moved
  nothing (a partial `write` returns its count), `wait4` only with no zombie child. A new blocking call must keep to it.
- `mmap` of a file (`MAP_PRIVATE`, or `MAP_SHARED` read-only) is an **eager copy**: the range is reserved and the file bytes are written in at call time (`Process::mmap_file`); a later write to the file is not seen, and a writable `MAP_SHARED` is `EINVAL`.
- Frames are `akuma-pmm`'s, with its ledgers and quarantine off, so a freed frame is reused at once. A process's memory is freed on `exit`, `execve` (both by `UserAddressSpace`'s `Drop`) and `munmap`; file data is freed on the last `unlink`+`close`.
- **Threads** (`clone`'s `Thread` kind, what `pthread_create` passes): each thread is its own task slot with one `pid`
  (the tgid) and its own `tid`, registers, signal mask, pending signals and block state. The process fields (address
  space, mmap layout, descriptor table, cwd, umask, action table, names, `ITIMER_REAL`) live in one slot of the group,
  the *holder*, and `Kernel::run_task` swaps them into a thread before running it (`Process::swap_shared`), so the
  running slot always holds them and only code reading *another* slot's process fields asks `Kernel::holder`. A
  new field on `Process` must be one or the other. `CLONE_SETTLS`, `CLONE_PARENT_SETTID`, `CLONE_CHILD_SETTID`,
  `CLONE_CHILD_CLEARTID` (zeroed and futex-woken at the thread's `exit`) and `set_tid_address` are served; `exit` ends
  one thread and `exit_group`, a fatal signal or exit from the leader end them all
  (`akuma_syscalls_proc::exit::scope`, the leader case a pinned divergence as on the other kernels); `execve` ends
  the other threads. `kill` posts to one thread that does not block the signal, `tkill`/`tgkill` to the named one.
  The exclusive monitor is cleared on every switch. **Futexes** are `akuma_syscalls_sync::body` (decode, deadlines,
  wake, requeue, `WAKE_OP`, the waiter table) with this kernel's wait (`src/futex.rs`): a wait queues the slot and
  blocks by restart, a wake sets `futex_woken` so the restarted wait returns 0 without re-reading the word, and every
  other way out of a wait (signal, deadline, exit) drops the slot's queue entry. Keys are `(tgid, uaddr)` for
  private and shared alike (no memory is shared between processes). Threads count against the 16 task slots.
- `fork` is an eager copy (no copy-on-write). `clone` accepts what `akuma_syscalls_proc::clone::decode` calls `Fork` and `SpawnFork` with `SIGCHLD` as the exit signal: a plain fork, and musl's `posix_spawn` child (`CLONE_VM | CLONE_VFORK | SIGCHLD` on a new stack, behind `system()` and `popen`), served by the same copy entering on the given stack; the parent is not suspended (it waits on musl's close-on-exec pipe). Other non-thread flags are `ENOSYS` ([`MICROPYTHON_TLS_ON_AKUMA.md`](../../archive/MICROPYTHON_TLS_ON_AKUMA.md)); `dup` and `fork` copy an open file's offset
  instead of sharing it; permissions are not enforced (everyone is root).
- **Signals are delivered on every return to user mode** (`signal::deliver`, before each `kw_run`). Generation
  (`kill`, the console's `ISIG`, a child's exit as `SIGCHLD`, a broken pipe) only pends a bit; `akuma_syscalls_signal`
  decides drop / pend / fatal (`tkill_action`), the next signal (`next_deliverable`), the handler's mask and whether the
  interrupted call restarts (`Action`). A handler gets an `akuma_sigframe_aarch64::RtSigFrame` (the AArch64 kernel's
  layout: siginfo, ucontext, FPSIMD record) at a 16-aligned `sp`, `x30` = the action's restorer; `rt_sigreturn`
  restores the registers, `NZCV`, the FP/SIMD state and the mask, and writes `x0` itself (the dispatcher stores nothing
  over it). A blocked call woken by a signal still has its `pc` on the `SVC`: `SA_RESTART` (unless the call is in
  `nr::NEVER_RESTARTED`) leaves it there, otherwise `x0 = -EINTR` and `pc` moves past it. `rt_sigsuspend` waits in
  `Wait::Signal` with the caller's mask kept in `Process::suspend_mask` for the frame. Not modelled: `sigaltstack`
  (accepted, unused), queued real-time signals (a pending signal is one bit), `siginfo` beyond `si_signo`/`si_code`,
  stops.
- **One session, one process group.** `getpgid`, `getsid` and `TIOCGPGRP` answer 1, while `setpgid` and `TIOCSPGRP` are accepted and change
  nothing, so a job-control shell's `tcgetpgrp() == getpgrp()` handshake completes. A terminal signal (`ISIG`) goes to every
  process (`Kernel::signal_all`) and is decided per process, as above: a shell that catches it runs its handler.
- **A timed wait keeps its deadline in `Process::sleep_until`** (0 = no call under way, `u64::MAX` = no timeout) so the restart
  after a wake does not start the clock again; any pipe, socket or child change calls `kernel::bump`, which ends every
  `Wait::Event`, and the call re-reads its descriptors from the top.

## What runs on it (2026-11-26)

Alpine's static `busybox` and `apk`, and (dynamically linked, from `apk add` or a pre-seeded archive) `curl` 8.23 with
libcurl, OpenSSL 3.5, c-ares, nghttp2, brotli, zstd, libidn2 and libpsl: `curl -sI https://example.com` does a DNS lookup
over UDP, a TLS 1.3 handshake with certificate verification and an HTTP/2 request to the real internet, in the browser
(through `serve.py`'s relay) or under Node (`poc/akuma/run-node.mjs`, direct sockets). `/dev/{null,zero,random,urandom,tty,console}`
exist (`Kind::Char`, `Fd::Dev`). Threads are not needed: c-ares' resolver needs only `eventfd2` here.

## Reuse and what could not be (2026-11-26)

The heap made the alloc-based crates usable, and pipes and the poll/select/sockaddr surface now come from them. The AF_INET descriptor table comes from `akuma-net` with default features disabled. Host-driven operations and receive buffers live in the wasm adapter. The native smoltcp protocol stack and NIC are outside the wasm dependency graph. [Socket table extraction](../../archive/AKUMA_WASM_SOCKET_TABLE.md)

## Not done (work list, in order)

1. **Pluggable address space.** `akuma-mmu`'s `UserAddressSpace` has a wasm64 half, on the same walk and the same
   PMM as the other two ([four walks, one descent](../../archive/AKUMA_FOUR_PAGE_TABLE_WALKS.md)). It keeps its
   own surface: reservations live in the PTEs rather than in `akuma-mmap` regions, there is no frame ledger, and
   `fork` is an eager copy rather than `akuma-cow`'s. Serving it from those crates is the remaining step. **M.**
2. **User access.** `akuma-user-access` and `akuma-mmu::read_current_user_val` dereference the live TTBR0 mapping;
   the wasm path needs the software walk (`akuma-user-walk::Walk` is the policy) in every copy, string and prefault
   path. A tree-wide inventory of direct dereferences is a prerequisite. **L.**
3. **Blocking, the rest.** Restart (above) serves pipes, `wait4`, sockets, `ppoll`/`pselect6` and sleeps; futex and `epoll` still need wait records (the console's stdin restarts like a pipe)
   with state across the wait (Codex's census: 29 wait sites, only the pre-effect ones restart safely). Akuma's dispatcher parks (`schedule_blocking`: pipes, stdin, futex, poll, child waits) and its
   threads switch stacks in asm. Wasm cannot; unkernel's Linux uses JSPI (`wasm_switch_to`, a suspending import)
   for exactly this. Either run the existing runtime on JSPI task stacks, or give syscalls explicit continuations
   ("return to the scheduler"). `akuma-syscalls-glue::handle_syscall` cannot be called from the loop until then. **L.**
4. **Lazy file `mmap`, `ext2`.** File mappings use eager copies. The root filesystem uses a volatile inode table and reads untouched files from the ustar image in place. See the [crate reuse notes](../../archive/AKUMA_WASM_CRATE_REUSE.md) for the ext2 evaluation. **M.**
5. **Emulation speed.** kwemu's JIT tier is on (`build.rs`: `KWEMU_JIT_OBJ` = `kwemu-jit.o`, the table exported;
   `host.mjs`'s `jitHost` compiles and installs the blocks; `KWEMU_JIT=0` in `poc/akuma/build.sh` links the interpreter
   alone). Measured 2026-11-26 under Node: `apk update` 29 s -> 17 s, `apk add curl` 118 s -> 76 s, about 11 M guest
   instructions/s. A CPU profile puts 39% in compiled blocks, 21% in the interpreter, 18% in `kw_run`, and under 1% in
   this kernel (root file system, page tables, syscalls) and in the network path, so what is left is kwemu's: its compile
   threshold (16384 instead of 131072 changed nothing) and the cost of leaving and entering compiled code. **M** (kwemu).
6. **`sigaltstack`, a suspending `vfork`, copy-on-write `fork`,** and file-backed or shared `mmap`. **L.**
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

`akuma-kernel-wasm` is GPL-2.0-or-later, as kwemu, which it links (`crates/akuma-kernel-wasm/LICENSE`).
`akuma-kernel-wasm-core` links no kwemu and is BSD-2-Clause, as the rest of the tree.
