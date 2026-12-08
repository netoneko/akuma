//! Walk handles that borrow the **owner** of a page-table tree, not a bare root address
//! (`docs/archive/UNSAFE_BOUNDARIES.md` item 2, `docs/archive/UNSAFE_PAGETABLE_LIFETIME_RESEARCH.md`).
//!
//! The integer-root walkers (`amd64::lookup(root: u64, ..)` and friends) return slots of any lifetime the caller
//! names: the crate contract's "not freed while a reference derived from it is alive" is a promise nothing checks.
//! Here the promise is made **once per owner type**, by `unsafe impl` [`TableMemory`], and every handle borrows that
//! owner:
//!
//! * [`LiveRoot`] borrows it shared: the tree cannot be torn down or edited through its owner while one (or a
//!   [`ReadSlot`] from one) is alive.
//! * [`EditRoot`] borrows it exclusively: the only way to an [`EditSlot`], and to a mapping that allocates tables
//!   (which [`TableMemory::alloc_table`] records as the owner's own).
//!
//! A physical address returned by a walk stays an observation; it carries no permission to dereference anything.
//!
//! What the borrow checker now refuses:
//!
//! A root outliving its owner:
//!
//! ```compile_fail,E0597
//! # use akuma_pagetable::{PhysMap, root::{LiveRoot, TableMemory}};
//! # struct Id; impl PhysMap for Id { fn table_addr(pa: u64) -> usize { pa as usize } }
//! # struct Space; unsafe impl TableMemory for Space {
//! #     type Map = Id; fn root(&self) -> u64 { 0 } fn alloc_table(&mut self) -> Option<u64> { None } }
//! let live;
//! {
//!     let space = Space;
//!     live = LiveRoot::of(&space);
//! }
//! let _ = live.pa();
//! ```
//!
//! A slot outliving the borrow it came from:
//!
//! ```compile_fail,E0597
//! # use akuma_pagetable::{PhysMap, amd64::owned, root::{LiveRoot, TableMemory}};
//! # struct Id; impl PhysMap for Id { fn table_addr(pa: u64) -> usize { pa as usize } }
//! # struct Space; unsafe impl TableMemory for Space {
//! #     type Map = Id; fn root(&self) -> u64 { 0 } fn alloc_table(&mut self) -> Option<u64> { None } }
//! let slot;
//! {
//!     let space = Space;
//!     slot = owned::leaf_slot(LiveRoot::of(&space), 0x1000);
//! }
//! let _ = slot.map(|s| s.get());
//! ```
//!
//! An edit while a read slot is alive:
//!
//! ```compile_fail,E0502
//! # use akuma_pagetable::{PhysMap, amd64::owned, root::{EditRoot, LiveRoot, TableMemory}};
//! # struct Id; impl PhysMap for Id { fn table_addr(pa: u64) -> usize { pa as usize } }
//! # struct Space; unsafe impl TableMemory for Space {
//! #     type Map = Id; fn root(&self) -> u64 { 0 } fn alloc_table(&mut self) -> Option<u64> { None } }
//! let mut space = Space;
//! let read = owned::leaf_slot(LiveRoot::of(&space), 0x1000);
//! let mut edit = EditRoot::of(&mut space);
//! let _ = owned::unmap(&mut edit, 0x1000);
//! let _ = read.map(|s| s.get());
//! ```
//!
//! A second handle to one edit slot:
//!
//! ```compile_fail,E0599
//! # use akuma_pagetable::{PhysMap, amd64::owned, root::{EditRoot, TableMemory}};
//! # struct Id; impl PhysMap for Id { fn table_addr(pa: u64) -> usize { pa as usize } }
//! # struct Space; unsafe impl TableMemory for Space {
//! #     type Map = Id; fn root(&self) -> u64 { 0 } fn alloc_table(&mut self) -> Option<u64> { None } }
//! let mut space = Space;
//! let mut edit = EditRoot::of(&mut space);
//! let slot = owned::leaf_slot_mut(&mut edit, 0x1000).unwrap();
//! let twin = slot.clone();
//! ```

use crate::{PhysMap, Slot};

