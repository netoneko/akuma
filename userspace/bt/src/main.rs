// SPDX-License-Identifier: BSD-2-Clause
//! `bt` — Akuma's Bluetooth headphones manager.
//!
//! ```text
//! bt status                    the controller, the link, the stream
//! bt scan [secs]               look for headphones (10-60 s, default 10)
//! bt pair <AA:BB:..> [name]    pair (Just Works) and save /etc/bt/<name>
//! bt list                      paired headphones (never the key)
//! bt connect [name]            connect to paired headphones (default: the last ones)
//! bt disconnect                drop the link; stop reconnecting until `connect`
//! bt forget <name>             delete the pairing
//! bt play <file.wav | ->       play a 16-bit WAV file (or s16le 44.1 kHz stereo on stdin)
//! bt tone [secs]               play a 440 Hz tone (default 3 s)
//! bt auto                      the herd service: owns the controller
//! ```
//!
//! `bt auto` is the only owner of the controller (`socket(AF_BLUETOOTH,
//! SOCK_RAW, BTPROTO_HCI)` on the HCI user channel is exclusive); every other
//! command is a client of it over the abstract Unix socket `akuma.bt`
//! ([`bt::ctl`]). Only headphones are supported: A2DP source, SBC, nothing else.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::boxed::Box;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use bt::bond::{self, Bond};
use bt::ctl::{self, Request};
use bt::headset::{Headset, Notice, PCM_SAMPLES};
use bt::pcm::{Convert, parse_wav};
use bt::text::{self, AddrText, Kind, Name};
use bt_core::Instant;
use libakuma::{
    sleep_ms,
    PollFd, arg, argc, chmod, close, exit, mkdir_p, open, open_flags, poll, print, read, read_dir, rename, socket,
    syscall, unlink, uptime, write,
};

const AF_UNIX: i32 = 1;
const AF_BLUETOOTH: i32 = 31;
const SOCK_STREAM: i32 = 1;
const SOCK_RAW: i32 = 3;
const SOCK_NONBLOCK: i32 = 0o4000;
const SOCK_CLOEXEC: i32 = 0o2000000;
const BTPROTO_HCI: i32 = 1;
const HCI_CHANNEL_USER: u16 = 1;
const EAGAIN: isize = -11;
const POLLIN: i16 = 0x001;
const POLLHUP: i16 = 0x010;
/// The local name headphones show for us.
const LOCAL_NAME: &str = "Akuma";
/// How long a client waits for `pair`/`connect` to finish.
const LINK_WAIT_US: u64 = 60_000_000;

fn out(s: &str) {
    print(s);
}

fn fail(s: &str) -> ! {
    out("bt: ");
    out(s);
    out("\n");
    exit(1)
}

fn usage() -> ! {
    out("usage: bt status | scan [secs] | pair <AA:BB:CC:DD:EE:FF> [name] | list |\n");
    out("          connect [name] | disconnect | forget <name> | play <file.wav|-> | tone [secs] | auto\n");
    exit(2)
}

fn now() -> Instant {
    Instant::from_micros(uptime())
}

// ---------------------------------------------------------------- files

fn read_file(path: &str) -> Option<String> {
    let fd = open(path, open_flags::O_RDONLY);
    if fd < 0 {
        return None;
    }
    let mut bytes = Vec::new();
    let mut buf = [0u8; 512];
    loop {
        let n = read(fd, &mut buf);
        if n <= 0 {
            break;
        }
        bytes.extend_from_slice(&buf[..n as usize]);
    }
    close(fd);
    String::from_utf8(bytes).ok()
}

/// Replace `path` with `text`, mode 0600, through a temporary file.
fn write_private(path: &str, text: &str) -> Result<(), String> {
    if !mkdir_p(bond::DIR) || chmod(bond::DIR, 0o700) < 0 {
        return Err(format!("cannot create {} root-only", bond::DIR));
    }
    let tmp = format!("{path}.tmp");
    unlink(&tmp);
    let fd = open(&tmp, open_flags::O_WRONLY | open_flags::O_CREAT | open_flags::O_TRUNC);
    if fd < 0 {
        return Err(format!("{tmp}: cannot create ({fd})"));
    }
    if chmod(&tmp, 0o600) < 0 {
        close(fd);
        unlink(&tmp);
        return Err(format!("{tmp}: cannot make it root-only"));
    }
    let w = write(fd, text.as_bytes());
    close(fd);
    if w < 0 || w as usize != text.len() || rename(&tmp, path) < 0 {
        unlink(&tmp);
        return Err(format!("{path}: write failed"));
    }
    Ok(())
}

