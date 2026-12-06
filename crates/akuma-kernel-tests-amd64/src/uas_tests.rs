//! The shared [`akuma_mmu::UserAddressSpace`], exercised on real hardware.
//!
//! This is now the **only** x86 user-space walker on this target: step 5a
//! deleted `crates/akuma-kernel-amd64/src/paging.rs`'s `AddressSpace` and pointed `mm.rs`, `idt.rs`,
//! `loader.rs`, `usermode.rs` and `fd.rs` at this type
//! (`docs/archive/AKUMA_AMD64_STEP5A_ONE_WALKER.md`). It has real runtime
//! callers now, which changes what this suite is *for* rather than making it
//! redundant: the boot suite runs before any process exists, so it is the only
//! place the methods can be driven on an address space nobody is standing on —
//! which is exactly what `drop_returns_frames_test` needs.
//!
//! It was written when the type had no caller here at all, because B3 had
//! widened it from 6 methods to 30 (`docs/archive/AKUMA_SELF_HOSTING_AMD64.md`)
//! and a compile-only proof of thirty methods is a proof that they *type-check*.
//!
//! # What this cannot cover, and why
//!
//! The suite never writes `CR3` — apart from `paging::activate`, which the
//! process tests do for real before `live_l0_registry_test` runs. Installing a
//! second address space mid-boot to
//! reach the two `map_user_page_tracked*` methods would put the running kernel's
//! stack and code behind a page table this test just built — a mistake there is
//! a triple fault with no console, on a box whose only recovery is a walk to
//! another room (`docs/runbooks/amd64-bare-metal-loop.md`). Those two methods
//! are covered by their refusal path instead: they check `CR3` against their own
//! root and decline, which is the branch that runs here.
//!
//! Everything else is reachable without a switch, because every other method
//! walks `self.root` explicitly rather than the installed tables — that
//! property is itself worth pinning, and `translate`-after-`map` is what pins
//! it.
//!
//! Moved whole from `crates/akuma-kernel-amd64/src/uas.rs` (2026-11-11): the module was nothing but this suite,
//! and it reaches only `akuma-mmu` and `akuma-boot-amd64`, never the kernel's own state.

use akuma_mmu::{user_flags, UserAddressSpace};
use akuma_selftest::Suite;

use akuma_boot_amd64::phys::phys_ptr;

/// A VA in the lower half, clear of anything the kernel maps. The address space
/// under test is private, so this only has to avoid colliding with itself.
const TEST_VA: usize = 0x4000_0000;
const PATTERN: u64 = 0x0bad_c0de_dead_beef;

/// x86 leaf PTE bits, spelled out here rather than imported: `akuma-mmu` keeps
/// them private, and a test that reads them through the crate's own constants
/// would pass even if those drifted — the same argument
/// `prot_roundtrips_to_todays_bits` makes on the host.
const PTE_P: u64 = 1 << 0;
const PTE_RW: u64 = 1 << 1;
const PTE_US: u64 = 1 << 2;
/// The copy-on-write marker `demote_range_to_ro` sets. Must equal
/// `paging::COW` — that they are the same bit is the point of checking it.
const PTE_COW: u64 = 1 << 9;
const PTE_NX: u64 = 1 << 63;
const PTE_ADDR: u64 = 0x000f_ffff_ffff_f000;