/// Something that **owns** a page-table tree: its root, every table below it that it linked, and the right to
/// edit and free them.
///
/// # Safety
/// An implementor promises, for every value:
///
/// 1. [`root`](Self::root) names a 4 KiB page-table frame reachable through `Self::Map`, and returns the same
///    address for as long as the value is only shared-borrowed.
/// 2. Every table frame reachable from that root stays a live table of this tree — not freed, not repurposed —
///    while the value is borrowed (shared or exclusive). Tables are freed only by `Drop` or through `&mut self`,
///    and a value that shares its tree with others (a shared view) keeps the tree alive until the last of them
///    goes.
/// 3. A frame that a present leaf of the tree names is RAM that no Rust object lives in, and it is not freed
///    while the value is shared-borrowed and the leaf still names it.
/// 4. [`alloc_table`](Self::alloc_table) returns a frame nothing else uses, reachable through `Self::Map`, and
///    from then on owns it under clause 2. The walker zeroes and links it.
///
/// The obligation hardware adds on top (a core still translating through a table after the last Rust borrow
/// ended) stays the owner's teardown protocol: TLB shootdown before free, active-root checks.
pub unsafe trait TableMemory {
    /// How a table frame's physical address becomes a kernel-virtual one.
    type Map: PhysMap;

    /// The root table's physical address.
    fn root(&self) -> u64;

    /// A frame for a new intermediate table, now owned by `self`; `None` fails the map that asked.
    fn alloc_table(&mut self) -> Option<u64>;
}

/// A shared borrow of a tree's owner: what a read-only walk takes.
pub struct LiveRoot<'a, O: TableMemory + ?Sized> {
    owner: &'a O,
}

impl<O: TableMemory + ?Sized> Clone for LiveRoot<'_, O> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<O: TableMemory + ?Sized> Copy for LiveRoot<'_, O> {}

impl<'a, O: TableMemory + ?Sized> LiveRoot<'a, O> {
    /// Borrow `owner`'s tree for reading.
    #[must_use]
    pub fn of(owner: &'a O) -> Self {
        Self { owner }
    }

    /// The root's physical address (an observation, for a print or a comparison).
    #[must_use]
    pub fn pa(&self) -> u64 {
        self.owner.root()
    }
}

/// An exclusive borrow of a tree's owner: what an edit takes.
pub struct EditRoot<'a, O: TableMemory + ?Sized> {
    owner: &'a mut O,
}

impl<'a, O: TableMemory + ?Sized> EditRoot<'a, O> {
    /// Borrow `owner`'s tree for editing.
    #[must_use]
    pub fn of(owner: &'a mut O) -> Self {
        Self { owner }
    }

    /// The root's physical address (an observation).
    #[must_use]
    pub fn pa(&self) -> u64 {
        self.owner.root()
    }

    /// Read through the edit borrow.
    #[must_use]
    pub fn live(&self) -> LiveRoot<'_, O> {
        LiveRoot { owner: self.owner }
    }

    /// A table frame for the walk, owned by the tree from now on.
    pub(crate) fn alloc_table(&mut self) -> Option<u64> {
        self.owner.alloc_table()
    }
}

/// One entry, readable for as long as the owner borrow it came from.
#[derive(Clone, Copy)]
pub struct ReadSlot<'a>(Slot<'a>);

impl<'a> ReadSlot<'a> {
    pub(crate) fn new(slot: Slot<'a>) -> Self {
        Self(slot)
    }

    /// The entry.
    #[must_use]
    pub fn get(&self) -> u64 {
        self.0.get()
    }

    /// The entry, acquire (pairs with a publishing [`EditSlot::compare_exchange`]).
    #[must_use]
    pub fn get_acquire(&self) -> u64 {
        self.0.get_acquire()
    }
}

/// One entry, editable for as long as the exclusive owner borrow it came from. Neither `Clone` nor `Copy`.
///
/// `set` takes any word for now: the integer walkers it replaces did too, and a frame-token form belongs with the
/// callers' migration (research § 3, "Do not expose unrestricted `EditSlot::set`" as the final API).
pub struct EditSlot<'a>(Slot<'a>);

impl<'a> EditSlot<'a> {
    pub(crate) fn new(slot: Slot<'a>) -> Self {
        Self(slot)
    }

    /// The entry.
    #[must_use]
    pub fn get(&self) -> u64 {
        self.0.get()
    }

    /// Store the entry. The caller owns the TLB maintenance.
    pub fn set(&mut self, entry: u64) {
        self.0.set(entry);
    }

    /// Replace `old` with `new` if the entry still holds `old` (acquire-release).
    ///
    /// # Errors
    /// The current entry, when it was not `old`.
    pub fn compare_exchange(&mut self, old: u64, new: u64) -> Result<u64, u64> {
        self.0.compare_exchange(old, new)
    }
}
