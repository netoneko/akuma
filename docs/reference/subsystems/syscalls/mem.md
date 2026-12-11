# mem syscalls

mmap / munmap / brk / mremap / mprotect / madvise / msync / membarrier. Source:
`src/syscall/mem.rs`. For PMM, the kernel heap allocator, CoW fork, lazy
regions, the mmap bump allocator, MAP_FIXED, lazy anonymous mmap, and page
eviction, see [`../memory.md`](../memory.md) — this doc covers only the
syscall entry-point layer: argument validation, error codes, and quirks
visible at the syscall boundary.

> **Stability: B (verify behaviour).** Upgraded from C on 2026-08-29: the
> family's decisions and its region algebra now have 62 host tests behind them
> (`akuma-syscalls-mem` 41, `akuma-mmap` 21) and a live gate that runs all ten
> probes (`scripts/mem_suite.py`), where before there was neither. Verified the
> same day on **both** platforms — QEMU (3 boots, 0 FAILED) and Firecracker under
> Lima (307 PASSED, 0 FAILED, 0 POISON) — with `mem_suite` 10/10, and benchmarked
> against real Linux (see below).
>
> Still not A, and the reasons are specific: region-boundary bugs surface here
> first, and the fault
> path — where the measured gap to Linux actually is — is untouched by any of the
> above. ~~`cowstale` is a known open flake that also fails on `main`~~ —
> **corrected 2026-08-30**: the stale-write-fault residual got its second fix
> stage (absorb re-checks after the fault-slot wait and at SIGSEGV delivery,
> `archive/COWSTALE_FORK_THREAD_SEGV.md` header); at SMP=4 in-boot it went
> hammer 1/15, classic 0/8, but the hammer survivor keeps the class off grade-A
> until explained.
>
> The recurring lesson: **validate arguments before calling `lookup_process`** —
> an `EINVAL`/`EFAULT` check done first keeps a kernel-test caller (no current
> process) from getting `ESRCH` instead of the argument error Linux expects.
> Two 2026-08-29 defects were the same lesson at a different scale: `len` was
> not validated at all, so `mmap(len=-1)` and `madvise(len=-1)` became unbounded
> kernel loops reachable from unprivileged userspace.

## Where the logic lives (2026-08-29)

The family's pure decisions and its region algebra were extracted so they could be
host-tested instead of boot-tested. Three homes, and the split is the point:

| what | where | why there |
|---|---|---|
| mapping-kind plan (lazy/eager, file-backed, shared-writable, `shared_anon`), `MAP_FIXED` validation, `munmap` sizing, mremap's move-vs-expand, madvise's advice decode, `MADV_DONTNEED`'s range + per-page rule, membarrier decode | [`crates/akuma-syscalls-mem`](../../../../crates/akuma-syscalls-mem) | pure over the argument bits; **never sees a region**, which is what keeps it a leaf beside `-sync` and `-poll` |
| `MmapRegion`, `PhysFrame`, CoW-fork inheritance, `munmap`'s clip-and-split, the PTE permission vocabulary (`user_flags`, `is_write`) | [`crates/akuma-mmap`](../../../../crates/akuma-mmap) | region *algebra*; zero dependencies, so it cannot lock, allocate or name a `Process` |
| every probe, lock, frame, page-table edit, TLB flush, user-memory access; `Process::vm_lock` / `vm_with_regions`; `dontneed_count_shared` / `dontneed_apply`; the fault path | `src/syscall/mem.rs`, `crates/akuma-exceptions/src/lib.rs` | effects, and arguments about locking and hardware |

If a change to `akuma-syscalls-mem` finds itself wanting `MmapRegion`, the seam is
drawn in the wrong place — move the seam, do not add the dependency.

## Known divergences from Linux

Preserved on purpose and pinned by a test named to say what it is, so an
extraction stays A/B-able against what it replaced. Numbering matches
`akuma_syscalls_mem`'s crate docs.

| # | divergence | pinned by |
|---|---|---|
| 1 | `munmap(addr, 0)` unmaps **one page**; Linux returns `EINVAL` | `diverge_munmap_zero_length_unmaps_one_page` |
| 2 | `MADV_DONTNEED` with an unaligned start rounds **down**, clearing a strict superset of Linux's range including the caller's partial head page; Linux returns `EINVAL` | `diverge_unaligned_start_rounds_down_and_covers_the_head_page`, counted by `DONTNEED_UNALIGNED` |
| 3 | `MADV_FREE` returns `EINVAL` — deliberate: Redis reads it as "older kernel" and starts, where a fabricated 0 sends it into a self-check it cannot pass without `/proc/<pid>/smaps` | `diverge_madv_free_is_einval_not_success` |
| 4 | every other advice returns success without acting, including ones Linux implements | `diverge_unknown_advice_reports_success` |
| 5 | a shrinking `mremap` returns the old address and leaves the tail mapped; Linux unmaps it | `diverge_shrink_is_in_place_and_leaves_the_tail_mapped` |
| 6 | *(resolved 2026-11-12)* `MAP_FIXED_NOREPLACE` refuses an occupied range with `EEXIST` on both kernels | `mapnoreplace` probe |
| 7 | `membarrier` recognises only `QUERY`/`PRIVATE_EXPEDITED`/`REGISTER_PRIVATE_EXPEDITED`; `GLOBAL` (1) and the `SYNC_CORE` family are `EINVAL` | `diverge_global_and_unknown_commands_are_einval` |

`/proc/<pid>/` is not populated (no `smaps`, `maps`, `statm`), which `smapsdirty`
reports as DIVERGE rather than FAIL.

## Testing