pub fn smoke_test(t: &mut Suite) {
    let Some(mut uas) = UserAddressSpace::new() else {
        t.check("uas: new", false);
        return;
    };
    t.check("uas: new", true);

    // ── identity ───────────────────────────────────────────────────────────
    // `ttbr0` is the packed `(asid << 48) | root` word `ProcAddressSpace`
    // mirrors lock-free on both architectures. With no ASID here it must be the
    // bare root, or that mirror hands out a corrupt `l0_phys` on this target.
    t.check_eq("uas: ttbr0 is the root", uas.ttbr0(), uas.l0_phys() as u64);
    t.check_eq("uas: asid is 0 (no ASID on x86)", u64::from(uas.asid()), 0);
    t.check("uas: a fresh space is not shared", !uas.is_shared());

    // ── the VA starts empty ────────────────────────────────────────────────
    t.check("uas: test VA starts unmapped", !uas.is_mapped(TEST_VA));
    t.check("uas: translate is None before mapping", uas.translate(TEST_VA).is_none());
    t.check("uas: is_range_mapped is false before mapping", !uas.is_range_mapped(TEST_VA, 4096));
    t.check("uas: empty range is trivially mapped", uas.is_range_mapped(TEST_VA, 0));

    // ── map, and prove the ledger saw everything ───────────────────────────
    let Ok(frame) = uas.alloc_and_map(TEST_VA, user_flags::RW_NO_EXEC) else {
        t.check("uas: alloc_and_map", false);
        return;
    };
    t.check("uas: alloc_and_map", true);
    t.check_eq("uas: translate matches the frame", uas.translate(TEST_VA).unwrap_or(0) as u64, frame.addr as u64);
    t.check("uas: is_mapped after mapping", uas.is_mapped(TEST_VA));
    t.check("uas: is_range_mapped after mapping", uas.is_range_mapped(TEST_VA, 4096));
    t.check("uas: the ledger tracks the data frame", uas.tracks_user_frame(frame.addr));
    t.check_eq("uas: one user frame", uas.user_frame_count() as u64, 1);
    // A first mapping into an empty PML4 allocates a PDPT, a PD and a PT. If
    // the walk did not hand those to the ledger they would be unreachable on
    // teardown — the leak `x86_map_page_in_tracked` exists to prevent.
    t.check_eq("uas: three page-table frames tracked", uas.page_table_frame_count() as u64, 3);

    // ── the mapping points where the walk says ─────────────────────────────
    t.check("uas: write_page_bytes", uas.write_page_bytes(TEST_VA, 8, &PATTERN.to_le_bytes()));
    // SAFETY: `frame` came from the PMM, which is inside the physmap.
    let via_phys = unsafe { phys_ptr::<u64>(frame.addr as u64).add(1).read_volatile() };
    t.check_eq("uas: the write is visible at the physical alias", via_phys, PATTERN);
    t.check_eq(
        "uas: phys_addr_for_page_va matches",
        uas.phys_addr_for_page_va(TEST_VA).unwrap_or(0) as u64,
        frame.addr as u64,
    );

    // ── the permission bits are the ones asked for ─────────────────────────
    let pte = uas.read_l3_page_entry(TEST_VA).unwrap_or(0);
    t.check("uas: RW_NO_EXEC is present", pte & PTE_P != 0);
    t.check("uas: RW_NO_EXEC is user-accessible", pte & PTE_US != 0);
    t.check("uas: RW_NO_EXEC is writable", pte & PTE_RW != 0);
    t.check("uas: RW_NO_EXEC is no-execute", pte & PTE_NX != 0);

    uas.update_page_flags(TEST_VA, user_flags::RX);
    let pte = uas.read_l3_page_entry(TEST_VA).unwrap_or(0);
    t.check("uas: RX dropped write", pte & PTE_RW == 0);
    t.check("uas: RX is executable", pte & PTE_NX == 0);
    t.check_eq("uas: update_page_flags kept the frame", pte & PTE_ADDR, frame.addr as u64);

    // ── the CoW marker ─────────────────────────────────────────────────────
    // The one place the two architectures genuinely cannot share a body:
    // AArch64 has no marker bit and is handed `refs > 0`, this target sets
    // PTE bit 9. Demoting without it makes every CoW fault here look like a
    // real protection violation.
    uas.update_page_flags(TEST_VA, user_flags::RW_NO_EXEC);
    t.check_eq("uas: demote_range_to_ro demoted one page", uas.demote_range_to_ro(TEST_VA, 1) as u64, 1);
    let pte = uas.read_l3_page_entry(TEST_VA).unwrap_or(0);
    t.check("uas: demoted page is read-only", pte & PTE_RW == 0);
    t.check("uas: demoted page carries the CoW marker", pte & PTE_COW != 0);
    t.check_eq("uas: demote kept the frame", pte & PTE_ADDR, frame.addr as u64);
    // Nothing to demote a second time — the range walk must not double-count.
    t.check_eq("uas: demoting again finds nothing", uas.demote_range_to_ro(TEST_VA, 1) as u64, 0);

    // ── the refusal path of the two CR3-guarded methods ────────────────────
    // This address space is not installed, so both must decline rather than
    // edit the tables the kernel is running on. In a `debug_assertions` build
    // they would trip a `debug_assert!` first; the boot suite is a release
    // build, which is where this branch is reachable.
    if cfg!(not(debug_assertions)) {
        t.check(
            "uas: map_user_page_tracked refuses an uninstalled space",
            !uas.map_user_page_tracked(TEST_VA, frame, user_flags::RW_NO_EXEC),
        );
    } else {
        t.note("uas: CR3-guard refusal not checked (debug build)", 0);
    }

    // ── eviction ───────────────────────────────────────────────────────────
    // The page is read-only now, so it is a candidate. The frame comes back
    // because this address space held its only reference.
    let evicted = uas.try_evict_ro_page(TEST_VA);
    t.check("uas: try_evict_ro_page returned the frame", evicted.map(|f| f.addr) == Some(frame.addr));
    t.check("uas: the evicted VA is unmapped", !uas.is_mapped(TEST_VA));
    t.check_eq("uas: the ledger dropped it", uas.user_frame_count() as u64, 0);

    // ── zero_mapped_page, then unmap-and-free ──────────────────────────────
    let Ok(frame2) = uas.alloc_and_map(TEST_VA, user_flags::RW_NO_EXEC) else {
        t.check("uas: remap after eviction", false);
        return;
    };
    t.check("uas: remap after eviction", true);
    // The walk should have reused the PDPT/PD/PT it already had.
    t.check_eq("uas: remap allocated no new tables", uas.page_table_frame_count() as u64, 3);
    t.check("uas: write before zeroing", uas.write_page_bytes(TEST_VA, 8, &PATTERN.to_le_bytes()));
    t.check("uas: zero_mapped_page", uas.zero_mapped_page(TEST_VA));
    // SAFETY: as above — a PMM frame inside the physmap.
    let after_zero = unsafe { phys_ptr::<u64>(frame2.addr as u64).add(1).read_volatile() };
    t.check_eq("uas: the page really is zero", after_zero, 0);

    // A read-only page is *not* a `PROT_NONE` one: `user_flags::NONE` must
    // reach ring 3 as a present-but-kernel-only page, which is how x86 spells
    // an inaccessible mapping.
    uas.update_page_flags(TEST_VA, user_flags::NONE);
    let pte = uas.read_l3_page_entry(TEST_VA).unwrap_or(0);
    t.check("uas: PROT_NONE stays present", pte & PTE_P != 0);
    t.check("uas: PROT_NONE is not user-accessible", pte & PTE_US == 0);

    t.check(
        "uas: unmap_and_free_page returned the frame",
        uas.unmap_and_free_page(TEST_VA).map(|f| f.addr) == Some(frame2.addr),
    );
    t.check("uas: unmapped after free", !uas.is_mapped(TEST_VA));

    // No-op on this architecture, and called for the same reason the shared
    // callers call it: to prove it exists and returns.
    uas.invalidate_icache_for_page_va(TEST_VA);

    // ── the range walks ────────────────────────────────────────────────────
    range_walk_test(t, &mut uas);


    // ── a shared view owns nothing ─────────────────────────────────────────
    let root = uas.l0_phys();
    let Some(shared) = UserAddressSpace::new_shared(root) else {
        t.check("uas: new_shared", false);
        return;
    };
    t.check("uas: new_shared", true);
    t.check("uas: a shared view says so", shared.is_shared());
    t.check_eq("uas: a shared view has the same root", shared.l0_phys() as u64, root as u64);
    t.check_eq("uas: a shared view owns no frames", shared.user_frame_count() as u64, 0);
    // It reads the owner's tables, though — that is what makes it a view.
    t.check("uas: a shared view sees the owner's unmapped VA", !shared.is_mapped(TEST_VA));

    // Hand the two data frames back by hand — they were mapped through
    // `map_page`, which does not track, so the ledger never claimed them and
    // `Drop` will not release them.
    // Boot: no thread owns these yet, so tid 0 — the same value the rest of
    // the pre-`init` allocation paths on this target pass.
    akuma_pmm::free_page(frame.addr, 0);
    akuma_pmm::free_page(frame2.addr, 0);
    // `uas` and `shared` drop here. Nothing leaks any more: the page-table
    // frames the walks above allocated go back through the ledger. That used to
    // be a deliberate 12 KiB per boot, noted rather than fixed, because this
    // target had no `Drop` for an address space.
    drop(shared);
    drop(uas);

    pte_level_test(t);
    upper_half_refusal_test(t);
    drop_returns_frames_test(t);
    shared_view_survives_owner_drop_test(t);
}