/// Every parseable bond, by name.
fn bonds() -> Vec<(String, Bond)> {
    let mut v = Vec::new();
    let Some(dir) = read_dir(bond::DIR) else { return v };
    for e in dir {
        if e.is_dir || !text::valid_name(&e.name) {
            continue;
        }
        if let Some(b) = read_file(&format!("{}/{}", bond::DIR, e.name)).and_then(|t| bond::parse(&t)) {
            v.push((e.name, b));
        }
    }
    v.sort_by(|a, b| a.0.cmp(&b.0));
    v
}

fn last() -> Option<String> {
    read_file(bond::LAST).map(|s| String::from(s.trim())).filter(|s| text::valid_name(s))
}

fn set_last(name: &str) {
    let _ = write_private(bond::LAST, name);
}

fn save_bond(name: &str, b: &Bond) -> Result<(), String> {
    let mut s = String::new();
    let _ = bond::format(b, &mut s);
    write_private(&format!("{}/{name}", bond::DIR), &s)
}

// ---------------------------------------------------------------- sockets

fn unix_addr(name: &[u8]) -> ([u8; 110], u64) {
    let mut a = [0u8; 110];
    a[..2].copy_from_slice(&(AF_UNIX as u16).to_ne_bytes());
    a[3..3 + name.len()].copy_from_slice(name);
    (a, (3 + name.len()) as u64)
}

fn write_all(fd: i32, mut b: &[u8]) -> bool {
    while !b.is_empty() {
        let n = write(fd, b);
        if n == EAGAIN {
            let mut p = [PollFd { fd, events: 0x004, revents: 0 }];
            poll(&mut p, 1000);
            continue;
        }
        if n <= 0 {
            return false;
        }
        b = &b[n as usize..];
    }
    true
}

/// Connect to `bt auto`, send `line`, and return the connected fd.
fn request(line: &str) -> i32 {
    let fd = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    if fd < 0 {
        fail("cannot open a Unix socket");
    }
    let (a, len) = unix_addr(ctl::SOCKET);
    if (syscall(syscall::CONNECT, fd as u64, a.as_ptr() as u64, len, 0, 0, 0) as i64) < 0 {
        fail("the bt service is not running (herd enable bt, or bt auto)");
    }
    if !write_all(fd, line.as_bytes()) || !write_all(fd, b"\n") {
        fail("the bt service hung up");
    }
    fd
}

/// Print the service's reply lines; return whether it ended with `ok`.
fn relay(fd: i32) -> bool {
    match try_relay(fd) {
        Ok(()) => true,
        Err(e) => {
            out("bt:");
            out(&e);
            out("\n");
            false
        }
    }
}

/// Print the service's lines until its final one; `Err` carries an error's text.
fn try_relay(fd: i32) -> Result<(), String> {
    let mut pending: Vec<u8> = Vec::new();
    let mut buf = [0u8; 512];
    loop {
        let n = read(fd, &mut buf);
        if n <= 0 {
            return Err(String::from(" the bt service hung up"));
        }
        pending.extend_from_slice(&buf[..n as usize]);
        while let Some(i) = pending.iter().position(|&c| c == b'\n') {
            let line: Vec<u8> = pending.drain(..=i).collect();
            let line = core::str::from_utf8(&line[..i]).unwrap_or("");
            if line == "ok" {
                return Ok(());
            }
            if let Some(e) = line.strip_prefix("error") {
                return Err(String::from(e));
            }
            out(line);
            out("\n");
        }
    }
}

/// Headphones are connected (the stream may still be coming up).
fn connected() -> bool {
    let fd = request("status");
    let mut text = Vec::new();
    let mut buf = [0u8; 256];
    loop {
        let n = read(fd, &mut buf);
        if n <= 0 {
            break;
        }
        text.extend_from_slice(&buf[..n as usize]);
        if text.ends_with(b"ok\n") || text.windows(6).any(|w| w == b"error ") {
            break;
        }
    }
    close(fd);
    text.starts_with(b"connected") || text.windows(10).any(|w| w == b"\nconnected")
}

fn simple(line: &str) -> ! {
    let fd = request(line);
    let ok = relay(fd);
    close(fd);
    exit(if ok { 0 } else { 1 })
}

// ---------------------------------------------------------------- client commands

fn cmd_list() {
    let all = bonds();
    if all.is_empty() {
        out("no paired headphones (bt scan, then bt pair <address>)\n");
        return;
    }
    let l = last();
    for (name, b) in all {
        let mark = if l.as_deref() == Some(name.as_str()) { '*' } else { ' ' };
        let auto = if b.autoconnect { "" } else { "  (no autoconnect)" };
        out(&format!(" {mark} {name:<24} {}{auto}\n", AddrText(b.addr)));
    }
}

fn resolve(name: Option<&str>) -> (String, Bond) {
    let all = bonds();
    let want = match name {
        Some(n) => String::from(n),
        None => match last() {
            Some(n) => n,
            None if all.len() == 1 => all[0].0.clone(),
            None => fail("which headphones? (bt list)"),
        },
    };
    all.into_iter()
        .find(|(n, _)| *n == want)
        .unwrap_or_else(|| fail(&format!("no paired headphones called {want} (bt list)")))
}

