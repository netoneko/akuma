//! The wasm64 half: a user address space in the layout unkernel's kwemu walks, RISC-V Sv48 whatever the guest ISA.
//!
//! The structure bits and the walk are `akuma_pagetable::{sv48, walk}`'s, the frames `akuma-pmm`'s and the bytes go
//! through this crate's checked physical copies, as on the other two targets. What is this half's own is the leaf
//! encoding and the demand paging kwemu needs:
//!
//! - kwemu never writes a PTE. An access with `A = 0`, or a store with `D = 0`, faults, and [`UserAddressSpace::fault`]
//!   sets the bit.
//! - [`UserAddressSpace::reserve`] writes a non-valid leaf carrying [`RESERVED`] and the protection; the first touch
//!   (a fault or a kernel copy) gives it a frame. The reservation is the region record, so there is no `MmapRegion`.
//! - There is no frame ledger: the map and fault paths allocate nothing from the heap, `fork` copies eagerly, and
//!   teardown walks the tree.
//!
//! The emulator is reached through [`Mmu`], which the kernel implements over its CPU.

use akuma_pagetable::walk;
use akuma_pagetable::{Slot, sv48};
use akuma_primitives::addr::VirtAddr;
use akuma_user_space::MappingPins;
use akuma_user_walk::{Walk, copy_from, copy_to};

use crate::{KernelPhysMap as Ram, PAGE_SIZE};

const V: u64 = sv48::V;
const R: u64 = 1 << 1;
const W: u64 = 1 << 2;
const X: u64 = 1 << 3;
const U: u64 = 1 << 4;
const A: u64 = 1 << 6;
const D: u64 = 1 << 7;
/// Software bit: reserved by `mmap`/`brk`/the stack, no frame yet.
const RESERVED: u64 = 1 << 8;
const PROT_BITS: u64 = R | W | X;

/// `PROT_READ`, `PROT_WRITE`, `PROT_EXEC`.
pub const PROT_R: u64 = 1;
pub const PROT_W: u64 = 2;
pub const PROT_X: u64 = 4;

/// kwemu faults any address with bits 63..48 set: there is no sign extension.
const VA_LIMIT: usize = 1 << 48;

/// The emulated MMU an address space is walked by.
pub trait Mmu {
    /// Walk the tables rooted at the frame `root` from now on (drops the TLB).
    fn set_root(&mut self, root: u64);
    /// Drop cached translations for `[start, end)`.
    fn flush(&mut self, start: VirtAddr, end: VirtAddr);
}

/// What a faulting access wanted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Access {
    Read,
    Write,
    Exec,
}

fn prot_pte(prot: u64) -> u64 {
    let mut p = 0;
    if prot & PROT_R != 0 {
        p |= R;
    }
    if prot & PROT_W != 0 {
        p |= W | R; // W without R is reserved in Sv48
    }
    if prot & PROT_X != 0 {
        p |= X;
    }
    p
}

fn alloc_frame() -> Option<u64> {
    akuma_pmm::alloc_page_zeroed().map(|pa| pa as u64)
}

/// Returns a table frame, or the frame of a leaf that maps one, to the allocator.
fn free_table(table: u64) {
    akuma_pmm::free_page(table as usize, 0);
}

fn free_leaf(pte: u64) {
    if pte & V != 0 {
        free_table(sv48::frame(pte));
    }
}

/// `prot` on the leaf `slot` holds: an already-present page keeps its frame; `keep` are the old bits that survive.
fn reprotect(slot: Slot<'_>, prot: u64, keep: u64) {
    let pte = slot.get();
    let new = if pte & (V | RESERVED) != 0 { (pte & !PROT_BITS) | (pte & keep) | prot_pte(prot) } else { RESERVED | prot_pte(prot) };
    slot.set(new);
}

pub struct UserAddressSpace {
    root: u64,
    /// Empty: no file mapping here pins an inode. Present so the methods shared with the other targets compile.
    pub(crate) mapping_pins: MappingPins,
}

impl UserAddressSpace {
    /// The space of a task that has none (a free slot, a zombie).
    pub const EMPTY: Self = Self { root: 0, mapping_pins: MappingPins::new() };

    /// A new empty space. Not current: [`Self::activate`] makes it so.
    #[must_use]
    pub fn new() -> Option<Self> {
        Some(Self { root: alloc_frame()?, mapping_pins: MappingPins::new() })
    }

    /// Makes this the space `mmu` walks.
    pub fn activate(&self, mmu: &mut (impl Mmu + ?Sized)) {
        mmu.set_root(self.root);
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.root == 0
    }

