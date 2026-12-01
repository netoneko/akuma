//! What a full-screen TUI's scroll costs the console, in surface writes.
//!
//! `TUI_STREAM=<file> cargo test -p akuma-fbcon --test tui_scroll -- --ignored --nocapture`
//! replays a captured terminal stream (a program's raw output, e.g. from `script -q`, with a
//! line `=====SCROLL=====` inserted where scrolling starts), split at that marker, and prints the pixel writes the scroll
//! phase made. Pixel writes to write-combined video memory are the cost that
//! matters; the host time printed is only for comparison between changes.

use akuma_fbcon::{Console, Rgb, Surface};
use std::fmt::Write;

struct Counting {
    w: usize,
    h: usize,
    writes: usize,
}

impl Surface for Counting {
    fn width(&self) -> usize {
        self.w
    }
    fn height(&self) -> usize {
        self.h
    }
    fn put(&mut self, _: usize, _: usize, _: Rgb) {
        self.writes += 1;
    }
    fn fill(&mut self, _: usize, _: usize, w: usize, h: usize, _: Rgb) {
        self.writes += w * h;
    }
}

#[test]
#[ignore = "needs TUI_STREAM=<captured stream>"]
fn scroll_phase_cost() {
    let path = std::env::var("TUI_STREAM").expect("TUI_STREAM=<file>");
    let data = std::fs::read(path).unwrap();
    let text = String::from_utf8_lossy(&data).into_owned();
    let (pre, post) = text.split_once("=====SCROLL=====").expect("marker");
    let (w, h): (usize, usize) = (
        std::env::var("W").ok().and_then(|v| v.parse().ok()).unwrap_or(1920),
        std::env::var("H").ok().and_then(|v| v.parse().ok()).unwrap_or(1200),
    );
    let mut c = Console::new(Counting { w, h, writes: 0 }).unwrap();
    c.write_str(pre).unwrap();
    let before = c.surface_mut().writes;
    let t = std::time::Instant::now();
    c.write_str(post).unwrap();
    let writes = c.surface_mut().writes - before;
    println!("scroll phase: {} KB in, {} pixel writes ({:.1} MB at 4 B), host {:?}", post.len() / 1024, writes, writes as f64 * 4.0 / 1e6, t.elapsed());
}
