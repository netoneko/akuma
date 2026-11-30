//! The relative-pointer rule every consumer of [`PointerEvent::Move`] needs.
//!
//! `Move` carries the finger's absolute pad position mapped onto the panel. A
//! touchpad moves the pointer *relatively*: by how far the finger travelled
//! since the previous `Move` of the same stroke. The first `Move` after a
//! [`PointerEvent::Lift`] (or after start) only anchors, so a finger landing
//! somewhere else on the pad moves nothing. A consumer that took `Move` as an
//! absolute position snaps the pointer to wherever the finger lands, which reads
//! as the pointer being dragged back.
//!
//! The console's mouse reports ([`crate::tty`]) and the kiosk compositor (over
//! `/dev/input/mouse0`'s records) both go through this, so they agree.
//!
//! [`PointerEvent::Move`]: crate::PointerEvent::Move
//! [`PointerEvent::Lift`]: crate::PointerEvent::Lift

/// Default gain: 3/2 — a full swipe across the pad crosses one and a half
/// screens' width... of *pad-sized* travel; in practice a comfortable
/// two-thirds-of-a-pad swipe spans the screen.
pub const DEFAULT_GAIN: (i32, i32) = (3, 2);

/// One finger stroke's anchor and the gain applied to its travel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Stroke {
    /// Where the finger was at the previous `Move` of this stroke, in pad
    /// pixels. `None` after a `Lift`: the next `Move` only anchors.
    anchor: Option<(i32, i32)>,
    /// Pointer travel per unit of finger travel, as `num / den`.
    gain: (i32, i32),
}

impl Default for Stroke {
    fn default() -> Self {
        Self::new()
    }
}

impl Stroke {
    #[must_use]
    pub const fn new() -> Self {
        Self { anchor: None, gain: DEFAULT_GAIN }
    }

    /// With a chosen gain (`num / den`; a zero `den` is taken as 1).
    #[must_use]
    pub const fn with_gain(num: i32, den: i32) -> Self {
        Self { anchor: None, gain: (num, if den == 0 { 1 } else { den }) }
    }

    /// The stroke ended (`Lift`, or the pointer was warped): the next `Move`
    /// only anchors.
    pub fn lift(&mut self) {
        self.anchor = None;
    }

    /// A `Move` to pad position `(x, y)`: the pointer delta to apply, scaled by
    /// the gain, or `None` if this `Move` only anchored a new stroke.
    pub fn moved(&mut self, x: u32, y: u32) -> Option<(i32, i32)> {
        let (fx, fy) = (x.cast_signed(), y.cast_signed());
        let (ax, ay) = self.anchor.replace((fx, fy))?;
        let (gn, gd) = self.gain;
        Some(((fx - ax) * gn / gd, (fy - ay) * gn / gd))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stroke_anchors_then_moves_by_travel() {
        let mut s = Stroke::with_gain(1, 1);
        assert_eq!(s.moved(100, 100), None);
        assert_eq!(s.moved(110, 95), Some((10, -5)));
        assert_eq!(s.moved(120, 95), Some((10, 0)));
    }

    #[test]
    fn after_a_lift_the_landing_is_not_motion() {
        let mut s = Stroke::with_gain(1, 1);
        s.moved(100, 100);
        s.moved(200, 200);
        s.lift();
        // the finger lands far away: no jump
        assert_eq!(s.moved(10, 10), None);
        assert_eq!(s.moved(15, 10), Some((5, 0)));
    }

    #[test]
    fn gain_scales_travel() {
        let mut s = Stroke::new();
        s.moved(0, 0);
        assert_eq!(s.moved(10, 4), Some((15, 6)));
    }
}
