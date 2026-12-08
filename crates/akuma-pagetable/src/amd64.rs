//! The amd64 4-level walker, over [`akuma_pte_amd64`]'s entry format.
//!
//! One descent, [`lookup`], reads the path from a PML4 root to whatever maps a
//! virtual address and reports it in the shape every caller wants: where the walk
//! stopped, the entry, a [`Slot`] to edit it, and the permissions **accumulated
//! across every level**. `translate`, `unmap`, "is this reachable from ring 3",
//! and the range walk that skips an absent subtree whole are all readings of that
//! one result, which is why they cannot disagree.
//!
//! Mapping is [`map_leaf`], which allocates missing intermediate tables through a
//! caller-supplied closure — the kernel's own mappings allocate straight from the
//! PMM, a process's also record each frame in its ledger, and that difference is
//! the closure's, not a flag.

use akuma_primitives::addr::VirtAddr;
use akuma_pte_amd64::{self as pte, Step};

use crate::walk::{self, Format, Stop, frame_table};
use crate::{PhysMap, Slot};

/// The amd64 [`Format`]: a present entry without `PS` is a table.
pub struct Layout;

impl Format for Layout {
    fn next_table(entry: u64, _level: u32) -> Option<u64> {
        (pte::is_present(entry) && !pte::is_large(entry)).then_some(pte::frame(entry))
    }
}

/// Where a [`lookup`] ended.
#[derive(Clone, Copy)]
pub enum Lookup<'a> {
    /// The entry at `level` (4 = PML4 … 1 = PT) is not present: nothing maps the
    /// address, and nothing does for the whole `pte::entry_span(level)`
    /// around it.
    Missing { level: u32 },
    /// A large page ends the walk at `level` (3 = 1 GiB, 2 = 2 MiB).
    Large { level: u32, entry: u64, us_all: bool, rw_all: bool },
    /// A present 4 KiB leaf.
    Leaf { slot: Slot<'a>, entry: u64, us_all: bool, rw_all: bool },
}

/// Walk `root` down to whatever maps `va`.
///
/// `us_all` / `rw_all` are the AND of `U/S` and `R/W` over every entry the walk
/// passed through, **including the final one** — on amd64 the effective
/// permission is the AND across the whole path, so a PML4E with `U/S` clear makes
/// the 512 GiB beneath it supervisor-only however the leaf is marked.
///
/// `root` is a promise; see the crate docs.
#[must_use]
pub fn lookup<'a, M: PhysMap>(root: u64, va: usize) -> Lookup<'a> {
    let (mut us_all, mut rw_all) = (true, true);
    let mut and = |entry: u64| {
        us_all &= entry & pte::US != 0;
        rw_all &= entry & pte::RW != 0;
    };
    let walked = walk::descend::<M>(root, VirtAddr::new(va), |slot, level| {
        let entry = slot.get();
        if pte::is_present(entry) {
            and(entry);
        }
        Layout::next_table(entry, level)
    });
    match walked {
        Err(Stop { level, entry }) if pte::is_present(entry) => Lookup::Large { level, entry, us_all, rw_all },
        Err(Stop { level, .. }) => Lookup::Missing { level },
        Ok(slot) => match slot.get() {
            entry if pte::is_present(entry) => {
                and(entry);
                Lookup::Leaf { slot, entry, us_all, rw_all }
            }
            _ => Lookup::Missing { level: 1 },
        },
    }
}

/// The physical address `va` resolves to, large pages included.
///
/// Walks rather than trusting a shadow structure, so it reports what the
/// *hardware* would do — the only useful answer when checking whether a mapping
/// took effect.
#[must_use]
pub fn translate<M: PhysMap>(root: u64, va: usize) -> Option<u64> {
    match lookup::<M>(root, va) {
        Lookup::Missing { .. } => None,
        // The base clears the PAT bit (bit 12), which is not an address bit in a
        // large-page entry — the framebuffer's PDEs carry it.
        Lookup::Large { level, entry, .. } => {
            Some(pte::large_frame(entry, level) + (va as u64 & (pte::entry_span(level) as u64 - 1)))
        }
        Lookup::Leaf { entry, .. } => Some(pte::frame(entry) + (va as u64 & (pte::PAGE_SIZE as u64 - 1))),
    }
}