```bash
# Host, milliseconds — the decisions and the region algebra
cargo test -p akuma-syscalls-mem -p akuma-mmap --target $(rustc -vV | grep '^host:' | cut -d' ' -f2)

# Live guest — the c_stress memory probes
scripts/mem_suite.py --port 2322            # add --only <a,b> for a subset

# Cost, A/B/A, ratio-to-getpid not ns
scripts/benchmarks/mem_ab_run.sh <label> <outdir> 4
```

`mem_suite.py` refuses to score a **silent** probe as a pass — output must exist,
exit must be 0, no `FAIL` word — and treats `DIVERGE` as green. `mem_op_cost`
takes a third argument `hostile` (default 1); `hostile=0` skips the two arms a
pre-2026-08-29 kernel cannot survive, so a baseline A/B arm can still run.

### Where this family stands, measured (2026-08-29)

`mem_op_cost` is built as one static musl binary and run on **both** kernels, so
the code is identical and only the kernel differs. Ratios are to each kernel's own
`getpid`, because Akuma runs under QEMU and the Linux baseline under Apple `vz` —
absolute nanoseconds across the two are not comparable.

| arm | Akuma | Linux | Akuma / Linux |
|---|---:|---:|---:|
| `mremap_inplace` | 0.97x | 1.30x | **0.75x** |
| `mmap_einval` | 1.00x | 1.18x | 0.85x |
| `mremap_efault` | 1.00x | 1.18x | 0.85x |
| `madv_willneed` | 1.24x | 1.46x | 0.85x |
| `membarrier` | 0.94x | 0.97x | 0.97x |
| `brk_query` | 1.22x | 1.02x | 1.20x |
| `mprotect_noop` | 2.76x | 1.34x | **2.06x** |
| `munmap_noent` | 2.99x | 1.12x | **2.66x** |
| `madv_unmapped` | 4.38x | 1.61x | **2.72x** |

**The split is clean and it says where to work.** Every *decode* path — the part
`akuma-syscalls-mem` owns — is at or better than Linux. The whole remaining gap is
the three arms that do real page work: TLB maintenance, region bookkeeping and the
per-page walk. Nothing in the extracted crates is on the critical path for those.

The most recent win there shows the shape of what is available: `madv_unmapped`
was **13.94x** before `madvise_dontneed_range` stopped taking a lock per page
(`docs/archive/CONSOLE_LOG_COST.md` §9), and is 4.38x now — still 2.72x Linux.

Syscall floor for scale: Akuma 152 ns, Linux 105 ns (1.45x, different
hypervisors). `getuid` is `FastPath::Leaf` and costs **0.72x** Akuma's own
`getpid`; the same call on Linux is 1.00x of its own — that tier has no Linux
counterpart.

Reproduce the Linux side with `userspace/probes/memprobe/c/build.sh --push-lima fc`.

**A `mprotect` bug this gate found — fixed 2026-08-29, and the fix is four
changes because the bug was four writers.** A child writing to a page its parent
had `mprotect(PROT_READ)`-ed did not `SIGSEGV`: the EL0 write-fault handler's
CoW-break arm fires on `cow_ref > 0` alone and hands the writer a private
*writable* copy. A CoW-demoted page and an `mprotect`-demoted page are both
read-only in the PTE; the region's recorded protection is what distinguishes them,
and the CoW arm never consulted it.

Gating the CoW break on that record is correct in principle and broke `rustc`
three times in a row in practice, because **`MmapRegion::flags` had only ever been
read to GRANT a write, and every writer was sloppy in a way that is invisible to a
granting reader and fatal to a denying one**:

| writer | wrote | denied |
|---|---|---|
| `MmapRegion::owned()` | `NONE` meaning "unrecorded" | every region built without explicit flags |
| `update_eager_region_flags` | a sub-range `mprotect` against the **whole** region | a guard page's neighbours |
| `sys_mremap` | `old_flags.unwrap_or(NONE)` | every `mremap` of a lazy or sub-range source — i.e. every `realloc` |
| `fork`'s region copy | the value without "was it recorded" | a child of an unrecorded parent |

All four are fixed: `MmapRegion::prot_recorded` / `recorded_prot()` separate a
statement from a default; `mprotect` now **splits** the region
(`akuma_mmap::mprotect_eager_regions_in_range`) so a piece's flags describe that
piece alone; `mremap` produces `MmapRegion::owned()` for an unknown source; and
`fork` carries `prot_recorded`. Removing any one brings the crash back.

The bug class, the three failed fixes, and the two structural tells that a record
is grant-only are written up in
[`archive/GRANT_RECORDS_VS_DENY_RECORDS.md`](../../../archive/GRANT_RECORDS_VS_DENY_RECORDS.md).
Read it before adding a reader to any permission record.

Verified: `eager_mprotect_probe` both phases, and an in-VM `cargo build --release`
of Akuma in devbox-smoltcp — the reproducer that killed `thiserror-impl` and
`zerocopy-derive` on every run — now finishes in 1m 39s with **0 SIGSEGV and 0
`[MPROTECT-DENY]`**.

Probe: `userspace/probes/forktest/c_stress/eager_mprotect_probe`.

## Syscall table