    /// The leaf slot for `va`, building the tables to it when `create`.
    fn slot(&self, va: VirtAddr, create: bool) -> Option<Slot<'static>> {
        if va.get() >= VA_LIMIT {
            return None;
        }
        let link = |frame| sv48::entry(frame, V);
        if create { walk::create::<sv48::Layout, Ram>(self.root, va, alloc_frame, link) } else { walk::follow::<sv48::Layout, Ram>(self.root, va).ok() }
    }

    /// An eager copy: every present page gets its own frame with the same bytes and protection (accessed and dirty
    /// bits clear, so the child's first touches take the fault path), every reservation is carried over.
    #[must_use]
    pub fn fork(&self) -> Option<Self> {
        let child = Self::new()?;
        let mut ok = true;
        walk::for_each_leaf::<sv48::Layout, Ram>(self.root, 0, VA_LIMIT, |va, _, pte| {
            if !ok {
                return;
            }
            let copy = if pte & V == 0 {
                Some(pte)
            } else {
                alloc_frame().and_then(|frame| {
                    let copied = crate::copy_phys_page(frame as usize, sv48::frame(pte) as usize);
                    let copy = sv48::entry(frame, pte & (PROT_BITS | U | V));
                    // Linked or not, the frame is the child's to free: an unlinked one goes back here.
                    if copied { Some(copy) } else { free_table(frame); None }
                })
            };
            ok = match (copy, child.slot(VirtAddr::new(va), true)) {
                (Some(copy), Some(slot)) => {
                    slot.set(copy);
                    true
                }
                (Some(copy), None) => {
                    free_leaf(copy);
                    false
                }
                (None, _) => false,
            };
        });
        ok.then_some(child)
    }

    /// Reserves `start..end` (page-aligned) with `prot`. An already-present page keeps its frame and takes the
    /// new protection; with `merge` it keeps its old protection too (two ELF segments that share a page).
    pub fn reserve(&mut self, mmu: &mut (impl Mmu + ?Sized), start: VirtAddr, end: VirtAddr, prot: u64, merge: bool) -> bool {
        let keep = if merge { PROT_BITS } else { 0 };
        let mut va = start;
        while va < end {
            let Some(slot) = self.slot(va, true) else { return false };
            reprotect(slot, prot, keep);
            va = va + PAGE_SIZE;
        }
        mmu.flush(start, end);
        true
    }

    /// Unmaps `start..end`, returning its frames to the allocator.
    pub fn unmap(&mut self, mmu: &mut (impl Mmu + ?Sized), start: VirtAddr, end: VirtAddr) {
        walk::for_each_leaf::<sv48::Layout, Ram>(self.root, start.get(), end.get(), |_, slot, pte| {
            free_leaf(pte);
            slot.set(0);
        });
        mmu.flush(start, end);
    }

    /// Changes the protection of the present or reserved pages in `start..end`.
    pub fn protect(&mut self, mmu: &mut (impl Mmu + ?Sized), start: VirtAddr, end: VirtAddr, prot: u64) {
        walk::for_each_leaf::<sv48::Layout, Ram>(self.root, start.get(), end.get(), |_, slot, pte| {
            if pte & (V | RESERVED) != 0 {
                reprotect(slot, prot, 0);
            }
        });
        mmu.flush(start, end);
    }

    /// Gives the reserved leaf `slot` a frame. New PTEs have `A = 0`, `D = 0`, so the first access faults again and
    /// takes the accessed/dirty path.
    fn populate(slot: Slot<'_>, pte: u64) -> Option<u64> {
        let pte = sv48::entry(alloc_frame()?, (pte & PROT_BITS) | V | U);
        slot.set(pte);
        Some(pte)
    }

    /// Resolves a page fault the emulator reported. True: retry the instruction. False: the access is illegal
    /// (SIGSEGV).
    pub fn fault(&mut self, mmu: &mut (impl Mmu + ?Sized), va: VirtAddr, access: Access) -> bool {
        let Some(slot) = self.slot(va, false) else { return false };
        let pte = slot.get();
        if pte & V == 0 {
            return pte & RESERVED != 0 && Self::populate(slot, pte).is_some();
        }
        let need = match access {
            Access::Read => R,
            Access::Write => W,
            Access::Exec => X,
        };
        if pte & need == 0 || pte & U == 0 {
            return false;
        }
        let new = pte | A | if access == Access::Write { D } else { 0 };
        if new != pte {
            slot.set(new);
            let page = va.align_down();
            mmu.flush(page, page + PAGE_SIZE);
        }
        // `new == pte` is a spurious fault; the caller bounds how many it tolerates in a row.
        true
    }

    /// Kernel access to the user byte at `va`: its physical address and how many bytes remain in its page.
    /// Populates a reserved page. `write` makes a missing `W` an error, as `copy_to_user` does on Linux;
    /// `force` ignores protection (the loader writes text it will then make read-only).
    fn user_page(&self, va: VirtAddr, write: bool, force: bool) -> Option<(usize, usize)> {
        let slot = self.slot(va, false)?;
        let mut pte = slot.get();
        if pte & V == 0 {
            if pte & RESERVED == 0 {
                return None;
            }
            pte = Self::populate(slot, pte)?;
        }
        if !force && (pte & U == 0 || pte & if write { W } else { R } == 0) {
            return None;
        }
        let off = va.page_offset();
        Some((sv48::frame(pte) as usize + off, PAGE_SIZE - off))
    }

    /// `copy_to_user`.
    #[allow(clippy::needless_pass_by_ref_mut)] // `&mut`: it writes the process's memory, whatever the walk needs
    pub fn copy_out(&mut self, va: VirtAddr, bytes: &[u8]) -> bool {
        copy_to(&UserPages { space: self, force: false }, va.get() as u64, bytes)
    }

    /// Loader write: ignores the page's protection.
    #[allow(clippy::needless_pass_by_ref_mut)] // as `copy_out`
    pub fn poke(&mut self, va: VirtAddr, bytes: &[u8]) -> bool {
        copy_to(&UserPages { space: self, force: true }, va.get() as u64, bytes)
    }

    /// `copy_from_user`.
    pub fn copy_in(&self, va: VirtAddr, out: &mut [u8]) -> bool {
        copy_from(&UserPages { space: self, force: false }, out, va.get() as u64)
    }

    /// Hands the user bytes `va..va+len` to `f` one page-sized piece at a time, with no copy: the console write
    /// path. False if any piece is unreadable (nothing after it is passed to `f`).
    pub fn read_chunks(&self, va: VirtAddr, len: u64, mut f: impl FnMut(&[u8])) -> bool {
        let mut done = 0u64;
        while done < len {
            let Some((pa, room)) = self.user_page(va + done as usize, false, false) else { return false };
            let n = (room as u64).min(len - done) as usize;
            let page = pa & !(PAGE_SIZE - 1);
            if akuma_mmu_raw::with_phys_window(page, pa - page, n, |bytes| f(bytes)).is_none() {
                return false;
            }
            done += n as u64;
        }
        true
    }

    /// Copies the NUL-terminated user string at `va` into `out` (without the NUL); its length, or `None` if it
    /// faults or does not end within `out`.
    #[must_use]
    pub fn copy_in_cstr(&self, va: VirtAddr, out: &mut [u8]) -> Option<usize> {
        akuma_user_walk::read_cstr_into(&UserPages { space: self, force: false }, va, out).ok()
    }

    pub fn put_u64(&mut self, va: VirtAddr, v: u64) -> bool {
        self.copy_out(va, &v.to_le_bytes())
    }

    #[must_use]
    pub fn get_u64(&self, va: VirtAddr) -> Option<u64> {
        self.read_val(va)
    }

    #[must_use]
    pub fn read_val<T: akuma_pod::Pod + Default>(&self, va: VirtAddr) -> Option<T> {
        let mut value = T::default();
        self.copy_in(va, akuma_pod::bytes_of_mut(&mut value)).then_some(value)
    }
}

/// Frees every frame and table. The space must not be the one the MMU is walking.
impl Drop for UserAddressSpace {
    fn drop(&mut self) {
        if self.is_empty() {
            return;
        }
        walk::free_tree::<sv48::Layout, Ram>(self.root, &mut free_leaf, &mut free_table);
        free_table(self.root);
    }
}

/// One address space as `akuma_user_walk` sees it: a page at a time, `force` ignoring protection (the loader).
struct UserPages<'a> {
    space: &'a UserAddressSpace,
    force: bool,
}

impl Walk for UserPages<'_> {
    fn read_page(&self, va: u64, out: &mut [u8]) -> bool {
        self.space.user_page(VirtAddr::new(va as usize), false, self.force).is_some_and(|(pa, _)| crate::copy_from_phys(pa, out))
    }

    fn write_page(&self, va: u64, src: &[u8]) -> bool {
        self.space.user_page(VirtAddr::new(va as usize), true, self.force).is_some_and(|(pa, _)| crate::copy_to_phys(pa, src))
    }
}