/// The leaf slot for `va`, without allocating.
///
/// `None` if any level is absent or a large page — this walker never creates one,
/// so a `PS` entry on the way down means the mapping is not a 4 KiB page and is
/// not ours to edit.
#[must_use]
pub fn leaf_slot<'a, M: PhysMap>(root: u64, va: usize) -> Option<Slot<'a>> {
    match lookup::<M>(root, va) {
        Lookup::Leaf { slot, .. } => Some(slot),
        _ => None,
    }
}

/// The leaf slot for `va`, present or not.
///
/// Every level above it must be present and none a large page. For a caller that installs or inspects a lazy
/// leaf (`leaf_slot` reports only a present one).
#[must_use]
pub fn leaf_table_slot<'a, M: PhysMap>(root: u64, va: usize) -> Option<Slot<'a>> {
    walk::follow::<Layout, M>(root, VirtAddr::new(va)).ok()
}

/// Copy the bytes of the page `va` is mapped to (under `root`) at `va`'s offset into `out`. The range must
/// stay inside the page. `false` if `va` is not mapped as a present 4 KiB leaf or the range crosses the page.
///
/// The translation is done here, so the claim is the crate's usual one (`root` is a live root), not "this
/// physical address is somebody's frame".
#[must_use]
pub fn read_user<M: PhysMap>(root: u64, va: usize, out: &mut [u8]) -> bool {
    let off = va & 0xFFF;
    if off + out.len() > 4096 {
        return false;
    }
    let Lookup::Leaf { entry, .. } = lookup::<M>(root, va) else {
        return false;
    };
    let base = M::table_addr(pte::frame(entry));
    // SAFETY: `base` is the kernel-virtual address of the 4 KiB frame a present leaf names, and
    // `off + len <= 4096` keeps the copy inside it; `out` is a distinct Rust slice, so they do not overlap.
    unsafe { core::ptr::copy_nonoverlapping((base + off) as *const u8, out.as_mut_ptr(), out.len()) };
    true
}

/// As [`read_user`], writing `src` into the page. Does **not** require the leaf to be writable: the kernel
/// writes image bytes into read-only pages through the physmap.
#[must_use]
pub fn write_user<M: PhysMap>(root: u64, va: usize, src: &[u8]) -> bool {
    let off = va & 0xFFF;
    if off + src.len() > 4096 {
        return false;
    }
    let Lookup::Leaf { entry, .. } = lookup::<M>(root, va) else {
        return false;
    };
    let base = M::table_addr(pte::frame(entry));
    // SAFETY: as [`read_user`]; the frame is the task's, whose mapping the caller has already prepared
    // (CoW-broken, filled).
    unsafe { core::ptr::copy_nonoverlapping(src.as_ptr(), (base + off) as *mut u8, src.len()) };
    true
}

/// Clear the leaf for `va`, returning the frame it mapped. The caller owns the
/// TLB invalidation and the frame's fate.
#[must_use = "the frame is the caller's to free, and None means nothing was mapped"]
pub fn unmap<M: PhysMap>(root: u64, va: usize) -> Option<u64> {
    let Lookup::Leaf { slot, entry, .. } = lookup::<M>(root, va) else {
        return None;
    };
    slot.set(0);
    Some(pte::frame(entry))
}

