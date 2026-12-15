//! `wifi` — Akuma's wifi manager (`proposals/AKUMA_WIFI_CONTROL.md`).
//!
//! ```text
//! wifi status                     the link, from /dev/wifi0
//! wifi scan                       networks in range (* = known)
//! wifi list                       known networks in /etc/wifi (never the key)
//! wifi add <name> [ssid]          passphrase on stdin -> /etc/wifi/<name> (psk, 0600)
//! wifi add -i                     asks for the network name and password
//! wifi add-open <name> [ssid]     an open network
//! wifi connect [name]             join <name>, or the best known network in range
//! wifi disconnect                 drop the link and pause automatic joins
//! wifi resume                     re-enable automatic joins
//! wifi forget <name>
//! wifi auto                       the herd service: keep the best known network joined
//! ```
//!
//! No supplicant: the kernel does WPA2. This program picks a network and hands
//! the driver one line — `connect wlan0 <ssid-hex> <psk-hex>` — then watches the
//! state the device reports. The pure parts are `lib.rs`, host-tested.

#![no_std]
#![no_main]

extern crate alloc;

use alloc::string::String;
use alloc::vec::Vec;
use alloc::format;

use akuma_wifi::cmd::{self, Command};
use akuma_wifi::status::{Link, ScanResult, Status};
use akuma_wifi::{IfName, Ssid};
use libakuma::{
    arg, argc, chmod, close, exit, mkdir_p, open, open_flags, print, read, read_dir, rename,
    sleep_ms, socket, syscall, unlink, uptime, write,
};
use wifi::{
    AutoProfiles, AutoStep, CONFIG_DIR, LAST_FILE, Network, auto_backoff, choose, last_choice, derive_psk, name_for_ssid, parse_config, printable_ssid, replacing,
    scan_mark, valid_name, valid_passphrase,
};

const OFFLINE: &str = "/etc/wifi/.offline";
const POLL_MS: u64 = 100;
const JOIN_WAIT_US: u64 = 90_000_000;
const SCAN_WAIT_US: u64 = 18_000_000;
const COMMAND_WAIT_US: u64 = 110_000_000;
const COMMAND_LOCK: &[u8] = b"akuma.wifi.command";
const AUTO_LOCK: &[u8] = b"akuma.wifi.auto";
const DEVICE: &str = "/dev/wifi0";
const IFACE: &[u8] = b"wlan0";

fn out(s: &str) {
    print(s);
}

fn fail(s: &str) -> ! {
    out("wifi: ");
    out(s);
    out("\n");
    exit(1)
}

fn usage() -> ! {
    out("usage: wifi status | scan | list | add [-i | <name> [ssid]] | add-open <name> [ssid] |\n");
    out("            connect [name] | disconnect | resume | forget <name> | auto |\n");
    out("            debug [--out PATH] [--seconds N] (default 3, range 0..60)\n");
    out("debug reads state only: no scan, connect, disconnect, DHCP reset or service restart.\n");
    out("It creates one new file (never overwrites), default /var/log/wifi-debug-<uptime-seconds>.txt.\n");
    exit(2)
}

fn iface() -> IfName {
    IfName::new(IFACE).unwrap_or_else(|| fail("bad interface name"))
}

// ---------------------------------------------------------------- device

// An abstract Unix socket releases the lock on close or process exit.
struct ControlLock(i32);

impl Drop for ControlLock {
    fn drop(&mut self) {
        close(self.0);
    }
}

fn try_lock(name: &[u8]) -> Result<Option<ControlLock>, String> {
    const AF_UNIX: i32 = 1;
    const SOCK_STREAM: i32 = 1;
    const EADDRINUSE: i64 = 98;
    let fd = socket(AF_UNIX, SOCK_STREAM, 0);
    if fd < 0 {
        return Err(format!("cannot open Wi-Fi control lock: {fd}"));
    }
    let mut addr = [0u8; 110];
    addr[..2].copy_from_slice(&(AF_UNIX as u16).to_ne_bytes());
    addr[3..3 + name.len()].copy_from_slice(name);
    let result = syscall(syscall::BIND, fd as u64, addr.as_ptr() as u64, (3 + name.len()) as u64, 0, 0, 0) as i64;
    if result == 0 {
        return Ok(Some(ControlLock(fd)));
    }
    close(fd);
    if result == -EADDRINUSE { Ok(None) } else { Err(format!("cannot bind Wi-Fi control lock: {result}")) }
}

