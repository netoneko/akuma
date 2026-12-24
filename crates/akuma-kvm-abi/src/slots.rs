//! The guest-memory slot table.
//!
//! `SET_USER_MEMORY_REGION` is `{slot u32, flags u32, gpa u64, size u64, uaddr u64}`. The VMM's RAM is
//! its own anonymous memory (`uaddr`, 4 KiB aligned); this hypervisor instead gives the guest a
//! slice of the reserved block and **remaps the VMM's range onto it**, so a slot records both: where the
//! VMM sees the memory and the host-physical address that backs its first byte. The nested page
//! table maps `gpa -> backing` with 2 MiB leaves where both sides allow it and 4 KiB leaves elsewhere.
//!
//! Slots are 4 KiB granular and change at runtime: QEMU deletes (`size` 0) and re-adds slots each
//! time the guest's firmware toggles the 0xC0000-0xFFFFF shadow, and maps the same VMM range in more
//! than one slot (the BIOS at 0xFFFC0000 and its top 128 KiB at 0xE0000) — `docs/archive/QEMU_KVM_ACCEL.md`.
//! Only the local-APIC page is off limits: it is the in-kernel LAPIC's (a nested fault there is how
//! its registers are reached).

use crate::{rd32, rd64};

pub const ARG_LEN: usize = 32;
pub const MAX_SLOTS: usize = 32;
/// Granularity of `gpa`, `size` and `uaddr`.
pub const PAGE: u64 = 4096;
/// The guest-physical ceiling: 1 TiB (a four-level nested table reaches 256 TiB; the reserve is what
/// really bounds a guest).
pub const GPA_LIMIT: u64 = 1 << 40;
/// The local-APIC page at its default base: no slot may cover it.
pub const LAPIC_PAGE: u64 = 0xFEE0_0000;
/// `flags` bit 1: the guest reads the slot and its stores are the VMM's (MMIO exits) — QEMU's ROMs,
/// and a chipset's "read ROM, write RAM" shadowing.
pub const READONLY: u32 = 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Region {
    pub slot: u32,
    pub flags: u32,
    pub gpa: u64,
    pub size: u64,
    pub uaddr: u64,
}

impl Region {
    #[must_use]
    pub fn parse(b: &[u8]) -> Option<Self> {
        Some(Self { slot: rd32(b, 0)?, flags: rd32(b, 4)?, gpa: rd64(b, 8)?, size: rd64(b, 16)?, uaddr: rd64(b, 24)? })
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Refused {
    /// Slot number out of range.
    Slot,
    /// A flag other than [`READONLY`] (dirty logging): not supported.
    Flags,
    /// `gpa`/`size` not 4 KiB aligned, size zero, beyond [`GPA_LIMIT`], or over the LAPIC page.
    Geometry,
    /// `uaddr` not page aligned, or the user range wraps / leaves the user half.
    UserRange,
    /// Overlaps a live slot in guest-physical space.
    Overlap,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Slot {
    pub region: Region,
    // `region.flags & READONLY`: the guest may not store to it.
    /// Offset in the reserved slice that backs the region's first byte.
    pub slice_off: u64,
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Table {
    slots: [Option<Slot>; MAX_SLOTS],
}

/// The top of the user half of the address space (canonical lower half).
pub const USER_TOP: u64 = 1 << 47;

impl Table {
    #[must_use]
    pub const fn new() -> Self {
        Self { slots: [None; MAX_SLOTS] }
    }

    /// Validate `r` against the geometry rules and the live slots; nothing is recorded. A region
    /// with `size` 0 is a deletion and is checked only for its slot number.
    pub fn check(&self, r: &Region) -> Result<(), Refused> {
        if r.slot as usize >= MAX_SLOTS {
            return Err(Refused::Slot);
        }
        if r.size == 0 {
            return Ok(());
        }
        if r.flags & !READONLY != 0 {
            return Err(Refused::Flags);
        }
        let end = r.gpa.checked_add(r.size).ok_or(Refused::Geometry)?;
        if !r.gpa.is_multiple_of(PAGE) || !r.size.is_multiple_of(PAGE) || end > GPA_LIMIT {
            return Err(Refused::Geometry);
        }
        if r.gpa < LAPIC_PAGE + PAGE && end > LAPIC_PAGE {
            return Err(Refused::Geometry);
        }
        let uend = r.uaddr.checked_add(r.size).ok_or(Refused::UserRange)?;
        if !r.uaddr.is_multiple_of(PAGE) || uend > USER_TOP {
            return Err(Refused::UserRange);
        }
        for (i, s) in self.slots.iter().enumerate() {
            if let Some(s) = s
                && i != r.slot as usize
                && r.gpa < s.region.gpa + s.region.size
                && s.region.gpa < end
            {
                return Err(Refused::Overlap);
            }
        }
        Ok(())
    }

    /// Record a validated region whose first byte is backed at host-physical `slice_off`; a
    /// region of `size` 0 deletes the slot (deleting an empty slot is not an error).
    pub fn set(&mut self, r: Region, slice_off: u64) -> Result<(), Refused> {
        self.check(&r)?;
        self.slots[r.slot as usize] = (r.size != 0).then_some(Slot { region: r, slice_off });
        Ok(())
    }

    #[must_use]
    pub fn get(&self, slot: u32) -> Option<&Slot> {
        self.slots.get(slot as usize)?.as_ref()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Slot> {
        self.slots.iter().flatten()
    }

    /// Re-point every slot backed inside `[from, from + len)` at the same offset from `to` (a
    /// backing was moved: the VMM's range was remapped onto a larger one enclosing it).
    pub fn rebase(&mut self, from: u64, len: u64, to: u64) {
        for s in self.slots.iter_mut().flatten() {
            if s.slice_off >= from && s.slice_off - from < len {
                s.slice_off = s.slice_off - from + to;
            }
        }
    }

    /// Where guest-physical `gpa` lives: the offset in the slice.
    #[must_use]
    pub fn slice_offset(&self, gpa: u64) -> Option<u64> {
        self.iter()
            .find(|s| gpa >= s.region.gpa && gpa - s.region.gpa < s.region.size)
            .map(|s| s.slice_off + (gpa - s.region.gpa))
    }

    /// The VMM's virtual address of guest-physical `gpa` (for reading what the guest sees through the VMM's
    /// own mapping).
    #[must_use]
    pub fn user_addr(&self, gpa: u64) -> Option<u64> {
        self.iter()
            .find(|s| gpa >= s.region.gpa && gpa - s.region.gpa < s.region.size)
            .map(|s| s.region.uaddr + (gpa - s.region.gpa))
    }
}