/// The walk refuses a virtual address in the kernel's half — on **both** map
/// entry points, and without allocating a page table on the way to saying no.
///
/// # Why this is a boot check and not a host test
///
/// `x86_map_page_in` dereferences page tables through the physmap, so it does
/// not exist on this repo's host; and the property is about the *aliasing* this
/// target does in [`UserAddressSpace::new`], which copies the kernel's PML4
/// slots 256/257/511 into every user root by reference. A walk that reaches
/// slot 256 is a walk through the live kernel tables, and `x86_next_table`
/// widens every intermediate entry it descends to `P|RW|US` — so one bad
/// `p_vaddr` would hand ring 3 the physmap, in every address space at once,
/// with no fault and no message.
///
/// Until C1 step 6 the only thing preventing that was `loader.rs` checking
/// `USER_VA_LIMIT` before it mapped, one `if` in the one caller that
/// remembered. `akuma-elf`, which replaced it, has no such check.
///
/// Two probes, because they fail differently:
///
/// * **slot 256** is the physmap and is *present* in this space's root, so an
///   unguarded map would allocate nothing and simply write a leaf into a live
///   kernel table — invisible to any free-count check.
/// * **slot 300** is absent, so an unguarded map would allocate three table
///   frames on the way down. The PMM free count is the discriminator there,
///   which is why the refusal alone is not the whole check.
fn upper_half_refusal_test(t: &mut Suite) {
    use akuma_mmu::PteProt;

    /// PML4 slot 256: the physmap. Present in every user root by aliasing.
    const SHARED_SLOT_VA: usize = akuma_mmu::USER_HALF_END;
    /// PML4 slot 300: mapped by nothing, so a walk here has to allocate.
    /// Deliberately non-canonical — a corrupt `p_vaddr` need not be canonical,
    /// and the walk indexes rather than validates.
    const ABSENT_SLOT_VA: usize = 300usize << 39;

    let Some(mut uas) = UserAddressSpace::new() else {
        t.check("uas: upper-half test address space", false);
        return;
    };
    let Some(frame) = akuma_pmm::alloc_page().map(akuma_mmap::PhysFrame::new) else {
        t.check("uas: upper-half test frame", false);
        return;
    };

    t.check(
        "uas: alloc_and_map refuses the kernel's half",
        uas.alloc_and_map(SHARED_SLOT_VA, user_flags::RW_NO_EXEC).is_err(),
    );
    // ...and keeps the frame it had already allocated. `alloc_and_map` takes
    // the frame from the PMM *before* the map and, unlike `map_and_track_pte`
    // below, neither untracks nor frees it when the map fails — on **both**
    // architectures (`akuma-mmu`'s `map_and_track` is the shared half). Nothing
    // is lost: the ledger holds it, so `Drop` returns it. But the address space
    // is left owning a page nothing maps, and the two "install a frame" entry
    // points disagree about what a failed install leaves behind.
    //
    // Asserted rather than tidied. This is a shared-crate asymmetry C1 step 6
    // *found* — by being the first thing ever to take that error arm on purpose
    // — and did not cause; fixing it changes the AArch64 kernel's OOM path and
    // wants its own change and its own A/B.
    t.check_eq(
        "uas: a refused alloc_and_map still holds its frame (known asymmetry)",
        uas.user_frame_count() as u64,
        1,
    );
    t.check(
        "uas: map_page_pte refuses the kernel's half",
        !uas.map_page_pte(SHARED_SLOT_VA, frame.addr, PteProt::USER_RW, false),
    );
    t.check(
        "uas: map_and_track_pte refuses an absent kernel slot",
        !uas.map_and_track_pte(ABSENT_SLOT_VA, frame, PteProt::USER_RW, false),
    );
    // The discriminating check: slot 300 is mapped by nothing, so an unguarded
    // walk would have allocated three page-table frames on the way down and
    // tracked every one. Zero means the refusal happened at the top.
    t.check_eq(
        "uas: a refused walk allocated no page table",
        uas.page_table_frame_count() as u64,
        0,
    );
    // And `map_and_track_pte` put its own ledger entry back, so the count is
    // still the one frame `alloc_and_map` left above rather than two.
    t.check_eq(
        "uas: map_and_track_pte untracked the frame it did not map",
        uas.user_frame_count() as u64,
        1,
    );

    drop(uas);
    akuma_pmm::free_page(frame.addr, 0);
}

