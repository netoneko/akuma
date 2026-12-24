//! Interrupt requests of a VMM that keeps the 8259s and the I/O APIC itself.
//!
//! That is QEMU's `kernel-irqchip=split` (`docs/archive/QEMU_KVM_ACCEL.md`): the GSI routing
//! table, MSI messages, interrupt lines and `ENABLE_CAP`.
//!
//! Layouts are the recorded ones. The meaning of an MSI's address and data is the architecture's
//! (AMD APM vol 2 §16.5, "Interrupt Delivery"): the destination APIC ID in address bits 19:12, the
//! vector in data bits 7:0, the delivery mode in data bits 10:8.

use crate::{rd32, rd64};

/// `SET_GSI_ROUTING`: a header `{nr u32, flags u32}` and `nr` entries of [`ROUTE_LEN`].
pub const ROUTING_HDR: usize = 8;
/// One routing entry: `{gsi u32, type u32, flags u32, pad u32, u [32 bytes]}`.
pub const ROUTE_LEN: usize = 48;
/// The most routes kept (QEMU sets 24 I/O APIC pins plus one per MSI vector in use).
pub const MAX_ROUTES: usize = 64;
/// Route type 2: the GSI sends an MSI (`u` = address lo, address hi, data).
pub const ROUTE_MSI: u32 = 2;
/// Route type 1: the GSI is a pin of an in-kernel interrupt controller (`u` = chip, pin).
pub const ROUTE_IRQCHIP: u32 = 1;
/// `SIGNAL_MSI`: `{address lo u32, address hi u32, data u32, flags u32, pad}`.
pub const MSI_LEN: usize = 32;
/// `IRQ_LINE`: `{irq u32, level u32}`.
pub const LINE_LEN: usize = 8;
/// `ENABLE_CAP`: `{cap u32, flags u32, args [u64; 4], pad [u8; 64]}`.
pub const ENABLE_CAP_LEN: usize = 104;
/// The capability `ENABLE_CAP` turns on for a split irqchip; `args[0]` is the I/O APIC's pin count.
pub const CAP_SPLIT_IRQCHIP: u32 = 0x79;

/// An MSI message as the VMM states it.
#[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
pub struct Msi {
    pub addr_lo: u32,
    pub addr_hi: u32,
    pub data: u32,
}

/// MSI delivery modes (data bits 10:8).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Delivery {
    Fixed,
    LowestPriority,
    Smi,
    Nmi,
    Init,
    ExtInt,
    Reserved,
}

impl Msi {
    #[must_use]
    pub fn parse(b: &[u8]) -> Option<Self> {
        Some(Self { addr_lo: rd32(b, 0)?, addr_hi: rd32(b, 4)?, data: rd32(b, 8)? })
    }

    /// The destination APIC ID (address bits 19:12).
    #[must_use]
    pub const fn dest(&self) -> u8 {
        (self.addr_lo >> 12) as u8
    }

    #[must_use]
    pub const fn vector(&self) -> u8 {
        self.data as u8
    }

    #[must_use]
    pub const fn delivery(&self) -> Delivery {
        match (self.data >> 8) & 7 {
            0 => Delivery::Fixed,
            1 => Delivery::LowestPriority,
            2 => Delivery::Smi,
            4 => Delivery::Nmi,
            5 => Delivery::Init,
            7 => Delivery::ExtInt,
            _ => Delivery::Reserved,
        }
    }

    /// Data bit 15: level-triggered (an I/O APIC pin's message, whose EOI the pin waits for).
    #[must_use]
    pub const fn level_triggered(&self) -> bool {
        self.data & (1 << 15) != 0
    }

    /// Does this message raise a vector in a local APIC (fixed or lowest priority, vector >= 16)?
    #[must_use]
    pub const fn raises_vector(&self) -> bool {
        matches!(self.delivery(), Delivery::Fixed | Delivery::LowestPriority) && self.vector() >= 16
    }
}

/// One routing entry: what a GSI does when raised.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Target {
    Msi(Msi),
    Pin { chip: u32, pin: u32 },
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Route {
    pub gsi: u32,
    pub target: Target,
}

impl Route {
    /// `None` for a type this model does not route (Hyper-V SynIC, Xen event channels).
    #[must_use]
    pub fn parse(b: &[u8]) -> Option<Self> {
        let gsi = rd32(b, 0)?;
        let target = match rd32(b, 4)? {
            ROUTE_MSI => Target::Msi(Msi::parse(b.get(16..)?)?),
            ROUTE_IRQCHIP => Target::Pin { chip: rd32(b, 16)?, pin: rd32(b, 20)? },
            _ => return None,
        };
        Some(Self { gsi, target })
    }
}

/// The routing table: a fixed array, replaced whole by each `SET_GSI_ROUTING`.
#[derive(Clone, Copy, Debug)]
pub struct Routes {
    entries: [Option<Route>; MAX_ROUTES],
}

impl Default for Routes {
    fn default() -> Self {
        Self::new()
    }
}

impl Routes {
    #[must_use]
    pub const fn new() -> Self {
        Self { entries: [None; MAX_ROUTES] }
    }

    /// Replace the table with the `n` entries in `b` (after the header). `None` when `n` exceeds
    /// [`MAX_ROUTES`] or `b` is short; entries of an unrouted type are skipped.
    #[must_use]
    pub fn parse(b: &[u8], n: usize) -> Option<Self> {
        if n > MAX_ROUTES || b.len() < n * ROUTE_LEN {
            return None;
        }
        let mut t = Self::new();
        for i in 0..n {
            t.entries[i] = Route::parse(&b[i * ROUTE_LEN..(i + 1) * ROUTE_LEN]);
        }
        Some(t)
    }

    /// Set entry `i` (a `SET_GSI_ROUTING` read one entry at a time). False past [`MAX_ROUTES`].
    pub fn set(&mut self, i: usize, r: Option<Route>) -> bool {
        match self.entries.get_mut(i) {
            Some(e) => {
                *e = r;
                true
            }
            None => false,
        }
    }

    /// What raising `gsi` does: the first entry for it (a GSI may have several; the first is used).
    #[must_use]
    pub fn lookup(&self, gsi: u32) -> Option<Target> {
        self.entries.iter().flatten().find(|r| r.gsi == gsi).map(|r| r.target)
    }
}

/// `IRQ_LINE`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Line {
    pub irq: u32,
    pub level: u32,
}

impl Line {
    #[must_use]
    pub fn parse(b: &[u8]) -> Option<Self> {
        Some(Self { irq: rd32(b, 0)?, level: rd32(b, 4)? })
    }
}

/// `ENABLE_CAP`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct EnableCap {
    pub cap: u32,
    pub flags: u32,
    pub args: [u64; 4],
}

impl EnableCap {
    #[must_use]
    pub fn parse(b: &[u8]) -> Option<Self> {
        Some(Self {
            cap: rd32(b, 0)?,
            flags: rd32(b, 4)?,
            args: [rd64(b, 8)?, rd64(b, 16)?, rd64(b, 24)?, rd64(b, 32)?],
        })
    }
}