/// Install `entry` as the 4 KiB leaf for `va`, building the path to it.
///
/// `user` says whether the intermediate entries must be user-accessible (they are
/// widened on the way down if not — a parent masks every child). `alloc_table`
/// supplies a frame for each missing table; it is called **before** the frame is
/// linked, may record it wherever the caller keeps such things, and a `None`
/// fails the map. Returns `false` on that, or when the path meets a large page
/// (splitting one is not implemented — `boot.s`'s identity map is 2 MiB pages,
/// and mapping a 4 KiB page below 1 GiB lands here instead of silently
/// corrupting it).
///
/// The caller owns the TLB invalidation.
pub fn map_leaf<M: PhysMap>(
    root: u64,
    va: usize,
    entry: u64,
    user: bool,
    mut alloc_table: impl FnMut() -> Option<u64>,
) -> bool {
    let walked = walk::descend::<M>(root, VirtAddr::new(va), |slot, _| match pte::step_down(slot.get(), user) {
        Step::Large => None,
        Step::Table { frame, widened } => {
            if let Some(wide) = widened {
                slot.set(wide);
            }
            Some(frame)
        }
        Step::Absent => {
            let frame = alloc_table()?;
            // Zeroing the fresh frame is what makes it a valid empty table.
            frame_table::<M>(frame).clear();
            slot.set(pte::table_entry(frame, user));
            Some(frame)
        }
    });
    walked.map(|slot| slot.set(entry)).is_ok()
}

/// Install `root` as the active PML4.
///
/// Here rather than in `akuma-cpu` for the reason the AArch64 `msr ttbr0_el1` is
/// not there: a safe wrapper would let any safe code repoint what the MMU
/// dereferences. Here rather than at each caller because there were three
/// byte-identical copies (`crates/akuma-kernel-amd64/src/paging.rs` ×2, `akuma-mmu`).
///
/// # Safety
/// `root` must be a PML4 that maps every page the kernel is currently executing
/// from and every page it will touch before switching back — the kernel image,
/// its stacks, the heap, the PMM pool and the LAPIC window. A root missing any of
/// those faults on the instruction after `mov cr3`, with no way to report it.
#[cfg(target_arch = "x86_64")]
pub unsafe fn load_cr3(root: u64) {
    // SAFETY: the caller's obligation, stated above. Writing CR3 also flushes
    // the non-global TLB, which is what makes the switch take effect.
    unsafe {
        core::arch::asm!("mov cr3, {}", in(reg) root, options(nostack, preserves_flags));
    }
}

/// Install `root` as the active PML4, **after checking** that it maps what the next instruction needs.
///
/// The safe counterpart of [`load_cr3`], for a caller that holds `root` as a bare address (a task's
/// recorded root) and cannot state `load_cr3`'s contract itself. A root that fails the check is a bug that
/// would otherwise be a triple fault on the instruction after `mov cr3` with nothing printed, so it is
/// refused loudly instead. What is checked is exactly what that instruction and the next few touch:
///
/// * `root` is a non-zero, page-aligned address inside the 52-bit physical space;
/// * the PML4 slots covering **this function's code**, **the current stack** and **the table-access window**
///   (`M::table_addr`, the physmap the walkers reach frames through) are present in `root` and identical to
///   the live root's. Every address space shares the kernel half by aliasing (`init_root`), so for a real
///   task root this is always true; a stray, zeroed or lower-half-only frame fails it.
///
/// Not checked: that every *other* kernel mapping (heap, PMM pool, LAPIC window) is present. They live under
/// the same shared kernel-half slots in this kernel, which is what the slot comparison establishes for the
/// three it names; a kernel that scatters them across slots must name those slots too.
///
/// # Panics
/// If `root` fails the checks above.
#[cfg(target_arch = "x86_64")]
pub fn activate<M: PhysMap>(root: u64) {
    assert!(root != 0 && root.trailing_zeros() >= 12 && root >> 52 == 0, "activate: not a page-aligned physical address");
    let live = akuma_cpu::ctlreg::cr3() & pte::ADDR_MASK;
    if root != live {
        let stack_probe = 0u8;
        let here = activate::<M> as *const () as usize;
        let on_stack = core::ptr::from_ref(&stack_probe) as usize;
        let window = M::table_addr(root);
        for va in [here, on_stack, window] {
            let slot = (va >> 39) & 0x1FF;
            let want = frame_table::<M>(live).get(slot);
            assert!(
                want & 1 != 0 && frame_table::<M>(root).get(slot) == want,
                "activate: root does not share the live kernel slot {slot} - refusing to load it"
            );
        }
    }
    // SAFETY: the checks above are `load_cr3`'s obligation for the addresses executed next.
    unsafe { load_cr3(root) };
}

