//! The owner's **region**: a `/dev/fb0` owner may claim a rectangle of the screen.
//!
//! An Akuma extension, so the console keeps drawing everywhere else (the kiosk
//! compositor in a herdr pane, `proposals/KIOSK_RS_FRAMEBUFFER.md` step 2).
//!
//! `open` still takes the whole screen (the Linux behaviour). Then
//! `ioctl(fd, AKUMA_FBIO_SET_REGION, &[x, y, w, h])` (four `u32`, panel pixels)
//! narrows the claim to that rectangle; `w == 0 || h == 0` widens it back to the
//! whole screen; `x ==` [`HIDDEN`] gives it all back to the console while keeping
//! the device open (a herdr pane in a tab that is not on screen). The console clips every draw and every present to the outside of
//! the region ([`Rect::spans_outside`]); the owner draws only inside it — nothing
//! stops it drawing elsewhere, it just gets overwritten by the next console draw.
//!
//! Not a Linux ioctl: the number is in the fbdev `'F'` space above the range
//! Linux uses (`0x00..=0x20`), so a Linux program never sends it by accident.

use crate::Geometry;

/// `_IOW('F', 0xA0, [u32; 4])`.
pub const AKUMA_FBIO_SET_REGION: u32 = 0x4010_46A0;
/// `x` (or `col`) of a request for [`Region::Hidden`].
pub const HIDDEN: u32 = u32::MAX;

/// Bytes of the request: `x, y, w, h` as little-endian `u32`.
pub const REGION_ARG_SIZE: usize = 16;

/// `_IOWR('F', 0xA1, [u32; 4])`: the same claim given in **console cells**.
///
/// The argument is `col, row, cols, rows` of the kernel console's text grid. The kernel converts
/// with its own grid — origin and cell size, which userspace cannot see — sets
/// the region, and writes the pixel rectangle back over the argument. How a
/// compositor inside a terminal multiplexer's pane (herdr) finds its pixels.
pub const AKUMA_FBIO_SET_REGION_CELLS: u32 = 0xC010_46A1;

/// `_IOW('F', 0xA2, [u64; 2])`: copy the screen **as it is on the glass** into a user buffer.
///
/// The argument is `buf, len`; rows are packed (`width * 4`
/// bytes each, no pitch padding) in the format `FBIOGET_VSCREENINFO` describes,
/// as many whole rows as fit. Returns the bytes written. Allowed on an observer
/// (`O_RDONLY`) descriptor, which owns nothing: a screenshot of the console, an
/// owner's pixels and its region together.
pub const AKUMA_FBIO_READ_SCREEN: u32 = 0x4010_46A2;

/// The console's text grid in pixels: what [`cells_to_rect`] converts with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TextGrid {
    pub origin_x: usize,
    pub origin_y: usize,
    pub cell_w: usize,
    pub cell_h: usize,
    pub cols: usize,
    pub rows: usize,
}

/// A cells request (`col, row, cols, rows`) to the region it asks for: clamped
/// to the grid, then to the screen. `cols == 0 || rows == 0` is [`Region::Whole`];
/// `None` when nothing of it is on the grid.
#[must_use]
pub fn cells_to_rect(arg: &[u8; REGION_ARG_SIZE], grid: &TextGrid, screen: &Geometry) -> Option<Region> {
    let word = |i: usize| u32::from_le_bytes([arg[i * 4], arg[i * 4 + 1], arg[i * 4 + 2], arg[i * 4 + 3]]) as usize;
    let (col, row, cols, rows) = (word(0), word(1), word(2), word(3));
    if col == HIDDEN as usize {
        return Some(Region::Hidden);
    }
    if cols == 0 || rows == 0 {
        return Some(Region::Whole);
    }
    if col >= grid.cols || row >= grid.rows {
        return None;
    }
    let cols = cols.min(grid.cols - col);
    let rows = rows.min(grid.rows - row);
    let x = grid.origin_x.checked_add(col.checked_mul(grid.cell_w)?)?;
    let y = grid.origin_y.checked_add(row.checked_mul(grid.cell_h)?)?;
    let w = cols.checked_mul(grid.cell_w)?.min((screen.width as usize).checked_sub(x)?);
    let h = rows.checked_mul(grid.cell_h)?.min((screen.height as usize).checked_sub(y)?);
    if w == 0 || h == 0 {
        return None;
    }
    Some(Region::Rect(Rect { x: x as u32, y: y as u32, w: w as u32, h: h as u32 }))
}

