//! One pointer, two consumers: the console program's mouse reports, and the
//! `/dev/fb0` owner's region.
//!
//! While a console program (herdr) has mouse reporting on, the console bridge
//! takes every pointer event — so a compositor owning a rectangle of the screen
//! (`akuma_fbdev::region`; the kiosk in a herdr pane) would never see one. The
//! console keeps **the** pointer ([`MouseEncoder`]); [`Router::route`] decides
//! per event where it goes:
//!
//! - over the region (or a button held since a press inside it — a drag that
//!   leaves the region stays with it), the event becomes a record for
//!   `/dev/input/mouse0`: motion as [`kind::ABS`] relative to the region's
//!   corner, buttons and wheel as they are;
//! - anywhere else, the console program's report, as before; the first event
//!   back on the console's side after the region's also owes the region a
//!   [`kind::LEAVE`] ([`Router::take_leave`]), so it stops drawing its cursor.
//!
//! [`kind::ABS`]: crate::ptp::kind::ABS
//! [`kind::LEAVE`]: crate::ptp::kind::LEAVE

use crate::PointerEvent;
use crate::ptp::{EVENT_BYTES, encode, encode_abs};
use crate::tty::{Grid, MouseEncoder, Tracking};

/// The owner's region, panel pixels.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Region {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Region {
    const fn contains(&self, (x, y): (i32, i32)) -> bool {
        x >= self.x && x < self.x + self.w && y >= self.y && y < self.y + self.h
    }
}

/// Where one event went.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Routed {
    /// `n` bytes of mouse report for the console program were written to `out`.
    Console(usize),
    /// A record for the region's owner.
    Region([u8; EVENT_BYTES]),
    /// Nothing to deliver (a stroke's anchor, a lift).
    Nothing,
}

/// Whether a press inside the region is still held.
#[derive(Clone, Copy, Debug, Default)]
pub struct Router {
    captured: bool,
    /// The last routed event went to the region.
    inside: bool,
    /// A `LEAVE` is owed to the region.
    left: bool,
}

impl Router {
    /// Route `ev`. With no region this is exactly [`MouseEncoder::feed`].
    pub fn route(
        &mut self,
        enc: &mut MouseEncoder,
        ev: &PointerEvent,
        region: Option<Region>,
        mode: Tracking,
        sgr: bool,
        grid: &Grid,
        out: &mut [u8],
    ) -> Routed {
        let routed = self.decide(enc, ev, region, mode, sgr, grid, out);
        match routed {
            Routed::Region(_) => self.inside = true,
            Routed::Console(_) if self.inside => {
                self.inside = false;
                self.left = true;
            }
            _ => {}
        }
        routed
    }

    /// A `LEAVE` record is owed to the region (the pointer went back to the
    /// console's side); reading it clears it.
    pub const fn take_leave(&mut self) -> bool {
        let l = self.left;
        self.left = false;
        l
    }

    fn decide(
        &mut self,
        enc: &mut MouseEncoder,
        ev: &PointerEvent,
        region: Option<Region>,
        mode: Tracking,
        sgr: bool,
        grid: &Grid,
        out: &mut [u8],
    ) -> Routed {
        let Some(r) = region else {
            self.captured = false;
            return console(enc.feed(ev, mode, sgr, grid, out));
        };
        match *ev {
            PointerEvent::Move { .. } => {
                // Where the pointer will be: a copy moves it without reporting.
                let mut next = *enc;
                next.feed(ev, Tracking::Off, sgr, grid, &mut []);
                let Some(at) = next.px() else { return Routed::Nothing };
                if self.captured || r.contains(at) {
                    *enc = next;
                    let rel = |v: i32, lo: i32, len: i32| (v - lo).clamp(0, len - 1) as u16;
                    return Routed::Region(encode_abs(rel(at.0, r.x, r.w), rel(at.1, r.y, r.h)));
                }
                console(enc.feed(ev, mode, sgr, grid, out))
            }
            PointerEvent::Button { down, .. } => {
                let inside = enc.px().is_some_and(|p| r.contains(p));
                if (down && inside) || (!down && self.captured) {
                    self.captured = down;
                    return Routed::Region(encode(ev));
                }
                console(enc.feed(ev, mode, sgr, grid, out))
            }
            PointerEvent::Wheel { .. } => {
                if enc.px().is_some_and(|p| r.contains(p)) {
                    return Routed::Region(encode(ev));
                }
                console(enc.feed(ev, mode, sgr, grid, out))
            }
            PointerEvent::Lift => console(enc.feed(ev, mode, sgr, grid, out)),
        }
    }
}