/// Make `root_frame` a fresh PML4 that shares the kernel's upper half.
///
/// The `shared` slots alias the live `kernel_root`'s — aliased, not copied, so one
/// kernel mapping cannot drift. Every other slot is zero, so the whole lower half
/// starts unmapped.
///
/// `root_frame` is a frame the caller just allocated; it is zeroed.
pub fn init_root<M: PhysMap>(root_frame: u64, kernel_root: u64, shared: &[usize]) {
    let new = frame_table::<M>(root_frame);
    let kernel = frame_table::<M>(kernel_root);
    new.clear();
    for &slot in shared {
        new.set(slot, kernel.get(slot));
    }
}

/// Zero one entry of the root table. For `drop_identity_map`: PML4 slot 0 is the
/// only lower-half slot `boot.s` filled.
pub fn clear_root_slot<M: PhysMap>(root: u64, i: usize) {
    frame_table::<M>(root).set(i, 0);
}

/// The walkers above, over an owner borrow ([`crate::root`]) instead of a bare root.
///
/// The tree cannot be freed or edited elsewhere while a handle or a slot from one is alive. The integer-root
/// forms stay until their callers move (`docs/archive/UNSAFE_PAGETABLE_LIFETIME_RESEARCH.md` § 4).
pub mod owned {
    use super::{Lookup, lookup};
    use crate::root::{EditRoot, EditSlot, LiveRoot, ReadSlot, TableMemory};

    /// As [`super::translate`].
    #[must_use]
    pub fn translate<O: TableMemory + ?Sized>(root: LiveRoot<'_, O>, va: usize) -> Option<u64> {
        super::translate::<O::Map>(root.pa(), va)
    }

    /// The present 4 KiB leaf for `va`, with the U/S and R/W accumulated over the whole path:
    /// `(entry, us_all, rw_all)`. `None` for a hole or a large page.
    #[must_use]
    pub fn leaf<O: TableMemory + ?Sized>(root: LiveRoot<'_, O>, va: usize) -> Option<(u64, bool, bool)> {
        match lookup::<O::Map>(root.pa(), va) {
            Lookup::Leaf { entry, us_all, rw_all, .. } => Some((entry, us_all, rw_all)),
            _ => None,
        }
    }

