//! `vol`: the speaker volume through `/dev/mixer`. The lib header has the usage.
#![no_std]
#![no_main]

use libakuma::{close, eprint, exit, open, open_flags, print, syscall, write_fd};
use vol::{Command, Control, DEV, USAGE, both, line, parse, split, target};

fn fail(msg: &str) -> ! {
    eprint("vol: ");
    eprint(msg);
    eprint("\n");
    exit(1);
}

/// `ioctl(fd, request, &mut value)`: the mixer reads and writes the `int` in place.
fn mixer(fd: i32, request: u32, value: &mut i32) -> bool {
    let Ok(fd) = u64::try_from(fd) else { return false };
    let r = syscall(libakuma::syscall::IOCTL, fd, u64::from(request), core::ptr::from_mut(value) as u64, 0, 0, 0);
    r.cast_signed() >= 0
}

fn read(fd: i32, c: Control) -> i32 {
    let mut v = 0;
    if !mixer(fd, c.read_request(), &mut v) {
        fail("cannot read the mixer");
    }
    v
}

#[unsafe(no_mangle)]
pub extern "C" fn main() {
    let mut buf: [&str; 3] = [""; 3];
    let n = libakuma::argc().saturating_sub(1) as usize;
    if n > buf.len() {
        print(USAGE);
        exit(2);
    }
    for (i, slot) in (1u32..).zip(buf.iter_mut().take(n)) {
        *slot = libakuma::arg(i).unwrap_or("");
    }
    let Ok(cmd) = parse(&buf[..n]) else {
        print(USAGE);
        exit(2);
    };
    let fd = open(DEV, open_flags::O_RDONLY | open_flags::O_CLOEXEC);
    if fd < 0 {
        fail("no /dev/mixer: the kernel needs the `sound` feature and a sound card");
    }
    if let Command::Change(c, change) = cmd {
        let (left, _) = split(read(fd, c));
        let mut v = both(target(change, left));
        if !mixer(fd, c.write_request(), &mut v) {
            fail("cannot set the mixer");
        }
    }
    let mut out = [0u8; 32];
    for c in Control::ALL {
        let n = line(c, read(fd, c), &mut out);
        write_fd(1, &out[..n]);
    }
    close(fd);
    exit(0);
}
