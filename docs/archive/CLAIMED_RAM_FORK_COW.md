# Claimed RAM made copy-on-write by `fork` (gpumem, kvmmem)

**Status:** fixed 2026-12-26 (`cf92a52a`, `5ba95b93`), verified on the yoga7. amd64 kernels.

## Symptom

`gpumem=<MiB>` gives the GPU a block of system RAM. A process maps it through `/dev/gpu0` (`SYSMEM`), and
the GPU reaches the same frames through its GART. After the process forks, the two views come apart.
`gpu forkcheck` maps two pages of the block and writes `0x11111111` to both. It forks, the parent writes
`0xaaaaaaaa` to page 0 at once, and the child writes `0x22222222` and `0x33333333` after 200 ms and exits.
On the yoga7 with kernel `b22c2cca`:

```
forkcheck: child exit 0; parent sees 0xaaaaaaaa 0x11111111, a fresh mapping sees 0x22222222 0x11111111
forkcheck: FAILED -- the parent's view and the block have come apart (copy-on-write?)
```

- The parent is on a private copy of page 0. Its later writes never reach the GPU, and the GPU's writes never
  reach it.
- The block's page 0 holds the child's write, and page 0 itself went back to the page allocator (below).
- The child's write to page 1 went to the child's own copy and was lost.

No crash and no log line: every step was an ordinary, correct-looking copy-on-write step.

## Cause

The amd64 fork (`usermode::fork_share_memory`) decides per leaf whether the page is the process's RAM, through
`akuma_user_tree::fork_leaf`. Its only input for that was the leaf's **cache type**: write-back meant "RAM
this process owns", anything else meant "device memory" (`/dev/fb0`, the BARs). A gpumem page is write-back
RAM that the process does **not** own. The block is allocated once at boot and held by the GPU's owner for the
rest of the boot. Fork classified it as owned RAM (`DemoteBoth`): it took a share count, recorded the frame in
the child's ledger, and made both sides copy-on-write.

That gives the free, step by step, for page 0 (`akuma-pmm`'s `cow_ref_dec` reports "last holder" when the count
reaches 0, and the caller frees):

| step | share count | what happens |
|---|---|---|
| fork | 0 → 2 | child's ledger records the frame |
| parent writes | 2 → 1 | `Copy`: parent moves to a fresh frame |
| child writes | 1 → 0 | `TakeInPlace`: the child now "owns" the gpumem frame outright |
| child exits | 0, last | teardown finds it in the child's ledger: `free_page` of gpumem page 0 |

The GPU's page table still pointed at that frame, and the next allocation anywhere in the kernel could receive
it. If the parent does not write first, the child's exit leaves a stale share count of 1 on the frame instead,
which the next fork builds on.

The `kvmmem=` guest-RAM reserve had the same shape (`mmap_frames` maps slices of it write-back and untracked).
Each reserve kept its own record of its block: kvmmem in a private static in `akuma-svm-switch-amd64`, gpumem
nowhere. Neither told the allocator or fork. `akuma-gpudev`'s docs carried the gpumem case as a rule ("a
process that maps it must not fork"). The rule was not enforceable: on amd64 `posix_spawn` is served as a
copy-on-write fork, so any GPU or VMM process that starts a subprocess would hit it.

## Fix

`akuma_pmm::claims` is a single registry of RAM the allocator handed out whole to an owner for the boot:

- `claims::claim_contiguous_zeroed(pages, Owner::{Gpumem, Kvmmem})` allocates and records the block in one step.
  `gpudev::register` and `akuma_svm_switch_amd64`'s reserve both use it.
- `free_page_at`, `free_pages_contiguous` and `cow_ref_inc` check `claims::claimed_by` first and refuse a
  claimed page. Each refusal is counted (`claims::refusals()`) and logged as
  `[PMM-CLAIM] REFUSED <op> of pa=... claimed by <owner>` (the first 64), so a path that tries is found.
- Fork classifies a claimed page as `Backing::Device`: the child maps the same frame, with no share count, no
  ledger entry and no copy-on-write.

The table is fixed (8 entries) and never shrinks. Entries are published before the count, so the lookup on
the free path is one `Acquire` load when no claim exists (as on AArch64 and the platform kernels).

## Verification

- Host: `akuma-pmm`'s `claims` tests (5). One drives the real `free_page`, `cow_ref_inc` and
  `free_pages_contiguous` against a claimed page and checks that each is refused and counted, with no share
  count taken.
- `premerge_build.sh --fast`: 9/9.
- yoga7, kernel `cf92a52a`, `gpumem=2048`: `gpu forkcheck` passes three times, before GPU bring-up and after
  `gpu gart` + `gpu run vadd 4194304 ram`:

  ```
  forkcheck: child exit 0; parent sees 0x22222222 0x33333333, a fresh mapping sees 0x22222222 0x33333333
  forkcheck: parent and child share the gpumem frames -- no copy-on-write
  ```

  `vadd` and `iota` stay correct, `vm_fault` is 0, and `dmesg` has no `[PMM-CLAIM]` line.

## Still open

- **Not observed: reuse of the freed page.** The run on the old kernel was followed by a reboot, so the freed
  page's reuse was not observed; the free is established from the code path above and the observed values.
- **AArch64:** it has no gpumem or kvmmem. Its fork does not consult claims, and needs to if a claim ever
  appears there.
- **Other untracked write-back leaves:** fork still classifies them by cache type. `remap_user_to_phys` and
  `mmap_frames` are the other producers. Anything that maps RAM a process does not own must take a claim, or
  fork will treat the RAM as the process's own (`docs/reference/subsystems/memory.md` § Claims).
- The kvmmem path was changed but not exercised on hardware in this round. The yoga7 boots without `kvmmem=`.

## Background

- `docs/reference/subsystems/memory.md` § Claims: the rule this established.
- `docs/archive/AMDGPU_DRIVER_LOG.md`: the GPU driver work that introduced gpumem.
- `crates/akuma-gpudev/src/lib.rs`: the `SYSMEM` selector.