/// The PTE-level entry points step 5a added, and the CoW marker they carry.
///
/// `map_page`/`alloc_and_map` above take an **AArch64** flag word and decode it
/// to a neutral `Prot`; nothing that goes through them can set the copy-on-write
/// marker, because a region's protection has no business carrying a page-table
/// software bit. `fork`, `mprotect` over a shared frame and `mremap` all have to,
/// so `map_page_pte`/`map_and_track_pte`/`pte_prot` take the x86 triple and the
/// marker directly. This is the only coverage they have — the walk dereferences
/// page tables through the physmap and does not exist on this repo's host.
fn pte_level_test(t: &mut Suite) {
    use akuma_mmu::PteProt;

    let Some(mut uas) = UserAddressSpace::new() else {
        t.check("uas: pte-level address space", false);
        return;
    };
    let Some(frame) = akuma_pmm::alloc_page().map(akuma_mmap::PhysFrame::new) else {
        t.check("uas: pte-level frame", false);
        return;
    };

    // Tracked as it maps, which is the difference from `map_page_pte`.
    t.check(
        "uas: map_and_track_pte maps and tracks",
        uas.map_and_track_pte(TEST_VA, frame, PteProt::USER_RO, true)
            && uas.user_frame_count() == 1,
    );
    // The round trip: what was asked for is what the hardware now says.
    let read_back = uas.pte_prot(TEST_VA);
    t.check(
        "uas: pte_prot reports the triple back",
        read_back.is_some_and(|(prot, _)| prot == PteProt::USER_RO),
    );
    t.check("uas: pte_prot reports the CoW marker", read_back.is_some_and(|(_, cow)| cow));
    // ...and it is the same bit `paging::COW` names. Read raw, so this is not
    // the decoder agreeing with the encoder.
    let raw = uas.read_l3_page_entry(TEST_VA).unwrap_or(0);
    t.check(
        "uas: the marker is PTE bit 9, read raw",
        raw & PTE_COW != 0 && raw & PTE_RW == 0 && raw & PTE_US != 0,
    );

    // `map_page_pte` re-points an existing leaf without touching the ledger —
    // which is what `mremap` and the CoW break rely on.
    let before = uas.user_frame_count();
    t.check(
        "uas: map_page_pte re-permissions in place",
        uas.map_page_pte(TEST_VA, frame.addr, PteProt::USER_RW, false)
            && uas.user_frame_count() == before,
    );
    t.check(
        "uas: ...and the marker is gone",
        uas.pte_prot(TEST_VA) == Some((PteProt::USER_RW, false)),
    );

    // `LeafAction::Remap` points the leaf at a *different* frame in one store,
    // which is `MADV_DONTNEED`'s break-sharing arm.
    let Some(fresh) = akuma_pmm::alloc_page() else {
        t.check("uas: pte-level second frame", false);
        return;
    };
    let rewritten = uas.rewrite_leaves_in_range(TEST_VA, TEST_VA + 4096, |_ledger, _leaf| {
        akuma_mmu::LeafAction::Remap(fresh, PteProt::USER_RW, false)
    });
    t.check_eq("uas: Remap visited the leaf", rewritten as u64, 1);
    t.check_eq(
        "uas: Remap points the VA at the new frame",
        uas.translate(TEST_VA).unwrap_or(0) as u64,
        fresh as u64,
    );
    t.check_eq(
        "uas: Remap left the ledger alone",
        uas.user_frame_count() as u64,
        before as u64,
    );

    // The ledger still claims the *old* frame, so `Drop` releases that one;
    // `fresh` was never tracked and is ours to return.
    drop(uas);
    akuma_pmm::free_page(fresh, 0);
}

