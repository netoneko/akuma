# Four page-table walks, one descent

Date: 2026-11-26. Branch `unkernel-poc`, after
[the runtime-seam pass](AKUMA_WASM_RUNTIME_SEAM_AND_PORTS.md). Commits `70b567fb` (the walk), `f23764f2`
(`akuma-mmu`'s AArch64 half) and the wasm half that follows them.

## What there was

The tree descended a 4-level, 4 KiB-granule page table in four places. All four index the same way: 9 bits per
level, level 1 the leaf table. Each one restated that arithmetic and its own loop.

| Walk | Where | Format | What its descent did besides follow tables |
| --- | --- | --- | --- |
| 1 | `akuma_pagetable::aarch64` | AArch64 stage 1 | `lookup` (Missing/Block/Leaf), `map_leaf` refusing a block |
| 2 | `akuma_pagetable::amd64` | x86-64 long mode | ANDs `U/S` and `R/W` across the path; `map_leaf` widens a kernel-only parent |
| 3 | `akuma-mmu`'s AArch64 half (`lib.rs`) | AArch64 stage 1, again | records new tables in the ledger, **shatters** a 2 MiB block into pages, publishes a table with a compare-and-swap on the fault path |
| 4 | `akuma-kernel-wasm/src/sv48.rs` | RISC-V Sv48 (kwemu's layout) | `slot(va, create)`, plus a recursive copy (`fork`) and a recursive free (teardown) |

Walk 3 did not use walk 1, although both read the same descriptors. It had five copies of the descent
(`l3_slot_in`, `resolve_user_leaf`, `for_each_mapped_user_pte`, `get_or_create_table` with two callers, and
`map_user_page_inner` over `get_or_create_table_atomic`). Each opened with the same four `(va >> n) & 0x1FF`
lines. Walk 2's amd64 counterpart in `akuma-mmu` already went through walk 2, so the AArch64 side was the odd one
out.

## The seam

The formats differ only in what an entry *above* the leaf says: absent, a table at some frame, or memory mapped at
that level (a block or a large page). That is all `akuma_pagetable::walk::Format` states:

```rust
pub trait Format {
    fn next_table(entry: u64, level: u32) -> Option<u64>;
}
```

`aarch64::Layout` (`0b11` is a table), `amd64::Layout` (present and not `PS`) and `sv48::Layout` (`V` with
`R = W = X = 0`) are a few lines each. What a leaf grants stays the caller's encoding, as before.

Everything a walker did besides following tables went into a closure rather than a flag:

- `walk::descend(root, va, step)` hands `step` each slot on the way down. Ledgering, shattering, widening, the
  permission AND and the CAS install are all closures over it, so none of them restates the index arithmetic.
- `walk::follow` is the read-only descent. It returns the leaf slot, or a `Stop { level, entry }` saying where and
  what ended the walk, which is all that `Lookup::{Missing, Block, Large}` needed.
- `walk::create` allocates, zeroes and links each missing table.
- `walk::for_each_leaf` skips an absent or block entry's whole span and scans a leaf table in place. That is the
  shape `for_each_mapped_user_pte` already had.
- `walk::free_tree` is a post-order teardown for a space with no ledger (wasm).

## What changed in each walk

1. **AArch64 walker:** rebuilt on `follow`/`create`. Same signatures, same results; its tests are unchanged.
2. **amd64 walker:** rebuilt on `descend`/`follow`. The AND and the widening are closures. Same signatures and
   tests.
3. **`akuma-mmu` AArch64 half:** all five descents go through the walk with `aarch64::Layout`. `resolve_user_leaf`
   is `aarch64::lookup` plus a span-derived mask, and the two `get_or_create_table*` loops are `descend` closures.
   `lib.rs` went from 2,740 to 2,668 code lines.
4. **wasm:** `sv48.rs` is gone. Its behaviour is now `akuma-mmu`'s wasm64 half (`crates/akuma-mmu/src/wasm.rs`),
   built on the walk with `sv48::Layout`. Frames come from `akuma-pmm` and bytes go through `akuma-mmu`'s checked
   physical copies, as on the other two targets. The wasm kernel's `mem.rs` hands guest RAM to the PMM instead of
   running its own bump allocator and free list. Its five bounds-checked `unsafe` accessors went with it, and
   `rootfs.rs`'s frame store uses the PMM and the same copies.

## Behaviour that changed

- **Two reserved AArch64 encodings now read as unmapped.** These are a valid L0 entry without bit 1, and an L3
  entry `0b01`. Walk 3 followed the first and reported the second as a page. The hardware faults on both. Every
  production writer sets bit 1 (`map_page`, `map_device_page`, `shatter_into`, `map_user_page_inner`,
  `remap_current_user_page`, the boot and device tables). Four characterization tests wrote `0b01` pages; they now
  write real page descriptors, and `a_reserved_l3_encoding_is_not_a_page` pins the rule.
- **Bug fix:** `map_user_page_inner` (the AArch64 fault path) ignored `get_or_create_table_atomic`'s
  out-of-frames `0` and walked on into physical frame 0. It now returns "not installed", so the caller frees `pa`.
- **wasm:** a frame from `alloc_page_zeroed` is zeroed even when it is fresh. The bump allocator relied on new
  linear memory being zero. The PMM runs with its ledgers and quarantine off, so a freed frame is reused at once,
  as before. A table address outside guest RAM is no longer refused by the accessor; `KernelPhysMap` is the
  identity there, and only this code writes table entries.
- **wasm `Access`** is `akuma_mmu::Access`, and the CPU implements `akuma_mmu::Mmu` (`set_root`, `flush`) instead
  of exposing `set_pgd`/`flush_range`. `UserAddressSpace` frees itself in `Drop`, so `kernel.rs` lost its
  `destroy()` calls.

## Counts

Production code lines (`cloc_akuma.py` over each file up to its `#[cfg(test)]` module):

| | Before | After |
| --- | ---: | ---: |
| `akuma-pagetable/src` | 344 | 416 |
| `akuma-mmu/src/lib.rs` | 2,546 | 2,472 |
| `akuma-mmu/src/wasm.rs` | - | 243 |
| `akuma-kernel-wasm/src` | 3,102 | 2,767 |
| **Total** | **5,992** | **5,898** |

The total is 94 fewer production lines. `akuma-pagetable` gained the shared walk (90 lines) and the Sv48 format
(18), and its two walkers lost 38. The wasm kernel lost `sv48.rs` (357 physical lines) and `mem.rs`'s allocator;
its `src/` went from 3,884 to 3,442 physical lines. `unsafe` sites: wasm 24 -> 19 (`mem.rs`'s accessors),
`akuma-pagetable` 12 -> 11 (the two walkers' `frame_table` became the walk's one). The release module went from
488,201 to 500,252 bytes: the PMM and `akuma-mmu`'s wasm half now link in.

The budgets moved with the code. Wasm's `mut` count fell 267 -> 234 while `akuma-mmu`'s rose 111 -> 138 and
`akuma-pagetable`'s 12 -> 15 (`&mut self` and `&mut impl Mmu` moved with the address space). `akuma-mmu` gained
2 untyped address parameters, `Walk::{read_page, write_page}(va: u64)`. That is `akuma-user-walk`'s trait
signature, moved here from the wasm crate. Every new walk entry point takes `VirtAddr`.

## Verification

- Host tests: `akuma-pagetable` (10, including the new walk test), `akuma-mmu` (31).
- Clippy `-D warnings`: `akuma-pagetable` and `akuma-mmu` for `aarch64-unknown-none`, `x86_64-unknown-none`,
  the host and wasm64; `akuma-kernel-wasm` for wasm64.
- `scripts/premerge_build.sh --fast` after stage 1 and after stage 2: 9/9 (AArch64; amd64 headless and ryzen;
  taoxichuan, shanghai and denver on both architectures).
- Wasm: `poc/akuma/build.sh test` 15/15 guests `ok`. The Node v26 curl run printed `HTTP/2 200`,
  `HTTP/1.1 200 OK` and `redirect-ok` with the `/dev/null` redirect hiding its output (exit 0), on an idle
  machine. An earlier run under premerge load lost the HTTPS line, as earlier passes saw.
- Budgets: `check_unsafe_budget` and `check_user_ptr_params` ok. `check_budgets` and `check_addr_params` were
  ratcheted once with `--update` for the moves above.
- Boot gates (`scripts/gate.py`, an AArch64 boot with `scripts/mem_suite.py`) are offloaded and recorded
  separately.

## Still open

- `akuma-mmu`'s free functions (`map_user_page_inner`, `current_user_l3_pte`, ...) still read `TTBR0_EL1`
  through `akuma-cpu` on every target. On amd64 and wasm they compile and are never called; splitting them out by
  architecture is a separate cut.
- The boot-time identity and device tables in `akuma-mmu` (`ensure_boot_identity_covers`,
  `extend_boot_ram_identity_map`, `init_shared_device_tables`) still index L1 by hand. They build kernel blocks,
  not user walks.
- The wasm half is eager-copy `fork` with no frame ledger. Copy-on-write through `akuma-cow` needs per-frame
  counts, and the PMM has them now, but adopting them is a behaviour change, not reuse.
