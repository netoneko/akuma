//! Per-board pin configuration overrides.
//!
//! A pin's configuration default is the firmware's description of the board,
//! and some boards describe a pin as unconnected that is wired to a speaker. The
//! entries here come from what the board's own OS drives (read from the running
//! system's codec state), never from another kernel's source.

use crate::codec::Graph;

/// One override: on a codec `vendor` (parameter 0) whose function group reports
/// `subsystem` (`F20`), pin `nid` gets configuration default `cfg`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PinOverride {
    pub vendor: u32,
    pub subsystem: u32,
    pub nid: u8,
    pub cfg: u32,
}

/// Fixed internal speaker, association 1, sequence 1: the second speaker pair.
const SECOND_SPEAKER: u32 = 0x9017_0111;

pub const PIN_OVERRIDES: &[PinOverride] = &[
    // Lenovo Yoga Slim 7 14AGP11 (yoga7): Realtek ALC287. The firmware marks pin
    // 0x17 "N/A" (0x411111f0), but Pop!_OS drives it as output ("Bass Speaker",
    // pin-ctls 0x40, fed from DAC 0x02 like the speaker pin 0x14).
    PinOverride { vendor: 0x10ec_0287, subsystem: 0x17aa_394c, nid: 0x17, cfg: SECOND_SPEAKER },
];

/// Apply every override that matches this codec. Returns how many applied.
pub fn apply(g: &mut Graph, vendor: u32, subsystem: u32) -> usize {
    let mut n = 0;
    for o in PIN_OVERRIDES.iter().filter(|o| o.vendor == vendor && o.subsystem == subsystem) {
        let Some(i) = o.nid.checked_sub(g.first).map(usize::from) else { continue };
        if i < usize::from(g.count) && g.widgets[i].kind == crate::codec::Kind::Pin {
            g.widgets[i].pin_cfg = o.cfg;
            n += 1;
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::codec::{PinRole, Widget};

    #[test]
    fn second_speaker_config_reads_as_a_connected_speaker() {
        let w = Widget { pin_cfg: SECOND_SPEAKER, pin_caps: 1 << 4, ..crate::codec::tests_support::pin(0x17) };
        assert_eq!(w.output_role(), Some(PinRole::Speaker));
        let na = Widget { pin_cfg: 0x4111_11f0, ..w };
        assert_eq!(na.output_role(), None);
    }

    #[test]
    fn overrides_apply_only_to_the_matching_board() {
        let mut g = crate::codec::tests_support::graph_with_pin(0x17, 0x4111_11f0);
        assert_eq!(apply(&mut g, 0x10ec_0287, 0x17aa_0000), 0);
        assert_eq!(g.get(0x17).unwrap().pin_cfg, 0x4111_11f0);
        assert_eq!(apply(&mut g, 0x10ec_0287, 0x17aa_394c), 1);
        assert_eq!(g.get(0x17).unwrap().pin_cfg, SECOND_SPEAKER);
    }
}