    /// As [`super::leaf_slot`], readable for as long as `root`'s owner borrow.
    #[must_use]
    pub fn leaf_slot<O: TableMemory + ?Sized>(root: LiveRoot<'_, O>, va: usize) -> Option<ReadSlot<'_>> {
        super::leaf_slot::<O::Map>(root.pa(), va).map(ReadSlot::new)
    }

    /// As [`super::leaf_slot`], editable for as long as the exclusive borrow of `root`.
    #[must_use]
    pub fn leaf_slot_mut<'b, O: TableMemory + ?Sized>(root: &'b mut EditRoot<'_, O>, va: usize) -> Option<EditSlot<'b>> {
        super::leaf_slot::<O::Map>(root.pa(), va).map(EditSlot::new)
    }

    /// As [`super::leaf_table_slot`] (present or not), editable for as long as the exclusive borrow of `root`.
    #[must_use]
    pub fn leaf_table_slot_mut<'b, O: TableMemory + ?Sized>(root: &'b mut EditRoot<'_, O>, va: usize) -> Option<EditSlot<'b>> {
        super::leaf_table_slot::<O::Map>(root.pa(), va).map(EditSlot::new)
    }

    /// As [`super::read_user`].
    #[must_use]
    pub fn read_user<O: TableMemory + ?Sized>(root: LiveRoot<'_, O>, va: usize, out: &mut [u8]) -> bool {
        super::read_user::<O::Map>(root.pa(), va, out)
    }

    /// As [`super::map_leaf`]; each missing table comes from the owner's [`TableMemory::alloc_table`].
    pub fn map_leaf<O: TableMemory + ?Sized>(root: &mut EditRoot<'_, O>, va: usize, entry: u64, user: bool) -> bool {
        let pa = root.pa();
        super::map_leaf::<O::Map>(pa, va, entry, user, || root.alloc_table())
    }

    /// As [`super::unmap`].
    #[must_use = "the frame is the caller's to free, and None means nothing was mapped"]
    pub fn unmap<O: TableMemory + ?Sized>(root: &mut EditRoot<'_, O>, va: usize) -> Option<u64> {
        super::unmap::<O::Map>(root.pa(), va)
    }

    #[cfg(test)]
    mod tests {
        //! A tree owned by a value: frames are heap blocks, "physical" addresses are their addresses (an identity
        //! physmap), and dropping the owner frees them and says how many.
        use std::sync::Arc;
        use std::sync::atomic::{AtomicUsize, Ordering};

        use akuma_pte_amd64::{self as pte, MemAttr, PteProt};

        use super::*;
        use crate::PhysMap;

        #[repr(C, align(4096))]
        struct Frame([u8; 4096]);

        fn frame() -> Box<Frame> {
            Box::new(Frame([0; 4096]))
        }

        struct Identity;
        impl PhysMap for Identity {
            fn table_addr(pa: u64) -> usize {
                pa as usize
            }
        }

        /// Owns its root and every table it linked; counts the frames its `Drop` releases.
        struct Space {
            root: Box<Frame>,
            tables: Vec<Box<Frame>>,
            freed: Arc<AtomicUsize>,
        }

        impl Space {
            fn new(freed: &Arc<AtomicUsize>) -> Self {
                Self { root: frame(), tables: Vec::new(), freed: freed.clone() }
            }
        }

        // SAFETY: the root and every table are heap blocks this value owns (clause 1, 4), freed only by its `Drop`
        // (clause 2); the tests map only frames that outlive the space (clause 3).
        unsafe impl TableMemory for Space {
            type Map = Identity;
            fn root(&self) -> u64 {
                core::ptr::from_ref::<Frame>(&self.root) as u64
            }
            fn alloc_table(&mut self) -> Option<u64> {
                let t = frame();
                let pa = core::ptr::from_ref::<Frame>(&t) as u64;
                self.tables.push(t);
                Some(pa)
            }
        }

        impl Drop for Space {
            fn drop(&mut self) {
                self.freed.fetch_add(1 + self.tables.len(), Ordering::SeqCst);
            }
        }

        const VA: usize = 0x7f12_3456_7000;

        fn leaf_for(data: &Frame) -> u64 {
            pte::leaf(core::ptr::from_ref(data) as u64, PteProt::USER_RW, MemAttr::WriteBack, false)
        }

        #[test]
        fn map_read_edit_and_unmap_through_the_owner() {
            let freed = Arc::new(AtomicUsize::new(0));
            let mut data = frame();
            data.0[0x10..0x14].copy_from_slice(b"akum");
            let data_pa = core::ptr::from_ref::<Frame>(&data) as u64;
            let mut space = Space::new(&freed);

            assert!(map_leaf(&mut EditRoot::of(&mut space), VA, leaf_for(&data), true));
            assert_eq!(space.tables.len(), 3, "PDPT, PD and PT, recorded by the owner");
            let live = LiveRoot::of(&space);
            assert_eq!(translate(live, VA + 0x10), Some(data_pa + 0x10));
            assert_eq!(leaf(live, VA), Some((leaf_for(&data), true, true)));
            let mut out = [0u8; 4];
            assert!(read_user(live, VA + 0x10, &mut out));
            assert_eq!(&out, b"akum");
            assert!(!read_user(live, VA + 0xFFE, &mut out), "a copy crossing the page is refused");

            let mut edit = EditRoot::of(&mut space);
            let mut slot = leaf_slot_mut(&mut edit, VA).unwrap();
            let e = slot.get();
            slot.set(e | pte::COW);
            assert!(pte::is_cow(leaf_slot(edit.live(), VA).unwrap().get()));
            assert_eq!(unmap(&mut edit, VA), Some(data_pa));
            assert!(leaf_slot_mut(&mut edit, VA).is_none());
            assert!(leaf_table_slot_mut(&mut edit, VA).is_some(), "the leaf table stays");
            drop(space);
            assert_eq!(freed.load(Ordering::SeqCst), 4);
            drop(data);
        }

        #[test]
        fn shared_view_keeps_root_and_tables_alive() {
            let freed = Arc::new(AtomicUsize::new(0));
            let data = frame();
            let mut space = Space::new(&freed);
            assert!(map_leaf(&mut EditRoot::of(&mut space), VA, leaf_for(&data), true));
            let owner = Arc::new(space);
            let view = owner.clone();
            drop(owner);
            assert_eq!(freed.load(Ordering::SeqCst), 0, "a view keeps the tree");
            assert_eq!(translate(LiveRoot::of(&*view), VA), Some(core::ptr::from_ref::<Frame>(&data) as u64));
            drop(view);
            assert_eq!(freed.load(Ordering::SeqCst), 4, "the last one frees the root and its three tables");
        }

        #[test]
        fn teardown_waits_for_last_mapping_pin() {
            let freed = Arc::new(AtomicUsize::new(0));
            let data = frame();
            let mut space = Space::new(&freed);
            assert!(map_leaf(&mut EditRoot::of(&mut space), VA, leaf_for(&data), true));
            let a = Arc::new(space);
            let b = a.clone();
            let pin = leaf_slot(LiveRoot::of(&*b), VA).unwrap();
            drop(a);
            assert_eq!(pin.get(), leaf_for(&data), "the pin still reads its entry");
            assert_eq!(freed.load(Ordering::SeqCst), 0);
            // `drop(b)` here would not compile: `pin` borrows it (the compile_fail cases in `crate::root`).
            let _ = pin;
            drop(b);
            assert_eq!(freed.load(Ordering::SeqCst), 4);
        }
    }
}

#[cfg(test)]
mod tests {
    use akuma_pte_amd64::{self as pte, MemAttr, PteProt};