fn lock_command() -> ControlLock {
    let deadline = uptime().saturating_add(COMMAND_WAIT_US);
    loop {
        if let Some(lock) = try_lock(COMMAND_LOCK).unwrap_or_else(|e| fail(&e)) {
            return lock;
        }
        if uptime() >= deadline {
            fail("timed out waiting for the current Wi-Fi command");
        }
        sleep_ms(POLL_MS);
    }
}

fn read_status() -> Result<Status, String> {
    let fd = open(DEVICE, open_flags::O_RDONLY);
    if fd == -2 {
        return Err(format!("{DEVICE}: device missing"));
    }
    if fd < 0 {
        return Err(format!("{DEVICE}: open failed ({fd})"));
    }
    let mut text = Vec::with_capacity(4096);
    let mut buf = [0u8; 1024];
    loop {
        let n = read(fd, &mut buf);
        if n < 0 {
            close(fd);
            return Err(format!("{DEVICE}: read failed ({n})"));
        }
        if n == 0 {
            break;
        }
        text.extend_from_slice(&buf[..n as usize]);
    }
    close(fd);
    Status::parse(&text)
        .filter(|status| status.iface == iface())
        .ok_or_else(|| String::from("unreadable status or unexpected interface from the device"))
}

fn send(c: &Command) -> Result<(), String> {
    let mut line = [0u8; 256];
    let n = cmd::write(c, &mut line).ok_or_else(|| String::from("command too long"))?;
    let fd = open(DEVICE, open_flags::O_WRONLY);
    if fd < 0 {
        return Err(format!("{DEVICE}: open failed ({fd})"));
    }
    let r = write(fd, &line[..n]);
    close(fd);
    if r == n as isize {
        Ok(())
    } else if r == -16 {
        Err(format!("{DEVICE}: another Wi-Fi command is in progress"))
    } else {
        Err(format!("{DEVICE}: command write returned {r}, expected {n}"))
    }
}

/// Scan and wait for the result, including firmware cancellation on timeout.
fn scan() -> Result<Status, String> {
    let before = read_status()?.scans;
    send(&Command::Scan { iface: iface() })?;
    let deadline = uptime().saturating_add(SCAN_WAIT_US);
    while uptime() < deadline {
        let s = read_status()?;
        if s.scans != before && s.command_pending != Some(true) {
            return if s.scan_result == Some(ScanResult::Failed) {
                Err(String::from("driver did not complete the scan"))
            } else {
                Ok(s)
            };
        }
        sleep_ms(POLL_MS);
    }
    Err(String::from("scan did not complete within 18 s"))
}

/// Join and wait (up to ~90 s) until connected or failed. A real radio retries
/// a join that times out (the rtw89 station: three whole attempts, each up to
/// ~25 s on a bad channel), so the wait covers all of them.
fn join(n: &Network, mut submitted: impl FnMut(Option<u32>)) -> Result<Status, String> {
    let generation = read_status()?.connects.map(|n| n.wrapping_add(1));
    send(&Command::Connect { iface: iface(), ssid: n.ssid, psk: n.psk, bssid: n.bssid, prefer_5ghz: n.prefer_5ghz })?;
    submitted(generation);

    let deadline = uptime().saturating_add(JOIN_WAIT_US);
    while uptime() < deadline {
        let s = read_status()?;
        if s.command_pending != Some(true) && s.connects == generation && s.ssid == n.ssid
            && (s.link == Link::Failed
                || (s.link == Link::Connected && n.bssid.is_none_or(|bssid| s.bssid == bssid)))
        {
            return Ok(s);
        }
        sleep_ms(POLL_MS);
    }
    Err(String::from("no answer from the driver within 90 s"))
}

// ---------------------------------------------------------------- /etc/wifi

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

