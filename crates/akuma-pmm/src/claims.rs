//! **Claims**: contiguous RAM this allocator handed out whole, for the rest of the boot, to one
//! owner that maps it into processes itself: `gpumem=` (the GPU's working memory) and
//! `kvmmem=` (guest RAM).
//!
//! Such a page looks like ordinary RAM in a page table (write-back, inside the managed range),
//! but no process owns it: the owner does, and it is never given back. Before this registry
//! the only way to tell was the leaf's cache type, which says "RAM" for these, so `fork` made
//! them copy-on-write and a child's exit handed a page of the block to the allocator while the
//! GPU, or a guest, still used it. Now the allocator itself records each block when it hands it
//! out, and:
//!
//! * [`crate::free_page_at`], [`crate::free_pages_contiguous`] and [`crate::cow_ref_inc`] ask
//!   [`claimed_by`] first, and **refuse** a claimed page: counted ([`refusals`]) and logged
//!   (`[PMM-CLAIM] REFUSED ...`, the first 64), so a path that tries is found, not survived;
//! * `fork` classifies a claimed page like device memory: the child maps the same frame, with
//!   no share count and no copy-on-write.
//!
//! Claims are added at boot and never removed: there is no release, so a lookup needs no lock.
//! Entries are published entry-first, count-last ([`Claims::add`]); a reader loads the count
//! (`Acquire`) and scans that many. The table is fixed ([`MAX_CLAIMS`]) because the lookup sits
//! on the page-free path.

use akuma_primitives::addr::PhysAddr;
use core::sync::atomic::{AtomicU8, AtomicUsize, Ordering};
use spinning_top::Spinlock;

/// Who holds a claim.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Owner {
    /// `gpumem=`: the GPU's system-memory block (`/dev/gpu0`'s `SYSMEM`).
    Gpumem = 1,
    /// `kvmmem=`: the hypervisor's guest-RAM reserve.
    Kvmmem = 2,
}

impl Owner {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Gpumem => "gpumem",
            Self::Kvmmem => "kvmmem",
        }
    }

    const fn from_u8(v: u8) -> Option<Self> {
        match v {
            1 => Some(Self::Gpumem),
            2 => Some(Self::Kvmmem),
            _ => None,
        }
    }
}

/// More than any boot needs (there are two owners, each claiming once).
pub const MAX_CLAIMS: usize = 8;

/// Why [`Claims::add`] refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AddError {
    /// Empty, unaligned, or wrapping.
    Bad,
    /// Overlaps an existing claim by `Owner`.
    Overlaps(Owner),
    /// [`MAX_CLAIMS`] already.
    Full,
}

/// The table. One instance is the kernel's ([`claimed_by`] and friends); tests make their own.
pub struct Claims {
    base: [AtomicUsize; MAX_CLAIMS],
    end: [AtomicUsize; MAX_CLAIMS],
    owner: [AtomicU8; MAX_CLAIMS],
    count: AtomicUsize,
    writer: Spinlock<()>,
}

