//! Read-only diagnostic collection. Profile values are copied only by allowlist;
//! this path never calls `parse_config`, decodes a PSK, or derives a key.
use alloc::{format, string::String, vec::Vec};
use core::fmt::Write;

pub const LIMIT: usize = 128 * 1024;
pub const PROFILE_LIMIT: usize = 16 * 1024;
pub const OFFLINE: &str = "/etc/wifi/.offline";

#[derive(Debug, PartialEq, Eq)]
pub struct Options<'a> {
    pub out: Option<&'a str>,
    pub seconds: u64,
}

pub fn options<'a>(args: &[&'a str]) -> Result<Options<'a>, &'static str> {
    let mut result = Options { out: None, seconds: 3 };
    let mut seconds_seen = false;
    let mut i = 0;
    while i < args.len() {
        let value = *args.get(i + 1).ok_or("debug option needs a value")?;
        match args[i] {
            "--out" if result.out.is_none() && !value.is_empty() => result.out = Some(value),
            "--seconds" if !seconds_seen => {
                result.seconds = value.parse().map_err(|_| "seconds must be 0..60")?;
                if result.seconds > 60 { return Err("seconds must be 0..60"); }
                seconds_seen = true;
            }
            _ => return Err("unknown or repeated debug option"),
        }
        i += 2;
    }
    Ok(result)
}

/// Reads are bounded by `limit`; log reads seek to the tail. Errors never include contents.
pub trait Sources {
    fn uptime_us(&self) -> u64;
    fn sleep_second(&mut self);
    fn read(&mut self, path: &str, limit: usize) -> Result<Vec<u8>, String>;
    fn profiles(&mut self) -> Result<Vec<String>, String>;
    fn exists(&mut self, path: &str) -> bool;
    fn kernel_log(&mut self) -> Result<Vec<u8>, String>;
    fn ipv4(&mut self) -> String;
}

pub fn profile_summary(name: &str, bytes: &[u8]) -> String {
    let mut out = format!("profile {name:?} (credential fields omitted)\n");
    for line in bytes.split(|b| *b == b'\n') {
        let Ok(line) = core::str::from_utf8(line) else { continue };
        let Some((key, value)) = line.trim().split_once('=') else { continue };
        let key = key.trim();
        if matches!(key, "ssid" | "ssid_hex" | "priority" | "autoconnect" | "bssid" | "prefer_5ghz") {
            // Debug formatting escapes control bytes and prevents forged headings.
            let _ = writeln!(out, "{key}={:?}", value.trim());
        }
    }
    out
}

fn section(out: &mut String, title: &str, data: Result<Vec<u8>, String>) {
    let _ = writeln!(out, "\n=== {title} ===");
    match data {
        Ok(bytes) => { out.push_str(&String::from_utf8_lossy(&bytes)); out.push('\n'); }
        Err(error) => { let _ = writeln!(out, "unavailable: {error}"); }
    }
}

pub fn log_sections(out: &mut String, title: &str, data: Result<Vec<u8>, String>) {
    if let Ok(bytes) = &data {
        let _ = writeln!(out, "\n=== {title}: wifi/net lines (within bounded tail) ===");
        for line in String::from_utf8_lossy(bytes).lines() {
            if ["[mt7925]", "[wifi", "[net", "[dhcp", "DHCP", "[SmolNet]", "IPv4:"]
                .iter().any(|tag| line.contains(tag)) {
                let _ = writeln!(out, "{line}");
            }
        }
    }
    section(out, &format!("{title}: unfiltered tail (at most {LIMIT} bytes)"), data);
}

