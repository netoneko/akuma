# Firefox's child processes crashed on unsealed shared memory (2026-12-07)

**Status:** fixed for memfd seals and `seccomp` `TSYNC` on the amd64 kernel. Firefox 161.0.1 (Alpine) renders a
headless screenshot under KVM **with its sandboxes on**. Its shutdown hang is fixed too (`FIREFOX_PIPE2_NONBLOCK.md`).

## Symptom

`firefox --headless --screenshot` on the amd64 kernel under KVM (a Codex run, report kept in
`/tmp/codex-firefox/report.txt` at the time) produced no screenshot. Every child logged:

```text
[Child 103: Main Thread]: W/SharedMemory shm is shrinkable??
IPDL protocol error: Shared memory PlatformHandle is not safe to map
```

and then died with `SIGSEGV` at address 0 (Firefox's own `MOZ_CRASH`).

## Cause

Firefox's parent creates its shared memory with `memfd_create(MFD_CLOEXEC | MFD_ALLOW_SEALING | MFD_NOEXEC_SEAL)`,
seals it with `F_ADD_SEALS(F_SEAL_SHRINK | F_SEAL_GROW)` and then `F_ADD_SEALS(0x17)` (adds `F_SEAL_SEAL` and
`F_SEAL_FUTURE_WRITE`). It makes the read-only copy it sends a child by reopening `/proc/self/fd/N` with `O_RDONLY`.
The child refuses to map memory whose `F_GET_SEALS` lacks the seals the protocol requires.

There were two faults:

1. **No seal state.** `akuma_syscalls_glue_amd64::fcntl` answered `F_ADD_SEALS` and `F_GET_SEALS` with 0 for any
   open descriptor and stored nothing. It was written for Firecracker, which seals its ring and only checks that
   the call succeeded. `F_GET_SEALS` therefore reported no seals at all, and glue's own `fcntl` (AArch64) answered
   `EINVAL`.
2. **A reopen lost the seals.** Even with seals stored, the `/proc/self/fd/N` reopen in glue's `openat` builds a new
   `KernelFile` for the same inode. The first fixed boot showed the parent's seals set and the child's
   `F_GET_SEALS` answering `EINVAL`.

## Fix

- **Decisions:** `akuma_syscalls_mem::seals` holds them, with host tests:
  - `initial`: a memfd is born with `F_SEAL_SEAL` unless `MFD_ALLOW_SEALING` is given; `MFD_NOEXEC_SEAL` starts it
    with `F_SEAL_EXEC`.
  - `add`: `EINVAL` for an unknown bit, `EPERM` once `F_SEAL_SEAL` is set.
  - `write`, `truncate`, `fallocate` and `map_shared_writable`: whether each may proceed under the seals.
  - The constants are `akuma_syscalls_linux::flags::{fcntl::seal, memfd, falloc}`.
- **State:** `KernelFile::seals` is an `Arc<AtomicU32>` shared by every copy of the descriptor (`dup`, `fork`,
  `SCM_RIGHTS`), like its offset. `F_ADD_SEALS` updates it with a CAS. Other files carry `None` and answer `EINVAL`
  to both commands, as a non-shmem file does on Linux. The cell is allocated fallibly (`Arc::try_new`) at
  `memfd_create`; a failure closes the new fd and returns `ENOMEM`.
- **Reopen:** `KernelFile::with_seals_of` makes the `/proc/self/fd/N` reopen share the original's cell.
- **Enforcement:**
  - `write` and `pwrite` (which `writev` and `pwritev` reach), `ftruncate`, `fallocate` and `MAP_SHARED|PROT_WRITE`
    `mmap` all ask `seals` first.
  - A file with no seals pays one `Option` test and no size lookup.
  - `ftruncate` now refuses a negative length with `EINVAL`.
  - `memfd_create` refuses unknown flag bits and `MFD_HUGETLB` with `EINVAL`.
- **The stub is gone:** `akuma_syscalls_glue_amd64::fcntl` is a plain forward to glue.

## Verified

- **Host tests:** `cargo test -p akuma-syscalls-mem` (8 seal tests, including Firefox's own call sequence).
- **Firefox under KVM:**
  - Image: the Codex Firefox image. Kernel: `headless` with this change.
  - The parent's seals hold (the child's `F_GET_SEALS` reads `0x37`), and the "not safe to map" errors are gone.
  - With the sandboxes disabled (`MOZ_DISABLE_*_SANDBOX=1`), `--screenshot` of a `data:` page renders the text and
    colours correctly once `font-dejavu` is installed. Without a font package every glyph shows as a hex box.
- **amd64 boot suite under KVM:** 512 passed. The only 3 failures are the disk tests, as on the baseline (no disk
  attached).

## `seccomp` `TSYNC` (same day)

With seals fixed and the sandboxes on, the children were killed: "Sandbox: Thread N unresponsive for 10 seconds.
Killing process."

- **Cause:** Firefox installs its filter with `SECCOMP_FILTER_FLAG_TSYNC`. Akuma refused every flag with `EINVAL`, so
  Firefox fell back to signalling each thread to install the filter itself, and those threads never answered.
- **Fix:**
  - `Seccomp::install_tsync` (`akuma-exec`) checks that every other thread of the group carries no filter or an
    ancestor of the caller's chain, then makes the new filter their whole chain. The check and the swap run under
    one install lock with interrupts off and allocate nothing.
  - A thread with a filter of its own fails the call with its `gettid` id (the thread slot, not the process-table
    pid), or with `ESRCH` under `TSYNC_ESRCH`.
  - glue decodes the flags: `LOG` and `SPEC_ALLOW` are accepted and ignored; `NEW_LISTENER` and undefined bits are
    `EINVAL`.
- **Verified:**
  - `userspace/seccomp_probe/guest.c` gained `test_tsync`: the filter reaches a thread created before the call, a
    thread with its own filter is named and nothing is installed, a null program is `EFAULT` (Firefox's probe), and
    an undefined flag is `EINVAL`. The whole probe passes on Linux and on Akuma.
  - Firefox's children now install `TSYNC|SPEC_ALLOW` and get 0, and `--screenshot` of a `data:` page succeeds with
    the sandboxes on.

## Still open

- **Shutdown hang: fixed the same day.** It was two kernel bugs: `pipe2` dropped `O_NONBLOCK`, and
  `shutdown(SHUT_RD)` did not wake a blocked `recvmsg` (`FIREFOX_PIPE2_NONBLOCK.md`). The extension-startup
  blockers below were the same hang seen from `AsyncShutdown`'s side. The first analysis, kept for the record:
  - `toolkit.asyncshutdown.log` named every built-in extension stuck at `asyncEmitManifestEntry("background")`.
  - With `extensions.webextensions.remote=false`, shutdown reached `XPCOMShutdownFinal` and hung there.
- **The guest freeze: fixed the same day.** "Core 1 held the BKL and waited forever for core 2's TLB shootdown
  acknowledgement" reproduced without the debug dump. It was a core spinning on a process's fd-table lock with
  interrupts off (`FD_TABLE_SHOOTDOWN_DEADLOCK.md`).
- **Startup cost:** every Firefox process makes about 8,192 `mremap` probes per `pthread_getattr_np` of the main
  thread. musl walks the main stack down a page at a time until `EFAULT`. PSTATS shows `mremap=24576` and an equal
  `fcntl=24576` per process, roughly 1.7 s of kernel time each.
- **`https://example.com` hung** until the timeout. Not investigated; it may be the guest network.
- **`unshare(CLONE_NEWPID)`** is `ENOSYS`. Firefox logs it and carries on.
- **Two seal divergences,** pinned in the module:
  - `F_SEAL_WRITE` while a shared writable mapping exists succeeds (Linux: `EBUSY`).
  - `mprotect` adding `PROT_WRITE` to an existing shared mapping of a write-sealed memfd is not refused.
- **AArch64 has no `memfd_create` at all,** so the seal code is reachable only on amd64 for now. Glue's `fcntl`
  answers `EINVAL` there for every other file, as before.
- **A possible ext2 hard-link bug** surfaced in the same Firefox install (`/bin/sh` became a directory after apk
  replaced busybox). It is being investigated separately.

## Background

- `docs/reference/subsystems/syscalls/mem.md` § memfd seals: the current rule.
- `docs/archive/AKUMA_ONE_SHARED_WRITABLE_TABLE.md`: the shared writable mapping table the `mmap` check sits in
  front of.