impl Claims {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            base: [const { AtomicUsize::new(0) }; MAX_CLAIMS],
            end: [const { AtomicUsize::new(0) }; MAX_CLAIMS],
            owner: [const { AtomicU8::new(0) }; MAX_CLAIMS],
            count: AtomicUsize::new(0),
            writer: Spinlock::new(()),
        }
    }

    /// Record `[base, base + len)` as `owner`'s. Page-aligned, non-empty, overlapping nothing.
    pub fn add(&self, base: PhysAddr, len: usize, owner: Owner) -> Result<(), AddError> {
        let Some(end) = base.as_usize().checked_add(len) else { return Err(AddError::Bad) };
        if len == 0 || !base.is_page_aligned() || len % crate::PAGE_SIZE != 0 {
            return Err(AddError::Bad);
        }
        let _w = self.writer.lock();
        let n = self.count.load(Ordering::Acquire);
        if let Some(o) = self.overlapping(base, len) {
            return Err(AddError::Overlaps(o));
        }
        if n == MAX_CLAIMS {
            return Err(AddError::Full);
        }
        self.base[n].store(base.as_usize(), Ordering::Relaxed);
        self.end[n].store(end, Ordering::Relaxed);
        self.owner[n].store(owner as u8, Ordering::Relaxed);
        self.count.store(n + 1, Ordering::Release);
        Ok(())
    }

    /// The owner of the claim holding `pa`, if any.
    #[must_use]
    pub fn claimed_by(&self, pa: PhysAddr) -> Option<Owner> {
        self.overlapping(pa, 1)
    }

    /// The owner of a claim overlapping `[pa, pa + len)`, if any (`len` 0 is treated as 1).
    #[must_use]
    pub fn overlapping(&self, pa: PhysAddr, len: usize) -> Option<Owner> {
        let n = self.count.load(Ordering::Acquire);
        let pa = pa.as_usize();
        let end = pa.saturating_add(len.max(1));
        (0..n).find_map(|i| {
            let (b, e) = (self.base[i].load(Ordering::Relaxed), self.end[i].load(Ordering::Relaxed));
            (pa < e && b < end).then(|| Owner::from_u8(self.owner[i].load(Ordering::Relaxed))).flatten()
        })
    }

    /// Each claim, in the order added: `(base, len, owner)`.
    pub fn for_each(&self, mut f: impl FnMut(PhysAddr, usize, Owner)) {
        for i in 0..self.count.load(Ordering::Acquire) {
            let (b, e) = (self.base[i].load(Ordering::Relaxed), self.end[i].load(Ordering::Relaxed));
            if let Some(o) = Owner::from_u8(self.owner[i].load(Ordering::Relaxed)) {
                f(PhysAddr::from_usize(b), e - b, o);
            }
        }
    }
}

impl Default for Claims {
    fn default() -> Self {
        Self::new()
    }
}

static CLAIMS: Claims = Claims::new();
static REFUSALS: AtomicUsize = AtomicUsize::new(0);

/// Take `pages` contiguous, zeroed pages and claim them for `owner` in one step, so the block
/// is never unclaimed while someone holds it. `None` if there is no such block or the claim
/// was refused (then nothing is held).
#[must_use]
pub fn claim_contiguous_zeroed(pages: usize, owner: Owner) -> Option<PhysAddr> {
    let pa = PhysAddr::from_usize(crate::alloc_pages_contiguous_zeroed(pages)?);
    match CLAIMS.add(pa, pages * crate::PAGE_SIZE, owner) {
        Ok(()) => Some(pa),
        Err(e) => {
            akuma_primitives::safe_print!(128, "[PMM-CLAIM] {} claim of {} pages at {:#x} refused: {:?}\n", owner.name(), pages, pa, e);
            crate::free_pages_contiguous_unclaimed(pa, pages);
            None
        }
    }
}

/// The owner of the claim holding `pa`, if any.
#[must_use]
pub fn claimed_by(pa: PhysAddr) -> Option<Owner> {
    CLAIMS.claimed_by(pa)
}

/// The owner of a claim overlapping `[pa, pa + len)`, if any.
#[must_use]
pub fn overlapping(pa: PhysAddr, len: usize) -> Option<Owner> {
    CLAIMS.overlapping(pa, len)
}

/// Each claim: `(base, len, owner)`.
pub fn for_each(f: impl FnMut(PhysAddr, usize, Owner)) {
    CLAIMS.for_each(f);
}

/// How many times something tried to free, or share-count, a claimed page. Should stay 0;
/// each one is logged.
#[must_use]
pub fn refusals() -> usize {
    REFUSALS.load(Ordering::Relaxed)
}