/// Each unavailable source is recorded independently. No radio commands exist
/// on this interface, making a scan/connect impossible in the collector.
pub fn collect(sources: &mut impl Sources, seconds: u64) -> String {
    let mut out = format!("Wi-Fi debug; uptime_us={}\nRead only: no scan, connect, disconnect, DHCP reset or service restart.\nTails are bounded; unavailable proc files may not be implemented.\n", sources.uptime_us());
    for path in ["/proc/version", "/proc/uptime", "/var/log/ryzen/count"] {
        section(&mut out, path, sources.read(path, 4096));
    }
    // Capture the ring before waiting, while the incident is still recent.
    log_sections(&mut out, "kernel ring at start", sources.kernel_log());
    let _ = writeln!(out, "\n=== known networks (no credentials) ===");
    match sources.profiles() {
        Ok(names) => for name in names.into_iter().filter(|n| crate::valid_name(n)) {
            match sources.read(&format!("{}/{name}", crate::CONFIG_DIR), PROFILE_LIMIT) {
                Ok(bytes) => out.push_str(&profile_summary(&name, &bytes)),
                Err(e) => { let _ = writeln!(out, "profile {name:?}: unavailable: {e}"); }
            }
        },
        Err(e) => { let _ = writeln!(out, "unavailable: {e}"); }
    }
    let last = sources.read(crate::LAST_FILE, 4096).map(|bytes| {
        let text = String::from_utf8_lossy(&bytes);
        if crate::valid_name(text.trim()) { format!("{:?}\n", text.trim()).into_bytes() }
        else { b"invalid last-choice name (contents omitted)\n".to_vec() }
    });
    section(&mut out, crate::LAST_FILE, last);
    let _ = writeln!(out, "\n=== {OFFLINE} ===\npresent={}", sources.exists(OFFLINE));
    log_sections(&mut out, "wifi auto /var/log/herd/wifi.log", sources.read("/var/log/herd/wifi.log", LIMIT));
    for sample in 0..=seconds {
        if sample != 0 { sources.sleep_second(); }
        let _ = writeln!(out, "\n=== sample {sample}, uptime_us={} ===", sources.uptime_us());
        section(&mut out, "/dev/wifi0 raw snapshot", sources.read("/dev/wifi0", LIMIT));
        let _ = writeln!(out, "\n=== IPv4 (eth0 is the Wi-Fi IP interface) ===\n{}", sources.ipv4());
        for path in ["/proc/net/dev", "/proc/net/route", "/proc/net/arp", "/proc/net/dhcp", "/etc/resolv.conf"] {
            section(&mut out, path, sources.read(path, 16384));
        }
    }
    log_sections(&mut out, "kernel ring at end", sources.kernel_log());
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn arguments_are_bounded_and_strict() {
        assert_eq!(options(&[]).unwrap(), Options { out: None, seconds: 3 });
        assert_eq!(options(&["--seconds", "0", "--out", "/tmp/x"]).unwrap().seconds, 0);
        for args in [&["--seconds", "61"][..], &["--seconds", "-1"], &["--out"], &["--scan", "yes"], &["--seconds", "1", "--seconds", "2"]] {
            assert!(options(args).is_err());
        }
    }
    struct Fake { sleeps: u64 }
    impl Sources for Fake {
        fn uptime_us(&self) -> u64 { self.sleeps * 1_000_000 }
        fn sleep_second(&mut self) { self.sleeps += 1; }
        fn read(&mut self, path: &str, _: usize) -> Result<Vec<u8>, String> {
            match path {
                "/etc/wifi/home" => Ok(b"ssid = Onyxia\npsk = 0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\npassphrase = HIDDENpassword\npriority = 4\nautoconnect = false\nprefer_5ghz = true\nbssid = 00:01:02:03:04:05\nunknown = OTHERsecret\n".to_vec()),
                "/var/lib/wifi/last" => Ok(b"home\n".to_vec()),
                _ => Err(String::from("missing (-2)")),
            }
        }
        fn profiles(&mut self) -> Result<Vec<String>, String> { Ok(alloc::vec![String::from("home")]) }
        fn exists(&mut self, _: &str) -> bool { true }
        fn kernel_log(&mut self) -> Result<Vec<u8>, String> { Ok(b"other\n[mt7925] lost\n[dhcp] retry\n".to_vec()) }
        fn ipv4(&mut self) -> String { String::from("169.254.65.77 (link-local)") }
    }
    #[test]
    fn report_survives_missing_device_and_never_copies_profile_keys() {
        let mut fake = Fake { sleeps: 0 };
        let report = collect(&mut fake, 2);
        assert_eq!(fake.sleeps, 2);
        for secret in ["0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef", "HIDDENpassword", "OTHERsecret", "psk =", "passphrase ="] { assert!(!report.contains(secret)); }
        for expected in ["Onyxia", "autoconnect=\"false\"", "present=true", "home", "sample 2", "unavailable:", "other", "[mt7925] lost", "link-local"] { assert!(report.contains(expected), "{expected}"); }
    }
}
