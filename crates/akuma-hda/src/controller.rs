//! Which PCI audio functions this driver takes, and the per-vendor config-space
//! edit that makes their DMA coherent with the CPU caches.
//!
//! Class 04:03 is also what a GPU's HDMI audio function reports (NVIDIA `10de`,
//! AMD/ATI `1002`); those codecs carry no analog output, so the walk matches the
//! vendor too, and takes the chipset's controller.

/// A controller family the driver knows how to set up.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Family {
    /// Intel chipset HDA (`8086`).
    Intel,
    /// AMD chipset/APU HDA (`1022`): Raven, Rembrandt and later (`15e3`), X370/X570.
    Amd,
}

pub const INTEL: u16 = 0x8086;
pub const AMD: u16 = 0x1022;

/// The family of a class 04:03 function, or `None` for one to leave alone
/// (an HDMI-only GPU function, or a vendor nobody has set up yet).
#[must_use]
pub const fn family(vendor: u16) -> Option<Family> {
    match vendor {
        INTEL => Some(Family::Intel),
        AMD => Some(Family::Amd),
        _ => None,
    }
}

/// AMD: config byte `0x42`, whose low three bits select the snoop mode; `0b010`
/// enables PCIe snoop (FreeBSD `hdac.c`, `hdac_pcie_snoop[]`: register `0x42`,
/// mask `0xf8`, enable `0x02`, for both ATI and AMD vendor ids).
pub const AMD_SNOOP_REG: u8 = 0x42;

/// The value to write back to [`AMD_SNOOP_REG`].
#[must_use]
pub const fn amd_snoop(v: u8) -> u8 {
    (v & 0xf8) | 0x02
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdmi_functions_are_left_alone() {
        assert_eq!(family(0x8086), Some(Family::Intel));
        assert_eq!(family(0x1022), Some(Family::Amd));
        assert_eq!(family(0x1002), None); // Radeon HDMI (yoga7 c1:00.1)
        assert_eq!(family(0x10de), None); // NVIDIA HDMI (trashcan)
    }

    #[test]
    fn amd_snoop_sets_mode_two_and_keeps_the_high_bits() {
        assert_eq!(amd_snoop(0x00), 0x02);
        assert_eq!(amd_snoop(0x07), 0x02);
        assert_eq!(amd_snoop(0xa5), 0xa2);
    }
}