/// Count and log a refused operation on a claimed page. `what` names the operation.
pub(crate) fn refuse(what: &str, pa: PhysAddr, owner: Owner) {
    let n = REFUSALS.fetch_add(1, Ordering::Relaxed);
    if n < 64 {
        akuma_primitives::safe_print!(160, "[PMM-CLAIM] REFUSED {} of pa={:#x}: claimed by {} (refusal #{})\n", what, pa, owner.name(), n + 1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const P: usize = crate::PAGE_SIZE;

    #[test]
    fn a_claim_covers_exactly_its_pages() {
        let c = Claims::new();
        c.add(PhysAddr::from_usize(0x1_4000_0000), 512 * P, Owner::Gpumem).unwrap();
        assert_eq!(c.claimed_by(PhysAddr::from_usize(0x1_4000_0000)), Some(Owner::Gpumem));
        assert_eq!(c.claimed_by(PhysAddr::from_usize(0x1_4000_0000 + 511 * P + 0xfff)), Some(Owner::Gpumem));
        assert_eq!(c.claimed_by(PhysAddr::from_usize(0x1_4000_0000 + 512 * P)), None, "one past the end");
        assert_eq!(c.claimed_by(PhysAddr::from_usize(0x1_4000_0000 - 1)), None, "one before");
        assert_eq!(c.overlapping(PhysAddr::from_usize(0x1_4000_0000 - P), 2 * P), Some(Owner::Gpumem));
        assert_eq!(c.overlapping(PhysAddr::from_usize(0x1_4000_0000 - P), P), None);
    }

    #[test]
    fn owners_are_told_apart_and_listed_in_order() {
        let c = Claims::new();
        c.add(PhysAddr::from_usize(0x1000_0000), 16 * P, Owner::Kvmmem).unwrap();
        c.add(PhysAddr::from_usize(0x2000_0000), 16 * P, Owner::Gpumem).unwrap();
        assert_eq!(c.claimed_by(PhysAddr::from_usize(0x1000_5000)), Some(Owner::Kvmmem));
        assert_eq!(c.claimed_by(PhysAddr::from_usize(0x2000_5000)), Some(Owner::Gpumem));
        let mut seen = Vec::new();
        c.for_each(|b, l, o| seen.push((b.as_usize(), l, o)));
        assert_eq!(seen, [(0x1000_0000, 16 * P, Owner::Kvmmem), (0x2000_0000, 16 * P, Owner::Gpumem)]);
    }

    #[test]
    fn refuses_bad_overlapping_and_too_many() {
        let c = Claims::new();
        assert_eq!(c.add(PhysAddr::from_usize(0x1000), 0, Owner::Gpumem), Err(AddError::Bad));
        assert_eq!(c.add(PhysAddr::from_usize(0x1001), P, Owner::Gpumem), Err(AddError::Bad));
        assert_eq!(c.add(PhysAddr::from_usize(0x1000), 0x800, Owner::Gpumem), Err(AddError::Bad));
        assert_eq!(c.add(PhysAddr::from_usize(usize::MAX & !(P - 1)), 2 * P, Owner::Gpumem), Err(AddError::Bad));
        c.add(PhysAddr::from_usize(0x10_0000), 4 * P, Owner::Kvmmem).unwrap();
        assert_eq!(c.add(PhysAddr::from_usize(0x10_0000 + 3 * P), 4 * P, Owner::Gpumem), Err(AddError::Overlaps(Owner::Kvmmem)));
        for i in 1..MAX_CLAIMS {
            c.add(PhysAddr::from_usize(0x100_0000 * (i + 1)), P, Owner::Gpumem).unwrap();
        }
        assert_eq!(c.add(PhysAddr::from_usize(0x7000_0000), P, Owner::Gpumem), Err(AddError::Full));
        assert_eq!(c.claimed_by(PhysAddr::from_usize(0x7000_0000)), None, "a refused claim records nothing");
    }

    /// The real entry points, against the kernel's table: a claimed page is refused by every
    /// path that could hand it to the allocator or share-count it. The address is far from any
    /// other test's (the table is global and claims are permanent).
    #[test]
    fn the_allocator_refuses_a_claimed_page() {
        const PA: usize = 0x7e00_0000_0000;
        CLAIMS.add(PhysAddr::from_usize(PA), 4 * P, Owner::Gpumem).unwrap();
        let before = refusals();
        crate::free_page(PA + P, 1);
        crate::cow_ref_inc(PA + 2 * P);
        assert_eq!(crate::cow_ref_get(PA + 2 * P), 0, "no share count was taken");
        crate::free_pages_contiguous(PA - P, 2);
        assert!(refusals() >= before + 3, "each of the three was refused and counted");
        assert_eq!(claimed_by(PhysAddr::from_usize(PA + 3 * P)), Some(Owner::Gpumem));
    }

    #[test]
    fn an_empty_table_claims_nothing() {
        let c = Claims::new();
        assert_eq!(c.claimed_by(PhysAddr::from_usize(0)), None);
        assert_eq!(c.overlapping(PhysAddr::from_usize(0), usize::MAX), None);
    }
}
