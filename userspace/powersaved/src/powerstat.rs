//! powerstat RUN [start_us=N] [end_us=N] [hz=N]
#![cfg_attr(feature = "akuma", no_std)]
#![cfg_attr(feature = "akuma", no_main)]
extern crate alloc;
use alloc::{string::String, vec::Vec};

fn analyze(args: &[String], text: &str) -> Result<String, &'static str> {
    if args.get(1).map(String::as_str) == Some("model") {
        if args.len() != 8 {
            return Err(
                "usage: powerstat RUN model A_START A_END B_START B_END HELD_START HELD_END (microseconds)",
            );
        }
        let mut ranges = [(0, 0); 3];
        for (i, r) in ranges.iter_mut().enumerate() {
            *r = (
                args[2 + i * 2].parse().map_err(|_| "invalid start")?,
                args[3 + i * 2].parse().map_err(|_| "invalid end")?,
            );
        }
        return powersaved::simulator::validation(&powersaved::trace::parse(text)?, ranges);
    }
    let mut start = 0;
    let mut end = u64::MAX;
    let mut hz = 100;
    for arg in &args[1..] {
        let (key, value) = arg.split_once('=').ok_or("expected key=value")?;
        let value = value.parse().map_err(|_| "invalid number")?;
        match key {
            "start_us" => start = value,
            "end_us" => end = value,
            "hz" => hz = value,
            _ => return Err("unknown option"),
        }
    }
    powersaved::trace::report(&powersaved::trace::parse(text)?, start, end, hz)
}

#[cfg(not(feature = "akuma"))]
fn main() {
    let args: Vec<_> = std::env::args().skip(1).collect();
    let result = args
        .first()
        .ok_or("usage: powerstat RUN [start_us=N] [end_us=N] [hz=N]")
        .and_then(|p| std::fs::read_to_string(p).map_err(|_| "cannot read run"))
        .and_then(|text| analyze(&args, &text));
    match result {
        Ok(out) => std::print!("{out}"),
        Err(e) => {
            std::eprintln!("{e}");
            std::process::exit(2);
        }
    }
}

#[cfg(feature = "akuma")]
#[unsafe(no_mangle)]
pub extern "C" fn main() {
    use libakuma::{close, open, open_flags, print, read_fd};
    let args: Vec<String> = (1..libakuma::argc())
        .filter_map(libakuma::arg)
        .map(String::from)
        .collect();
    let result = (|| {
        let path = args
            .first()
            .ok_or("usage: powerstat RUN [start_us=N] [end_us=N] [hz=N]")?;
        let fd = open(path, open_flags::O_RDONLY);
        if fd < 0 {
            return Err("cannot open run");
        }
        let mut data = Vec::new();
        let mut buf = [0u8; 4096];
        let mut failed = false;
        loop {
            let n = read_fd(fd, &mut buf);
            if n < 0 {
                failed = true;
                break;
            }
            if n == 0 {
                break;
            }
            data.extend_from_slice(&buf[..n as usize]);
        }
        close(fd);
        if failed {
            return Err("read failed");
        }
        let text = core::str::from_utf8(&data).map_err(|_| "invalid UTF-8")?;
        analyze(&args, text)
    })();
    match result {
        Ok(out) => print(&out),
        Err(e) => {
            print(e);
            print("\n");
            libakuma::exit(2);
        }
    }
}
