# Reducing raw unsafe in Akuma

The first production change should be to make single-writer registration an invariant of `OnceCopy`. The first block-removal change should be in the kernel test fixtures, where repeated frame fills and reads can use existing memory abstractions. Leave individual CPU instructions visible for review. A block around a register read in one architecture crate costs much less to maintain than a safe method that requires every caller to know when a physical page can be borrowed.

## Inventory

Based on the working tree at HEAD `7176cdad`. Across 822 tracked Rust files present outside the top-level `userspace/` tree, 77 files contain 398 textual matches for a raw unsafe block. This wide inventory includes boot suites, host tools, examples, and mutually exclusive architectures. It excludes external dependencies and generated output. It measures source occurrences before macro expansion. Reproduce it from the repository root with:

```sh
git ls-files -z -- '*.rs' ':!userspace/**' |
  xargs -0 rg --no-filename --only-matching --multiline '\bunsafe\s*\{' |
  rg -c '\{'
```

This is a lexical search and can include examples in comments or strings. For production review Akuma already has a complementary lexer and ratchet. The checked-in [budget](../reference/unsafe-budget.json) allows 348 production unsafe **sites** and records 114 components with forbids. That is a ceiling with a different unit and scope. The [gate](../../scripts/check_unsafe_budget.py) measures `src`, `crates`, and `taoxichuan/src`. Neither number measures unsafe code linked into one particular kernel.

| Concentration | Block matches | What drives the count |
|---|---:|---|
| akuma-cpu | 77 | Architecture operations already collected behind named functions |
| akuma-kernel-tests-aarch64 | 56 | Boot probes, frame manipulation, test setup |
| akuma-kernel-amd64 | 21 | 13 in idt.rs, all within the smoke-test region |
| akuma-pagetable | 18 | Traversal, translated copies, register access, fixtures |
| akuma-switch / akuma-kernel-wasm | 15 each | Context switching and host boundaries respectively |
| akuma-alloc / akuma-trap-aarch64 | 14 / 13 | Allocator internals and trap machinery |
| akuma-primitives / akuma-dma / akuma-user-access | 12 / 11 / 11 | Existing shared mechanisms, including their tests |
| Remaining components | 135 | Includes architecture boot, MMU, NIC, physical memory and tools |

## Changes in priority order

1. **Enforce single-writer boot registration.** In [OnceCopy::set](../../crates/akuma-not-even-once/src/lib.rs), the acquire load and release store publish the value to readers, but two writers can both pass the load before either stores. The type implements `Sync` and its safe setter accepts a shared reference. Give the cell three atomic states: empty, initializing, ready. Claim empty with compare-exchange before writing. Only the winner writes and release-publishes ready. Readers acquire-load ready before touching the payload and return absent during initialization, so an interrupting reader never spins on the interrupted writer. Preserve the documented ignored duplicate setter. Exercise concurrent setters and readers in a host test. This can keep exactly the same block count while fixing a shared abstraction.

2. **Make frame lifetime part of the page-table interface.** [amd64 leaf_slot and read_user](../../crates/akuma-pagetable/src/amd64.rs) accept an integer root. The returned slot lifetime has no input borrow to bound it, and the byte-copy methods rely on a frame staying mapped throughout the copy. Start with a borrowed live-root handle issued by the address-space owner under its existing synchronization. Tie returned slots to that borrow. Require an exclusive edit capability for writes, including the loader's intentional writes through read-only user mappings. Hold frame lifetime and exclusion through the copy. Likewise, [copy_from_frame](../../crates/akuma-phys/src/lib.rs) checks alignment and same-frame aliasing, but a bare source address cannot establish that the CoW source stays live and read-only. Pass a pinned read guard issued by the CoW owner. Keep the physmap conversion private to the owner of that proof. Exercise teardown, CoW and page-edge copies before converting the second architecture.

3. **Represent device ownership alongside Rust borrows.** [DmaArray::write_range](../../crates/akuma-dma/src/lib.rs) checks bounds and acquires a software borrow, yet its safety argument also requires that the device has relinquished that subrange. Put the operation that establishes completion in the queue driver. Have it issue a CPU-owned descriptor or range guard, expose slices through that guard, and consume the guard on resubmission. Preserve cache maintenance and device-specific barriers at the handoff. Keep independently active ring slots accessible. Pilot this in one ring before changing the shared API. Test that a slot cannot be resubmitted while a CPU slice still borrows it. A closure limits how long a slice lives but cannot establish who owns it.

4. **Remove ordinary pointer work from boot tests.** In [process_tests.rs](../../crates/akuma-kernel-tests-aarch64/src/process_tests.rs), start with the direct frame writes around lines 4774 and 6406 and the setup/readback around 7199. For fresh allocations, fill via `FreshFrame::bytes_mut` while the fixture owns the frame, then consume it with `publish` at handoff. For readback after publication, borrow from the mapping owner. Avoid reconstructing ownership from a saved address. In the [waker test](../../crates/akuma-kernel-tests-aarch64/src/tests.rs), the pass condition checks a wake count and poll results. An `Arc`-backed `alloc::task::Wake` counter can preserve those assertions and delete the custom raw vtable and one block. On [amd64](../../crates/akuma-kernel-amd64/src/idt.rs), move the smoke-test code to its own gated module. Use the existing `TakeOnce` for the BIG buffer if the suite takes it once, or a scoped exclusive borrow if the suite can rerun. Preserve intentional fault accesses inside a small probe implementation so the tests still execute the recovery path. Moving the module isolates 13 matches without claiming 13 deletions.