fn cmd_pair() -> ! {
    let addr = arg(2).and_then(text::parse_addr).unwrap_or_else(|| usage());
    let mut derived = Name::default();
    text::name_for(None, addr, &mut derived);
    let name = arg(3).unwrap_or(derived.as_str());
    if !text::valid_name(name) {
        fail("a name is 1-64 of A-Z a-z 0-9 . _ - and does not start with a dot");
    }
    out("Put the headphones in pairing mode.\n");
    simple(&format!("pair {} {name}", AddrText(addr)))
}

fn cmd_connect() -> ! {
    let (name, b) = resolve(arg(2));
    set_last(&name);
    simple(&format!("connect {}", AddrText(b.addr)))
}

fn cmd_forget() -> ! {
    let name = arg(2).unwrap_or_else(|| usage());
    if !text::valid_name(name) || unlink(&format!("{}/{name}", bond::DIR)) < 0 {
        fail(&format!("no paired headphones called {name}"));
    }
    if last().as_deref() == Some(name) {
        unlink(bond::LAST);
    }
    out(&format!("forgot {name}\n"));
    simple("reload")
}

/// Stream PCM from `fd` after the header (`skip` bytes already consumed).
fn stream(rate: u32, channels: u8, mut next: impl FnMut(&mut [u8]) -> usize) -> ! {
    // Headphones that just connected need a few seconds of A2DP setup before
    // the stream exists: wait for it rather than fail (`bt pair x && bt tone`).
    let mut tries = 0;
    let s = loop {
        let s = request(&format!("play {rate} {channels}"));
        match try_relay(s) {
            Ok(()) => break s,
            Err(e) if e.contains("no headphones streaming") && tries < 15 && connected() => {
                close(s);
                tries += 1;
                sleep_ms(1_000);
            }
            Err(e) => {
                out("bt:");
                out(&e);
                out("\n");
                exit(1);
            }
        }
    };
    let mut buf = vec![0u8; 16 * 1024];
    loop {
        let n = next(&mut buf);
        if n == 0 || !write_all(s, &buf[..n]) {
            break;
        }
    }
    close(s);
    exit(0)
}

fn cmd_play() -> ! {
    let path = arg(2).unwrap_or_else(|| usage());
    if path == "-" {
        stream(44_100, 2, |b| read(0, b).max(0) as usize);
    }
    let fd = open(path, open_flags::O_RDONLY);
    if fd < 0 {
        fail(&format!("{path}: cannot open ({fd})"));
    }
    let mut head = vec![0u8; 4096];
    let mut got = 0;
    while got < head.len() {
        let n = read(fd, &mut head[got..]);
        if n <= 0 {
            break;
        }
        got += n as usize;
    }
    let w = parse_wav(&head[..got]).unwrap_or_else(|e| fail(&format!("{path}: {e}")));
    out(&format!("{path}: {} Hz, {} channel(s)\n", w.rate, w.channels));
    let mut left = w.data_len as usize;
    let mut pre: Vec<u8> = head[w.data_at.min(got)..got].to_vec();
    pre.truncate(left);
    let mut pre_at = 0;
    stream(w.rate, w.channels, move |b| {
        if pre_at < pre.len() {
            let n = (pre.len() - pre_at).min(b.len());
            b[..n].copy_from_slice(&pre[pre_at..pre_at + n]);
            pre_at += n;
            left -= n;
            return n;
        }
        if left == 0 {
            return 0;
        }
        let cap = left.min(b.len());
        let n = read(fd, &mut b[..cap]).max(0) as usize;
        left -= n;
        n
    })
}

/// A 440 Hz sine, from a quarter-wave table built with a Taylor series (no libm).
fn cmd_tone() -> ! {
    let secs: u32 = arg(2).and_then(|s| s.parse().ok()).filter(|s| (1..=600).contains(s)).unwrap_or(3);
    const RATE: u32 = 44_100;
    const HZ: u32 = 440;
    let mut table = [0i16; 256];
    for (i, t) in table.iter_mut().enumerate() {
        let x = (i as f64) * core::f64::consts::FRAC_PI_2 / 256.0;
        let x2 = x * x;
        let s = x * (1.0 - x2 / 6.0 * (1.0 - x2 / 20.0 * (1.0 - x2 / 42.0)));
        *t = (s * 8000.0) as i16;
    }
    let sine = move |phase: u32| -> i16 {
        // phase: 0..1024 per period.
        let q = phase & 1023;
        match q >> 8 {
            0 => table[(q & 255) as usize],
            1 => table[(255 - (q & 255)) as usize],
            2 => -table[(q & 255) as usize],
            _ => -table[(255 - (q & 255)) as usize],
        }
    };
    let total = RATE * secs;
    let mut n = 0u32;
    stream(RATE, 2, move |b| {
        let mut i = 0;
        while i + 4 <= b.len() && n < total {
            let phase = (u64::from(n) * u64::from(HZ) * 1024 / u64::from(RATE)) as u32;
            let v = sine(phase).to_le_bytes();
            b[i..i + 2].copy_from_slice(&v);
            b[i + 2..i + 4].copy_from_slice(&v);
            i += 4;
            n += 1;
        }
        i
    })
}

