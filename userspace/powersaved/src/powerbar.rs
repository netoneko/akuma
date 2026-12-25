//! powerbar — one status-bar line from `/proc/power` (`powersaved::bar`); herdr runs it.
#![cfg_attr(feature = "akuma", no_std)]
#![cfg_attr(feature = "akuma", no_main)]

#[cfg(not(feature = "akuma"))]
fn main() {
    let text = std::fs::read_to_string("/proc/power").unwrap_or_default();
    let mut out = String::new();
    let _ = powersaved::bar::line(&text, &mut out);
    if !out.is_empty() {
        println!("{out}");
    }
}

#[cfg(feature = "akuma")]
#[unsafe(no_mangle)]
pub extern "C" fn main() {
    use libakuma::{close, open, open_flags, print, read_fd};
    // /proc/power is rendered into a 2 KiB buffer in the kernel; one read takes it whole.
    let mut buf = [0u8; 2048];
    let fd = open("/proc/power", open_flags::O_RDONLY);
    if fd < 0 {
        return;
    }
    let n = read_fd(fd, &mut buf);
    close(fd);
    let Ok(text) = core::str::from_utf8(&buf[..n.max(0) as usize]) else { return };
    let mut line = akuma_line::Line::default();
    let _ = powersaved::bar::line(text, &mut line);
    if !line.as_str().is_empty() {
        print(line.as_str());
        print("\n");
    }
}

/// A fixed buffer for the line: no allocation for a 10-second tick. A line that would not fit
/// stops at the last whole field written before it (`write_str` refuses the rest).
#[cfg(feature = "akuma")]
mod akuma_line {
    pub struct Line {
        buf: [u8; 160],
        len: usize,
    }
    impl Default for Line {
        fn default() -> Self {
            Self { buf: [0; 160], len: 0 }
        }
    }
    impl Line {
        pub fn as_str(&self) -> &str {
            core::str::from_utf8(&self.buf[..self.len]).unwrap_or("")
        }
    }
    impl core::fmt::Write for Line {
        fn write_str(&mut self, s: &str) -> core::fmt::Result {
            let end = self.len + s.len();
            if end > self.buf.len() {
                return Err(core::fmt::Error);
            }
            self.buf[self.len..end].copy_from_slice(s.as_bytes());
            self.len = end;
            Ok(())
        }
    }
}