/// The pixel rectangle written back by [`AKUMA_FBIO_SET_REGION_CELLS`]
/// (`[0, 0, width, height]` for the whole screen).
#[must_use]
pub fn region_bytes(region: Region, screen: &Geometry) -> [u8; REGION_ARG_SIZE] {
    let r = match region {
        Region::Whole => Rect { x: 0, y: 0, w: screen.width, h: screen.height },
        Region::Rect(r) => r,
        Region::Hidden => Rect { x: HIDDEN, y: 0, w: 0, h: 0 },
    };
    let mut b = [0u8; REGION_ARG_SIZE];
    for (i, v) in [r.x, r.y, r.w, r.h].into_iter().enumerate() {
        b[i * 4..i * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
    b
}

/// A rectangle of panel pixels, non-empty and inside the screen.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Rect {
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
}

/// What a `AKUMA_FBIO_SET_REGION` request asks for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Region {
    /// The whole screen: the console is muted (the state after `open`).
    Whole,
    /// Just this rectangle: the console draws outside it.
    Rect(Rect),
    /// Nothing: the owner keeps the device but shows nothing; the console draws
    /// everywhere until the next claim.
    Hidden,
}

/// Decode and check a request against the screen. `None` (`EINVAL`) when the
/// rectangle leaves the screen or its arithmetic overflows.
#[must_use]
pub fn decode(arg: &[u8; REGION_ARG_SIZE], screen: &Geometry) -> Option<Region> {
    let word = |i: usize| u32::from_le_bytes([arg[i * 4], arg[i * 4 + 1], arg[i * 4 + 2], arg[i * 4 + 3]]);
    let r = Rect { x: word(0), y: word(1), w: word(2), h: word(3) };
    if r.x == HIDDEN {
        return Some(Region::Hidden);
    }
    if r.w == 0 || r.h == 0 {
        return Some(Region::Whole);
    }
    let fits = |at: u32, len: u32, max: u32| at.checked_add(len).is_some_and(|end| end <= max);
    (fits(r.x, r.w, screen.width) && fits(r.y, r.h, screen.height)).then_some(Region::Rect(r))
}

impl Rect {
    /// Whether pixel `(x, y)` is inside.
    #[must_use]
    pub const fn contains(&self, x: usize, y: usize) -> bool {
        let (rx, ry) = (self.x as usize, self.y as usize);
        x >= rx && x < rx + self.w as usize && y >= ry && y < ry + self.h as usize
    }

