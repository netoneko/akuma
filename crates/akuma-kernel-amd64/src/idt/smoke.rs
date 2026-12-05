// SPDX-License-Identifier: BSD-2-Clause
// Copyright (C) 2026 Akuma contributors
//! The trap handlers' boot-suite probes: faults taken on purpose (demand paging, user-copy fixup) and checked.
//!
//! Built only without `no-tests`. Kept apart from the handlers so the shipped `idt.rs` holds no probe code, and
//! so the probes' raw accesses, which must stay raw to take the faults they test, sit in one gated module.

#![cfg(not(feature = "no-tests"))]

use super::*;
use akuma_selftest::Suite;

/// Take a fault on purpose and service it.
///
/// Chosen VA is 2 GiB — outside the identity map *and* clear of the 1 GiB
/// address `paging::smoke_test` uses, so nothing here can pass by accidentally
/// hitting an existing mapping.
///
/// Touching four pages proves the handler is re-entrant across faults rather
/// than working once, and reading the values back afterwards proves the mappings
/// survived — a handler that mapped the page and then lost it would still let
/// the faulting store retire.
#[allow(unsafe_code)] // boot-suite probe; gated by `no-tests` (lib.rs)
pub fn smoke_test(t: &mut Suite) {
    const LAZY_BASE_VA: u64 = 2 << 30;
    const PAGES: u64 = 4;
    const LEN: u64 = PAGES * 4096;

    let free_before = akuma_pmm::free_count();
    arm_lazy(LAZY_BASE_VA, LEN);

    for i in 0..PAGES {
        let va = (LAZY_BASE_VA + i * 4096) as *mut u64;
        // SAFETY: unmapped on purpose — the #PF handler maps it and `iretq`
        // re-executes this store. That is the behaviour under test.
        unsafe { va.write_volatile(0xfeed_0000 + i) };
    }

    t.check_eq(
        "demand paging: faults serviced",
        DEMAND_FAULTS.load(Ordering::Relaxed) as u64,
        PAGES,
    );

    let mut readback_ok = true;
    for i in 0..PAGES {
        let va = (LAZY_BASE_VA + i * 4096) as *const u64;
        // SAFETY: mapped by the faults above.
        if unsafe { va.read_volatile() } != 0xfeed_0000 + i {
            readback_ok = false;
        }
    }
    t.check("demand paging: mappings survive the fault", readback_ok);

    disarm_lazy();

    // Release what the handler allocated, so the frame count returns to where it
    // started — a leak here would be invisible without this check.
    let mut unmapped = 0;
    for i in 0..PAGES {
        if let Some(pa) = paging::unmap_page((LAZY_BASE_VA + i * 4096) as usize) {
            akuma_pmm::free_page(pa as usize, 0);
            unmapped += 1;
        }
    }
    t.check_eq("demand paging: pages unmapped", unmapped, PAGES);

    // Exactly two frames stay out: the page directory and the page table that
    // had to be allocated to describe the 2 GiB region. `unmap_page` clears the
    // leaf and deliberately does not reclaim the tables above it — doing so
    // safely needs a per-table live-entry count, since another mapping may still
    // sit in the same table.
    //
    // This is pinned rather than tolerated. The previous version of this test
    // *printed* `126348 -> 126346` and scored itself `[OK]` anyway, because the
    // frame count was in the output and not in the condition. If table reclaim
    // is ever implemented, this number becomes 0 and the test says so.
    const RETAINED_TABLES: u64 = 2;
    t.check_eq(
        "demand paging: only the two intermediate tables retained",
        (free_before - akuma_pmm::free_count()) as u64,
        RETAINED_TABLES,
    );
}