const fn console(n: usize) -> Routed {
    if n == 0 { Routed::Nothing } else { Routed::Console(n) }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Button;
    use crate::ptp::kind;

    const GRID: Grid = Grid { origin_x: 0, origin_y: 0, cell_w: 10, cell_h: 20, cols: 100, rows: 50 };
    const REGION: Region = Region { x: 500, y: 0, w: 500, h: 1000 };

    fn mv(x: u32, y: u32) -> PointerEvent {
        PointerEvent::Move { x, y }
    }

    fn setup() -> (Router, MouseEncoder) {
        let mut e = MouseEncoder::with_gain(1, 1);
        e.warp(100, 100, &GRID);
        (Router::default(), e)
    }

    fn go(r: &mut Router, e: &mut MouseEncoder, ev: PointerEvent) -> Routed {
        let mut out = [0u8; 64];
        r.route(e, &ev, Some(REGION), Tracking::Any, true, &GRID, &mut out)
    }

    #[test]
    fn outside_the_region_is_the_console_programs() {
        let (mut r, mut e) = setup();
        assert_eq!(go(&mut r, &mut e, mv(0, 0)), Routed::Nothing); // anchor
        assert!(matches!(go(&mut r, &mut e, mv(50, 0)), Routed::Console(_)));
        assert_eq!(e.px(), Some((150, 100)));
    }

    #[test]
    fn over_the_region_motion_is_absolute_in_it() {
        let (mut r, mut e) = setup();
        go(&mut r, &mut e, mv(0, 0));
        // 100 -> 600: inside, at 100 px from the region's left edge
        let Routed::Region(rec) = go(&mut r, &mut e, mv(500, 0)) else { panic!() };
        assert_eq!(rec[0], kind::ABS);
        assert_eq!(u16::from_le_bytes([rec[4], rec[5]]), 100);
        assert_eq!(u16::from_le_bytes([rec[6], rec[7]]), 100);
    }

    #[test]
    fn a_press_inside_holds_the_pointer_until_release() {
        let (mut r, mut e) = setup();
        go(&mut r, &mut e, mv(0, 0));
        go(&mut r, &mut e, mv(500, 0)); // at 600
        let down = PointerEvent::Button { button: Button::Left, down: true };
        assert!(matches!(go(&mut r, &mut e, down), Routed::Region(_)));
        // dragged out to 300: still the region's, clamped to its edge
        let Routed::Region(rec) = go(&mut r, &mut e, mv(200, 0)) else { panic!() };
        assert_eq!(u16::from_le_bytes([rec[4], rec[5]]), 0);
        let up = PointerEvent::Button { button: Button::Left, down: false };
        assert!(matches!(go(&mut r, &mut e, up), Routed::Region(_)));
        // released: the console's again, and the region is told once
        assert!(matches!(go(&mut r, &mut e, mv(190, 0)), Routed::Console(_)));
        assert!(r.take_leave());
        assert!(!r.take_leave());
        assert!(matches!(go(&mut r, &mut e, mv(180, 0)), Routed::Console(_)));
        assert!(!r.take_leave());
    }

    #[test]
    fn wheel_follows_the_pointer() {
        let (mut r, mut e) = setup();
        let wheel = PointerEvent::Wheel { dx: 0, dy: 1 };
        assert!(matches!(go(&mut r, &mut e, wheel), Routed::Console(_)));
        go(&mut r, &mut e, mv(0, 0));
        go(&mut r, &mut e, mv(500, 0));
        assert!(matches!(go(&mut r, &mut e, wheel), Routed::Region(_)));
    }
}