5. **Reuse established hardware boundaries.** The direct CR3 read in [amd64 page tables](../../crates/akuma-pagetable/src/amd64.rs) duplicates [akuma-cpu's cr3 accessor](../../crates/akuma-cpu/src/lib.rs). Route it through the existing accessor after checking target cfgs and dependency direction. Keep the address-space switch separate because installing a root requires stronger guarantees than reading one. For mapped registers, reuse [MmioWindow](../../crates/akuma-primitives/src/mmio.rs) at discovery and pass bounded subwindows to drivers. Keep mapping validity, lifetime, alignment and permitted register widths explicit at construction. For syscalls, use [UserSlice and the copy helpers](../../crates/akuma-user-access/src/lib.rs) so validation and fault recovery stay together. Preserve independent probes of the raw copy loop.

## Enforcing the wall

Use the existing crates as boundaries by invariant: physical memory owns pointer formation and frame borrows, CPU and switch code own instruction and context contracts, user access owns fault-tolerant copies, and each device driver owns the hardware handoff. Keep primitive entry points private wherever callers can use these narrower operations. Keep each necessary unsafe block adjacent to the operation and document which check, owner, or hardware guarantee discharges its preconditions.

Apply crate-level `#![forbid(unsafe_code)]` to consumers once their final raw operation is gone. For mixed crates that still contain architecture entry points, use crate-level `deny(unsafe_code)` with narrow exceptions on named leaf modules. Enable `deny(unsafe_op_in_unsafe_fn)` in those leaves to keep individual operations reviewable. Include unsafe impls, assembly entry points and FFI declarations in boundary review even when a patch removes all textual block matches from its caller.

Land the registration fix, fixture cleanup, and ownership migrations independently. For each migration record blocks deleted, blocks relocated, and consumer modules newly covered by the compiler lint. Run the affected host tests and architecture boot suites, then run `python3 scripts/check_unsafe_budget.py` and review any downward budget update. Acceptance for a memory or DMA migration is that a safe caller cannot retain the old view across release or handoff. A lower count alone cannot establish that property.

This is a source inventory with targeted interface review. Runtime behavior, feature-specific linking and the proposed migrations have not been tested.

## Status

- **2026-12-05, item 1 done.** `OnceCopy` has three states (`EMPTY`, `WRITING`, `READY`); `set` claims `EMPTY`
  with a compare-exchange and only the winner writes, `get`/`is_set` report `READY` only, so a reader that
  interrupts a setter gets `None` instead of waiting. Same unsafe block count (346 production sites).
  `concurrent_setters_one_wins_and_readers_see_only_its_value` races four setters against four readers 200
  times with a `(i, !i)` payload, so a torn or second write would show as a pair no setter wrote.
- **2026-12-05, item 3: virtio-net done, the report's pilot done, two rings open.** virtio-net receive
  holds its buffer as an `RxInFlight` the device owns until completion (`1c860c07`,
  [`AKUMA_NET_NIC_FORBID.md`](AKUMA_NET_NIC_FORBID.md)); `akuma-net-nic` and `akuma-virtio` forbid `unsafe`.
  The Realtek ring is the report's pilot (`3d01a92c`): `akuma-net-rtl8169`'s `Nic` issues a `CpuSlot`
  (no `Clone`, private constructor) only at ring setup, on a receive descriptor read with `OWN` clear and
  for the reclaimed transmit producer slot; the `Rings` buffer accessors take `&CpuSlot` and posting a
  descriptor consumes it, so no borrow of a buffer outlives its handoff. Three `compile_fail` doctests
  pin it with their error codes (borrow across the post, clone, forge). `DmaArray::write_range`'s own
  block stays. **Open:** the same for `akuma-ext2` and `akuma-mt7925`'s `write_range` callers.
- **2026-12-05, item 5: CR3 read and virtio `MmioWindow` done; `UserSlice` not audited.**
  `akuma_pagetable::amd64::activate` reads CR3 through `akuma_cpu::ctlreg::cr3` (`a3c07a53`; pagetable
  11 -> 10); the root write stays behind `activate`'s checks. Virtio discovery maps the slot array as one
  window and drivers get bounded subwindows (`26235673`). **Open:** whether every syscall copy goes
  through `akuma-user-access`'s `UserSlice`.
- **2026-12-05, item 4 done** (`a48d46d4`). The aarch64 waker test uses an `Arc` `alloc::task::Wake`;
  the fork, isolation and `MADV_DONTNEED` fixtures fill and read frames through `akuma_mmu::copy_{to,from}_phys`
  (7 test blocks gone). The amd64 IDT probes are in a gated `idt/smoke.rs` (`idt.rs` 15 -> 0 matches), with
  `BIG` a `TakeOnce`; their raw accesses stay because they must take the faults they test. Boot-verified on
  amd64 (KVM) and aarch64 (TCG).
- **2026-12-05, item 2 researched, not started.** An inventory and API proposal (live-root / edit-root
  handles issued by the address-space owner, a `PinnedRead` CoW source) is in
  [`UNSAFE_PAGETABLE_LIFETIME_RESEARCH.md`](UNSAFE_PAGETABLE_LIFETIME_RESEARCH.md). Its main findings:
  amd64 shared views hold a raw root without retaining the owner, so ownership must be canonicalised
  first; Tokio's live CoW copy goes through `copy_from_phys`, not `copy_from_frame`; and the first
  milestone removes no `unsafe` net.
- **2026-12-05, also:** `akuma-kernel-wasm-core` forbids `unsafe` (2 -> 0;
  [`AKUMA_KERNEL_WASM_CORE_FORBID.md`](AKUMA_KERNEL_WASM_CORE_FORBID.md)); the checked cell that replaced
  its `UnsafeCell` found a real alias in `net::send`. Tree: 346 -> 332 production sites, 120 of 159
  crates forbid.