    use super::*;
    use crate::{Table, index};

    /// A fake physmap: "physical" addresses are offsets into one leaked arena,
    /// so a whole PML4 -> PT tree can be built and walked on the host.
    const FRAMES: usize = 32;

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

    fn alloc() -> Option<u64> {
        let n = NEXT.fetch_add(1, core::sync::atomic::Ordering::SeqCst);
        (n < FRAMES).then(|| (n * 4096) as u64)
    }

    // One test owns the arena: the walkers are exercised in sequence on a single
    // tree, and `cargo test` runs tests on threads.
    #[test]
    fn map_translate_unmap_and_the_and_of_permissions() {
        let root = 0u64; // frame 0
        let va = 0x7f12_3456_7000usize;
        let leaf = pte::leaf(0xdead_b000, PteProt::USER_RW, MemAttr::WriteBack, false);

        assert!(matches!(lookup::<Fake>(root, va), Lookup::Missing { level: 4 }));
        assert_eq!(translate::<Fake>(root, va), None);

        assert!(map_leaf::<Fake>(root, va, leaf, true, alloc));
        assert_eq!(translate::<Fake>(root, va), Some(0xdead_b000));
        assert_eq!(translate::<Fake>(root, va + 0x123), Some(0xdead_b123));
        let Lookup::Leaf { entry, us_all, rw_all, .. } = lookup::<Fake>(root, va) else { panic!() };
        assert_eq!(entry, leaf);
        assert!(us_all && rw_all, "a user RW leaf under permissive parents is user-writable");

        // A second mapping in the same PT allocates nothing.
        let before = NEXT.load(core::sync::atomic::Ordering::SeqCst);
        assert!(map_leaf::<Fake>(root, va + 0x1000, leaf, true, alloc));
        assert_eq!(NEXT.load(core::sync::atomic::Ordering::SeqCst), before);

        // A kernel-only leaf: the path is not user-reachable.
        let kleaf = pte::leaf(0xbeef_0000, PteProt::KERNEL_RW, MemAttr::WriteBack, false);
        assert!(map_leaf::<Fake>(root, va + 0x2000, kleaf, false, alloc));
        let Lookup::Leaf { us_all, .. } = lookup::<Fake>(root, va + 0x2000) else { panic!() };
        assert!(!us_all, "the leaf's own U/S counts");

        // leaf_slot edits in place; unmap clears and returns the frame.
        let slot = leaf_slot::<Fake>(root, va).unwrap();
        slot.set(slot.get() | pte::COW);
        assert!(pte::is_cow(leaf_slot::<Fake>(root, va).unwrap().get()));
        assert_eq!(unmap::<Fake>(root, va), Some(0xdead_b000));
        assert_eq!(unmap::<Fake>(root, va), None);
        assert!(matches!(lookup::<Fake>(root, va), Lookup::Missing { level: 1 }));

        // A mapping that must be user-reachable widens a kernel-only path.
        assert!(map_leaf::<Fake>(root, va + 0x2000, leaf, true, alloc));
        let Lookup::Leaf { us_all, .. } = lookup::<Fake>(root, va + 0x2000) else { panic!() };
        assert!(us_all);

        // Allocation failure fails the map and links nothing.
        assert!(!map_leaf::<Fake>(root, 0x40_0000_0000, leaf, true, || None));
        assert!(matches!(lookup::<Fake>(root, 0x40_0000_0000), Lookup::Missing { level: 4 }));

        // Large pages: translate honours them, map refuses to split them.
        let big = 0x3_0000_0000usize;
        assert!(map_leaf::<Fake>(root, big, leaf, true, alloc)); // builds PML4->PDPT->PD->PT
        let pd = {
            let Lookup::Leaf { .. } = lookup::<Fake>(root, big) else { panic!() };
            // Re-walk by hand to the PD entry and make it a 2 MiB page.
            // SAFETY: arena frames.
            let pml4 = unsafe { Table::at(Fake::table_addr(root)) };
            let pdpt_pa = pte::frame(pml4.get(index(big, 4)));
            let pdpt = unsafe { Table::at(Fake::table_addr(pdpt_pa)) };
            let pd_pa = pte::frame(pdpt.get(index(big, 3)));
            unsafe { Table::at(Fake::table_addr(pd_pa)) }
        };
        pd.set(index(big, 2), 0x20_0000 | pte::P | pte::RW | pte::PS | pte::PAT_4K);
        assert!(matches!(lookup::<Fake>(root, big), Lookup::Large { level: 2, .. }));
        assert_eq!(translate::<Fake>(root, big + 0x1_2345), Some(0x20_0000 + 0x1_2345));
        assert!(!map_leaf::<Fake>(root, big, leaf, true, alloc), "splitting a large page is refused");
        assert_eq!(unmap::<Fake>(root, big), None);

        clear_root_slot::<Fake>(root, index(big, 4));
        assert!(matches!(lookup::<Fake>(root, big), Lookup::Missing { level: 4 }));
    }
}