/// `UserAddressSpace::drop` hands every frame it holds back to the PMM.
///
/// The destructor is what step 5a replaced `Process::free`'s
/// `free_all_frames` + `AddressSpace::free` pair with, and nothing else here
/// asserts it *directly* — a leak is silent, and a double free surfaces
/// somewhere else entirely. Measured as a PMM free-count round trip, which is
/// the one observation that cannot be satisfied by the ledger agreeing with
/// itself.
///
/// The address space under test is never activated, so `any_core_on_l0` and
/// `any_saved_ctx_on_l0` both answer "nobody" and the free is immediate rather
/// than parked. `drain_pending_ttbr_frees` is called anyway: if a future change
/// makes this park, the check should still measure the frames coming back and
/// not silently start passing for the wrong reason.
fn drop_returns_frames_test(t: &mut Suite) {
    /// Far enough apart to need two PTs under two PD entries, so the page-table
    /// frames being released are more than the minimum three.
    const A: usize = TEST_VA;
    const B: usize = TEST_VA + (2 << 20);

    let before = akuma_pmm::free_count();
    let held = {
        let Some(mut uas) = UserAddressSpace::new() else {
            t.check("uas: drop test address space", false);
            return;
        };
        for va in [A, B] {
            if uas.alloc_and_map(va, user_flags::RW_NO_EXEC).is_err() {
                t.check("uas: drop test mapped its pages", false);
                return;
            }
        }
        t.check("uas: drop test mapped its pages", true);
        // + 1 for the L0 itself, which the ledger does not track.
        uas.user_frame_count() + uas.page_table_frame_count() + 1
    };
    // Two data pages; four page tables — a PDPT, one PD (the two VAs are 2 MiB
    // apart, so they are two *entries* of one PD, not two PDs) and a PT under
    // each of those entries; and the L0, which the ledger does not track.
    //
    // Pinned as an equality rather than a lower bound: this is the count `Drop`
    // has to return, and a walker that started tracking the shared PML4 slots'
    // tables — the kernel's own — would show up here as a larger number before
    // it showed up as a dead machine.
    t.check_eq("uas: drop test held page tables and data", held as u64, 2 + 4 + 1);
    akuma_mmu::drain_pending_ttbr_frees();
    t.check_eq(
        "uas: drop returns every frame the address space held",
        akuma_pmm::free_count() as u64,
        before as u64,
    );
}

/// A shared view keeps its owner's tables and frames alive: the owner dropping
/// first parks them in `SHARED_L0_TABLE`, the view still walks them, and the
/// view dropping last frees every one (`docs/archive/UNSAFE_PAGETABLE_LIFETIME_RESEARCH.md`
/// § 4 step 2). Until 2026-12-06 a view registered nothing here, so the owner's
/// drop freed the tables under it - what `clone_thread`'s per-thread view did
/// whenever the group leader's space went first.
fn shared_view_survives_owner_drop_test(t: &mut Suite) {
    const A: usize = TEST_VA;
    akuma_mmu::drain_pending_ttbr_frees();
    let before = akuma_pmm::free_count();
    let Some(mut uas) = UserAddressSpace::new() else {
        t.check("uas: view-outlives-owner address space", false);
        return;
    };
    if uas.alloc_and_map(A, user_flags::RW_NO_EXEC).is_err() {
        t.check("uas: view-outlives-owner mapped its page", false);
        return;
    }
    let held = uas.user_frame_count() + uas.page_table_frame_count() + 1;
    let Some(view) = UserAddressSpace::new_shared(uas.l0_phys()) else {
        t.check("uas: view-outlives-owner new_shared", false);
        return;
    };
    drop(uas);
    akuma_mmu::drain_pending_ttbr_frees();
    t.check_eq(
        "uas: an owner dropped under a live view frees nothing",
        akuma_pmm::free_count() as u64,
        (before - held) as u64,
    );
    t.check("uas: the view still walks the owner's tables", view.is_mapped(A));
    drop(view);
    akuma_mmu::drain_pending_ttbr_frees();
    t.check_eq(
        "uas: the last view frees what the owner parked",
        akuma_pmm::free_count() as u64,
        before as u64,
    );
}

