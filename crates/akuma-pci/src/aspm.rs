//! PCIe Active State Power Management: what a link supports, what is on, and
//! what to write.
//!
//! The layout is the PCI Express Capability structure of the PCI Express Base
//! Specification (§ "PCI Express Capability Structure"): the Capabilities
//! register at `+0x02` (Device/Port Type in bits 7:4), Link Capabilities at
//! `+0x0C` (ASPM Support in bits 11:10, Clock Power Management in bit 18) and
//! Link Control at `+0x10` (ASPM Control in bits 1:0, Enable Clock Power
//! Management in bit 8).
//!
//! A link has two ends: the port above it (a root port or a switch's
//! downstream port) and the device below it. ASPM L1 entry is requested by the
//! device below, so [`order`] turns the port above on first (it is ready to
//! accept before anything asks) and the device below off first.
//!
//! Only the standard registers: L1 PM Substates are an extended capability
//! (config space past 0x100), out of reach of the 0xCF8 mechanism.

use crate::capability_id::PCI_EXPRESS;
use crate::capabilities;

/// ASPM states, as the two-bit field of Link Capabilities and Link Control.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct States(pub u8);

impl States {
    pub const NONE: Self = Self(0);
    pub const L0S: Self = Self(0b01);
    pub const L1: Self = Self(0b10);

    #[must_use]
    pub const fn has_l1(self) -> bool {
        self.0 & Self::L1.0 != 0
    }

    #[must_use]
    pub const fn has_l0s(self) -> bool {
        self.0 & Self::L0S.0 != 0
    }

    /// `"-"`, `"L0s"`, `"L1"` or `"L0s+L1"`.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self.0 & 0b11 {
            0b01 => "L0s",
            0b10 => "L1",
            0b11 => "L0s+L1",
            _ => "-",
        }
    }
}

/// Device/Port Type values (PCI Express Capabilities register, bits 7:4).
pub mod port_type {
    pub const ENDPOINT: u8 = 0x0;
    pub const LEGACY_ENDPOINT: u8 = 0x1;
    pub const ROOT_PORT: u8 = 0x4;
    pub const SWITCH_UPSTREAM: u8 = 0x5;
    pub const SWITCH_DOWNSTREAM: u8 = 0x6;
    pub const PCIE_TO_PCI_BRIDGE: u8 = 0x7;
    pub const RC_INTEGRATED_ENDPOINT: u8 = 0x9;
    pub const RC_EVENT_COLLECTOR: u8 = 0xA;
}

/// Offsets inside the PCI Express capability.
pub const LINK_CAPABILITIES: u8 = 0x0C;
pub const LINK_CONTROL: u8 = 0x10;

const LNKCAP_CLOCK_PM: u32 = 1 << 18;
const LNKCTL_ASPM: u16 = 0b11;
const LNKCTL_CLOCK_PM: u16 = 1 << 8;

/// One function's end of a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LinkEnd {
    /// Config offset of the PCI Express capability.
    pub cap: u8,
    pub port_type: u8,
    pub supported: States,
    pub clock_pm_capable: bool,
    /// Link Control as read.
    pub control: u16,
}

impl LinkEnd {
    /// The function's link, if it has a PCI Express capability and sits on a
    /// link (root-complex integrated endpoints and event collectors do not).
    #[must_use]
    pub fn parse(cfg: &[u8], first_capability: u8) -> Option<Self> {
        let cap = capabilities(cfg, first_capability).find(|c| c.id == PCI_EXPRESS)?.offset;
        let at = usize::from(cap);
        if cfg.len() < at + 0x14 {
            return None;
        }
        let pcie_caps = u16::from_le_bytes([cfg[at + 2], cfg[at + 3]]);
        let port_type = ((pcie_caps >> 4) & 0xf) as u8;
        if matches!(port_type, port_type::RC_INTEGRATED_ENDPOINT | port_type::RC_EVENT_COLLECTOR) {
            return None;
        }
        let lnkcap = u32::from_le_bytes([cfg[at + 0xC], cfg[at + 0xD], cfg[at + 0xE], cfg[at + 0xF]]);
        let control = u16::from_le_bytes([cfg[at + 0x10], cfg[at + 0x11]]);
        Some(Self {
            cap,
            port_type,
            supported: States(((lnkcap >> 10) & 0b11) as u8),
            clock_pm_capable: lnkcap & LNKCAP_CLOCK_PM != 0,
            control,
        })
    }

    /// ASPM states enabled in [`Self::control`].
    #[must_use]
    pub const fn enabled(&self) -> States {
        States((self.control & LNKCTL_ASPM) as u8)
    }

    /// Is Enable Clock Power Management set?
    #[must_use]
    pub const fn clock_pm_enabled(&self) -> bool {
        self.control & LNKCTL_CLOCK_PM != 0
    }

