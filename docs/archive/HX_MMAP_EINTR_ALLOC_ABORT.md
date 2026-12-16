# hx aborted in `malloc` at 14 GiB free: `mmap` answered `EINTR` (2026-12-16)

## Symptom

On yoga7 (amd64 kernel, herdr on the console), hx died by `SIGABRT` now and then, usually right after it
was opened, and the next `hx` of the same file worked. The kernel log says only
`[signal] pid=N killed by signal 6 (default action)`; the panel shows hx's last words:

```
memory allocation of 131072 bytes failed          (Rust's alloc-error handler, 23 of them)
tree-sitter failed to reallocate 224 bytes        (tree-sitter's ts_*_default, 3 of them)
```

32 such deaths in five boots' klogs (`/var/log/ryzen/klog-{55,56,89,93}.all` on p5; boot 93 alone has 25),
requests from 224 bytes to 128 KiB, every one with 12-14 GiB of physical memory free.

## Cause

`akuma-syscalls-glue`'s dispatch prologue answers `EINTR` to every syscall that is not on its
`never_interrupted` list while the thread's interrupt bit is set, and the check **consumes** the bit.
A process-directed signal raises the bit when it is posted; the handler's frame clears it on delivery.
Any syscall in that window gets the `EINTR` meant for a blocking wait. The memory calls were not on the
list. hx gets `SIGWINCH` from herdr whenever a pane is laid out or resized, and its startup is a burst of
allocation across a tokio runtime's threads.

musl's `mmap` is one raw syscall with no retry, so the `EINTR` became `MAP_FAILED`, `malloc` returned
NULL, and Rust's alloc-error handler (or tree-sitter's default allocator) aborted. Linux never answers
`EINTR` from `mmap`, `munmap`, `mprotect`, `madvise` or `mremap`, and a raw `brk` returns a break, not an
errno, so `-4` from `brk` is a bad break.

The one boot that ran with `strace_err` (`klog-56.all`) shows it directly, for the process that then died:

```
[T50.10] [sc!] pid=226 task=48 nr=9 a1=0x0 a2=0x5000 a3=0x3 a4=0x22 -> -4
[signal] pid=226 killed by signal 6 (default action)
... memory allocation of 16384 bytes failed ... hx meow.py
```

(`nr=9` is x86_64 `mmap`: 20 KiB, `PROT_READ|PROT_WRITE`, `MAP_PRIVATE|MAP_ANONYMOUS`.)

The same mechanism, with `clock_gettime`, crashed codex under herdr: `CLOCK_GETTIME_EINTR_ON_SIGNAL.md`.

## Fix

`never_interrupted` now also lists `mmap`, `munmap`, `mprotect`, `mremap`, `madvise` and `brk`
(`crates/akuma-syscalls-glue/src/lib.rs`). They no longer consume the bit, so the blocking call it is
meant for still sees it. Shared glue: both architectures and every kernel built on glue.

## Verification

`userspace/probes/forktest/c_stress/memintr.c` (in `scripts/mem_suite.py`): one thread loops the six
memory calls while another sends the process a handled `SIGWINCH` as fast as it can; any `EINTR` is a
`FAIL`. A thread-directed `tgkill` does not reproduce it, only a process-directed signal does.

| kernel | result |
|---|---|
| yoga7, unfixed (`1bf37a6f`) | `FAIL` twice: 152 and 179 `EINTR`s in 4 s each, from all six calls |
| yoga7, fixed (`dc102fa4` + this change, `no-tests,vfat,ext4,linux-tid`) | `PASS` 4 of 4: 0 `EINTR`s in about 5 M memory calls |
| Linux 7.2 (workstation), same static binary | `PASS`: 0 `EINTR`s, 21k signals handled |

## Still open

- The list is the wrong way round, and the other non-blocking syscalls are still exposed: the audit is
  `proposals/FUTURE_WORK.md` § "Spurious `EINTR` from glue's prologue" (E1, E2).
- Signal storms are handled at about 50 a second in some shapes: a thread-directed `tgkill` storm (200 of
  612k sent in 4 s, in a Rust version of the probe), and `memintr.c` itself (about 190 of 2-3 M sent in
  4 s, before and after the fix); a process-directed `kill` from an unblocked Rust thread was handled every
  time (E3).
- `RUST_BACKTRACE=1` (now in the console's profile) does not help this class of crash: Rust's
  alloc-error handler aborts without a backtrace.

## Background

`CLOCK_GETTIME_EINTR_ON_SIGNAL.md`, `SIGNAL_FATAL_DEFAULT_LINUX.md`, `HELIX_SETUP.md`,
`YOGA7_ALPINE_PURGE_AND_HELIX_VIM.md`. The crash inventory and the theory ranking came from a Codex
(gpt-6.1-sol) read of the klogs and the code.