// ---------------------------------------------------------------- the service

struct Client {
    fd: i32,
    line: Vec<u8>,
    state: Wait,
    deadline: u64,
}

#[derive(Clone, PartialEq, Eq)]
enum Wait {
    /// Reading the request line.
    Request,
    Scan,
    /// `pair`/`connect`: until the link is secure (and, for `connect`, streaming).
    Link { addr: text::Addr, name: Option<String>, secure: bool },
    Done,
}

struct Player {
    fd: i32,
    conv: Convert,
    /// Input bytes read but not yet converted (a partial frame, or more than
    /// the encoder wanted).
    held: Vec<u8>,
    eof: bool,
}

struct Service {
    hci: i32,
    hs: Headset,
    clients: Vec<Client>,
    player: Option<Player>,
    /// Names promised by `pair` requests, by address.
    pair_names: Vec<(text::Addr, String)>,
    scratch: Vec<i16>,
    /// The scan in progress, one entry per address: a device answers an
    /// inquiry more than once, often without its name the first time.
    found: Vec<(text::Addr, u32, Option<i8>, Option<String>)>,
    /// The mixer's output ([`ctl::DSP`] holding the tap) while the headphones stream.
    tap: Option<Player>,
    /// [`ctl::PCM_FIFO`], open for reading, when it could be made.
    fifo: Option<Player>,
    /// The FIFO's writer is sending audio (set by data, cleared at its EOF).
    fifo_live: bool,
}

fn reply(fd: i32, line: &str) {
    let _ = write_all(fd, line.as_bytes()) && write_all(fd, b"\n");
}

fn open_controller() -> Result<i32, String> {
    let fd = socket(AF_BLUETOOTH, SOCK_RAW | SOCK_NONBLOCK | SOCK_CLOEXEC, BTPROTO_HCI);
    if fd < 0 {
        return Err(format!("no Bluetooth support in this kernel ({fd})"));
    }
    let mut a = [0u8; 6];
    a[..2].copy_from_slice(&(AF_BLUETOOTH as u16).to_ne_bytes());
    a[4..6].copy_from_slice(&HCI_CHANNEL_USER.to_ne_bytes());
    let r = syscall(syscall::BIND, fd as u64, a.as_ptr() as u64, 6, 0, 0, 0) as i64;
    if r < 0 {
        close(fd);
        return Err(match r {
            -19 => String::from("no Bluetooth controller (boot with `bt` on the command line)"),
            -16 => String::from("the controller is in use by another program"),
            _ => format!("cannot bind the controller ({r})"),
        });
    }
    Ok(fd)
}

fn log(s: &str) {
    out("bt: ");
    out(s);
    out("\n");
}

impl Service {
    fn load_bonds(&mut self) {
        self.hs.clear_bonds();
        for (_, b) in bonds() {
            self.hs.add_bond(b.addr, b.key, b.key_type);
        }
    }

    fn status(&self, fd: i32) {
        if !self.hs.ready() {
            reply(fd, "controller: starting");
        }
        match (self.hs.link(), self.hs.target()) {
            (Some(a), _) => reply(fd, &format!("connected: {}{}", AddrText(a), self.name_of(a))),
            (None, Some(a)) => reply(fd, &format!("not connected (will reconnect to {}{})", AddrText(a), self.name_of(a))),
            (None, None) => reply(fd, "not connected"),
        }
        match (self.hs.streaming(), self.hs.format()) {
            (true, Some((r, c))) => reply(fd, &format!("stream: SBC {r} Hz, {c} channel(s){}", if self.player.is_some() { ", playing" } else if self.tap.is_some() { ", playing the mixer (/dev/dsp)" } else if self.fifo_live { ", playing from /run/bt.pcm" } else { ", silent" })),
            _ => reply(fd, "stream: none"),
        }
        reply(fd, "ok");
    }

    fn name_of(&self, a: text::Addr) -> String {
        bonds().into_iter().find(|(_, b)| b.addr == a).map(|(n, _)| format!(" ({n})")).unwrap_or_default()
    }

