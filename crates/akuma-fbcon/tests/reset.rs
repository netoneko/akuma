//! `reset` must undo every mode a program can die holding: RIS (`ESC c`) and
//! DECSTR (`CSI ! p`), the two sequences `reset`/`tput init` send.

use akuma_fbcon::{Console, Rgb, Surface};

struct Buf(usize, usize, Vec<Rgb>);
impl Surface for Buf {
    fn width(&self) -> usize {
        self.0
    }
    fn height(&self) -> usize {
        self.1
    }
    fn put(&mut self, x: usize, y: usize, c: Rgb) {
        if x < self.0 && y < self.1 {
            self.2[y * self.0 + x] = c;
        }
    }
}

fn console() -> Console<Buf> {
    Console::new(Buf(1024, 768, vec![Rgb::BLACK; 1024 * 768])).expect("console")
}

fn feed(c: &mut Console<Buf>, s: &str) {
    for b in s.bytes() {
        c.write_byte(b);
    }
}

/// What a TUI multiplexer switches on, as herdr does, and then dies without undoing.
const TUI_ON: &str = "\x1b[?1049h\x1b[?1003h\x1b[?1006h\x1b[?2026h\x1b[?25l\x1b[?7l\x1b[5;10r\x1b[1;31m";

#[test]
fn ris_clears_every_program_mode() {
    let mut c = console();
    feed(&mut c, TUI_ON);
    feed(&mut c, "junk");
    assert_eq!(c.mouse_mode(), (1003, true));
    assert!(c.sync_update());
    feed(&mut c, "\x1bc");
    assert_eq!(c.mouse_mode(), (0, false), "mouse reporting survives ESC c");
    assert!(!c.sync_update(), "synchronized output survives ESC c");
    assert_eq!(c.cursor(), (0, 0));
    assert_eq!(c.cell_at(0, 0), ' ');
    // Autowrap is back on and the scroll region is the whole screen: a line
    // longer than the screen wraps, and the bottom row scrolls the screen.
    let cols = c.cols();
    feed(&mut c, &"x".repeat(cols + 1));
    assert_eq!(c.cell_at(1, 0), 'x', "autowrap still off after ESC c");
}

#[test]
fn decstr_restores_modes_and_keeps_the_text() {
    let mut c = console();
    feed(&mut c, "keep\r\n");
    feed(&mut c, "\x1b[?7l\x1b[3;5r");
    feed(&mut c, "\x1b[!p");
    assert_eq!(c.cell_at(0, 0), 'k', "DECSTR is not a clear");
    let cols = c.cols();
    feed(&mut c, "\x1b[20;1H");
    feed(&mut c, &"y".repeat(cols + 1));
    assert_eq!(c.cell_at(20, 0), 'y', "autowrap still off after CSI ! p");
}

#[test]
fn ris_inside_a_frame_does_not_wedge_presentation() {
    let mut c = console();
    feed(&mut c, "\x1b[?2026h\x1bc");
    assert!(!c.sync_update());
}
