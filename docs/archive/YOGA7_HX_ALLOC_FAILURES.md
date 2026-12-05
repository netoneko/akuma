# yoga7: hx aborts on a small allocation with 14 GB free

**Status (2026-12-06): open. Boot 34 showed the refusal is not `ENOMEM`; the kernel now logs any errno (below).**

## Symptom

In boot 30 on yoga7 (`klog-30.all`), helix (`/usr/local/bin/hx`, dynamically linked musl PIE)
aborted 14 times while the user was editing a Rust project in herdr. Each abort printed one of two
messages:

- `memory allocation of 296 bytes failed` (Rust's alloc error hook, then `SIGABRT`)
- `tree-sitter failed to allocate 320 bytes`

Some aborts came at `hx src/main.rs` startup. The sizes never varied. Meanwhile the kernel's
`mem:` lines showed heap 286-294 of 1024 MiB and 13.5-14 GB of free PMM memory. Each abort followed
a `cargo build`/`cargo check` in the same session, with several processes `killed by signal 9`
just before. After each, herd reaped one orphan (hx's rust-analyzer child).

The user read this as "bad terminal configuration". The messages are allocator failures, not
termios errors, although `akuma-syscalls-glue/src/term.rs` does answer `ENOMEM` for a terminal
ioctl on a process with no terminal state (a recorded divergence: Linux says `ENOTTY`). That would
read `Cannot allocate memory (os error 12)`, which is not what hx printed.

## What was ruled out

- **Kernel heap:** flat at ~300 MB of 1 GiB across the failures.
- **mmap VA window exhaustion:** the window is 112 TiB (`MMAP_BASE`..`MMAP_TOP` in
  `crates/akuma-kernel-amd64/src/mm.rs`).
- **Terminal size:** hx run over ssh at 40x120 and 300x1000 starts and exits cleanly. At 0x0 and
  1x1 it panics in its own code (`helix-term/src/ui/prompt.rs:782`), which is a different failure.
- **Reproduction:** six clean hx starts over ssh in the same directory, with no cargo build
  running.

## What changed

A small allocation fails only when `mmap`, `brk` or `mremap` refuses. With no `strace_err` on the
command line, nothing logged which call refused or why. Since this change, the first 64 memory
refusals of a boot print the `[sc!]` line regardless of flags:

- `mmap`, `mprotect` or `mremap` answering `ENOMEM`;
- `brk` returning a break below the one asked for, which is how it refuses.

The code is `memory_refusal_logged` in `usermode.rs`. The `[sc!]` line also gained `a4`, which
holds `mmap`'s flags.

**Verified under KVM** (`headless,no-tests`, `-smp 4`): `busybox dd bs=1000000000000000` printed
`[sc!] pid=9 task=11 nr=9 a1=0x0 a2=0x38d7ea4c68000 a3=0x3 a4=0x22 -> -12`, and the boot was
otherwise unchanged.

## Next

Boot the logging kernel on yoga7, reproduce (hx right after a `cargo build`), and grep the klog for
`nr=9 ` / `nr=12 ` / `nr=25 `. The line names the call, its length and flags, and the pid. The
hypothesis to test first is a refusal tied to process churn: the aborts follow a build that
starts and kills many processes.

## Boot 34 (2026-12-06, kernel `c8b77cdf`)

`hx meow.py` died at startup again: `memory allocation of 131072 bytes failed`, then `SIGABRT` (pid 5303; pid
5004 also died on signal 6 earlier in the boot). 131072 bytes is above musl's malloc threshold, so it was
served by `mmap`. **No `[sc!]` line was logged for it** although the cap had 3 lines left: 61 of the 64 went to
bun (Claude Code, pid 670) growing its stack in place with `mremap(addr, 4096, 8192, 0)`, which answers
`ENOMEM` when the next page is taken, exactly as Linux does. So the refusal behind the hx abort was not
`ENOMEM`. Candidates in `sys_mmap` (`crates/akuma-syscalls-glue/src/mem.rs`): `ESRCH` when
`current_owner()` finds no process, `EACCES`, `EEXIST`, `EINVAL`. Kernel heap and PMM were healthy (heap
~288 MiB of 1 GiB, 13.6 GB free).

Since `370037e5` the log covers `mmap`/`mprotect`/`mremap` failing with **any** errno and skips the in-place
`mremap` growth. Next: boot it on yoga7, wait for the next hx abort, and read the `[sc!]` line's errno.

## Background

- `docs/runbooks/trace-failing-syscalls-amd64.md` (the `[sc!]` line)
- `docs/archive/YOGA7_ALPINE_PURGE_AND_HELIX_VIM.md` (how hx came to the box)