All always-on (no `sc-*` gate; see [`../syscalls.md`](../syscalls.md) "The
`src/syscall/` split").

| Syscall | nr | Entry point |
|---|---|---|
| `brk` | 214 | `sys_brk` |
| `munmap` | 215 | `sys_munmap` |
| `mremap` | 216 | `sys_mremap` |
| `mmap` | 222 | `sys_mmap` |
| `mprotect` | 226 | `sys_mprotect` |
| `msync` | 227 | `sys_msync` |
| `madvise` | 233 | `sys_madvise` |
| `membarrier` | 283 | `membarrier_cmd` |

## Argument validation & error codes

**`mmap`** (`sys_mmap`, glue — both kernels since 2026-11-12; amd64 keeps only
`/dev/fb0` and the `/dev/kvm` census in its dispatcher). Everything decidable
from the arguments is refused **before** the process lookup, so a kernel-test
caller with no current process gets Linux's errno, not `ESRCH` (a crash
regression test, `crash14: addr = 0xffffffffffffffea`, pins the ordering):
- `len == 0` → `EINVAL`; `len` past the user half → `ENOMEM`.
- `PROT_WRITE | PROT_EXEC` is **granted**, as Linux grants it. V8 needs it on
  its 512 MB code range (`jitprobe.c`,
  `docs/archive/AKUMA_AMD64_CHROMIUM_KERNEL_WORK.md` Fix 18). The ELF loader's
  refusal of a writable+executable *segment* is a separate rule and stands.
- `MAP_FIXED`/`MAP_FIXED_NOREPLACE`: unaligned `addr` → `EINVAL`; `addr` below
  one page, or the range past `akuma_mmu::USER_VA_END` → `EINVAL`; the range
  overlapping the kernel's RAM identity map (`ProcessMemory::kernel_hole()`:
  AArch64 only, scales with RAM; empty on amd64, whose `ld.so` loads at 1 GiB)
  → `EINVAL`.
- A file mapping at an unaligned offset → `EINVAL`.
- No owner process → `ESRCH`.
- A file mapping whose fd is not a regular file (socket, pipe, directory, a
  `/dev` node) → `EACCES`; `/dev/zero` maps as anonymous memory. A writable
  `MAP_SHARED` mapping of an fd not opened for writing → `EACCES`, and of a
  file the kernel's shared table cannot key (no inode) → `EACCES`.
- `MAP_FIXED_NOREPLACE` over anything — a region, or a page no region records
  (page walk capped at 256 MiB) → `EEXIST`. `MAP_FIXED_NOREPLACE` wins over
  `MAP_FIXED` when both are set, as on Linux.