    /// Does this function face down a link (a root port or a switch's
    /// downstream port): the "above" end of a link?
    #[must_use]
    pub const fn faces_down(&self) -> bool {
        matches!(self.port_type, port_type::ROOT_PORT | port_type::SWITCH_DOWNSTREAM)
    }
}

/// What to put on a link.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Want {
    /// ASPM off on both ends, clock power management as it was.
    Off,
    /// L1 where both ends support it, and clock power management on the
    /// device below where it is capable. L0s stays off: its exit costs every
    /// transaction after a short idle and it saves little next to L1.
    L1,
}

/// The Link Control values to write for `want`, `(above, below)`.
#[must_use]
pub fn plan(above: &LinkEnd, below: &LinkEnd, want: Want) -> (u16, u16) {
    match want {
        Want::Off => (above.control & !LNKCTL_ASPM, below.control & !LNKCTL_ASPM),
        Want::L1 => {
            let l1 = above.supported.has_l1() && below.supported.has_l1();
            let aspm = if l1 { u16::from(States::L1.0) } else { 0 };
            let mut b = (below.control & !LNKCTL_ASPM) | aspm;
            if l1 && below.clock_pm_capable {
                b |= LNKCTL_CLOCK_PM;
            }
            ((above.control & !LNKCTL_ASPM) | aspm, b)
        }
    }
}

/// Which end to write first: `true` = the end above. Enabling goes above
/// first and disabling below first, so the device below never asks for a
/// state the port above has not allowed.
#[must_use]
pub const fn order(above_new: u16, above_old: u16) -> bool {
    above_new & LNKCTL_ASPM >= above_old & LNKCTL_ASPM
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A config space with a PCI Express capability at 0x80: `port_type`,
    /// Link Capabilities `lnkcap`, Link Control `lnkctl`.
    fn cfg(port_type: u8, lnkcap: u32, lnkctl: u16) -> [u8; 256] {
        let mut c = [0u8; 256];
        c[0x06] = 1 << 4; // capability list
        c[0x34] = 0x80;
        c[0x80] = PCI_EXPRESS;
        c[0x81] = 0;
        c[0x82..0x84].copy_from_slice(&(u16::from(port_type) << 4 | 2).to_le_bytes());
        c[0x8C..0x90].copy_from_slice(&lnkcap.to_le_bytes());
        c[0x90..0x92].copy_from_slice(&lnkctl.to_le_bytes());
        c
    }

    fn end(port_type: u8, lnkcap: u32, lnkctl: u16) -> LinkEnd {
        LinkEnd::parse(&cfg(port_type, lnkcap, lnkctl), 0x80).unwrap()
    }

    const L0S_L1: u32 = 0b11 << 10;
    const L1_ONLY: u32 = 0b10 << 10;

    #[test]
    fn the_link_registers_are_read_from_the_pcie_capability() {
        let e = end(port_type::ENDPOINT, L0S_L1 | LNKCAP_CLOCK_PM, 0x0042);
        assert_eq!(e.cap, 0x80);
        assert_eq!(e.supported.name(), "L0s+L1");
        assert!(e.clock_pm_capable);
        assert_eq!(e.enabled(), States::L1);
        assert!(!e.clock_pm_enabled());
        assert!(!e.faces_down());
        assert!(end(port_type::ROOT_PORT, 0, 0).faces_down());
    }

    #[test]
    fn integrated_endpoints_have_no_link() {
        let c = cfg(port_type::RC_INTEGRATED_ENDPOINT, L0S_L1, 0);
        assert_eq!(LinkEnd::parse(&c, 0x80), None);
        let mut none = [0u8; 256];
        none[0x06] = 1 << 4;
        assert_eq!(LinkEnd::parse(&none, 0), None);
    }

    #[test]
    fn l1_goes_on_only_where_both_ends_support_it() {
        let port = end(port_type::ROOT_PORT, L0S_L1, 0x0040);
        let dev = end(port_type::ENDPOINT, L1_ONLY | LNKCAP_CLOCK_PM, 0x0040);
        assert_eq!(plan(&port, &dev, Want::L1), (0x0042, 0x0142));
        let l0s_only = end(port_type::ENDPOINT, 0b01 << 10, 0x0041);
        assert_eq!(plan(&port, &l0s_only, Want::L1), (0x0040, 0x0040), "no L1 below: L0s is turned off too");
    }

    #[test]
    fn off_clears_only_the_aspm_bits() {
        let port = end(port_type::ROOT_PORT, L0S_L1, 0x0143);
        let dev = end(port_type::ENDPOINT, L0S_L1, 0x0142);
        assert_eq!(plan(&port, &dev, Want::Off), (0x0140, 0x0140));
    }

    #[test]
    fn enabling_writes_the_port_above_first_and_disabling_the_device_first() {
        assert!(order(0b10, 0b00), "enable: above first");
        assert!(!order(0b00, 0b10), "disable: below first");
        assert!(order(0b10, 0b10));
    }
}