/// The three range walks C1 step 5a needs, on a private address space.
///
/// These are the one capability `akuma-mmu` did not have and `crates/akuma-kernel-amd64/src/mm.rs`
/// cannot be ported without: `munmap`, `mprotect`, `mremap`, `madvise`, `fork`'s
/// CoW demote and `/proc/self/maps` are all written against a *table* walk here,
/// where the AArch64 kernel iterates VAs from its region list
/// (`proposals/AMD64_STEP5_PROCESS_TABLE.md` § 5a).
///
/// The walk cannot be host-tested: it dereferences page tables through the
/// physmap and is `#[cfg(target_arch = "x86_64")]`, so on this repo's Apple
/// Silicon host it does not exist. That is the same reason the rest of this
/// module is a boot suite rather than a `#[test]`.
///
/// Three pages, placed to exercise the three things that distinguish this walk
/// from `for va in range { translate(va) }`: a **hole** between two leaves in
/// one page table, a third leaf under a *different* PD entry 2 MiB away, and a
/// wholly empty range that must cost nothing and report nothing.
fn range_walk_test(t: &mut Suite, uas: &mut UserAddressSpace) {
    use akuma_mmu::{Leaf, LeafAction, PteProt};

    /// Far enough from [`TEST_VA`] to land under a different PD entry, so the
    /// walk has to descend twice rather than run along one page table.
    const FAR: usize = TEST_VA + (2 << 20);
    /// A gap of one page between the first two, so "visits present leaves"
    /// is distinguishable from "visits every page in the range".
    const MID: usize = TEST_VA + 2 * 4096;

    let mut frames = [0usize; 3];
    for (i, va) in [TEST_VA, MID, FAR].into_iter().enumerate() {
        let Ok(f) = uas.alloc_and_map(va, user_flags::RW_NO_EXEC) else {
            t.check("uas: range walk setup mapped three pages", false);
            return;
        };
        frames[i] = f.addr;
    }
    t.check("uas: range walk setup mapped three pages", true);

    // Everything, in ascending VA order, with the frames it was given.
    let mut seen: [usize; 4] = [0; 4];
    let mut pas: [usize; 4] = [0; 4];
    let mut n = 0usize;
    let mut ordered = true;
    let mut all_rw_nx = true;
    uas.for_each_leaf_in_range(TEST_VA, FAR + 4096, |leaf: Leaf| {
        if n < seen.len() {
            if n > 0 && leaf.va <= seen[n - 1] {
                ordered = false;
            }
            seen[n] = leaf.va;
            pas[n] = leaf.pa;
        }
        if !(leaf.prot.write && leaf.prot.user && !leaf.prot.exec) || leaf.cow {
            all_rw_nx = false;
        }
        n += 1;
    });
    t.check_eq("uas: for_each_leaf_in_range visits every present leaf", n as u64, 3);
    t.check("uas: leaves arrive in ascending VA order", ordered);
    t.check("uas: leaves report the VAs that were mapped",
        seen[0] == TEST_VA && seen[1] == MID && seen[2] == FAR);
    t.check("uas: leaves report the frames that were mapped",
        pas[0] == frames[0] && pas[1] == frames[1] && pas[2] == frames[2]);
    t.check("uas: leaves decode RW_NO_EXEC and no CoW marker", all_rw_nx);

    // A range that stops before the far page. The bound is exclusive: a leaf
    // exactly at `end` must not be reported, which is the off-by-one that makes
    // `munmap(addr, len)` free one page too many.
    let mut n = 0usize;
    uas.for_each_leaf_in_range(TEST_VA, MID + 4096, |_| n += 1);
    t.check_eq("uas: the range end is exclusive", n as u64, 2);
    let mut n = 0usize;
    uas.for_each_leaf_in_range(TEST_VA, MID, |_| n += 1);
    t.check_eq("uas: a range ending at a leaf excludes it", n as u64, 1);

    // An empty range, and a range over an unmapped gigabyte. The second is the
    // case the subtree skipping exists for — `rustc` reserves address space this
    // size — and getting it wrong is a hang, not a wrong answer.
    let mut n = 0usize;
    uas.for_each_leaf_in_range(TEST_VA, TEST_VA, |_| n += 1);
    t.check_eq("uas: an empty range reports nothing", n as u64, 0);
    let mut n = 0usize;
    uas.for_each_leaf_in_range(TEST_VA + (4 << 30), TEST_VA + (5 << 30), |_| n += 1);
    t.check_eq("uas: an unmapped gigabyte reports nothing", n as u64, 0);

    // The whole user half finds the same three and nothing else — in particular
    // it must not wander into the kernel's shared upper half.
    let mut n = 0usize;
    let mut above_user = 0usize;
    uas.for_each_user_leaf(|leaf: Leaf| {
        n += 1;
        if leaf.va >= akuma_mmu::USER_HALF_END {
            above_user += 1;
        }
    });
    t.check_eq("uas: for_each_user_leaf finds every mapping", n as u64, 3);
    t.check_eq("uas: for_each_user_leaf stays in the user half", above_user as u64, 0);

    // ── the mutating walk ──────────────────────────────────────────────────
    // Reprotect: same frame, new permissions, CoW marker set. This is the
    // `mprotect` shape and the `fork` demote shape at once.
    let ro = PteProt { write: false, exec: false, user: true };
    let rewritten = uas.rewrite_leaves_in_range(TEST_VA, FAR + 4096, |_ledger, _leaf| LeafAction::Reprotect(ro, true));
    t.check_eq("uas: rewrite_leaves_in_range visited three", rewritten as u64, 3);
    let mut demoted = 0usize;
    let mut kept_frames = true;
    let mut i = 0usize;
    uas.for_each_leaf_in_range(TEST_VA, FAR + 4096, |leaf: Leaf| {
        if !leaf.prot.write && leaf.cow && leaf.prot.user {
            demoted += 1;
        }
        if i < frames.len() && leaf.pa != frames[i] {
            kept_frames = false;
        }
        i += 1;
    });
    t.check_eq("uas: Reprotect demoted every leaf", demoted as u64, 3);
    t.check("uas: Reprotect kept each frame", kept_frames);
    // Read back through the crate's own accessor too, so this is not just the
    // walk agreeing with itself.
    let pte = uas.read_l3_page_entry(TEST_VA).unwrap_or(0);
    t.check("uas: Reprotect is visible to read_l3_page_entry", pte & PTE_RW == 0 && pte & PTE_COW != 0);

    // Unmap: clears the entries and does **not** free the frames or touch the
    // ledger — the caller was handed each `pa` and owns that decision. Checking
    // the ledger is what makes that contract testable rather than a comment.
    let before = uas.user_frame_count();
    let mut reported = [0usize; 3];
    let mut i = 0usize;
    let unmapped = uas.rewrite_leaves_in_range(TEST_VA, MID + 4096, |_ledger, leaf: Leaf| {
        if i < reported.len() {
            reported[i] = leaf.pa;
        }
        i += 1;
        LeafAction::Unmap
    });
    t.check_eq("uas: Unmap visited the two leaves in range", unmapped as u64, 2);
    t.check("uas: Unmap reported each frame to the caller",
        reported[0] == frames[0] && reported[1] == frames[1]);
    t.check("uas: the unmapped VAs are gone", !uas.is_mapped(TEST_VA) && !uas.is_mapped(MID));
    t.check("uas: the out-of-range leaf survived", uas.is_mapped(FAR));
    t.check_eq("uas: Unmap left the ledger alone", uas.user_frame_count() as u64, before as u64);

    // Hand the three frames back by hand, since `Unmap` deliberately did not.
    for f in frames {
        uas.remove_user_frame(akuma_mmap::PhysFrame::new(f));
    }
    let _ = uas.unmap_and_free_page(FAR);
    for f in [frames[0], frames[1]] {
        akuma_pmm::free_page(f, 0);
    }
}