/// Every parseable known network; a broken file is reported and skipped.
fn known() -> Vec<Network> {
    let mut v = Vec::new();
    let Some(dir) = read_dir(CONFIG_DIR) else { return v };
    for e in dir {
        if e.is_dir || !valid_name(&e.name) {
            continue;
        }
        let path = format!("{CONFIG_DIR}/{}", e.name);
        match read_file(&path).map(|t| parse_config(&e.name, &t)) {
            Some(Ok(n)) => v.push(n),
            Some(Err(err)) => out(&format!("wifi: {path}: {err:?} — skipped\n")),
            None => out(&format!("wifi: {path}: unreadable — skipped\n")),
        }
    }
    v.sort_by(|a, b| b.priority.cmp(&a.priority).then_with(|| a.name.cmp(&b.name)));
    v
}

fn load(name: &str) -> Network {
    if !valid_name(name) {
        fail("network names are 1-64 of [A-Za-z0-9._-], not starting with a dot");
    }
    let path = format!("{CONFIG_DIR}/{name}");
    let text = read_file(&path).unwrap_or_else(|| fail(&format!("no such network: {path}")));
    parse_config(name, &text).unwrap_or_else(|e| fail(&format!("{path}: {e:?}")))
}

/// Write `/etc/wifi/<name>`, root-only before any byte of the key is in it.
///
/// Written to `.<name>.tmp` (a dot-name, which [`known`] never reads) and
/// renamed over the real file, so a crash or a full disk mid-write leaves the
/// old file intact rather than a truncated one that `wifi auto` then skips as
/// unparseable - which on a box reached over wifi is the box gone.
fn save(n: &Network) {
    if !mkdir_p(CONFIG_DIR) {
        fail(&format!("cannot create {CONFIG_DIR}"));
    }
    if chmod(CONFIG_DIR, 0o700) < 0 {
        fail(&format!("{CONFIG_DIR}: cannot make it root-only; not writing a key into it"));
    }
    let path = format!("{CONFIG_DIR}/{}", n.name);
    let tmp = format!("{CONFIG_DIR}/.{}.tmp", n.name);
    unlink(&tmp);
    let fd = open(&tmp, open_flags::O_WRONLY | open_flags::O_CREAT | open_flags::O_TRUNC);
    if fd < 0 {
        fail(&format!("{tmp}: cannot create ({fd})"));
    }
    if chmod(&tmp, 0o600) < 0 {
        close(fd);
        unlink(&tmp);
        fail(&format!("{tmp}: cannot make it root-only; not writing the key"));
    }
    let text = n.to_config();
    let w = write(fd, text.as_bytes());
    close(fd);
    if w < 0 || w as usize != text.len() {
        unlink(&tmp);
        fail(&format!("{tmp}: write failed ({w})"));
    }
    let r = rename(&tmp, &path);
    if r < 0 {
        unlink(&tmp);
        fail(&format!("{path}: cannot replace it ({r})"));
    }
}

/// Linux `TCGETS`/`TCSETS` (the same numbers on x86_64 and aarch64) and the
/// 36-byte kernel `struct termios` they move: four `u32` flag words, then
/// `c_line` and `c_cc`. `c_lflag` is the fourth word.
const TCGETS: u64 = 0x5401;
const TCSETS: u64 = 0x5402;
const LFLAG_OFFSET: usize = 12;
const ECHO: u32 = 0o10;

/// Turn terminal echo off on stdin, returning the settings to put back, or
/// `None` when stdin is not a terminal (a redirected file needs nothing).
fn echo_off() -> Option<[u8; 36]> {
    let mut saved = [0u8; 36];
    if (syscall(syscall::IOCTL, 0, TCGETS, saved.as_mut_ptr() as u64, 0, 0, 0) as i64) < 0 {
        return None;
    }
    let mut quiet = saved;
    let mut lflag = [0u8; 4];
    lflag.copy_from_slice(&quiet[LFLAG_OFFSET..LFLAG_OFFSET + 4]);
    let lflag = u32::from_ne_bytes(lflag) & !ECHO;
    quiet[LFLAG_OFFSET..LFLAG_OFFSET + 4].copy_from_slice(&lflag.to_ne_bytes());
    if (syscall(syscall::IOCTL, 0, TCSETS, quiet.as_ptr() as u64, 0, 0, 0) as i64) < 0 {
        return None;
    }
    Some(saved)
}