    fn on_request(&mut self, i: usize, now: Instant) {
        let line = String::from_utf8_lossy(&self.clients[i].line).into_owned();
        let fd = self.clients[i].fd;
        let Some(req) = ctl::parse(line.trim_end()) else {
            reply(fd, "error bad request");
            self.clients[i].state = Wait::Done;
            return;
        };
        let wait = match req {
            Request::Status => {
                self.status(fd);
                Wait::Done
            }
            Request::Scan { secs } => {
                self.found.clear();
                self.hs.scan(secs);
                self.clients[i].deadline = uptime() + u64::from(secs) * 1_000_000 + 10_000_000;
                Wait::Scan
            }
            Request::Pair { addr, name } => {
                self.pair_names.retain(|(a, _)| *a != addr);
                self.pair_names.push((addr, String::from(name)));
                self.hs.connect(now, addr);
                self.clients[i].deadline = uptime() + LINK_WAIT_US;
                reply(fd, &format!("connecting to {}", AddrText(addr)));
                Wait::Link { addr, name: Some(String::from(name)), secure: false }
            }
            Request::Connect { addr } => {
                self.hs.connect(now, addr);
                self.clients[i].deadline = uptime() + LINK_WAIT_US;
                if self.hs.link() == Some(addr) && self.hs.streaming() {
                    reply(fd, "already connected");
                    reply(fd, "ok");
                    Wait::Done
                } else {
                    reply(fd, &format!("connecting to {}", AddrText(addr)));
                    Wait::Link { addr, name: None, secure: false }
                }
            }
            Request::Disconnect => {
                self.hs.disconnect(now);
                reply(fd, "ok");
                Wait::Done
            }
            Request::Reload => {
                self.load_bonds();
                if let Some(a) = self.hs.link()
                    && !bonds().iter().any(|(_, b)| b.addr == a)
                {
                    self.hs.disconnect(now);
                }
                reply(fd, "ok");
                Wait::Done
            }
            Request::Play { rate, channels } => {
                match (self.player.is_some(), self.hs.streaming(), self.hs.format()) {
                    (true, ..) => reply(fd, "error something else is playing"),
                    (_, true, Some((r, c))) => {
                        reply(fd, "ok");
                        self.player = Some(Player {
                            fd,
                            conv: Convert::new(rate, channels, r, c),
                            held: Vec::new(),
                            eof: false,
                        });
                        self.clients.remove(i);
                        return;
                    }
                    _ => reply(fd, "error no headphones streaming (bt connect)"),
                }
                Wait::Done
            }
        };
        self.clients[i].state = wait;
    }

