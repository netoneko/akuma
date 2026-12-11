# Safety types: what the compiler carries for the kernel

Implements `docs/archive/TYPE_SYSTEM_SAFETY_REPORT.md` (2026-11-16, a read-only survey). That report ranked eleven
proposals; this page is the **status and the rules**: which type exists, where it lives, what bug class it removes, what
it deliberately does not, and what is still open. Each proposal landed as its own commit on branch `ouch`
(`git log --grep 'TYPE_SYSTEM_SAFETY_REPORT'`).

Where the report and the tree disagreed, the tree won: `Pod` (§3) and the fixes for defects A and B (§2) already
existed, and are noted as such below.

## Rules for new code

| You are about to... | Use | Why |
|---|---|---|
| return an errno from a user-copy helper | `akuma_primitives::errno::Errno` | has no conversion to `u64`; `?` into a `SysResult` arm does not compile. `Errno::ret()` is the one way to the ABI value |
| read a NUL-terminated user string | `copy_from_user_str`, which is `akuma_user_access::read_user_cstr` | validates each page it enters and uses the answer |
| size a kernel buffer from a user length | `akuma_user_access::read_user_vec(ptr, len, max)` | bounded before allocating, fallible allocation, validated copy. Never `vec![0u8; n]` with a user `n` |
| copy a struct across the boundary | a type admitted with `akuma_pod::pod!` | compile-time proof of no padding and no invalid bit patterns |
| offset a user pointer | `UserAddr::offset_of::<T>(i)` / `add` | checked; plain `+` on a `u64` wraps |
| take a user pointer in a new handler | `UserAddr`, not `*_ptr: u64` | `scripts/check_user_ptr_params.py` (pre-commit) fails a component that gains one |
| do something to the whole machine (reboot, mount, set the clock) | take a `HostRoot` | `akuma_exec::process::host_root()` is the check; the effect function demands the token |
| name a box | `BoxId`, and `CallerBox` for the caller's | `can_access_box(source, target)` is directional; the two ids are different types |
| spawn "into the caller's box" | `SpawnBox::Inherit` | the raw field's `0` means "inherit" there and "the host" everywhere else |
| key anything by file | `FileKey` (`MountId`, `Ino`) | an inode number means nothing without its mount |
| record a mapping's protection | `Protection` | unrecorded and `PROT_NONE` are different facts; a grant reader and a deny reader are different methods |
| convert a user length to pages | `Pages::from_len_ceil` | bounded by the 48-bit space once, so `bytes()` cannot wrap |
| hold a thread beyond the moment you learned its tid | `ThreadRef`; `OptTidCell::get_live()` when *acting* on it | a recycled slot is somebody else's thread |
| take a lock an IRQ handler or the scheduler also takes | `IrqSpinlock` | there is no unmasked `lock()` |
| write a guard that restores per-core / per-thread state | add `PhantomData<*mut ()>` | it must drop where it was made |

## The types

### `Errno` (`akuma-primitives::errno`) — report §1
`NonZeroU16`, `repr(transparent)`. The user-copy helpers in `akuma-user-access` return `Result<_, Errno>`. Before, they
carried a positive errno in a bare `u64` while `SysResult` carries a negated one, so `read_user_into(..)?` compiled and
returned `Err(14)`, which userspace reads as a successful call. `SysResult` is now `Result<u64, Errno>` too, along with
the ~45 glue helpers that carried a negated `u64` (`fs_error_to_errno`, `perm::check*`, `read_vector`, `mount_errno`, the
`ExecArch` trait both kernels implement, ...), so `?` is correct everywhere and `flat()` is the one place an `Errno` becomes
`x0`. `scripts/check_errno_sign.py` is deleted. `Errno::NAME` constants are generated from the errno table;
`Errno::from_negated` decodes a negated `u64`. A plain `-> u64` arm still returns the negated constants.

### `read_user_cstr`, `read_user_vec` (`akuma-user-access`) — §2
The report's defects A (a path argument naming kernel memory on AArch64) and B (an unbounded `vec!` from a user length)
were already fixed on this branch. What the work added: the walk is **one** function, so the byte read is private; and the
rump proxy's `copyinstr`, which walked bytes with no per-page check at all (the same hole as defect A), now uses it. Seven
user-sized allocations use `read_user_vec`; their bounds and errnos did not change.

