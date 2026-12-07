# Firefox's child processes crashed on unsealed shared memory (2026-12-07)

**Status:** fixed for memfd seals and `seccomp` `TSYNC` on the amd64 kernel. Firefox 161.0.1 (Alpine) renders a
headless screenshot under KVM **with its sandboxes on**. Its shutdown still hangs (open, below).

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

- **Shutdown hang.** After writing the screenshot, Firefox never finishes shutting down; the machine sits idle (load
  0.00) with every process alive.
  - Its `AsyncShutdown` crash timeout (60 s) then aborts at `XPIProvider.sys.mjs:2842`, the
    `Extension startup: <id>` blocker (exit 139).
  - With the timeout raised to 600 s it was still waiting after 7 minutes, so something it waits on never completes;
    it is not just slow.
  - `toolkit.asyncshutdown.log` names the blockers. Every built-in extension (`addons-search-detection`,
    `formautofill`, `ipp-activator`, `newtab`, `pictureinpicture`, `webcompat`) is stuck at
    `Startup: Run manifest, asyncEmitManifestEntry("background")`. Its background page never starts in the extension
    process.
  - With `extensions.webextensions.remote=false` (background pages in the parent), startup completes and shutdown
    gets to `XPCOMShutdownFinal`, where it hangs until Firefox's watchdog kills it. That is a second hang, also on
    the way to children exiting.
  - A slot dump (`DUMP_SLOT_TABLE` in `crates/akuma-kernel-amd64/src/sched.rs`, enabled in an uncommitted debug
    build) of the remote-extensions hang:
    - The `WebExtensions` process's main thread made 31,622 syscalls and is parked in `futex` (glue `sync.rs:733`).
    - Its `IPC I/O Child` thread is idle in `epoll_pwait`.
    - The fork server, the `FSBroker` threads and each child's `AsyncSignalThread` are in a blocking `recvmsg` or
      `read`, which is expected for them.
    - Nothing is in an unusual place. The likely shape is a lost wakeup: a futex wake, or an epoll readiness on the
      IPC socket that never arrives.
    - Next step: trace the WebExtensions main thread's futex and the IPC socket's readiness (`DUMP_FUTEX_WAITERS`,
      `strace_pid=`).
- **The debug build froze the guest.** With `DUMP_SLOT_TABLE` on:
  - Core 1 held the BKL and waited forever for core 2 to acknowledge a TLB shootdown:
    `[TLB] stuck: 1 peer(s) unacked ... core 2 task=10 idle=2 halted=0`.
  - Long `[bkls>]` spins appear only around the dumps, which print about 250 lines under the lock, so the dump most
    likely exposed it. Normal runs never froze.
  - Shootdown waited on under the BKL is still a candidate deadlock and worth a look on its own.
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