    fn on_notice(&mut self, n: Notice) {
        match &n {
            Notice::Ready { addr } => log(&format!("controller ready, {}", AddrText(*addr))),
            Notice::InitFailed { status } => log(&format!("controller init failed (0x{status:02x})")),
            Notice::Found { addr, cod, rssi, name } => match self.found.iter_mut().find(|f| f.0 == *addr) {
                Some(f) => {
                    if f.1 == 0 {
                        f.1 = *cod;
                    }
                    if rssi.is_some() && (f.2.is_none() || *rssi > f.2) {
                        f.2 = *rssi;
                    }
                    if f.3.is_none() {
                        f.3.clone_from(name);
                    }
                }
                None => self.found.push((*addr, *cod, *rssi, name.clone())),
            },
            Notice::ScanDone => {
                for (addr, cod, rssi, name) in &self.found {
                    let kind = match text::kind(*cod) {
                        Kind::Headphones => "headphones",
                        Kind::Speaker => "speaker",
                        Kind::Other if *cod == 0 => "",
                        Kind::Other => "other",
                    };
                    let rssi = rssi.map(|r| format!("{r} dBm")).unwrap_or_default();
                    let line = format!("{}  {kind:<10} {rssi:>8}  {}", AddrText(*addr), name.as_deref().unwrap_or(""));
                    for c in self.clients.iter().filter(|c| c.state == Wait::Scan) {
                        reply(c.fd, &line);
                    }
                }
                for c in self.clients.iter_mut().filter(|c| c.state == Wait::Scan) {
                    reply(c.fd, "ok");
                    c.state = Wait::Done;
                }
            }
            Notice::Paired { addr, key, key_type } => {
                let name = self
                    .pair_names
                    .iter()
                    .find(|(a, _)| a == addr)
                    .map(|(_, n)| n.clone())
                    .or_else(|| bonds().into_iter().find(|(_, b)| b.addr == *addr).map(|(n, _)| n))
                    .unwrap_or_else(|| {
                        let mut n = Name::default();
                        text::name_for(None, *addr, &mut n);
                        String::from(n.as_str())
                    });
                let b = Bond { addr: *addr, key: *key, key_type: Some(*key_type), autoconnect: true };
                match save_bond(&name, &b) {
                    Ok(()) => {
                        set_last(&name);
                        log(&format!("paired with {} as {name}", AddrText(*addr)));
                    }
                    Err(e) => log(&e),
                }
                self.hs.add_bond(*addr, *key, Some(*key_type));
                self.pair_names.retain(|(a, _)| a != addr);
            }
            Notice::KeyRejected { addr } => {
                log(&format!("{} no longer accepts our pairing; pair it again (bt pair)", AddrText(*addr)))
            }
            Notice::Connected { addr } => log(&format!("connected to {}", AddrText(*addr))),
            Notice::Secure { addr } => log(&format!("link to {} authenticated and encrypted", AddrText(*addr))),
            Notice::ConnectFailed { addr, status } => {
                log(&format!("connecting to {} failed (0x{status:02x})", AddrText(*addr)))
            }
            Notice::Streaming { rate, channels, bitpool } => {
                log(&format!("streaming SBC {rate} Hz, {channels} channel(s), bitpool {bitpool}"));
                // The format may have changed under a player.
                if let Some(p) = self.player.take() {
                    close(p.fd);
                }
                if let Some(f) = self.fifo.as_mut() {
                    f.conv = Convert::new(ctl::PCM_FIFO_RATE, ctl::PCM_FIFO_CHANNELS, *rate, *channels);
                    f.held.clear();
                }
                // Take the mixer's output for the headphones.
                if let Some(t) = self.tap.take() {
                    close(t.fd);
                }
                self.tap = open_tap(*rate, *channels);
            }
            Notice::Suspended => {
                log("stream suspended");
                self.release_tap();
            }
            Notice::Disconnected { addr, reason } => {
                log(&format!("disconnected from {} (0x{reason:02x})", AddrText(*addr)));
                if let Some(p) = self.player.take() {
                    close(p.fd);
                }
                self.release_tap();
            }
            Notice::Underrun { frames } => log(&format!("{frames} frame(s) of PCM underrun")),
            Notice::Error(e) => log(e),
        }
        // Answer `pair`/`connect` clients.
        for c in &mut self.clients {
            let Wait::Link { addr, name, secure } = &mut c.state else { continue };
            match &n {
                Notice::Secure { addr: a } if a == addr => {
                    *secure = true;
                    if let Some(name) = name {
                        reply(c.fd, &format!("paired and connected; saved as {name}"));
                        reply(c.fd, "ok");
                        c.state = Wait::Done;
                    } else {
                        reply(c.fd, "connected");
                    }
                }
                Notice::Streaming { rate, channels, .. } if *secure => {
                    reply(c.fd, &format!("streaming {rate} Hz, {channels} channel(s)"));
                    reply(c.fd, "ok");
                    c.state = Wait::Done;
                }
                Notice::ConnectFailed { addr: a, status } if a == addr => {
                    reply(c.fd, &format!("error cannot reach {} (0x{status:02x}); is it on and in range?", AddrText(*a)));
                    c.state = Wait::Done;
                }
                Notice::KeyRejected { addr: a } if a == addr => {
                    reply(c.fd, "error the headphones refused the pairing");
                    c.state = Wait::Done;
                }
                Notice::Disconnected { addr: a, .. } if a == addr => {
                    reply(c.fd, "error the headphones disconnected");
                    c.state = Wait::Done;
                }
                _ => {}
            }
        }
    }

    /// Give the mixer's output back to the sound card.
    fn release_tap(&mut self) {
        if let Some(t) = self.tap.take() {
            close(t.fd);
            log("sound back on the speakers");
        }
    }

    /// Keep the encoder fed: from `bt play`, else the mixer's tap, else the FIFO,
    /// else silence.
    fn feed(&mut self) {
        let (frames, frame) = self.hs.pcm_wanted();
        if frames == 0 {
            return;
        }
        let want = frames * frame;
        if self.scratch.len() < want {
            self.scratch.resize(want, 0);
        }
        // 0: `bt play`, 1: the mixer's tap, 2: the FIFO.
        let src = if self.player.is_some() { 0 } else if self.tap.is_some() { 1 } else { 2 };
        let live = src != 0;
        let Some(p) = (match src {
            0 => self.player.as_mut(),
            1 => self.tap.as_mut(),
            _ => self.fifo.as_mut(),
        }) else {
            self.scratch[..want].fill(0);
            self.hs.write_pcm(&self.scratch[..want]);
            return;
        };
        let mut filled = 0;
        let mut buf = [0u8; 4096];
        while filled < want {
            if p.held.is_empty() && !p.eof {
                let n = read(p.fd, &mut buf);
                if n == EAGAIN {
                    break;
                }
                if n <= 0 {
                    p.eof = true;
                    break;
                }
                p.held.extend_from_slice(&buf[..n as usize]);
            }
            let (used, n) = p.conv.run(&p.held, &mut self.scratch[filled..want]);
            p.held.drain(..used);
            filled += n;
            if used == 0 && n == 0 {
                if p.eof {
                    break;
                }
                // A partial frame: read more.
                let n = read(p.fd, &mut buf);
                if n == EAGAIN {
                    break;
                }
                if n <= 0 {
                    p.eof = true;
                    break;
                }
                p.held.extend_from_slice(&buf[..n as usize]);
            }
        }
        // Whole frames only: the encoder takes PCM a frame at a time.
        let whole = filled / frame * frame;
        if whole > 0 {
            self.hs.write_pcm(&self.scratch[..whole]);
        }
        if src == 2 && filled > 0 {
            self.fifo_live = true;
        }
        if p.eof && p.held.len() < 4 {
            close(p.fd);
            match src {
                0 => self.player = None,
                1 => {
                    self.tap = None;
                    log("the mixer's tap closed; sound back on the speakers");
                }
                _ => {
                    self.fifo_live = false;
                    // Its writer closed: open again for the next one.
                    self.fifo = open_fifo();
                }
            }
        } else if filled == 0 && live {
            // Nothing written to the FIFO: keep the stream alive with silence.
            self.scratch[..want].fill(0);
            self.hs.write_pcm(&self.scratch[..want]);
        }
    }