fn echo_restore(saved: Option<[u8; 36]>) {
    if let Some(t) = saved {
        syscall(syscall::IOCTL, 0, TCSETS, t.as_ptr() as u64, 0, 0, 0);
    }
}

// ---------------------------------------------------------------- commands

fn ipv4_text() -> String {
    // The ioctl ABI still calls the single stack interface eth0. The debug
    // heading uses the active NIC name reported by /proc/net/route.
    const SIOCGIFADDR: u64 = 0x8915;
    let fd = socket(2, 2, 0); // AF_INET, SOCK_DGRAM
    if fd < 0 {
        return String::from("IPv4: address unavailable\n");
    }
    let mut ifreq = [0u8; 40];
    ifreq[..4].copy_from_slice(b"eth0");
    let ret = syscall(libakuma::syscall::IOCTL, fd as u64, SIOCGIFADDR, ifreq.as_mut_ptr() as u64, 0, 0, 0);
    close(fd);
    let [a, b, c, d] = [ifreq[20], ifreq[21], ifreq[22], ifreq[23]];
    if ret != 0 {
        String::from("IPv4: address unavailable\n")
    } else if [a, b, c, d] == [0; 4] {
        String::from("IPv4: no address configured\n")
    } else if [a, b] == [169, 254] {
        format!("IPv4: {a}.{b}.{c}.{d} (link-local)\n")
    } else {
        format!("IPv4: {a}.{b}.{c}.{d}\n")
    }
}

fn ipv4_status() { out(&ipv4_text()); }

struct DebugSources;
impl wifi::debug::Sources for DebugSources {
    fn uptime_us(&self) -> u64 { uptime() }
    fn sleep_second(&mut self) { sleep_ms(1000); }
    fn exists(&mut self, path: &str) -> bool { libakuma::fs::exists(path) }
    fn ipv4(&mut self) -> String { ipv4_text() }
    fn profiles(&mut self) -> Result<Vec<String>, String> {
        read_dir(CONFIG_DIR).map(|entries| entries.into_iter().filter(|e| !e.is_dir).map(|e| e.name).collect())
            .ok_or_else(|| String::from("cannot list /etc/wifi"))
    }
    fn read(&mut self, path: &str, limit: usize) -> Result<Vec<u8>, String> {
        let fd = open(path, open_flags::O_RDONLY);
        if fd == -2 { return Err(String::from("source missing (-2)")); }
        if fd < 0 { return Err(format!("open failed ({fd})")); }
        // Logs may span many boots: seek to their bounded tail. Device/proc
        // snapshots are small and must be read until EOF, not via stat's size.
        if path == "/var/log/herd/wifi.log" {
            let end = libakuma::lseek(fd, 0, 2);
            if end < 0 || libakuma::lseek(fd, end.saturating_sub(limit as i64).max(0), 0) < 0 {
                close(fd); return Err(String::from("cannot seek log tail"));
            }
        }
        let mut bytes = Vec::with_capacity(limit);
        let mut buf = [0u8; 4096];
        while bytes.len() < limit {
            let want = buf.len().min(limit - bytes.len());
            let n = read(fd, &mut buf[..want]);
            if n < 0 { close(fd); return Err(format!("read failed ({n})")); }
            if n == 0 { break; }
            let chunk = &buf[..n as usize];
            bytes.extend_from_slice(chunk);
        }
        close(fd);
        Ok(bytes)
    }
    fn kernel_log(&mut self) -> Result<Vec<u8>, String> {
        // Same non-consuming READ_ALL action and buffer size as klogd.
        #[cfg(target_arch = "x86_64")]
        const SYSLOG: u64 = 103;
        #[cfg(target_arch = "aarch64")]
        const SYSLOG: u64 = 116;
        let mut bytes = alloc::vec![0u8; wifi::debug::LIMIT];
        let n = syscall(SYSLOG, 3, bytes.as_mut_ptr() as u64, bytes.len() as u64, 0, 0, 0) as i64;
        if n < 0 { return Err(format!("syslog READ_ALL failed ({n})")); }
        bytes.truncate(n as usize);
        Ok(bytes)
    }
}

