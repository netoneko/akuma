//! RISC-V Sv48's structure bits: the layout unkernel's kwemu walks for the wasm kernel, whatever the guest ISA.
//!
//! A PTE is `V R W X U G A D`, two software bits, then the PPN in bits 10..53. A valid entry with `R = W = X = 0`
//! points to the next table; anything else valid maps memory. What a leaf grants is the caller's encoding.

use crate::walk::Format;

/// Bit 0: the entry is valid.
pub const V: u64 = 1 << 0;
/// `R | W | X`: a valid entry with any of them set is a leaf.
pub const RWX: u64 = 0b1110;
const PPN_MASK: u64 = (1 << 44) - 1;

/// The frame an entry names.
#[must_use]
pub const fn frame(entry: u64) -> u64 {
    ((entry >> 10) & PPN_MASK) << 12
}

/// An entry naming `frame` with the low bits `bits` (a leaf's permissions, or [`V`] alone for a table).
#[must_use]
pub const fn entry(frame: u64, bits: u64) -> u64 {
    ((frame >> 12) << 10) | bits
}

/// The Sv48 [`Format`].
pub struct Layout;

impl Format for Layout {
    fn next_table(entry: u64, _level: u32) -> Option<u64> {
        (entry & (V | RWX) == V).then_some(frame(entry))
    }
}