    fn run(&mut self, listener: i32) -> ! {
        let mut pkt = [0u8; 1100];
        loop {
            let t = now();
            if let Some(d) = self.hs.next_deadline()
                && Instant::reached(t, d)
            {
                self.hs.handle_timeout(t);
            }
            let hci = self.hci;
            let mut failed = false;
            self.hs.step(t, &mut |p| {
                if !write_all(hci, p) {
                    failed = true;
                }
            });
            if failed {
                log("the controller refused a packet");
            }
            while let Some(n) = self.hs.poll_notice() {
                self.on_notice(n);
            }
            self.feed();

            // Expire and drop finished clients.
            let up = uptime();
            for c in &mut self.clients {
                if c.state != Wait::Done && c.state != Wait::Request && up > c.deadline {
                    reply(c.fd, "error timed out");
                    c.state = Wait::Done;
                }
            }
            self.clients.retain(|c| {
                if c.state == Wait::Done {
                    close(c.fd);
                    false
                } else {
                    true
                }
            });

            let mut fds: Vec<PollFd> = Vec::with_capacity(3 + self.clients.len());
            fds.push(PollFd { fd: self.hci, events: POLLIN, revents: 0 });
            fds.push(PollFd { fd: listener, events: POLLIN, revents: 0 });
            let source = self.player.as_ref().or(self.tap.as_ref()).or(self.fifo.as_ref()).map_or(-1, |p| p.fd);
            let wants = self.hs.pcm_wanted().0 > 0;
            fds.push(PollFd { fd: if wants { source } else { -1 }, events: POLLIN, revents: 0 });
            for c in &self.clients {
                fds.push(PollFd { fd: c.fd, events: POLLIN, revents: 0 });
            }
            let wait_ms = match self.hs.next_deadline() {
                Some(d) => {
                    let us = d.as_micros().saturating_sub(now().as_micros());
                    (us / 1000).min(1000) as i32
                }
                None => 1000,
            };
            // The encoder wants PCM on its own schedule; do not sleep past it.
            let wait_ms = if self.hs.pcm_wanted().0 > 0 { wait_ms.min(5) } else { wait_ms };
            poll(&mut fds, wait_ms);

            if fds[0].revents & POLLIN != 0 {
                for _ in 0..64 {
                    let n = read(self.hci, &mut pkt);
                    if n <= 0 {
                        break;
                    }
                    self.hs.ingest(now(), &pkt[..n as usize]);
                }
            }
            if fds[1].revents & POLLIN != 0 {
                let fd = libakuma::accept(listener);
                if fd >= 0 {
                    libakuma::set_nonblocking(fd, true);
                    self.clients.push(Client { fd, line: Vec::new(), state: Wait::Request, deadline: uptime() + 5_000_000 });
                }
            }
            let t = now();
            let mut i = 0;
            while i < self.clients.len() {
                let rev = fds.get(3 + i).map_or(0, |f| f.revents);
                let c = &mut self.clients[i];
                if rev & (POLLIN | POLLHUP) != 0 {
                    let mut buf = [0u8; 256];
                    let n = read(c.fd, &mut buf);
                    if n <= 0 && n != EAGAIN {
                        c.state = Wait::Done;
                    } else if n > 0 && c.state == Wait::Request {
                        c.line.extend_from_slice(&buf[..n as usize]);
                        if let Some(end) = c.line.iter().position(|&b| b == b'\n') {
                            c.line.truncate(end);
                            let before = self.clients.len();
                            self.on_request(i, t);
                            if self.clients.len() < before {
                                continue; // became the player
                            }
                        } else if c.line.len() > 200 {
                            c.state = Wait::Done;
                        }
                    }
                }
                i += 1;
            }
        }
    }
}