fn cmd_debug() {
    let args: Vec<&str> = (2..argc()).filter_map(arg).collect();
    if args.iter().any(|a| matches!(*a, "--help" | "-h")) { usage(); }
    let options = wifi::debug::options(&args).unwrap_or_else(|e| fail(e));
    let default_path = format!("/var/log/wifi-debug-{}.txt", uptime() / 1_000_000);
    let path = options.out.unwrap_or(&default_path);
    if options.out.is_none() && !mkdir_p("/var/log") { fail("cannot create /var/log"); }
    if libakuma::fs::exists(path) { fail("report path already exists; choose a new file"); }
    // O_EXCL prevents --out from overwriting an existing file.
    let fd = open(path, open_flags::O_WRONLY | open_flags::O_CREAT | akuma_syscalls_linux::flags::open::O_EXCL);
    if fd < 0 { fail(&format!("{path}: cannot create new report ({fd})")); }
    if !libakuma::fstat(fd).is_ok_and(|stat| stat.st_mode & 0o170000 == 0o100000) {
        close(fd); fail("report output must be a regular file");
    }
    if chmod(path, 0o600) < 0 { close(fd); unlink(path); fail("cannot make report root-only"); }
    let report = wifi::debug::collect(&mut DebugSources, options.seconds);
    let mut pos = 0;
    while pos < report.len() {
        let n = write(fd, &report.as_bytes()[pos..]);
        if n <= 0 { close(fd); fail(&format!("{path}: incomplete report, write failed ({n})")); }
        pos += n as usize;
    }
    close(fd);
    out(path);
    out("\n");
}

fn print_status(s: &Status) {
    let name = printable_ssid(&s.ssid);
    let line = match s.link {
        Link::NoRadio => format!("{}: no radio\n", s.iface.as_str()),
        Link::Down => format!("{}: down (radio {})\n", s.iface.as_str(), s.radio),
        Link::Scanning => format!("{}: scanning\n", s.iface.as_str()),
        Link::Associating => format!("{}: joining {name} (association or authentication)\n", s.iface.as_str()),
        Link::Connected => format!(
            "{}: connected to {name} ({}), chan {}, {} dBm, {} (radio {})\n",
            s.iface.as_str(),
            mac(&s.bssid),
            s.chan,
            s.signal,
            s.security.name(),
            s.radio
        ),
        Link::Failed => {
            let retry = if s.retry_pending == Some(true) { " (driver will retry)" } else { "" };
            format!("{}: joining {name} failed: {}{retry}\n", s.iface.as_str(), s.error.name())
        }
    };
    out(&line);
    if s.link == Link::Connected && matches!(s.radio, "mt7925" | "rtw89") {
        ipv4_status();
    }
}

fn mac(m: &[u8; 6]) -> String {
    let mut b = [0u8; 17];
    akuma_wifi::hex::encode_mac(m, &mut b);
    String::from(core::str::from_utf8(&b).unwrap_or("?"))
}

fn cmd_scan() {
    let _lock = lock_command();
    let s = scan().unwrap_or_else(|e| fail(&e));
    if s.scan_result == Some(ScanResult::Cached)
        || (s.scan_result.is_none() && s.radio == "mt7925" && s.link == Link::Connected)
    {
        out("Using cached results while associated.\n");
    } else if s.scan_result == Some(ScanResult::Fresh) {
        out("Fresh scan completed.\n");
    } else if s.scan_result == Some(ScanResult::Unverified) {
        out("Scan results available. Firmware completion could not be verified.\n");
    }
    let known = known();
    out("   signal chan security  bssid              ssid\n");
    let mut rows: Vec<_> = s.results().to_vec();
    rows.sort_by_key(|b| core::cmp::Reverse(b.signal));
    for b in rows {
        let mark = scan_mark(&known, &b);
        out(&format!(" {mark} {:>4}  {:>4} {:<9} {} {}\n", b.signal, b.chan, b.security.name(), mac(&b.bssid), printable_ssid(&b.ssid)));
    }
}

