// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! A user address space in the layout kwemu walks: RISC-V Sv48, whatever the guest ISA (`include/kw_emu.h`).
//!
//! 4 KiB pages, 4 levels of 512 eight-byte entries, user VAs below 2^48 (no sign extension: kwemu faults any
//! address with bits 63..48 set). A PTE is `V R W X U G A D`, two software bits (8: [`RESERVED`]), then the PPN in
//! bits 10..53. A valid entry with `R=W=X=0` points to the next level; leaves exist only at level 0. kwemu never
//! writes a PTE: an access with `A=0`, or a store with `D=0`, raises a fault and the kernel sets the bits
//! ([`AddressSpace::fault`]).
//!
//! Mappings are demand-paged: [`AddressSpace::reserve`] writes a non-valid PTE carrying [`RESERVED`] and the
//! protection, and the first touch ([`AddressSpace::fault`] or a kernel copy) gives it a frame. This is the
//! equivalent of Akuma's `MmapRegion` bookkeeping for the PoC; the real `akuma-mmap`/`akuma-mmu` pair replaces
//! it when the address-space backend is made pluggable (`docs/reference/subsystems/wasm.md`).
//!
//! A [`VirtAddr`] here is an address in the *guest's* space. On wasm64 `usize` is 64 bits, which is the only
//! reason the shared type can hold an aarch64 user address at all; nothing here turns one into a pointer.

// The user-memory writers take `&mut self` to state that they change guest memory, though the frames are reached
// through the physical-memory accessors rather than through a field of `self`.
#![allow(clippy::needless_pass_by_ref_mut)]

use crate::kw::{Access, Cpu};
use crate::mem::{self, PAGE};
use akuma_user_walk::{Walk, copy_from, copy_to};
use akuma_primitives::addr::{PhysAddr, VirtAddr};

const V: u64 = 1 << 0;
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

const VA_LIMIT: u64 = 1 << 48;
const PPN_MASK: u64 = (1 << 44) - 1;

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

fn pte_pa(pte: u64) -> PhysAddr {
    PhysAddr::new(((pte >> 10) & PPN_MASK) << 12)
}

fn pte_for(frame: PhysAddr, bits: u64) -> u64 {
    ((frame.get() >> 12) << 10) | bits
}

pub struct AddressSpace {
    root: PhysAddr,
}

impl AddressSpace {
    /// The space of a task that has none (a free slot, a zombie).
    pub const EMPTY: Self = Self { root: PhysAddr::new(0) };

    /// A new empty space. Not current: [`AddressSpace::activate`] makes it so.
    #[must_use]
    pub fn new() -> Option<Self> {
        Some(Self { root: mem::alloc_frame()? })
    }

    /// Makes this the space `cpu` walks (drops its TLB and exclusive monitor).
    pub fn activate(&self, cpu: &mut Cpu) {
        cpu.set_pgd(self.root);
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.root.get() == 0
    }

    /// An eager copy: every present page gets its own frame with the same bytes and protection (accessed and
    /// dirty bits clear), every reservation is carried over. The `fork` of a PoC with no copy-on-write
    /// (`akuma-cow` decides, but needs frame refcounts this backend does not have).
    #[must_use]
    pub fn fork(&self) -> Option<Self> {
        let child = Self::new()?;
        if Self::copy_table(self.root, child.root, 3) {
            Some(child)
        } else {
            let mut child = child;
            child.destroy();
            None
        }
    }

    fn copy_table(src: PhysAddr, dst: PhysAddr, level: u32) -> bool {
        for i in 0..512u64 {
            let Some(e) = mem::read64(src + i * 8) else { return false };
            if e == 0 {
                continue;
            }
            let copy = if level > 0 {
                // A table pointer: the new table is linked in before it is filled, so a failure below still
                // finds it when the half-made space is destroyed.
                let Some(next) = mem::alloc_frame() else { return false };
                if !mem::write64(dst + i * 8, pte_for(next, V)) || !Self::copy_table(pte_pa(e), next, level - 1) {
                    return false;
                }
                continue;
            } else if e & V != 0 {
                let Some(frame) = mem::alloc_frame() else { return false };
                let mut page = [0u8; PAGE as usize];
                if !mem::read_bytes(pte_pa(e), &mut page) || !mem::write_bytes(frame, &page) {
                    return false;
                }
                // Accessed and dirty start clear: the child's first touches take the fault path, like a new page.
                pte_for(frame, e & (PROT_BITS | U | V))
            } else {
                e // a reservation: no frame yet
            };
            if !mem::write64(dst + i * 8, copy) {
                return false;
            }
        }
        true
    }

    /// Frees every frame and table of this space. The space must not be the one `cpu` is running.
    pub fn destroy(&mut self) {
        if !self.is_empty() {
            Self::free_table(self.root, 3);
            mem::free_frame(self.root);
        }
        *self = Self::EMPTY;
    }

    fn free_table(table: PhysAddr, level: u32) {
        for i in 0..512u64 {
            let Some(e) = mem::read64(table + i * 8) else { return };
            if e & V == 0 {
                continue;
            }
            if level > 0 {
                Self::free_table(pte_pa(e), level - 1);
            }
            mem::free_frame(pte_pa(e));
        }
    }

