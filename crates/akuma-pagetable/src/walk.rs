//! The one 4-level descent every page-table walker in the tree uses.
//!
//! Its users: AArch64 ([`crate::aarch64`]), amd64 ([`crate::amd64`]), RISC-V Sv48 ([`crate::sv48`], the layout
//! kwemu walks for the wasm kernel), and `akuma-mmu` on top of them.
//!
//! All three formats share the shape: 4 KiB tables of 512 entries, 9 index bits per level, the leaf table at
//! level 1. They differ only in what an entry above the leaf says - absent, a table at some frame, or memory
//! mapped right there (a block, a large page) - and that is all a [`Format`] states. What a leaf grants stays
//! the caller's encoding.
//!
//! [`descend`] hands the caller each slot on the way down, so a walker that creates tables, splits a block,
//! widens a permission or publishes with a compare-and-swap does so in its closure and reuses the index
//! arithmetic rather than restating it. [`follow`] is the read-only descent, [`create`] the allocating one, and
//! [`for_each_leaf`] the range scan that skips an absent subtree whole.

use akuma_primitives::addr::VirtAddr;

use crate::{ENTRIES, PhysMap, Slot, Table, index};

/// What an entry above the leaf level means to a walk.
pub trait Format {
    /// The frame of the table `entry` (at `level`, 4..=2) links to; `None` if it is absent or maps memory itself.
    fn next_table(entry: u64, level: u32) -> Option<u64>;
}

/// Where a descent stopped above the leaf: the level and the entry it found there.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stop {
    pub level: u32,
    pub entry: u64,
}

/// Bytes one entry at `level` spans: 4 KiB, 2 MiB, 1 GiB, 512 GiB for levels 1..=4.
#[must_use]
pub const fn span(level: u32) -> usize {
    1 << (12 + 9 * (level - 1))
}

/// The table in the frame at `pa`: **the one place the walks claim "this frame is a page table"**. The root is the
/// caller's promise (the crate contract), every other frame is reached through a table entry of a live table, and a
/// fresh frame is one the caller's allocator just handed over.
pub(crate) fn frame_table<'a, M: PhysMap>(pa: u64) -> &'a Table {
    // SAFETY: as above.
    unsafe { Table::at(M::table_addr(pa)) }
}

/// Walk `root` to the leaf-level slot for `va`. At each level above the leaf `step` gets that level's slot and
/// returns the table to continue in, or `None` to stop there.
///
/// # Errors
/// The level `step` stopped at, and the entry it held then.
pub fn descend<'a, M: PhysMap>(root: u64, va: VirtAddr, mut step: impl FnMut(Slot<'a>, u32) -> Option<u64>) -> Result<Slot<'a>, Stop> {
    let (va, mut table) = (va.get(), root);
    for level in (2..=4).rev() {
        let slot = frame_table::<M>(table).slot(index(va, level));
        table = step(slot, level).ok_or_else(|| Stop { level, entry: slot.get() })?;
    }
    Ok(frame_table::<M>(table).slot(index(va, 1)))
}

/// The leaf-level slot for `va`, whatever it holds, through existing tables only.
///
/// # Errors
/// Where an absent entry or a block ended the walk.
pub fn follow<'a, F: Format, M: PhysMap>(root: u64, va: VirtAddr) -> Result<Slot<'a>, Stop> {
    descend::<M>(root, va, |slot, level| F::next_table(slot.get(), level))
}

/// The leaf-level slot for `va`, building each missing table on the way.
///
/// `alloc` supplies a frame (and may record it), which is zeroed and linked as `link(frame)`. `None` when `alloc`
/// fails or the path meets memory mapped above the leaf (splitting a block is the caller's business, through
/// [`descend`]).
pub fn create<'a, F: Format, M: PhysMap>(
    root: u64,
    va: VirtAddr,
    mut alloc: impl FnMut() -> Option<u64>,
    link: impl Fn(u64) -> u64,
) -> Option<Slot<'a>> {
    descend::<M>(root, va, |slot, level| {
        let entry = slot.get();
        if let Some(next) = F::next_table(entry, level) {
            return Some(next);
        }
        if entry != 0 {
            return None;
        }
        let frame = alloc()?;
        frame_table::<M>(frame).clear();
        slot.set(link(frame));
        Some(frame)
    })
    .ok()
}

/// Calls `f(va, slot, entry)` for every non-zero leaf-level entry in `[start, end)` that existing tables reach.
///
/// In address order. An absent or block entry skips everything beneath it in one step, and a leaf table is scanned
/// in place rather than re-walked per page. `f` may rewrite the slot it is handed; no table is freed under the scan.
pub fn for_each_leaf<'a, F: Format, M: PhysMap>(root: u64, start: usize, end: usize, mut f: impl FnMut(usize, Slot<'a>, u64)) {
    let mut va = start & !(span(1) - 1);
    while va < end {
        let next = match follow::<F, M>(root, VirtAddr::new(va)) {
            Err(stop) => (va | (span(stop.level) - 1)).checked_add(1),
            Ok(slot) => {
                let base = va & !(span(2) - 1);
                for i in index(va, 1)..ENTRIES {
                    let page = base + i * span(1);
                    if page >= end {
                        break;
                    }
                    let leaf = slot.table.slot(i);
                    let entry = leaf.get();
                    if entry != 0 {
                        f(page, leaf, entry);
                    }
                }
                (va | (span(2) - 1)).checked_add(1)
            }
        };
        let Some(next) = next else { break };
        va = next;
    }
}