fn cmd_list() {
    let known = known();
    if known.is_empty() {
        out(&format!("no known networks ({CONFIG_DIR} is empty)\n"));
        return;
    }
    out("name                 priority auto security ssid\n");
    for n in &known {
        out(&format!(
            "{:<20} {:>8} {:<4} {:<8} {}\n",
            n.name,
            n.priority,
            if n.autoconnect { "yes" } else { "no" },
            if n.psk.is_some() { "psk" } else { "open" },
            printable_ssid(&n.ssid)
        ));
    }
}

/// One line from stdin into `buf`, without the `\n` (or `\r\n`). Stops at EOF
/// or a full buffer. The returned slice borrows `buf`, which the caller wipes.
fn read_line(buf: &mut [u8]) -> &[u8] {
    let mut len = 0;
    while len < buf.len() {
        let n = read(0, &mut buf[len..]);
        if n <= 0 {
            break;
        }
        len += n as usize;
        if buf[..len].contains(&b'\n') {
            break;
        }
    }
    let line = buf[..len].split(|&c| c == b'\n').next().unwrap_or(&[]);
    line.strip_suffix(b"\r").unwrap_or(line)
}

/// Read a passphrase line. On a terminal, echo is off while it is typed, so the
/// passphrase is not left on the screen (or in a console log); `prompt` is
/// shown only then.
fn read_secret(buf: &mut [u8], prompt: &str) -> usize {
    let saved = echo_off();
    if saved.is_some() {
        out(prompt);
    }
    let len = read_line(buf).len();
    echo_restore(saved);
    if saved.is_some() {
        out("\n");
    }
    len
}

/// Write `/etc/wifi/<name>` (keeping what a re-add must keep) and say so.
fn store(name: &str, ssid: Ssid, psk: Option<[u8; 32]>) {
    // Re-adding a network keeps what was set on it (see `wifi::replacing`).
    let path = format!("{CONFIG_DIR}/{name}");
    let old = read_file(&path).and_then(|t| parse_config(name, &t).ok());
    let verb = if old.is_some() { "updated" } else { "added" };
    let kind = if psk.is_some() { "psk" } else { "open" };
    let fresh = Network { name: String::from(name), ssid, psk, priority: 0, autoconnect: true, bssid: None, prefer_5ghz: true };
    save(&replacing(fresh, old.as_ref()));
    out(&format!("{verb} {name} ({path}, {kind})\n"));
}

fn cmd_add(open_net: bool) {
    let name = arg(2).unwrap_or_else(|| usage());
    if !valid_name(name) {
        fail("network names are 1-64 of [A-Za-z0-9._-], not starting with a dot");
    }
    let ssid_text = arg(3).unwrap_or(name);
    let ssid = Ssid::new(ssid_text.as_bytes()).filter(|s| !s.is_empty()).unwrap_or_else(|| fail("an SSID is 1-32 bytes"));
    let psk = if open_net {
        None
    } else {
        // One line on stdin (see `read_secret`).
        let mut buf = [0u8; 128];
        let len = read_secret(&mut buf, "passphrase: ");
        let line = &buf[..len];
        if !valid_passphrase(line) {
            buf.fill(0);
            fail("a WPA2 passphrase is 8-63 printable ASCII characters (one line on stdin)");
        }
        let k = derive_psk(line, ssid.as_bytes());
        buf.fill(0);
        Some(k)
    };
    store(name, ssid, psk);
}