    /// The address of the PTE for `va`, creating the intermediate tables when `create`.
    fn slot(&self, va: VirtAddr, create: bool) -> Option<PhysAddr> {
        let va = va.get() as u64;
        if va >= VA_LIMIT {
            return None;
        }
        let mut table = self.root;
        for level in (1..=3).rev() {
            let at = table + ((va >> (12 + 9 * level)) & 511) * 8;
            let mut e = mem::read64(at)?;
            if e & V == 0 {
                if !create {
                    return None;
                }
                e = pte_for(mem::alloc_frame()?, V);
                if !mem::write64(at, e) {
                    return None;
                }
            }
            table = pte_pa(e);
        }
        Some(table + ((va >> 12) & 511) * 8)
    }

    /// Reserves `start..end` (page-aligned) with `prot`. An already-present page keeps its frame and takes the
    /// new protection; with `merge` it keeps its old protection too (two ELF segments that share a page).
    pub fn reserve(&mut self, cpu: &mut Cpu, start: VirtAddr, end: VirtAddr, prot: u64, merge: bool) -> bool {
        let mut va = start;
        while va < end {
            let Some(at) = self.slot(va, true) else { return false };
            let Some(pte) = mem::read64(at) else { return false };
            let keep = if merge { PROT_BITS } else { 0 };
            let new = if pte & (V | RESERVED) != 0 { (pte & !PROT_BITS) | (pte & keep) | prot_pte(prot) } else { RESERVED | prot_pte(prot) };
            if !mem::write64(at, new) {
                return false;
            }
            va = va + PAGE as usize;
        }
        cpu.flush_range(start, end);
        true
    }

    /// Unmaps `start..end`, returning its frames to the allocator.
    pub fn unmap(&mut self, cpu: &mut Cpu, start: VirtAddr, end: VirtAddr) {
        let mut va = start;
        while va < end {
            if let Some(at) = self.slot(va, false) {
                if let Some(pte) = mem::read64(at)
                    && pte & V != 0
                {
                    mem::free_frame(pte_pa(pte));
                }
                let _ = mem::write64(at, 0);
            }
            va = va + PAGE as usize;
        }
        cpu.flush_range(start, end);
    }

    /// Changes the protection of the present or reserved pages in `start..end`.
    pub fn protect(&mut self, cpu: &mut Cpu, start: VirtAddr, end: VirtAddr, prot: u64) {
        let mut va = start;
        while va < end {
            if let Some(at) = self.slot(va, false)
                && let Some(pte) = mem::read64(at)
                && pte & (V | RESERVED) != 0
            {
                let _ = mem::write64(at, (pte & !PROT_BITS) | prot_pte(prot));
            }
            va = va + PAGE as usize;
        }
        cpu.flush_range(start, end);
    }

    /// Gives the reserved page at `at` a frame. New PTEs have `A=0`, `D=0`, so the first access faults again and
    /// takes the accessed/dirty path.
    fn populate(at: PhysAddr, pte: u64) -> bool {
        let Some(frame) = mem::alloc_frame() else { return false };
        mem::write64(at, pte_for(frame, (pte & PROT_BITS) | V | U))
    }

    /// Resolves a page fault the emulator reported. True: retry the instruction. False: the access is illegal
    /// (SIGSEGV).
    pub fn fault(&mut self, cpu: &mut Cpu, va: VirtAddr, access: Access) -> bool {
        let Some(at) = self.slot(va, false) else { return false };
        let Some(pte) = mem::read64(at) else { return false };
        if pte & V == 0 {
            return pte & RESERVED != 0 && Self::populate(at, pte);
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
            let _ = mem::write64(at, new);
            let pg = va.align_down();
            cpu.flush_range(pg, pg + PAGE as usize);
        }
        // `new == pte` is a spurious fault; the caller bounds how many it tolerates in a row.
        true
    }

    /// Kernel access to the user byte at `va`: the physical address and how many bytes remain in its page.
    /// Populates a reserved page. `write` makes a missing `W` an error, as `copy_to_user` does on Linux;
    /// `force` ignores protection (the loader writes text it will then make read-only).
    fn user_page(&self, va: VirtAddr, write: bool, force: bool) -> Option<(PhysAddr, usize)> {
        let at = self.slot(va, false)?;
        let mut pte = mem::read64(at)?;
        if pte & V == 0 {
            if pte & RESERVED == 0 || !Self::populate(at, pte) {
                return None;
            }
            pte = mem::read64(at)?;
        }
        if !force && (pte & U == 0 || pte & if write { W } else { R } == 0) {
            return None;
        }
        let off = va.page_offset();
        Some((pte_pa(pte) + off as u64, PAGE as usize - off))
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
            if mem::with_bytes(pa, n, &mut f).is_none() {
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
        let mut done = 0;
        while done < out.len() {
            let (pa, room) = self.user_page(va + done, false, false)?;
            let n = room.min(out.len() - done);
            if !mem::read_bytes(pa, &mut out[done..done + n]) {
                return None;
            }
            if let Some(nul) = out[done..done + n].iter().position(|c| *c == 0) {
                return Some(done + nul);
            }
            done += n;
        }
        None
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

/// One address space as `akuma_user_walk` sees it: a page at a time, `force` ignoring protection (the loader).
struct UserPages<'a> {
    space: &'a AddressSpace,
    force: bool,
}

impl Walk for UserPages<'_> {
    fn read_page(&self, va: u64, out: &mut [u8]) -> bool {
        self.space.user_page(VirtAddr::new(va as usize), false, self.force).is_some_and(|(pa, _)| mem::read_bytes(pa, out))
    }

    fn write_page(&self, va: u64, src: &[u8]) -> bool {
        self.space.user_page(VirtAddr::new(va as usize), true, self.force).is_some_and(|(pa, _)| mem::write_bytes(pa, src))
    }
}