/// One process cannot reach another's memory, except through a copy-on-write share.
///
/// `A` and `B` are unrelated spaces with private pages at the **same** virtual addresses; `C` is `A`'s fork child, built
/// with the sequence `usermode.rs`'s fork walk uses (take a CoW reference, track the frame in the child, map it read-only
/// with the CoW marker, reprotect the parent). The only isolation a process has is its page table, so the test reads the
/// tables and the frames behind them: unrelated spaces share no frame and hold their own bytes; a page only `A` mapped is
/// unreachable from `B`; and after the fork every frame visible in two spaces is read-only in each, carries the CoW
/// marker and has a share count of at least 2, while `B` is untouched. The aarch64 counterpart is
/// `process_tests::test_process_memory_isolated_except_cow`.
pub fn isolation_except_cow_test(t: &mut Suite) {
    use akuma_mmu::{Leaf, LeafAction, PteProt};

    const PAGES: usize = 6;
    const A_ONLY: usize = TEST_VA + (PAGES + 4) * 4096;
    const A_BYTES: [u8; 8] = [0xA1; 8];
    const B_BYTES: [u8; 8] = [0xB2; 8];

    fn private_space(bytes: &[u8; 8]) -> Option<UserAddressSpace> {
        let mut uas = UserAddressSpace::new()?;
        for i in 0..PAGES {
            let va = TEST_VA + i * 4096;
            uas.alloc_and_map(va, user_flags::RW_NO_EXEC).ok()?;
            if !uas.write_page_bytes(va, 0, bytes) {
                return None;
            }
        }
        Some(uas)
    }
    fn leaves(uas: &UserAddressSpace) -> alloc::vec::Vec<Leaf> {
        let mut v = alloc::vec::Vec::new();
        uas.for_each_leaf_in_range(TEST_VA, A_ONLY + 4096, |l| v.push(l));
        v
    }
    fn first_byte(pa: usize) -> u8 {
        // SAFETY: a frame an address space in this test still owns, inside the physmap.
        unsafe { phys_ptr::<u8>(pa as u64).read_volatile() }
    }

    let (Some(mut a), Some(b)) = (private_space(&A_BYTES), private_space(&B_BYTES)) else {
        t.check("isolation: setup", false);
        return;
    };
    if a.alloc_and_map(A_ONLY, user_flags::RW_NO_EXEC).is_err() || !a.write_page_bytes(A_ONLY, 0, &A_BYTES) {
        t.check("isolation: setup", false);
        return;
    }
    t.check("isolation: setup", true);

    // 1. Private: same VAs, disjoint frames, each holding its owner's bytes.
    let (la, lb) = (leaves(&a), leaves(&b));
    t.check_eq("isolation: A maps the pages it was given", la.len() as u64, PAGES as u64 + 1);
    t.check_eq("isolation: B maps the pages it was given", lb.len() as u64, PAGES as u64);
    t.check("isolation: unrelated spaces share no frame", la.iter().all(|x| lb.iter().all(|y| x.pa != y.pa)));
    t.check("isolation: A's frames hold A's bytes", la.iter().all(|l| first_byte(l.pa) == A_BYTES[0]));
    t.check("isolation: B's frames hold B's bytes", lb.iter().all(|l| first_byte(l.pa) == B_BYTES[0]));
    t.check("isolation: a page only A mapped is unreachable from B", !b.is_mapped(A_ONLY) && b.translate(A_ONLY).is_none());
    t.check("isolation: private pages are writable and not CoW", la.iter().chain(lb.iter()).all(|l| l.prot.write && !l.cow));

    // 2. Fork A into C the way the fork walk does.
    let Some(mut c) = UserAddressSpace::new() else {
        t.check("isolation: child space", false);
        return;
    };
    let mut shared = 0u64;
    let mut ok = true;
    a.rewrite_leaves_in_range(TEST_VA, TEST_VA + PAGES * 4096, |_ledger, leaf: Leaf| {
        let frame = akuma_mmap::PhysFrame::new(leaf.pa);
        let demoted = PteProt { write: false, ..leaf.prot };
        akuma_pmm::cow_ref_inc(leaf.pa);
        c.track_user_frame(frame);
        if !c.map_page_pte(leaf.va, leaf.pa, demoted, true) {
            ok = false;
            return LeafAction::Keep;
        }
        shared += 1;
        LeafAction::Reprotect(demoted, true)
    });
    t.check("isolation: the fork walk mapped every page", ok && shared == PAGES as u64);

    let (la, lb, lc) = (leaves(&a), leaves(&b), leaves(&c));
    t.check("isolation: the child maps exactly the parent's shared frames",
        lc.len() == PAGES && lc.iter().all(|x| la.iter().any(|y| y.pa == x.pa)));
    t.check("isolation: the child did not get the page the parent did not share", c.translate(A_ONLY).is_none());
    // The invariant: a frame visible in two spaces is read-only in each, CoW-marked and counted as shared.
    let spaces = [&la, &lb, &lc];
    let mut sharing_is_safe = true;
    for (i, mine) in spaces.iter().enumerate() {
        for l in *mine {
            let elsewhere = spaces.iter().enumerate().any(|(j, o)| j != i && o.iter().any(|x| x.pa == l.pa));
            if elsewhere && (l.prot.write || !l.cow || akuma_pmm::cow_ref_get(l.pa) < 2) {
                sharing_is_safe = false;
            }
        }
    }
    t.check("isolation: every frame in two spaces is read-only, CoW-marked and counted", sharing_is_safe);

    // 3. The unrelated process is untouched, and the parent's bytes survive.
    t.check("isolation: B shares nothing with A or C",
        lb.iter().all(|x| la.iter().chain(lc.iter()).all(|y| y.pa != x.pa)));
    t.check("isolation: B's memory is unchanged", lb.len() == PAGES && lb.iter().all(|l| l.prot.write && !l.cow && first_byte(l.pa) == B_BYTES[0]));
    t.check("isolation: A's bytes survive the fork", la.iter().all(|l| first_byte(l.pa) == A_BYTES[0]));

    // Child first (each shared frame 2 -> 1, nothing freed), then the parent frees them; B frees its own.
    drop(c);
    drop(a);
    drop(b);
}