### `Pod` (`akuma-pod`) — §3
Already implemented, better than the report's sketch: `pod!` checks field types, field `Pod`-ness and that the fields tile the
struct (no padding) at compile time, with no `unsafe` at the call site. No change.

### `HostRoot`, `BoxId`, `CallerBox`, `SpawnBox` — §4
`HostRoot` (`akuma-primitives::privilege`) is zero-sized and `Copy`. Its two mint sites, by name: `vouch_checked()`, called
only from `akuma_exec::process::host_root()` after it has tested the caller's box and uid; and `kernel_boot()`, for kernel
code with no caller (the boot-time mounts). Effects that demand one: `akuma_boot::{system_reset, system_off}`, `akuma_vfs_glue::{mount_with, unmount, mount_in_namespace}`,
`akuma_primitives::clock::set_wall_clock`, glue's `install_block_device` (a raw `/dev/vdX` descriptor), the amd64 kernel's
`open_control` / `open_wifi` / `open_power` / `open_kvm` (the machine's control nodes) and its `clock::set_unix_us`
(`settimeofday`). The syscall layer no longer names the unchecked `set_utc_time_us`; that is a review rule, not a type. **It is
not unforgeable**: kernel code can mint one. Its value is that forgetting the check stops compiling, and forging one is a grep.
The one remaining caller of the bool form, `caller_is_host_root()`, is glue's `egress_allowed` (the cloud-metadata address): it
decides on a destination, it has no effect function to hand a token to, and it is a predicate by nature.

### `FileKey` (`akuma-primitives::file_key`) — §6
`FileKey { mount: MountId, ino: Ino }`, both `NonZeroU32` (as the report proposed; `Option<FileKey>` is 8 bytes). A record's two
fields become a key at one place, `FileKey::try_from_raw(mount_id, inode)`, which is `None` for "no stable identity" (no resolved
inode, or no mount). That test used to be repeated inside the callee (`if inode == 0 { ... }`, thirteen times, with three
different meanings); now:

- a function that can fall back to the path takes **`Option<FileKey>`** (`metadata_open_file`, `read_at_open_file`,
  `write_at_open_file_or_path`, `append_open_file`, `sync_open_file`, `truncate_open_file`, `fallocate_open_file`), and `None`
  is the fallback;
- a function that can only work by identity takes **`FileKey`** (`read_at_by_mount_inode`, `write_at_open_file`, the page
  caches' `lookup_and_ref`/`insert`/`mark_icache_clean`, `shm::{wrote, zeroed, reap_released}`) and its caller handles the `None`
  (skip, `-1`, or "not shareable", whichever the zero branch used to be);
- `KernelFile::file_key()` is the accessor for a descriptor, so the glue no longer rebuilds the pair at each site.

`akuma-fpcache-rw`'s ordered-map scans still need a key with a zero or `u32::MAX` mount for their range bounds, so `Key::bound`
(private) builds one from raw ids; no `FileKey` can.

### `Protection` (`akuma-mmap`) — §7
`Unrecorded | Stated(Prot)`. `MmapRegion`'s field is private; `grant_prot()` (unrecorded grants nothing) and
`recorded_prot()` (unrecorded denies nothing) are the two readers. Fork no longer patches a second field after building the
child region.

### `Pages`, `PageRange`, `page_ceil` (`akuma-primitives::pages`) — §10
`Pages::from_len_ceil(len) -> Option<Pages>` is bounded by `2^48 / 4096`; `PageRange` is an aligned start, a `Pages` count and an
end within `2^48`; `page_ceil(addr)` is `(addr + 0xFFF) & !0xFFF` that returns `None` instead of wrapping. The sweep (T7)
went by *where the number comes from*, because most page arithmetic in the tree is on region data the kernel already bounded:

| Site | Input | Was | Now |
|---|---|---|---|
| `Process::set_brk` | **user** `brk(addr)` | `(new_brk + 0xFFF) & !0xFFF` wrapped to page 0 for an address near the top, which read as a shrink: `drop_pages(0, old_top)` **unmapped the process's own image and heap** | `brk_tops` via `page_ceil`; a request it cannot honour returns the old break (as Linux) |
| ELF loaders (`load_elf`, the interpreter) | **file** `p_vaddr`/`p_memsz`/`p_filesz` | `vaddr + memsz` unchecked in `segment_span`, the deferred path's `end_page`, relocation and boundary passes | `validate_load_segments` once, before any rounding: a `PT_LOAD` must end inside the 48-bit space, must not wrap, and `p_filesz <= p_memsz` (Linux's `EINVAL`) |
| `akuma-mmu` range checks (4 sites) | user ranges, after `user_range_ok` | `(va_start + len + PAGE_SIZE - 1) & ...` | `page_span`: a range that wraps is "not mapped" |
| `prefault_user_range`, `madvise(WILLNEED)` | user ranges | unchecked / saturating then `+ 0xFFF` | `checked_add` + `page_ceil` |
| `munmap_len`, `sys_mprotect`, `sys_mmap`, `mremap::plan` (old and new size) | user lengths | wrapped to 0 | `Pages` / `PageRange` (earlier commit) |

**Left as they are, on purpose:** the ~70 other `* PAGE_SIZE` / `/ PAGE_SIZE` sites (`akuma-mmap`'s region and placement code,
the amd64 `mm.rs` region walks, `akuma-exec`'s fault paths). They compute on a region's recorded extent or a count already
produced by `Pages`, not on a fresh user number; converting them is churn with no defect behind it. The cases above were found
by asking, for each rounding, "can the caller choose this value?".

### `ThreadRef`, `with_live` and `OptTidCell` (`akuma-threading`, `akuma-exec`) — §5
`WakeHandle` generalised and renamed (`WakeHandle` is an alias). `Process::thread_id` is stored as a packed `ThreadRef`, so slot
and generation are read atomically.

- **`get_live()`** answers `None` for a recycled slot: a check, used where the tid is *reported* (`group_cpu_time_us`, the
  procfs `cpu_time`/`processor` fields, the SIGCHLD target choice) or collected for later.
- **`ThreadRef::with_live(f)`** is a *proof*: it pins the slot, checks the generation, runs `f(slot)`, unpins. A rebirth of the
  slot (`scrub_thread_slot` → `begin_rebirth`) bumps the generation and then **waits for the pins to drain before it clears
  anything**; a Dekker pair, all `SeqCst`. So an effect inside `f` cannot land on the next occupant. `f` must be short and must
  not block, yield, spawn, claim a slot, or take a lock a claim path may hold (a rebirth spins on it); IRQs are masked on the
  core for the duration. Used for `interrupt_thread` in `kill_process`/`kill_process_with_signal` and for the deferred
  `request_thread_kill` in `kill_thread_group` (which carries each sibling's recorded `ThreadRef` through its 2-second grace
  wait). `OptTidCell::{thread_ref, with_live}` are the cell-level forms.
- **The cross-thread effects that target a recorded thread now go through `with_live`** (T3): `interrupt_thread` and the
  deferred `request_thread_kill` (`kill_process*`, `kill_thread_group`); the group signal delivery's interrupt and
  `pend_signal_for_thread` (`kill_process_with_signal`'s multi-thread path, which carries each thread's recorded `ThreadRef`
  next to its tid); and the SIGCHLD raise on a parent (`raise_sigchld_for_parent`: `set_last_sigchld` and the pend in one
  section, so the siginfo side-channel and the signal land on the same incarnation; `sigchld_target_thread` returns the
  `ThreadRef`). `OptTidCell::live_ref()` is the cell accessor for "hold this reference across a later effect".
- **`tkill`/`tgkill` too** (T3): the tid is a number the caller supplied, so no stored reference exists for it. `thread_pid_map_insert`
  now records the registering thread's `ThreadRef` per slot (`REGISTERED_REF`, cleared by `thread_pid_map_remove`), and `sys_tkill`
  runs its interrupt and pend through `registered_thread_ref(slot)`'s `with_live`. A row left behind by a recycled slot (amd64
  keeps one until a sweep) carries a stale generation and is refused: the call reports success, as for a thread that just
  exited. A slot with no recorded incarnation keeps the bare-slot behaviour.
- **The grace-expiry hard terminate and the single-core terminate** (T4) run `mark_thread_terminated` through `with_live` with the
  sibling's recorded `ThreadRef`: its body is atomics, an optional trace line and the futex purge (a short spinlock), none of
  which a slot claimant holds, so it fits the contract. The 2-second-old snapshot can no longer terminate a recycled slot.
- **`Pid` newtype: decided against.** `Pid` is a `u32` alias (28 files, 304 occurrences, ~95 raw `pid: u32` parameters, plus the
  casts at the syscall boundary); tids are `usize`, so a pid and a tid cannot be swapped without an explicit cast, and the
  stale-tid class is `ThreadRef`'s. A newtype would be a 500-plus-edit sweep guarding against pid-versus-other-`u32` mixups that
  no incident motivates. Revisit if one appears.
- **Deliberately still bare-tid:** the itimer
  expiry (a per-slot table walk that owns its slot), the fault-handler pends in `akuma-exceptions` (the target is the *current*
  thread), the lifecycle functions a claimant owns (`seed_entry`, `publish_slot`, `abandon_slot`, `mark_thread_ready`), and the
  read-only diagnostics. Of the ~60 `tid: usize` functions in `akuma-threading`, the effects on *another* thread were the
  ones whose stale target was a bug class; the rest are reads of per-slot state or operate on the caller's own thread.
- Also fixed: the x86 claim path bumped the generation a second time after `scrub_thread_slot` had; one bump per rebirth now.
- **Tests:** `with_live_holds_off_a_rebirth_until_the_section_ends` runs a section on a second thread while the slot is
  released and re-claimed, and asserts the section's per-slot write survives and the rebirth returns only after the section
  ends. Mutation-checked: with the wait removed from `begin_rebirth` it fails ("the rebirth returned before the with_live
  section ended"). It runs on the host; it has not been exercised on real SMP hardware.
- **Not converted:** `kill_process_with_signal`'s per-thread loop over `all_tids` (plain tids guarded by `slot_still_owned_by`),
  and the grace-expiry hard terminate, whose effect (`mark_thread_terminated`) is not the short non-blocking kind `with_live`
  allows. The 60 `slot: usize` functions in `akuma-threading` and a distinct `Pid` type are unchanged.

### `IrqSpinlock` (`akuma-irq-lock`) — §9
A new crate, because `akuma-primitives` takes no dependencies and this needs `spinning_top`. `lock()` masks IRQs, then
acquires; the guard drops the lock, then restores the mask, and is `!Send`. This does **not** cover lock ordering.
Migrated: `IRQ_HANDLERS`, `POOL` (the scheduler's thread pool), `DMESG` and `CONSOLE_LOCK` (every IRQ-context print reaches
them). Each was verified on both boot suites. **Open:** classify the remaining ~100 static spinlocks. The rule is "any lock an
IRQ handler or the scheduler takes"; `grep -rn 'static [A-Z_]*: Spinlock<'` lists them, and a handler's call graph decides.

### `UserAddr`, `UserSlice` (`akuma-user-access`) — §8
`UserAddr` has no `Add`; `offset_of::<T: Pod>(i)` and `add` are checked, `slice(len, prefault)` validates and returns a
`UserSlice` proof. Used at the two pointer-arithmetic sites the report named, and as the parameter type of eight
`akuma-syscalls-time` handlers (the template conversion: change the parameter, wrap the raw argument once at dispatch, let
the compiler find the rest). `scripts/check_user_ptr_params.py` (pre-commit) ratchets the remaining untyped `*_ptr`
parameters per component; `--list <crate>` prints the sites. **Done:** the 189 real user pointers are `UserAddr`
(batches: `unixsock`/`net`, `fs`, the process/signal/small files, `poll`/`container`, then the amd64 handlers, `akuma-exec` and
`akuma-syscalls-time`); the budget is 0 and the hook keeps it there. Classified in "Untyped pointer classification" below.

### The self-test validation bypass (`BYPASS_VALIDATION`) — audit M7
Sealed before init since `ed65401d`; now also **compiled out** of any image built with `--features no-tests`
(`akuma-user-access` has its own `no-tests` feature and `build.rs`, reached through `akuma-exec/no-tests`). In such an image
the flag, `BypassValidationGuard` and every check that read them do not exist (`seal_bypass()` is a no-op; verified by building
the aarch64 `no-tests` release and finding no `Bypass` symbol). The two production reads were removed: `sys_spawn`'s redundant
pre-check (`copy_from_user` validates anyway; it uses `read_user_vec` now) and the amd64 `range_ok_or_bypassed` arm. In the
default image, which carries the boot suite, it is still present and sealed.

### `!Send` guards — §11
`IrqGuard`, `PreemptGuard`, `BypassValidationGuard`.

## Untyped pointer classification (2026-11-16)

`scripts/check_user_ptr_params.py` matched 210 parameters named `ptr` or `*_ptr` and typed `u64`/`usize`. Each was read by
function body (how the pointer is used) and by crate. They are not one problem.

| Class | Count | What it is | Decision |
|---|---|---|---|
| **Real user pointers** | **189** | 169 in `akuma-syscalls-glue`, 14 in the amd64 kernel's handlers (`usermode.rs`, `fd.rs`), 4 in `akuma-exec` (`clone_thread`'s two tid pointers and the fork/vfork `stack_ptr` value), 1 each in `akuma-syscalls-ipc` and `akuma-syscalls-time` | convert to `UserAddr` |
| **Boundary primitives** | 12 | the validators (`user_range_ok`, `validate_user_range`, `upper_half_range_ok`), the cstr walk and byte read in `akuma-user-access`, and amd64's `range_ok`/`read_bytes`/`write_bytes`/`read_val`/`write_val`/`read_cstr` | keep raw: this is the layer where a raw address becomes a checked one |
| **Not user pointers** | 9 | kernel heap pointers (`akuma-alloc`), a boxed-closure pointer (`akuma-switch`), the device-tree `dtb_ptr` (`akuma-kernel`, `akuma-kernel-glue`), a test helper (`akuma-threading`) | false positives of the name match |

The last two classes are now excluded from the ratchet (with the reasons in the script), so its budget, **189**, counts only
what is actionable.

**How the 189 are used inside their functions** (a heuristic on the body): about 130 only copy through the pointer
(`copy_from_user*`, `read_user_into`, `write_user_val`, `validate_user_ptr`); about 35 of those also test it against `0` first
(a NULL "optional out-parameter", e.g. `accept`'s address); about 55 only pass it to another handler or helper (the AF_INET
and AF_UNIX `dispatch_*`/`sys_*` pairs, `execve`/`spawn` and the amd64 twins, `pselect6`/`ppoll`), which therefore convert as
a chain; 3 are unused (`_addr_len_ptr`, `_sigmask_ptr`, `_data_ptr`, kept for ABI shape); and the rest are one-offs
(`trace_*` debug helpers, `sys_core_init`'s program pointer).

**Why convert, since none of this is a bug today.** 128 functions take these pointers, and 95 of them also take another bare
`u64`/`usize` (a length, a flag, an fd): a pointer and a length swapped at a call still compiles. 17 take four or more. A
`UserAddr` makes the pointer a different type from the integers beside it, gives `offset_of`/`add` instead of raw `+`, and
makes `slice()` the one validation. The previous defects in this family (validate-then-ignore, wrapping `iov + i * 16`) are
already fixed at their sites; what remains is preventing the next one.

**Conversion** (done 2026-11-17, in batches, with the compiler's JSON diagnostics wrapping each mismatched argument so the call
sites needed no hand edits): a handler takes `UserAddr` and shadows it with the raw value at the top of its body, so the body
is unchanged and the dispatch wraps `args[n]` once. Glue's own `validate_user_ptr` and `copy_from_user_str` stayed raw `u64`:
they are the boundary helpers beside the `akuma_user_access` copy family, and converting them wrapped ~120 call sites for
nothing. The plan that was followed:

1. `unixsock.rs` (12) and the matching `net.rs` `dispatch_*` (33): the largest pass-through chain, and the one with the most
   same-typed neighbours (`addr_ptr`, `len_ptr`, `addrlen_ptr`).
2. `fs.rs` (43): the most call sites; mostly `buf_ptr` + `count`.
3. `proc.rs` + `execve.rs` + amd64 `usermode.rs` (28 + 5): `execve`/`spawn`/`wait4`, converted with the amd64 twins.
4. `poll.rs`, `signal.rs`, `container.rs`, and the remaining small files (about 50).

Each step is one crate-local sweep with the pattern: change the parameter to `UserAddr`, wrap `args[n]` once at dispatch, let
the compiler find the rest, run both boot suites, lower the budget with `--update`.

**What this does not do yet.** The bodies still read the raw `u64` after the shadow; the type protects the signature (a pointer
cannot be swapped with a length or an fd) and the call sites, not the arithmetic inside. Moving a body onto `offset_of` /
`slice()` is incremental and is not required for the ratchet.

## Tests

- **Isolation** — `process_tests::test_process_memory_isolated_except_cow` (aarch64) and
  `uas_tests::isolation_except_cow_test` (amd64): unrelated processes share no physical frame, a page only one mapped is
  unreachable from the other, and after a fork every frame visible in two spaces is read-only, CoW-marked/counted ≥ 2, while an
  unrelated third process is untouched. These read page tables and frames; they do not execute a user read from a second
  process.
- **Behavioural probe (amd64, T10):** `userspace/probes/amd64/isoprobe` runs real processes, no page-table reading:
  a fork child sees the parent's secret through the COW share and writes its own copy; the parent's bytes are unchanged; a
  `fork`+`execve`'d peer (a fresh address space) loads the parent's address and is killed by `SIGSEGV`; a harness-sanity step
  aims the same flow at an address mapped in the peer and requires it is *not* reported killed (so the check cannot pass by always
  saying "killed"); a load of a kernel-half address is killed by `SIGSEGV`. `scripts/run_isolation_probe.sh` builds the kernel and
  disk, boots it under KVM (TCG if there is no `/dev/kvm`) with `INIT=/bin/isoprobe`, and exits 0/1/2 for pass/fail/no verdict.
  Mutation-checked: the fork walk keeping the child's mapping writable fails it ("COW leak: the child's write is visible in the
  parent"); aliasing PML4 slot 0 into every new space breaks the kernel outright (a page-table-walk panic, no verdict, exit 2).
  **aarch64 has no counterpart** (there is no `aarch64` musl or no_std userspace target installed here to build one).
- **Mutation-checked (2026-11-17), each reverted afterwards.** aarch64 under QEMU: skipping the parent's read-only demotion in
  `cow_share_and_demote_range` fails it ("a frame mapped in two processes is writable in one of them"); making two unrelated spaces
  map the test's page 3 to one frame fails it ("two unrelated processes share a physical frame", plus its knock-on checks).
  amd64 under KVM: the same shared-frame mutation in `map_page` fails five of its checks, and dropping the CoW marker in
  `map_page_pte` fails "every frame in two spaces is read-only, CoW-marked and counted" (and 13 fork tests).
- Host unit tests: `Errno` (incl. `from_negated`), `FileKey`, `Pages`/`PageRange`, `IrqSpinlock`, `SpawnBox`, `munmap_len`,
  `mremap::plan`, `ThreadRef` (packed round trip; stale after a slot's rebirth) and `OptTidCell` (`get` vs `get_live`). The crates
  above `akuma-mmu` build for the host since 2026-11-17 (`akuma-exec`: 112 of 114 pass; the two failures are old, see
  `proposals/FUTURE_WORK.md` E3).

How they were run: aarch64 under QEMU/TCG (`cargo build --release`, then `scripts/cargo_runner.sh` with `INSTANCE=10` so the
host ports are unprivileged, and the active toolchain's `rust-objcopy` on `PATH`); amd64 under QEMU with KVM
(`sh amd64/run.sh -accel kvm -cpu host`, `DISK=<img>` from `amd64/mkdisk.sh`). Not built or run: anything outside those two.

## Open work (what the report listed that is not done)

3. **§5** the 60 `slot: usize` functions in `akuma-threading` and a distinct `Pid` type; converting the remaining acting sites
   to `with_live` where their effect fits its contract.
4. **§8** the 189 untyped user-pointer parameters (classified below; the other 21 matches are validators or not user pointers). And deleting `BYPASS_VALIDATION` outright: it is compiled out of `no-tests`
   images now (below), but the boot self-tests still use it at ~125 sites that pass kernel buffers as user pointers; each needs
   a real user mapping instead (`proposals/FUTURE_WORK.md`).
5. **§9** classifying and migrating the other static spinlocks.

Out of scope on purpose, as in the report: newtypes for every id, `TidSlot` alone, lock ordering in types, may-allocate /
may-sleep tokens, typed PTE flags (already planned), a canonical-path type for the VFS.