/// Make and open [`ctl::PCM_FIFO`] without blocking: a nonblocking reader
/// returns at once and reads `EAGAIN` until a writer comes.
/// Open [`ctl::DSP`] and take the mixer's output (`akuma_oss::TAP`), converted to
/// the stream's `rate` and `channels`. `None` (logged) on a kernel without sound or the
/// tap, or when another program holds it; the FIFO is still there.
fn open_tap(rate: u32, channels: u8) -> Option<Player> {
    let fd = open(ctl::DSP, open_flags::O_RDONLY | open_flags::O_NONBLOCK | open_flags::O_CLOEXEC);
    if fd < 0 {
        log(&format!("{}: cannot open ({fd}); only `bt play` and {} play", ctl::DSP, ctl::PCM_FIFO));
        return None;
    }
    let r = syscall(syscall::IOCTL, fd as u64, ctl::DSP_TAP, 0, 0, 0, 0) as i64;
    if r < 0 {
        log(&format!("{}: the mixer refused its output ({r})", ctl::DSP));
        close(fd);
        return None;
    }
    log("sound from the mixer (/dev/dsp) goes to the headphones");
    Some(Player { fd, conv: Convert::new(ctl::DSP_RATE, 2, rate, channels), held: Vec::new(), eof: false })
}

fn open_fifo() -> Option<Player> {
    let _ = mkdir_p("/run");
    let r = libakuma::mkfifo(ctl::PCM_FIFO, 0o666);
    if r < 0 && r != -17 {
        log(&format!("no {} ({r}): only `bt play` can play", ctl::PCM_FIFO));
        return None;
    }
    let fd = open(ctl::PCM_FIFO, open_flags::O_RDONLY | open_flags::O_NONBLOCK | open_flags::O_CLOEXEC);
    if fd < 0 {
        log(&format!("{}: cannot open ({fd})", ctl::PCM_FIFO));
        return None;
    }
    // `F_SETPIPE_SZ` (1031 on both architectures): keep the queue short. A kernel without it
    // leaves the 64 KiB default, which still plays, only with more lag after a seek.
    let granted = syscall(syscall::FCNTL, fd as u64, 1031, ctl::PCM_FIFO_BYTES, 0, 0, 0) as i64;
    if granted < 0 {
        log(&format!("{}: F_SETPIPE_SZ refused ({granted}), keeping the default", ctl::PCM_FIFO));
    }
    Some(Player {
        fd,
        conv: Convert::new(ctl::PCM_FIFO_RATE, ctl::PCM_FIFO_CHANNELS, ctl::PCM_FIFO_RATE, 2),
        held: Vec::new(),
        eof: false,
    })
}

fn cmd_auto() -> ! {
    let listener = socket(AF_UNIX, SOCK_STREAM | SOCK_CLOEXEC, 0);
    let (a, len) = unix_addr(ctl::SOCKET);
    if listener < 0 || (syscall(syscall::BIND, listener as u64, a.as_ptr() as u64, len, 0, 0, 0) as i64) < 0 {
        fail("another bt service is running");
    }
    libakuma::listen(listener, 8);
    let hci = open_controller().unwrap_or_else(|e| fail(&e));
    let pcm: &'static mut [i16] = Box::leak(vec![0i16; PCM_SAMPLES].into_boxed_slice());
    let hs = Headset::new(LOCAL_NAME, pcm, now()).unwrap_or_else(|e| fail(e));
    let mut s = Service { hci, hs, clients: Vec::new(), player: None, pair_names: Vec::new(), scratch: Vec::new(), found: Vec::new(), tap: None, fifo: open_fifo(), fifo_live: false };
    s.load_bonds();
    // Go back to the last headphones (or the only ones), if they auto-connect.
    let all = bonds();
    let pick = last()
        .and_then(|l| all.iter().find(|(n, _)| *n == l).cloned())
        .or_else(|| if all.len() == 1 { all.first().cloned() } else { None });
    if let Some((name, b)) = pick
        && b.autoconnect
    {
        log(&format!("will connect to {name} ({})", AddrText(b.addr)));
        s.hs.connect(now(), b.addr);
    }
    log("running");
    s.run(listener)
}

#[unsafe(no_mangle)]
pub extern "C" fn main() {
    if argc() < 2 {
        usage();
    }
    match arg(1).unwrap_or("") {
        "status" => simple("status"),
        "scan" => {
            let secs: u8 = arg(2).map_or(Some(10), |s| s.parse().ok()).filter(|s| (10..=60).contains(s)).unwrap_or_else(|| usage());
            out("ADDRESS            KIND           RSSI  NAME\n");
            simple(&format!("scan {secs}"))
        }
        "pair" => cmd_pair(),
        "list" => cmd_list(),
        "connect" => cmd_connect(),
        "disconnect" => simple("disconnect"),
        "forget" => cmd_forget(),
        "play" => cmd_play(),
        "tone" => cmd_tone(),
        "auto" => cmd_auto(),
        _ => usage(),
    }
    exit(0)
}