/// `wifi add -i`: ask for the network name and the password, then write the
/// same file `wifi add` / `wifi add-open` would. The name is the SSID — any
/// bytes, UTF-8 included — and the file is named from it by `name_for_ssid`
/// (the SSID itself when that is a safe file name, else a slug plus a hash), and
/// the name is printed so `wifi connect <name>` / `wifi forget <name>` can be
/// typed. An empty password means an open network.
fn cmd_add_interactive() {
    out("network name (SSID): ");
    let mut nbuf = [0u8; 128];
    let ssid_bytes = read_line(&mut nbuf);
    let ssid = Ssid::new(ssid_bytes).filter(|s| !s.is_empty()).unwrap_or_else(|| fail("an SSID is 1-32 bytes"));
    let name = name_for_ssid(ssid.as_bytes());

    let mut buf = [0u8; 128];
    let len = read_secret(&mut buf, "password (empty for an open network): ");
    let psk = if len == 0 {
        None
    } else if valid_passphrase(&buf[..len]) {
        Some(derive_psk(&buf[..len], ssid.as_bytes()))
    } else {
        buf.fill(0);
        fail("a WPA2 passphrase is 8-63 printable ASCII characters");
    };
    buf.fill(0);
    store(&name, ssid, psk);
}

fn cmd_connect() {
    let _lock = lock_command();
    let n = match arg(2) {
        Some(name) => load(name),
        None => {
            let s = scan().unwrap_or_else(|e| fail(&e));
            let known = known();
            let Some((n, _)) = choose(&known, s.results()) else { fail("no known network in range") };
            n.clone()
        }
    };
    out(&format!("joining {} ({})\n", n.name, printable_ssid(&n.ssid)));
    let s = join(&n, |_| {}).unwrap_or_else(|e| fail(&e));
    print_status(&s);
    if s.link == Link::Connected || s.retry_pending == Some(true) {
        resume_auto();
    }
    if s.link != Link::Connected {
        exit(1);
    }
}

fn cmd_forget() {
    let name = arg(2).unwrap_or_else(|| usage());
    if !valid_name(name) {
        fail("network names are 1-64 of [A-Za-z0-9._-], not starting with a dot");
    }
    let _lock = lock_command();
    let path = format!("{CONFIG_DIR}/{name}");
    // A malformed profile can still be removed.
    let text = read_file(&path).unwrap_or_else(|| fail(&format!("no such network: {path}")));
    if unlink(&path) < 0 {
        fail(&format!("cannot remove {path}"));
    }
    if let Ok(n) = parse_config(name, &text)
        && let Ok(s) = read_status()
        && s.ssid == n.ssid
        && (s.link == Link::Connected || s.retry_pending == Some(true))
        && n.bssid.is_none_or(|pin| s.bssid == pin || s.bssid == [0; 6])
    {
        disconnect_link().unwrap_or_else(|e| fail(&e));
    }
    out(&format!("forgot {name}\n"));
}

fn offline() -> bool {
    libakuma::fs::exists(OFFLINE)
}

fn resume_auto() {
    let result = unlink(OFFLINE);
    if result != 0 && result != -2 {
        fail(&format!("cannot remove {OFFLINE}: {result}"));
    }
}

fn disconnect() {
    let _lock = lock_command();
    if !mkdir_p(CONFIG_DIR) {
        fail("cannot create the Wi-Fi configuration directory");
    }
    let fd = open(OFFLINE, open_flags::O_WRONLY | open_flags::O_CREAT);
    if fd < 0 {
        fail(&format!("cannot set offline mode: {fd}"));
    }
    close(fd);

    disconnect_link().unwrap_or_else(|e| fail(&format!("auto-join paused; {e}")));
    out("disconnected; automatic joins paused\n");
}

fn disconnect_link() -> Result<(), String> {
    let generation = read_status()?.disconnects.map(|n| n.wrapping_add(1));
    send(&Command::Disconnect { iface: iface() })?;
    let deadline = uptime().saturating_add(JOIN_WAIT_US);
    while uptime() < deadline {
        let s = read_status()?;
        if s.command_pending != Some(true) && s.link == Link::Down && s.disconnects == generation {
            return Ok(());
        }
        sleep_ms(POLL_MS);
    }
    Err(String::from("driver did not confirm disconnect within 90 s"))
}