    /// The parts of row `y`'s span `[x0, x1)` outside the rectangle: up to two
    /// half-open spans, an empty one written `(n, n)`. The console draws and
    /// presents only these.
    #[must_use]
    pub const fn spans_outside(&self, y: usize, x0: usize, x1: usize) -> [(usize, usize); 2] {
        let (rx0, ry0) = (self.x as usize, self.y as usize);
        let (rx1, ry1) = (rx0 + self.w as usize, ry0 + self.h as usize);
        if y < ry0 || y >= ry1 || x1 <= rx0 || x0 >= rx1 {
            return [(x0, x1), (x1, x1)];
        }
        let left = if x0 < rx0 { (x0, rx0) } else { (x0, x0) };
        let right = if x1 > rx1 { (rx1, x1) } else { (x1, x1) };
        [left, right]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn g() -> Geometry {
        let c = crate::Channel { pos: 0, len: 8 };
        Geometry { phys: 0, width: 1920, height: 1200, pitch: 7680, bpp: 32, red: c, green: c, blue: c }
    }

    fn arg(v: [u32; 4]) -> [u8; REGION_ARG_SIZE] {
        let mut a = [0u8; REGION_ARG_SIZE];
        for (i, w) in v.iter().enumerate() {
            a[i * 4..i * 4 + 4].copy_from_slice(&w.to_le_bytes());
        }
        a
    }

    #[test]
    fn decode_checks_the_screen() {
        assert_eq!(decode(&arg([0, 0, 0, 0]), &g()), Some(Region::Whole));
        assert_eq!(decode(&arg([5, 5, 0, 10]), &g()), Some(Region::Whole));
        assert_eq!(
            decode(&arg([960, 0, 960, 1200]), &g()),
            Some(Region::Rect(Rect { x: 960, y: 0, w: 960, h: 1200 }))
        );
        assert_eq!(decode(&arg([961, 0, 960, 1200]), &g()), None);
        assert_eq!(decode(&arg([0, 1, 10, 1200]), &g()), None);
        assert_eq!(decode(&arg([u32::MAX - 1, 0, 2, 2]), &g()), None);
    }

    #[test]
    fn cells_convert_with_the_console_grid() {
        // 11x22 cells, a 4x6 margin, 174x54 cells on 1920x1200
        let grid = TextGrid { origin_x: 4, origin_y: 6, cell_w: 11, cell_h: 22, cols: 174, rows: 54 };
        assert_eq!(
            cells_to_rect(&arg([88, 2, 85, 51]), &grid, &g()),
            Some(Region::Rect(Rect { x: 4 + 88 * 11, y: 6 + 44, w: 85 * 11, h: 51 * 22 }))
        );
        // past the grid's right edge: clamped to it
        assert_eq!(
            cells_to_rect(&arg([170, 0, 10, 1]), &grid, &g()),
            Some(Region::Rect(Rect { x: 4 + 170 * 11, y: 6, w: 4 * 11, h: 22 }))
        );
        assert_eq!(cells_to_rect(&arg([174, 0, 1, 1]), &grid, &g()), None);
        assert_eq!(cells_to_rect(&arg([0, 0, 0, 3]), &grid, &g()), Some(Region::Whole));
        assert_eq!(region_bytes(Region::Whole, &g()), arg([0, 0, 1920, 1200]));
    }

    #[test]
    fn spans_outside_the_rect() {
        let r = Rect { x: 100, y: 10, w: 50, h: 5 };
        // a row above / below: untouched
        assert_eq!(r.spans_outside(9, 0, 200), [(0, 200), (200, 200)]);
        assert_eq!(r.spans_outside(15, 0, 200), [(0, 200), (200, 200)]);
        // across: both sides
        assert_eq!(r.spans_outside(10, 0, 200), [(0, 100), (150, 200)]);
        // left of it, touching: untouched
        assert_eq!(r.spans_outside(12, 20, 100), [(20, 100), (100, 100)]);
        // overlapping one edge
        assert_eq!(r.spans_outside(12, 120, 180), [(120, 120), (150, 180)]);
        assert_eq!(r.spans_outside(12, 90, 110), [(90, 100), (110, 110)]);
        // inside: nothing
        let [a, b] = r.spans_outside(12, 110, 140);
        assert!(a.0 >= a.1 && b.0 >= b.1);
        assert!(r.contains(100, 10) && r.contains(149, 14));
        assert!(!r.contains(150, 10) && !r.contains(100, 15));
    }

    #[test]
    fn hidden() {
        let mut a = [0u8; REGION_ARG_SIZE];
        a[..4].copy_from_slice(&HIDDEN.to_le_bytes());
        assert_eq!(decode(&a, &g()), Some(Region::Hidden));
        let grid = TextGrid { origin_x: 15, origin_y: 9, cell_w: 11, cell_h: 22, cols: 171, rows: 53 };
        assert_eq!(cells_to_rect(&a, &grid, &g()), Some(Region::Hidden));
        assert_eq!(region_bytes(Region::Hidden, &g())[..4], HIDDEN.to_le_bytes());
    }
}