- No gap in the placement window for a non-fixed request (`vm_alloc_mmap`) → `ENOMEM`.
- Eager frame batch alloc fails, and reclaim-and-retry also fails: the mapping
  silently degrades to a lazy region instead of failing (a writable `MAP_SHARED`
  file mapping is always lazy and never gets here) (see `../memory.md` "Userspace memory
  model" — lazy anonymous mmap).

**A `MAP_SHARED|MAP_ANONYMOUS` mapping is never demand-paged.** Fork shares it
by identity by walking the parent's present pages; a page not yet faulted is
not one, and each side would fault a private frame. A writable `MAP_SHARED` file
mapping is a lazy region carrying both a `file` and a `shared_write` record, and
its pages are the shared writable table's (§ "Writable MAP_SHARED file-backed
mappings" below).

**`mremap`** (`sys_mremap`, glue `mem.rs`; **both kernels** since 2026-11-12):
- `MREMAP_FIXED` → `EINVAL`. The placer chooses the address, and returning a different one than
  the caller named is a confident wrong answer, so the flag is refused rather than ignored.
- `new_size == 0` → `EINVAL`; `old_addr` misaligned → `EINVAL`.
- `old_addr >= user_va_limit()` → `EFAULT`.
- Shrink (`new_pages <= old_pages`) → returns `old_addr` unchanged, a no-op
  (matches Linux; no copy performed).
- `!MREMAP_MAYMOVE` (grow in place only): `ENOMEM` if `old_addr` **is**
  mapped (can't satisfy an in-place grow) vs. `EFAULT` if it **isn't** mapped
  at all. This `ENOMEM`-vs-`EFAULT` split is deliberate and Linux-shaped —
  see Background: JSC's GC used to get `ENOMEM` for every unmapped probe
  address and couldn't distinguish "not my mapping" from "can't grow here".
- `MREMAP_MAYMOVE`, no process → `ESRCH`; no room → `ENOMEM`.
- **A move re-points pages; it never copies them.** The new region is demand-paged and carries the
  old one's recorded protection (or its absence), `file`, `shared_write` and `shared_anon` records,
  advanced to `old_addr`'s place. `UserAddressSpace::move_present` moves each present leaf with its
  bits (a CoW page stays CoW, a device page keeps its cache type); a page never touched stays
  absent and faults in from the same source. Then `unmap_range` retires the source. No frame is
  allocated, and no copy loop exists that could stop early and look finished
  ([`AKUMA_ONE_MREMAP_MADVISE.md`](../../../archive/AKUMA_ONE_MREMAP_MADVISE.md)).

**`brk`** (`sys_brk` → `Process::set_brk`; **both kernels** since 2026-11-12). brk's ABI has no
errno: a refusal answers the current break, and musl's `__expand_heap` then falls back to `mmap`.
- `new_brk == 0` → the current break. No process → `0`. Below the initial break → refused.
- **Growth** maps zeroed pages eagerly. It is refused when it asks for more pages than the PMM has
  free, when a region overlaps it, or when any page in it is already mapped: amd64's interpreter
  sits at `0x3000_0000`, 512 MiB above a PIE program, and is in no region. Nothing pre-maps the
  heap and no region records it, on either kernel. Out of
  memory part-way undoes this call's pages and refuses.
- **Shrinking** unmaps the pages past the new break, so a regrowth reads zeros.
- Heap pages are in no region. `MADV_DONTNEED` advises them anyway; fork copies them with the
  page table. Probe: `brkgrow` in `scripts/mem_suite.py`
  ([`AKUMA_ONE_BRK.md`](../../../archive/AKUMA_ONE_BRK.md)).

**`mprotect`** (`sys_mprotect`, glue `mem.rs`; **both kernels** since 2026-11-12 — amd64
dispatches it to glue):
- `addr` misaligned → `EINVAL` (checked before `len`, so `mprotect(odd, 0)` is `EINVAL`).
- `len == 0` → `0` (no-op success, matches Linux).
- `addr + len` past `akuma_mmu::USER_VA_END` → `EINVAL`. On amd64 this is what stops a walk
  of the kernel's shared upper half.
- Owner process lookup fails → `ESRCH`, as `mmap`/`munmap`.
- The regions split on exactly the range; then `UserAddressSpace::reprotect_present`
  rewrites every **present** page (absent pages are not an error; a lazy page picks up the
  new protection from its region when it faults).
- **A page whose frame is still copy-on-write shared stays without write**
  (`akuma_cow::marks_cow`), so the next store copies it — unless its region is shared *by
  identity* (`shared_anon`, `shared_write`), where it is granted the write. Never grant a
  write to a shared private frame from `mprotect`: the store lands in every holder
  ([`AKUMA_MPROTECT_CONVERGENCE.md`](../../../archive/AKUMA_MPROTECT_CONVERGENCE.md); probe
  `cowprotect` in `scripts/mem_suite.py`).

**`munmap`** (`sys_munmap`, both kernels): checked in Linux's order —
unaligned `addr` → `EINVAL`; `addr + len` past `akuma_mmu::USER_VA_END` →
`EINVAL`; owner lookup fails → `ESRCH`. `len` is page-rounded; unmapping an
address with nothing mapped there is **not** an error (matches Linux — silently
succeeds). The body, `unmap_range`, is one shape for every caller:

1. write back the shared writable table pages in the range while still mapped,
   unmap them and reap the entries whose frames that released
   (`release_shared_write`);
2. detach **every** region in the range, eager and lazy, and unpin each file
   no region names afterwards (`akuma_exec::process::detach_regions_in_range`);
3. sweep the whole range by live PTE (`UserAddressSpace::unmap_present`) and
   free, outside the address-space lock, the frames the ledger says this space
   held last.

**Never free by the region's recorded frames**: the record goes stale on every
CoW break and `MADV_DONTNEED`. **Never sweep only the regions' pages**: a range
may hold pages no region claims. A kernel's own callers (`MAP_FIXED`, `mremap`,
exit's shared-mapping release) use `akuma_syscalls_glue::mem::unmap_current`
([`AKUMA_ONE_MUNMAP.md`](../../../archive/AKUMA_ONE_MUNMAP.md)).

**`madvise`** (`sys_madvise`, `mem.rs:1001`): `MADV_FREE` returns `EINVAL`
(deliberately — see below); everything else returns `0` unconditionally, and OOM
during `MADV_WILLNEED` pre-faulting is silently swallowed.

`MADV_FREE`'s `EINVAL` is not a gap, it is the correct answer and load-bearing:
Redis probes `MADV_FREE`, reads `EINVAL` as "older kernel, presumably
unaffected", and starts — where a fabricated `0` sent it into a THP-corruption
self-check it cannot pass without `/proc/<pid>/smaps`
(`../../../archive/LONG_ROAD_TO_REDIS.md` §5). The **consequence** is that
`MADV_FREE`-probing allocators (jemalloc, mimalloc) fall back to
`MADV_DONTNEED`, so all of that traffic lands on the arm below.

### `MADV_DONTNEED` — breaks sharing, does not drop the mapping

`madvise_dontneed_range` (glue `mem.rs`; **both kernels** since 2026-11-12). What it touches:

- **Only pages inside a recorded region, or the `brk` heap.** The ELF image is mapped by the loader
  and is in no region; zeroing its text or data destroys the program with no way to re-read it.
  Regions are walked a fixed batch at a time, so the walk allocates nothing.
- **Never a device page.** A frame outside the PMM's RAM (`akuma_pmm::contains`, e.g. `/dev/fb0`)
  reads as absent to both passes.
- **A lazy file-backed page is dropped**, and the next touch re-reads the file.
- **A page of the shared writable table** is written back and dropped by
  `release_shared_write`, never zeroed (that would zero it for every mapper).
- No process → `ESRCH` (`len == 0` is `0` first).

Per anonymous page, the rule is `dontneed_page_action(mapped, cow_ref)`:

| `cow_ref` | What it means | Action |
|---|---|---|
| 0 | never shared | zero the frame in place, no allocation |
| 1 | the peer already went away (exited, or broke CoW itself) | zero in place |
| **≥ 2** | **another address space maps this frame** | **break the share** |

`cow_ref` counts **address spaces**, and the first share inserts 2
(`akuma_pmm::cow_ref_inc`), so 2 is the smallest value meaning "someone else can
see this frame". Breaking the share = `unmap_and_free_page(va)` — the usual
`released_last_va` gate, so `pmm::free_page` routes through `cow_ref_dec` and
declines to free the frame while the peer holds it — then a freshly zeroed
private frame mapped at the same VA with the **region's** recorded protection
(`RW_NO_EXEC` when it records none), never the old PTE's bits.

**Until 2026-08-14 every page in that bottom row was `memset` in place**, which
after a `fork` wrote through the frame the peer was still reading: the peer's
page went to zeroes, 0 of 4096 bytes surviving. That is the mechanism behind the
cargo null-`Rc` crash — cargo forks per rustc invocation, so its heap is exactly
that shape. (The corruption is proven; that the crash *took* this route is a
strong inference, and `dontneed_shared_frame` during a build is what settles it.)
See
[`../../../archive/MADV_DONTNEED_SHARED_FRAME.md`](../../../archive/MADV_DONTNEED_SHARED_FRAME.md).

**Why not Linux's drop-the-mapping.** Linux unmaps and lets the next touch
refault. That does not work here: **eager `mmap`s register no lazy region**
(≤ `config::MMAP_EAGER_MAX_PAGES` = 16 pages), so `ensure_user_page_mapped` would
have nothing to demand-page from and the next touch would be SIGSEGV rather than
a zero page. A private zero frame gives the caller the identical observable
result — mapped, readable, all zeroes — uniformly across eager and lazy mappings.

**Two passes, and why.** Frames must be allocated **outside** `as_lock` (the
PMM's reclaim path re-enters it and the `Spinlock` is not reentrant), but the
state that says how many are needed is in the page tables. So
`dontneed_count_shared` counts under the hold, the allocation happens between the
holds, and `dontneed_apply` re-reads every page and acts on what it finds *then*.
A peer that broke CoW inside that window is simply seen as unshared; a page that
became shared inside it (a concurrent `fork`) finds no spare frame and is
**skipped**, never wiped. The same skip absorbs a PMM that cannot serve the
batch — the advice is advisory, and failing to zero the caller's own page beats
zeroing someone else's.

**Counters** (`dontneed_audit_line`, in the PSTATS `[MADV]` line):

| Counter | Reads |
|---|---|
| `dontneed_shared_frame` | pages whose share was broken — before the fix, each one was a corruption |
| `dontneed_skipped` | shared pages left untouched for want of a frame. Expected 0; climbing means memory pressure is reaching this path |
| `dontneed_unaligned` | **still-open divergence**: Linux rejects a non-page-aligned `start` with `EINVAL`, this rounds it **down** (`dontneed_zero_range`), so the cleared range is a strict superset of Linux's and includes the caller's live head page. Has never read non-zero |

**Semantic gap (unchanged by the fix):** `MADV_DONTNEED` does not return pages to
the PMM, so a caller relying on it to shrink RSS will not see that effect. Doing
so would require teaching the eager path to register a region first.

**Regression coverage:** `madvshared` (in `verify_trim.py`'s `EXERCISES`, and
calibrated against real Linux arm64) and the boot test
`madvise_dontneed_spares_shared_frame`.

**`msync`** (`sys_msync`, glue `mem.rs`; both kernels): `addr` 0 or unaligned →
`EINVAL`; `len == 0` → `0`; no process → `ESRCH`. Otherwise it writes back the
shared writable pages present in the range and returns `0`, also for a range with
no such mapping (as Linux: a no-op on a clean/private range is a success).

**`membarrier`** (`membarrier_cmd`, `mem.rs:582`): `CMD_QUERY` returns a
capability bitmask (`0x18` = `PRIVATE_EXPEDITED | REGISTER_PRIVATE_EXPEDITED`).
`CMD_REGISTER_PRIVATE_EXPEDITED` is a no-op success. `CMD_PRIVATE_EXPEDITED`
issues a real `dsb ish` + `isb`. Any other cmd → `EINVAL`.

## `MAP_FIXED` replaces exactly as `munmap` removes

Whatever a `MAP_FIXED` mapping lands on is removed by glue's `unmap_range`, the function that
is `munmap`'s body. That covers eager regions (clipped, frames freed from the live PTE, shared
file pages written back), lazy regions and stray pages. Then a `PROT_NONE` reservation takes the
range until the new mapping is installed, so the placer cannot hand it to a `CLONE_VM` sibling
in between.

**Never clear a range by `unmap_page` alone.** It clears the PTE and nothing else. The frame
stays in the ledger until exit, and the old `MmapRegion` stays in the list under the new one,
which breaks the no-overlap invariant every region lookup relies on. Any path that replaces a
mapping goes through `unmap_range`. Gates:

- `userspace/probes/forktest/c_stress/mapfixed.c`, the `mem_suite.py` probe, measures free memory
  over 2000 replace cycles;
- `test_map_fixed_replaces_eager_mapping` (boot suite) checks the record count and the PMM.

[`archive/AKUMA_MAP_FIXED_EAGER_LEAK.md`](../../../archive/AKUMA_MAP_FIXED_EAGER_LEAK.md)

## Writable MAP_SHARED file-backed mappings (writeback)

One table for both kernels, `akuma_exec::shm` over `akuma-fpcache-rw`: every process that maps
page `p` of a file `MAP_SHARED|PROT_WRITE` maps **one frame**, writable and never CoW-marked,
keyed `(mount, inode, p)`. The region carries `shared_write` (mount, inode, offset, path) beside
its `file` record; fork shares its present pages by identity and copies the record.

- **Fault.** Both kernels' fault paths call `shm::fault_page` (a hit maps the peer's frame; a miss
  reads the file's current page and publishes it) for a `shared_write` region, and
  `shm::map_existing` first for a read-only page of any other file mapping, so a reader sees a
  writer's frame. A private writable mapping never takes the writer's frame.
- **Write-back** (`flush_shared_write`): `msync`, `munmap`/`MAP_FIXED`/`mremap`'s source,
  `MADV_DONTNEED`, exit and `execve` write each present page below the file's current size — by
  path while the path still names the inode, by inode otherwise. Then those callers unmap and
  reap only the entries whose frames the unmap released (`shm::reap_released`).
- **`write(2)`** and truncation are copied into the mapped frames (`MappedFileHooks`, registered by
  `akuma_vfs_glue::init_shared_write`); an inode's entries go when ext2 frees it.

Design, invariants and what is not promised:
[`../amd64-shared-write-mmap.md`](../amd64-shared-write-mmap.md);
[`AKUMA_ONE_SHARED_WRITABLE_TABLE.md`](../../../archive/AKUMA_ONE_SHARED_WRITABLE_TABLE.md).

## memfd seals

A memfd's seals (`F_ADD_SEALS`/`F_GET_SEALS`) belong to the **file**. `KernelFile::seals` is one `Arc<AtomicU32>`
shared by every copy of the descriptor: `dup`, `fork`, `SCM_RIGHTS`, and a `/proc/self/fd/N` reopen
(`KernelFile::with_seals_of`). Every other file carries `None` and answers `EINVAL` to both commands.

The decisions are `akuma_syscalls_mem::seals`:

- **The initial set:** `F_SEAL_SEAL` unless `MFD_ALLOW_SEALING`.
- **`F_ADD_SEALS`:** `EPERM` once sealed, `EINVAL` for an unknown bit, `EPERM` on a descriptor not open for writing.
- **The checks:**
  - `write` and `pwrite` (and so `writev` and `pwritev`): `EPERM` under `F_SEAL_WRITE`/`F_SEAL_FUTURE_WRITE`, or
    under `F_SEAL_GROW` past the end.
  - `ftruncate`: `EPERM` under `SHRINK`/`GROW` in the direction the size moves.
  - `fallocate`: `EPERM` for a hole punch under a write seal, or for an extending allocation under `GROW`.
  - A new `MAP_SHARED|PROT_WRITE` `mmap`: `EPERM` under a write seal.

**Never answer a seal command without the shared cell.** A stub that returned 0 is what made Firefox's children
refuse every shared-memory region. Two divergences are pinned in the module: `F_SEAL_WRITE` does not check for
existing writable mappings (`EBUSY` on Linux), and `mprotect` does not consult seals. `memfd_create` is one implementation for both
Akuma kernels, `akuma_syscalls_glue::mem::sys_memfd_create`. Incident: [`FIREFOX_MEMFD_SEALS.md`](../../../archive/FIREFOX_MEMFD_SEALS.md).

**A memfd is RAM: an unlinked file on the host's `/dev/shm`** (a `MemoryFilesystem`), made there whatever the
caller's namespace or `chroot` (`akuma_vfs_glue::with_host_view`), so a sandbox with no `/tmp` or `/dev/shm`
(bwrap `--unshare-all`) still gets one. After the open it is served by inode, never by path, and the fd's
`InodePin` keeps it alive. A kernel with no `/dev/shm` falls back to the host's `/tmp`, i.e. ext2, where every
write is synchronous ([`GLYCIN_FD0_SO_PEERPIDFD.md`](../../../archive/GLYCIN_FD0_SO_PEERPIDFD.md),
[`MEMFD_FTRUNCATE_SPARSE.md`](../../../archive/MEMFD_FTRUNCATE_SPARSE.md)).

## Placement: one placer, over the region list

Both kernels place with `akuma_mmap::place::find_free_va_from`: first fit over
`mmap_regions` from the per-process cursor (`ProcessMemory::next_mmap`), wrapping
once to the window's base, never into the window's hole (AArch64's kernel RAM
identity map, `[KERNEL_VA_START, kernel_va_end())`). A freed range is free again
as soon as its regions are gone; **there is no free list**. AArch64's window is
`ProcessMemory`'s `[mmap_base, mmap_limit)`; amd64's is still `[MMAP_BASE, MMAP_TOP)`
until its `mmap` moves to glue.

**Place and record in one hold.** `Process::vm_alloc_mmap` places under the region
lock and inserts a `PROT_NONE` demand-paged reservation before releasing it; the
mapping replaces it (`vm_install_region`, or a lazy push) or gives it back
(`vm_release_reservation`). Placing without recording lets two threads of one
process get the same range
([`AKUMA_ONE_VA_PLACER.md`](../../../archive/AKUMA_ONE_VA_PLACER.md)).

Since 2026-09-17 that order is an **invariant maintained by every writer, on
both kernels**, and it is what lets every walk over the list be a binary search.
`akuma_mmap::insert_region_sorted` owns it and documents it; the writers are
amd64's `mmap`/`mremap` and AArch64's `mmap`/`mremap` (`akuma-syscalls-glue`). Everything else in `akuma-mmap`
already preserved order: `inherit_mmap_regions_for_cow_child` maps over its
input, `mprotect_eager_regions_in_range` drains in order and emits each region's
pieces ascending, `detach_eager_regions_in_range` leaves survivors in the slot
the clipped region occupied, and fork copies the parent's snapshot in order.

What the invariant buys, all of it previously O(regions):

| search | replaces | on |
|---|---|---|
| `region_index_containing` | `iter().find(\|r\| r.contains(va))` | every **page fault** |
| `regions_overlapping` | a filtered scan of the whole list | `munmap`'s file-overlap pass |
| `detach_eager_regions_in_range`'s windowed walk | a walk from index 0 to the end | every `munmap`, **both kernels** |
| `find_free_va_from`'s cursor + `partition_point` | first-fit from `MMAP_BASE` | every amd64 `mmap` |

**A missed writer is a wrong answer, not a slow one**, and that cost an in-guest
`rustc` wedged with no panic and no log line (two `push` sites survived the first
pass). Two defences, in this order: `detach_eager_regions_in_range` heals a list
whose **last pair** is out of order — the shape an appending writer leaves — in
O(1), and then `debug_assert`s the rest, which host tests see and a release
kernel does not. The guard is not a proof: two appends that land in ascending
order defeat it. If you add a writer, use `insert_region_sorted`.

**Why this is worth a section.** The placer used to sort the whole list on every
`mmap`, justified as adaptive-and-therefore-linear on an already-sorted list.
Two appenders broke that assumption, and `rustc` interleaves ~53 k `munmap`s
with ~58 k `mmap`s compiling one small crate: measured in-guest, the list
averaged **4 400 regions with 18 % of calls arriving out of order**, and the sort
was **468 µs of a 483 µs `mmap` — 74 % of `rustc`'s entire wall clock**. With
that and the four walks above, an in-guest `cargo build -p zerocopy -j1` went
**63 s -> 15.1 s** on amd64 against a Linux reference of 8.8 s.

The ordering is not a tax on AArch64 and is a win there too: the in-place
survivor handling shifts the list **less** than the `remove`-and-`push` it
replaced, and its `munmap` — which walked the same list — went from 8.4 µs to
2.4 µs at 3 750 regions, flat instead of climbing.

### The amd64 placement cursor

`find_free_va_from` starts at a per-process cursor and wraps once to `MMAP_BASE`
if that finds nothing. The cursor is `ProcessMemory::next_mmap`, the field the
AArch64 placer already uses, so `fork` inheritance came for free; values outside
this target's window are clamped, which is what makes sharing it sound.

It gives up exact lowest-address first-fit — a hole below the cursor waits for
the wrap — which is weaker than the scan and stronger than the global bump
allocator that preceded both. A freed address is also recycled *later*, so a
stale pointer keeps faulting rather than landing in a live mapping.

### `mmap_scale` — placement cost against region count

`userspace/probes/memprobe/c/mmap_scale.c`, one static musl binary for both
architectures and for Linux (the rule the rest of this family follows). It mmaps
one page at a time and reports the per-call minimum bucketed by how many
mappings the process already holds, so a placement cost that is linear in the
region count shows up as a slope:

```
/tmp/mmap_scale 4000 3      # regions, repeats; minimum wins
```

Measured 2026-09-17 on Akuma/amd64 under Firecracker, before and after the
placement cursor:

| | slope | cost at 3 750 regions |
|---|---|---|
| first-fit from `MMAP_BASE` | 4.02 ns/region | 16 720 ns |
| with the cursor | **1.65 ns/region** | **7 600 ns** |
| Linux | flat | ~930 ns |
| AArch64 (bump cursor + free list, before 2026-11-12) | flat | ~1 400 ns |

**Compare the shape across kernels, never the nanoseconds** — those arms ran
under different hypervisors, and flat-vs-linear is the finding. The residual
amd64 slope is what is left of the scan after the cursor skips most of it.

**Read the probe's limits before trusting it.** Its grow phase never unmaps, so
the list it hands the placer is always already sorted — the best case for an
adaptive sort, and a case a real workload is never in. That is exactly why it
priced the §8 defect at 8 µs when it was 468 µs: a probe can reproduce the
*shape* of a workload and miss its *history*, and be linear, correct and off by
60x. It also cannot see the fault-path or `munmap` walks unless you read the
`munmap` column, which is why the numbers that actually drove §9 came from
`[PSTATS]` on a real build.

It times **groups of 10 calls** and takes the minimum, which matters under TCG:
timing a whole 250-call bucket and taking the best pass assumes some pass ran the
bucket undisturbed, and the first version of the probe reported buckets
alternating 1.5 µs / 25 µs with no relation to region count as a result.

**Read its limits before trusting it.** Its grow phase never unmaps, so the list
it hands the placer is always already sorted — the best case for an adaptive
sort, and a case a real workload is never in. That is exactly why it priced the
defect above at 8 µs when it was 468 µs: a probe can reproduce the *shape* of a
workload and miss its *history*, and be linear, correct and off by 60x.

## Cache caps live inside the kernel heap on amd64

A rule that is a property of the **amd64** kernel and not of the AArch64 one, so
it is easy to port a formula across and get it wrong: on amd64 the kernel heap is
a fixed `mem::HEAP_SIZE` (512 MB), carved once at boot. Anything sized as a
fraction of *RAM* is therefore sized against the wrong quantity — `min(RAM/8,
FSCACHE_CEILING_MB)` gives the ext2 block cache 384 MB of that 512 MB on a 6 GB
guest, and leaves 128 MB for the rest of the kernel.

That matters because `execve` on this target holds the **whole binary** in one
heap allocation while it loads (it reads in 64 KiB chunks and reserves fallibly,
but the reservation is the full file). `rust-lld` is 158 MB, so an in-guest
`cargo build` of the kernel died at `[ALLOC FAIL] requested=65536
heap_total=512MB heap_used=510MB` one allocation after the exec image was
reserved.

So the ext2 cap is `min(RAM/8, FSCACHE_CEILING_MB, HEAP_SIZE/4)`. **If you add
another heap-resident cache here, bound it against `HEAP_SIZE` too** — a
fraction, not a "leave N bytes free" constant, so it tracks the heap if that
moves. The streaming-`execve` fix that would remove the need for the headroom is
not done: `docs/archive/AKUMA_AMD64_SELFHOST_BUILD_SLOWNESS.md` §10.

## Taoxichuan: the lazy record is the leaf

Taoxichuan (`akuma-tokio-kernel-amd64`) has no region table, so a page that `mmap` reserved and nothing has
touched is recorded in **its own not-present leaf entry** (`akuma_tokio_kernel_core::lazy_record`: a tag bit, write/exec
bits, and for a file page the inode and page index; bit 0 clear, so the same layout serves an AArch64 descriptor). `lazy::fill` makes it present from a not-present
fault, from the kernel's `TaskWalk` copies, or from the `akuma_user_access` prefault hook that glue's
`validate_user_range` calls.

Rules that follow from the record being a leaf:

- **Every walker treats a lazy leaf as unmapped**, which is right for translation, teardown and the
  ledger. It is wrong in two places, and each has its own code: fork copies lazy leaves (the
  `akuma-user-tree` clone plan skips non-present ones), and `release_pages` clears them
  (`paging::unmap_page_in` clears only present leaves). A new path that unmaps a range goes through
  `release_pages`. A new path that copies a page table handles `lazy::is_lazy`.
- **A lazy file page pins its inode** while an unfilled record of it is left in the address space
  (`lazy::pin`, one per `(root, inode)` with the VA range its records live in). `release_pages` trims
  the range and drops the pin once nothing in it names the inode, unless a shared record there still
  writes back by inode (`lazy::unpin_released`). `mremap`'s move widens the range (`move_pins`), fork
  copies it, and `free_user_root` drops what is left. So `unlink` after `munmap` frees the blocks at
  once, as on Linux (`archive/UNLINKED_FILE_SPACE_RETURNED_LATE.md`). A mapping whose inode cannot
  be pinned is filled eagerly.
- **A writable `MAP_SHARED` file page is one frame for every mapper.** Its record carries `shared`, and
  its fill maps the frame `shmpages` (over `akuma-fpcache-rw`) holds for `(root mount, inode, page)`,
  publishing a fresh one on a miss. Fork shares every `MAP_SHARED` span writable and unmarked
  (`SharedSpans::ShareWritable`). glue's write observers copy a `write(2)` into the mapped frames.
  **Every path that drops a mapping of such a page writes it back first** (`shared_writeback` before
  `release_pages`: `munmap`, `MAP_FIXED`, exit, exec). The table then drops the entries nobody maps by
  a sweep, because this kernel's teardown frees a root from its page table alone and cannot name keys:
  `release_pages` sweeps when its range overlaps a shared file mapping, and so does `free_user_root`.
- **`MAP_SHARED | MAP_ANONYMOUS` is eager and recorded** (`SharedFile::anon`), so its frames exist
  before the first fork and the fork shares them. Two lazy records would fill two frames.
- **The ELF image is lazy where a page is wholly one thing**: a page entirely inside a segment's file
  bytes is a file record (so the image's text and rodata are the file-page cache's, shared by every
  process running it), and a page entirely past them is a zero-fill record. A page the segment's start
  or file end cuts is filled at exec. The initial stack below the argument block is zero-fill records.
- A ring-0 not-present fault fills zero pages only. A file fill reads the filesystem, which a ring-0
  fault may already hold. So **every kernel read of user memory prefaults first**: glue's copy
  helpers validate (and prefault) their range, and `copy_from_user_str`, which has no range until it
  has read the string, prefaults each page it enters. A path in an image's `.rodata` is a lazy file
  page; a new raw reader that skips the prefault answers `EFAULT` for it.
- **`mmap`'s offset is a page multiple or `EINVAL`**, as on Linux. `mremap` of a range overlapping a
  `MAP_SHARED` record is `EINVAL` (a pinned divergence: the record names its range, and moving the pages
  under it would make it name the wrong ones).
- **`PROT_NONE` is the user bit, not an unmap.** A present page keeps its frame with `U/S` clear, so
  `mprotect(RW)` gives its contents back and fork and teardown see an ordinary present page. A lazy
  record carries a `NONE` bit and is never filled. Every kernel copy checks `U/S`: `translate_filling`
  and glue's `validate_user_range` both answer `EFAULT` for such a page.
- **`mmap` maps exactly `PROT_WRITE`.** Nothing widens a `PROT_READ` mapping to RW.
- **A read-only file page is shared** through `akuma-fpcache`, one frame per `(inode, offset)`. Every
  path that writes file bytes must call `akuma_fpcache::invalidate_inode` after the write:
  `akuma-vfs-glue`'s writers do, and so does `shared_writeback`. A new write path that skips it serves
  stale pages to the next mapper. ext2's inode-freed hook is registered in `mount_root`, so a reissued
  inode number cannot hit an old entry.

`docs/archive/TAOXICHUAN_LAZY_MMAP.md`, `docs/archive/TAOXICHUAN_PROT_NONE_AND_SHARED_FILE_PAGES.md`,
`docs/archive/TAOXICHUAN_SHARED_MAPPINGS_AND_LAZY_IMAGE.md`.

## Feature notes

`mem.rs` is always compiled in (no `sc-*` gate; see
[`../syscalls.md`](../syscalls.md) "The `src/syscall/` split" table) — there
is no `ENOSYS`/porting gap in this family. The porting-relevant surprises are
the error-code quirks above, not missing syscalls.

## Background

- `archive/MEMORY_SYSCALL_STUB_FIXES.md` — the mremap `ENOMEM`-for-every-
  unmapped-probe bug (JSC's conservative GC issued 67 million `mremap`
  calls); fixed to return `EFAULT` for genuinely-unmapped ranges.
- `archive/FIX_MEMORY_MAPPING.md` — `MAP_POPULATE` and other silently-ignored
  flags, plus the fault-handler correctness/performance pass this syscall
  layer depends on.
- `archive/LLAMA_MMAP_OOM_KERNEL_ABORT.md` — the eager-mmap OOM → kernel abort
  chain that motivated the reclaim-and-retry-then-lazy-fallback path in
  `sys_mmap`.
- `archive/BUN_MEMORY_STUDY.md`, `archive/TCC_LOW_MEMORY.md` — per-binary mmap
  behavior studies.
- `archive/AKUMA_AMD64_SELFHOST_BUILD_SLOWNESS.md` §5 and §8 — amd64's
  first-fit placer: the O(n²) restart (§5) and the per-call sort over a list
  `munmap` kept re-ordering (§8), which between them were most of an in-guest
  `rustc`. §8 also documents the `[PSTATS]` traps on amd64 — tick-quantised
  timings before 2026-09-17, no output at all below `SMP=2`, and syscall
  numbers counted under two different numbering schemes in the same line.