/// Calls `free(frame)` for every table below `root` (not `root` itself), children before their parent.
///
/// `leaf(entry)` sees every non-zero leaf-level entry first. For a teardown that has no ledger of its tables.
pub fn free_tree<F: Format, M: PhysMap>(root: u64, leaf: &mut impl FnMut(u64), free: &mut impl FnMut(u64)) {
    fn visit<F: Format, M: PhysMap>(table: u64, level: u32, leaf: &mut impl FnMut(u64), free: &mut impl FnMut(u64)) {
        for i in 0..ENTRIES {
            let entry = frame_table::<M>(table).get(i);
            if level == 1 {
                if entry != 0 {
                    leaf(entry);
                }
            } else if let Some(next) = F::next_table(entry, level) {
                visit::<F, M>(next, level - 1, leaf, free);
                free(next);
            }
        }
    }
    visit::<F, M>(root, 4, leaf, free);
}

#[cfg(test)]
mod tests {
    use super::*;
    fn v(va: usize) -> VirtAddr {
        VirtAddr::new(va)
    }

    const FRAMES: usize = 16;

    #[repr(C, align(4096))]
    struct Arena([[u64; 512]; FRAMES]);

    static mut ARENA: Arena = Arena([[0; 512]; FRAMES]);
    static NEXT: core::sync::atomic::AtomicUsize = core::sync::atomic::AtomicUsize::new(1);

    struct Fake;
    impl PhysMap for Fake {
        fn table_addr(pa: u64) -> usize {
            assert!(pa < (FRAMES as u64) * 4096, "frame outside the fake physmap");
            (&raw mut ARENA) as usize + pa as usize
        }
    }

    /// A toy format: bit 0 valid, bit 1 "maps memory here", the frame in bits 12+.
    struct Toy;
    impl Format for Toy {
        fn next_table(entry: u64, _level: u32) -> Option<u64> {
            (entry & 3 == 1).then_some(entry & !0xfff)
        }
    }

    fn alloc() -> Option<u64> {
        let n = NEXT.fetch_add(1, core::sync::atomic::Ordering::SeqCst);
        (n < FRAMES).then(|| (n * 4096) as u64)
    }

    // One test owns the arena (tests run on threads).
    #[test]
    fn create_follow_scan_and_free() {
        let link = |f: u64| f | 1;
        let a = 0x7f12_3456_7000usize;
        assert_eq!(follow::<Toy, Fake>(0, v(a)).err(), Some(Stop { level: 4, entry: 0 }));
        create::<Toy, Fake>(0, v(a), alloc, link).unwrap().set(0xa000 | 1);
        create::<Toy, Fake>(0, v(a + 0x1000), alloc, link).unwrap().set(0xb000 | 1);
        // A second gigabyte, and a block one level up that stops a walk and is skipped whole by a scan.
        let b = 0x7f12_8000_0000usize;
        create::<Toy, Fake>(0, v(b), alloc, link).unwrap().set(0xc000 | 1);
        let block = 0x7f12_8020_0000usize;
        let Err(stop) = descend::<Fake>(0, v(block), |s, level| {
            if level == 2 {
                s.set(0x20_0003);
            }
            Toy::next_table(s.get(), level)
        }) else { panic!() };
        assert_eq!(stop, Stop { level: 2, entry: 0x20_0003 });
        assert!(create::<Toy, Fake>(0, v(block), alloc, link).is_none(), "a block is not split");
        assert_eq!(follow::<Toy, Fake>(0, v(a)).unwrap().get(), 0xa001);

        let mut seen = [0usize; 4];
        let mut n = 0;
        for_each_leaf::<Toy, Fake>(0, 0, 1 << 47, |va, _, _| {
            seen[n] = va;
            n += 1;
        });
        assert_eq!(&seen[..n], &[a, a + 0x1000, b]);
        let mut n = 0;
        for_each_leaf::<Toy, Fake>(0, a + 0x1000, b, |_, slot, e| {
            slot.set(e | 4);
            n += 1;
        });
        assert_eq!(n, 1, "the end bound is exclusive and the start is honoured");
        assert_eq!(follow::<Toy, Fake>(0, v(a + 0x1000)).unwrap().get(), 0xb005);

        let (mut leaves, mut tables) = (0, 0);
        free_tree::<Toy, Fake>(0, &mut |_| leaves += 1, &mut |_| tables += 1);
        assert_eq!((leaves, tables), (3, 5), "one level-3 table, two level-2 (one per gigabyte), two leaf tables");
    }

    #[test]
    fn spans() {
        assert_eq!(span(1), 4096);
        assert_eq!(span(2), 2 << 20);
        assert_eq!(span(4), 1 << 39);
    }
}