/// Record `n` as the network to try first next time (best effort: a box with
/// no writable `/var` just scans first).
fn remember_last(n: &Network) {
    if !mkdir_p("/var/lib/wifi") {
        return;
    }
    let fd = open(LAST_FILE, open_flags::O_WRONLY | open_flags::O_CREAT | open_flags::O_TRUNC);
    if fd >= 0 {
        write(fd, n.name.as_bytes());
        close(fd);
    }
}

/// Submit `n`, report, and remember it when it joined.
fn auto_submit(profiles: &mut AutoProfiles, n: &Network, how: &str) -> Result<bool, String> {
    out(&format!("wifi: joining {} ({}) {how}\n", n.name, printable_ssid(&n.ssid)));
    let result = join(n, |generation| profiles.submitted(n.clone(), generation))?;
    print_status(&result);
    if result.link == Link::Connected {
        remember_last(n);
    }
    Ok(profiles.observe(uptime(), &result) != AutoStep::Join)
}

fn auto_join(profiles: &mut AutoProfiles) -> Result<bool, String> {
    let mut known = known();
    profiles.retain_eligible(uptime(), &mut known);
    if known.is_empty() {
        return Ok(false);
    }
    if !profiles.started {
        profiles.started = true;
        if let Some(n) = read_file(LAST_FILE).and_then(|name| last_choice(&known, &name).cloned()) {
            return auto_submit(profiles, &n, "first, the last network joined (no scan)");
        }
    }
    let s = scan()?;
    let Some((n, bss)) = choose(&known, s.results()) else {
        return Err(String::from("no eligible known network in range"));
    };

    let band = if bss.chan <= 14 { "2.4 GHz" } else { "5 GHz" };
    let n = n.clone();
    auto_submit(profiles, &n, &format!("from scan candidate channel {} ({band})", bss.chan))
}

fn auto_poll(profiles: &mut AutoProfiles) -> Result<bool, String> {
    let Some(_lock) = try_lock(COMMAND_LOCK)? else { return Ok(true) };
    if offline() {
        return Ok(true);
    }
    let s = read_status()?;
    let mut known = known();
    profiles.retain_eligible(uptime(), &mut known);
    if let Some((n, bss)) = profiles.switch_target(uptime(), &s, &known) {
        let n = n.clone();
        let how = format!("instead: {} is not in the driver's scans, this is (channel {})", printable_ssid(&s.ssid), bss.chan);
        return auto_submit(profiles, &n, &how);
    }
    match profiles.observe(uptime(), &s) {
        AutoStep::Keep | AutoStep::Wait => Ok(true),
        AutoStep::NoRadio => Err(String::from("no radio")),
        AutoStep::Join => auto_join(profiles),
    }
}

/// Let the driver finish any retry it owns before choosing another profile.
fn cmd_auto() -> ! {
    let _owner = try_lock(AUTO_LOCK).unwrap_or_else(|e| fail(&e))
        .unwrap_or_else(|| fail("wifi auto is already running"));
    out("wifi: auto enabled; use wifi disconnect to pause it\n");
    let mut backoff_s = 5;
    let mut profiles = AutoProfiles::default();
    loop {
        let joined = auto_poll(&mut profiles).unwrap_or_else(|e| {
            out(&format!("wifi: {e}\n"));
            false
        });
        backoff_s = auto_backoff(backoff_s, joined);
        sleep_ms(backoff_s * 1000);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn main() {
    if argc() < 2 {
        usage();
    }
    match arg(1).unwrap_or("") {
        "status" => {
            if offline() {
                out("Automatic joins paused.\n");
            }
            print_status(&read_status().unwrap_or_else(|e| fail(&e)));
        }
        "debug" => cmd_debug(),
        "scan" => cmd_scan(),
        "list" => cmd_list(),
        "add" if arg(2) == Some("-i") => cmd_add_interactive(),
        "add" => cmd_add(false),
        "add-open" => cmd_add(true),
        "connect" => cmd_connect(),
        "disconnect" => disconnect(),
        "resume" => {
            let _lock = lock_command();
            resume_auto();
            out("automatic joins enabled\n");
        }
        "forget" => cmd_forget(),
        "auto" => cmd_auto(),
        _ => usage(),
    }
    exit(0)
}