/// The per-core live-L0 registry `UserAddressSpace::drop` gates on.
///
/// **This is the prerequisite for letting an address space drop at all on this
/// target** (`proposals/AMD64_STEP5_PROCESS_TABLE.md` § "the free gate is
/// blind"). `Drop` frees page tables, and it is safe only because
/// `any_core_on_l0` parks the frames when a core is still running them. The
/// registry is fed by `publish_l0_begin`/`publish_l0_end`, whose only caller
/// was the `cfg(aarch64)` `msr ttbr0_el1` in `akuma-threading`; this target
/// writes `CR3` in `paging::activate`, which now brackets itself.
///
/// Two properties, and the second is the one that was silently wrong:
///
/// 1. **The running root is published.** `any_core_on_l0(CR3)` must name a
///    core, and a root nothing runs must name none. Without this the gate
///    reports "free it" for every table in the system.
/// 2. **Cores publish into distinct slots.** `publish_l0_begin` used to read
///    `akuma_bkl::bkl::current_core_id()`, which is a literal `0` on every
///    build without `kernel_bkl_smp` — and this target is real SMP without
///    it. Four cores all writing slot 0 is worse than no registry: the last
///    writer erases the record of a table a peer is still executing on. Checked
///    by publishing distinct fake roots into each core's slot and reading all
///    of them back, which fails against the old single-slot behaviour.
pub fn live_l0_registry_test(t: &mut Suite) {
    // Called AFTER the process tests, not beside the rest of this module, and
    // the ordering is the substance: `ACTIVE_L0` starts at 0 ("boot/kernel
    // table, or never published" — safe, because neither is ever freed), so
    // "the root this core runs is in the registry" is not true until a real
    // address-space switch has gone through `paging::activate`. Placed early it
    // fails, which is what it did on its first run — the check was right and its
    // position was wrong.
    let live = akuma_boot_amd64::paging::active_root();
    t.check(
        "l0reg: the running root is published once processes have switched",
        akuma_mmu::any_core_on_l0(live as usize).is_some(),
    );
    // A plausible but unused frame address. Page-aligned and inside RAM, so a
    // walker would accept it — the point is that nothing *runs* it.
    const UNUSED_ROOT: usize = 0x0dea_d000;
    t.check(
        "l0reg: a root no core runs is not live",
        akuma_mmu::any_core_on_l0(UNUSED_ROOT).is_none(),
    );

    // Distinct slots. `test_publish_core_l0` is the crate's own boot-suite hook
    // — the cores cannot be made to genuinely park on a test table, so their
    // slots are written directly and read back through the real query.
    const CORES: usize = 4;
    let fake = |i: usize| 0x0011_0000usize + i * 0x1000;
    for i in 0..CORES {
        akuma_mmu::test_publish_core_l0(i, fake(i));
    }
    let mut distinct = 0u64;
    for i in 0..CORES {
        if akuma_mmu::any_core_on_l0(fake(i)) == Some(i) {
            distinct += 1;
        }
    }
    t.check_eq("l0reg: four cores occupy four slots", distinct, CORES as u64);
    // Put them back. Zero is the "boot/kernel table or never published" value,
    // and the boot table is never freed, so it is the safe resting state — but
    // core 0 is *this* core and must go back to what it is really running, or
    // the next real switch reads a stale PREV.
    for i in 1..CORES {
        akuma_mmu::test_publish_core_l0(i, 0);
    }
    akuma_mmu::test_publish_core_l0(0, live as usize);
    t.check(
        "l0reg: the running root survives the probe",
        akuma_mmu::any_core_on_l0(live as usize).is_some(),
    );
}