/// Exercise the user-copy fault recovery for real: take a page fault inside
/// `__arch_copy_user_memory` on purpose and check the kernel gets `EFAULT` back
/// instead of halting.
///
/// A build that links is no evidence here. The failed first attempt at this
/// mechanism compiled, linked, and resumed at a garbage address
/// (`docs/archive/AKUMA_USER_ACCESS_GATE_FIX.md`); only a caught fault proves
/// the stub's frame offsets, the `rip` rewrite and the trampoline's `ret` all
/// agree. Runs after [`smoke_test`] so demand paging is already known-good.
///
/// Five things, each of which fails independently:
///
/// 1. A copy between two kernel buffers is byte-exact and returns `Ok` — the
///    plain path, with no fault taken.
/// 2. A copy whose *source* is an unmapped lower-half address returns
///    `Err(EFAULT)` — a load fault, fixed up.
/// 3. A copy whose *destination* is unmapped returns `Err(EFAULT)` — a store
///    fault, the other operand.
/// 4. A copy that starts on a mapped page and runs off its end fails with
///    `EFAULT` **after** copying the mapped prefix — proof the fault was taken
///    mid-`rep movsb` and the CPU's own progress in rcx/rsi/rdi was honoured,
///    not that the copy was refused up front.
/// 5. A copy from a non-canonical address returns `EFAULT` — that is a `#GP`,
///    fixed up by the vector-13 stub; the `#PF` path never sees it.
/// 6. A copy out of the armed lazy region succeeds and reads zeroes — the
///    ordering in [`page_fault_dispatch`]: demand paging wins over fixup when
///    both apply. Fixup first would have failed this copy.
///
/// Plus the differential sweep from the crate itself, which pins `rep movsb`
/// against a byte loop over every alignment and tier-boundary length.
#[allow(unsafe_code)] // boot-suite probe; gated by `no-tests` (lib.rs)
pub fn user_copy_smoke_test(t: &mut Suite) {
    use akuma_user_access::copy_from_user_safe;
    const EFAULT: akuma_primitives::errno::Errno = akuma_primitives::errno::Errno::EFAULT;
    /// Lower half, well clear of anything a user program or test maps.
    const UNMAPPED_VA: u64 = 0x10_0000_0000;
    /// One page mapped on purpose, with the next page left unmapped.
    const EDGE_VA: u64 = 0x11_0000_0000;
    /// A lazy region for case 5, distinct from `smoke_test`'s 2 GiB.
    const LAZY_VA: u64 = 3 << 30;

    let free_before = akuma_pmm::free_count();
    let fixups_before = COPY_FIXUPS.load(Ordering::Relaxed);

    let mut src = [0u8; 256];
    for (i, b) in src.iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(31).wrapping_add(7);
    }
    let mut dst = [0xA5u8; 256];

    // 1. valid copy
    // SAFETY: both are live kernel stack buffers of the stated length.
    let r = unsafe { copy_from_user_safe(dst.as_mut_ptr(), src.as_ptr(), src.len()) };
    t.check("user copy: kernel-to-kernel copy returns Ok", r.is_ok());
    t.check("user copy: kernel-to-kernel copy is byte-exact", dst == src);

    // 2. unmapped source
    dst.fill(0xA5);
    // SAFETY: the source is unmapped ON PURPOSE — the #PF handler must redirect
    // the copy loop to its trampoline. That redirection is what is under test.
    let r = unsafe { copy_from_user_safe(dst.as_mut_ptr(), UNMAPPED_VA as *const u8, 64) };
    t.check_eq("user copy: unmapped source returns EFAULT", r.err().map_or(0, |e| e.code() as u64), EFAULT.code() as u64);
    t.check("user copy: unmapped source wrote nothing", dst.iter().all(|&b| b == 0xA5));

    // 3. unmapped destination
    // SAFETY: as above, with the store faulting instead of the load.
    let r = unsafe { copy_from_user_safe(UNMAPPED_VA as *mut u8, src.as_ptr(), 64) };
    t.check_eq("user copy: unmapped destination returns EFAULT", r.err().map_or(0, |e| e.code() as u64), EFAULT.code() as u64);

    // The kernel is still running — that is the point — and a copy after a
    // recovered fault behaves like one before it.
    dst.fill(0xA5);
    // SAFETY: as case 1.
    let r = unsafe { copy_from_user_safe(dst.as_mut_ptr(), src.as_ptr(), src.len()) };
    t.check("user copy: copy after a recovered fault still works", r.is_ok() && dst == src);

    // 4. fault mid-copy: one mapped page, then the edge
    let mut edge_ok = false;
    if let Some(pa) = akuma_pmm::alloc_page() {
        // SAFETY: a fresh PMM frame, reached through the physmap.
        unsafe {
            let p = phys_ptr::<u8>(pa as u64);
            for i in 0..4096 {
                p.add(i).write_volatile((i as u8) ^ 0x5C);
            }
        }
        if paging::map_page(EDGE_VA as usize, pa as u64, PteProt::KERNEL_RW, MemAttr::WriteBack) {
            // Too big for the boot stack; the suite runs once per boot, so it is taken once.
            static BIG: akuma_primitives::TakeOnce<[u8; 8192]> = akuma_primitives::TakeOnce::new([0; 8192]);
            let big = BIG.take().expect("user_copy_smoke_test runs once per boot");
            big.fill(0xEE);
            // SAFETY: the first 4096 bytes are mapped, the next 4096 are not; the
            // fault is intended and recovered.
            let r = unsafe { copy_from_user_safe(big.as_mut_ptr(), EDGE_VA as *const u8, 8192) };
            let prefix_ok = big[..4096].iter().enumerate().all(|(i, &b)| b == (i as u8) ^ 0x5C);
            let tail_untouched = big[4096..].iter().all(|&b| b == 0xEE);
            edge_ok = r == Err(EFAULT) && prefix_ok && tail_untouched;
            if let Some(pa) = paging::unmap_page(EDGE_VA as usize) {
                akuma_pmm::free_page(pa as usize, 0);
            }
        } else {
            akuma_pmm::free_page(pa, 0);
        }
    }
    t.check("user copy: fault off the end of a mapped page copies the prefix, then EFAULT", edge_ok);

    // 5. a NON-CANONICAL source: `#GP`, not `#PF`, fixed up by the vector-13
    //     stub. `uaccess::range_ok` refuses this address before any syscall
    //     copy reaches the loop; this goes through the raw primitive on purpose
    //     to prove the second line holds too.
    const NON_CANONICAL: u64 = 0x0000_8000_0000_0000;
    // SAFETY: the source is unaddressable ON PURPOSE; the #GP handler must
    // redirect the copy loop to its trampoline.
    let r = unsafe { copy_from_user_safe(dst.as_mut_ptr(), NON_CANONICAL as *const u8, 8) };
    t.check_eq("user copy: non-canonical source returns EFAULT via #GP", r.err().map_or(0, |e| e.code() as u64), EFAULT.code() as u64);
    t.check(
        "uaccess: range check refuses non-canonical, null-page and wrapping ranges",
        !crate::uaccess::range_ok(NON_CANONICAL, 8)
            && !crate::uaccess::range_ok(NON_CANONICAL - 4, 8)
            && !crate::uaccess::range_ok(0x800, 8)
            && !crate::uaccess::range_ok(u64::MAX - 4, 16)
            && crate::uaccess::range_ok(NON_CANONICAL - 8, 8)
            && crate::uaccess::range_ok(0x1000, 4096),
    );

    // 6. demand paging beats fixup
    arm_lazy(LAZY_VA, 4096);
    dst.fill(0xA5);
    let demand_before = DEMAND_FAULTS.load(Ordering::Relaxed);
    // SAFETY: the source is unmapped but inside the armed lazy region; the #PF
    // handler maps a zeroed page and re-executes the copy.
    let r = unsafe { copy_from_user_safe(dst.as_mut_ptr(), LAZY_VA as *const u8, dst.len()) };
    disarm_lazy();
    t.check(
        "user copy: a lazy-region fault inside the loop is demand-paged, not fixed up",
        r.is_ok()
            && dst.iter().all(|&b| b == 0)
            && DEMAND_FAULTS.load(Ordering::Relaxed) == demand_before + 1,
    );
    if let Some(pa) = paging::unmap_page(LAZY_VA as usize) {
        akuma_pmm::free_page(pa as usize, 0);
    }

    // 7. the direction flag does not leak into the kernel. musl's x86_64
    //    `memmove` is `std; rep movsb; cld`, so a fault on any byte of an
    //    overlapping copy — into a CoW page, a lazy page — is delivered with
    //    `DF=1`, and delivery does not clear it. Every kernel memcpy/memset is
    //    a `rep` string op: without the stub's `cld`, the demand-page zero this
    //    fault triggers runs *backwards* out of the fresh frame's base into the
    //    previous physical frame. One asm block, so `DF` is clear again before
    //    any Rust code runs; interrupts masked, so the fault under test is the
    //    only entry taken with the flag set. The page below the fresh frame
    //    cannot be checked from here; what can is that the dispatcher never
    //    saw `DF` (the tripwire) and the fresh page is zero end to end.
    //    `docs/archive/AKUMA_AMD64_TRAP_ENTRY_DIRECTION_FLAG.md`.
    const DF_VA: u64 = LAZY_VA + 4096; // same tables as case 6: nothing new retained
    arm_lazy(DF_VA, 4096);
    let df_before = trap_entry_df_seen();
    let demand_before = DEMAND_FAULTS.load(Ordering::Relaxed);
    let irq = akuma_cpu::daif::save_and_mask_irq();
    let first: u8;
    // SAFETY: `DF` is set and cleared inside the one block, so the ABI's
    // "clear on exit" holds; the load is from the armed lazy region, which the
    // #PF handler maps (zeroed) before re-executing it.
    unsafe {
        core::arch::asm!(
            "std",
            "mov {b}, byte ptr [{p}]",
            "cld",
            p = in(reg) DF_VA,
            b = out(reg_byte) first,
            options(nostack),
        );
    }
    akuma_cpu::daif::restore(irq);
    disarm_lazy();
    let mut zeroed = first == 0;
    if let Some(pa) = paging::unmap_page(DF_VA as usize) {
        // SAFETY: the frame the fault just mapped, reached through the physmap,
        // not yet freed.
        let page = unsafe { core::slice::from_raw_parts(phys_ptr::<u8>(pa), 4096) };
        zeroed &= page.iter().all(|&b| b == 0);
        akuma_pmm::free_page(pa as usize, 0);
    } else {
        zeroed = false;
    }
    t.check(
        "trap entry: a fault taken with DF set was demand-paged",
        DEMAND_FAULTS.load(Ordering::Relaxed) == demand_before + 1,
    );
    t.check("trap entry: the page it zeroed is zero end to end (the zeroing ran forwards)", zeroed);
    t.check_eq(
        "trap entry: no dispatcher ran with the direction flag set",
        trap_entry_df_seen() - df_before,
        0,
    );

    // Exactly four fixups: cases 2, 3, 4 (#PF) and 5 (#GP). Case 6 must not
    // have counted.
    t.check_eq(
        "user copy: exactly four faults were fixed up",
        (COPY_FIXUPS.load(Ordering::Relaxed) - fixups_before) as u64,
        4,
    );

    // Nothing in this kernel sets `TF` or arms a debug register, so a ring-0
    // `#DB` is corruption that [`debug_dispatch`] disarmed rather than a trap
    // anybody asked for. Zero here is the assertion; the `[DB]` lines in the
    // log say where if it is not. Checked in the suite rather than only
    // counted, because the whole value of surviving the trap is that a boot
    // still reports it.
    t.check_eq("debug: no ring-0 #DB was taken", ring0_debug_traps(), 0);

    // The same assertion one layer down: a ring-0 `#DB` is usually a restored
    // `rflags` that was rewritten in memory, and the canary at the bottom of
    // every kernel and trap stack says whether an overflow is what rewrote it
    // (`sched::check_canaries`, run on both sides of every switch).
    t.check_eq(
        "debug: no kernel stack canary was overwritten",
        crate::sched::stack_canary_failures(),
        0,
    );
    t.check_eq(
        "debug: every context switch held the kernel lock",
        crate::sched::switches_without_bkl(),
        0,
    );
    // The F8 tripwire's tally. Non-zero means the address-space free gate let an
    // L0 go while a task slot still named it and the switch had to demote that
    // slot to the kernel root — the `[SWITCH FREED-CR3]` use-after-free
    // (`proposals/AMD64_SWITCH_FREED_CR3_UAF.md`). Asserted rather than printed
    // because the demotion makes the failure survivable, and a survivable
    // failure is one a boot can otherwise scroll past.
    t.check_eq(
        "debug: no switch installed a freed page-table root",
        crate::sched::freed_cr3_trips(),
        0,
    );
    // Informational, deliberately not an equality: `yield_now` taking the lock
    // for a caller that had none is the guard working, not a fault. It is
    // printed so a boot says how often the kernel's wait loops reach the
    // scheduler unlocked.
    serial::puts("  sched: yields that took the BKL for their switch: ");
    serial::put_dec(crate::sched::yields_that_took_bkl());
    serial::puts("\n");

    // The differential sweep, on kernel memory: `rep movsb` vs. the byte loop.
    let (checked, bad, first_bad) = akuma_user_access::copy_loop_differential_sweep();
    t.check("user copy: differential sweep ran", checked > 100_000);
    if !t.check_eq("user copy: rep movsb agrees with the byte loop", u64::from(bad), 0) {
        serial::puts("  first mismatch (src_align<<32|dst_align<<16|len)=0x");
        serial::put_hex(first_bad);
        serial::puts("\n");
    }

    // Two intermediate tables each for EDGE_VA and LAZY_VA (`unmap_page` keeps
    // them, as `smoke_test` explains), so four frames stay out. Pinned, like
    // there, so a leak in the fixup path shows up as a number and not a note.
    const RETAINED_TABLES: u64 = 4;
    t.check_eq(
        "user copy: only the intermediate tables retained",
        (free_before - akuma_pmm::free_count()) as u64,
        RETAINED_TABLES,
    );
}
