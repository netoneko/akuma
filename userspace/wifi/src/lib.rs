//! Library half of `wifi`, the pure parts — host-testable without `libakuma`:
//!
//! ```text
//! cargo test -p wifi --lib --no-default-features --target $(rustc -vV | grep '^host:' | cut -d' ' -f2)
//! ```
//!
//! | | |
//! |---|---|
//! | [`Network`] / [`parse_config`] / [`Network::to_config`] | one `/etc/wifi/<network>` file |
//! | [`derive_psk`] | WPA2's PBKDF2-SHA1(passphrase, ssid, 4096, 32) — done here so the kernel never has to |
//! | [`choose`] | which known network to join, given a scan |
//! | [`auto_step`] / [`auto_backoff`] | what `wifi auto` does with one status read, and how long it then waits |
//! | [`valid_name`] / [`printable_ssid`] / [`scan_mark`] | file names and display |
//! | [`replacing`] | what `wifi add` keeps from a file it overwrites |
//!
//! The design is `proposals/AKUMA_WIFI_CONTROL.md`; the device protocol is
//! `akuma-wifi`, shared with the kernel.

#![no_std]

extern crate alloc;

use alloc::{string::String, vec::Vec};

use akuma_wifi::status::{Bss, Error, Link, Status};
use akuma_wifi::{Bssid, PSK_LEN, Security, Ssid, hex};

/// Where known networks live, one file each.
pub const CONFIG_DIR: &str = "/etc/wifi";

/// One known network: the contents of `/etc/wifi/<name>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Network {
    /// The file name — a label, not the SSID.
    pub name: String,
    pub ssid: Ssid,
    /// `None` = an open network.
    pub psk: Option<[u8; PSK_LEN]>,
    pub priority: i32,
    pub autoconnect: bool,
    pub bssid: Option<Bssid>,
    /// `prefer_5ghz = true|false`, default true: join the SSID's 5 GHz access
    /// point over a stronger 2.4 GHz one (the kernel ranks and rescans; this
    /// file only carries it), and between known networks of equal priority
    /// take the one seen on 5 GHz. Written to the file only when false.
    pub prefer_5ghz: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ConfigError {
    /// No `ssid =` line.
    NoSsid,
    BadSsid,
    /// `psk` not 64 hex digits.
    BadPsk,
    /// `passphrase` not 8..=63 printable ASCII characters (802.11i's rule).
    BadPassphrase,
    /// Both `psk` and `passphrase`.
    TwoKeys,
    BadPriority,
    BadAutoconnect,
    BadPrefer5ghz,
    BadBssid,
    UnknownKey,
}

/// WPA2-Personal's key: PBKDF2-HMAC-SHA1(passphrase, ssid, 4096 rounds, 32 bytes).
#[must_use]
pub fn derive_psk(passphrase: &[u8], ssid: &[u8]) -> [u8; PSK_LEN] {
    let mut psk = [0u8; PSK_LEN];
    pbkdf2::pbkdf2_hmac::<sha1::Sha1>(passphrase, ssid, 4096, &mut psk);
    psk
}

/// 802.11i: a passphrase is 8..=63 printable ASCII characters.
#[must_use]
pub fn valid_passphrase(p: &[u8]) -> bool {
    (8..=63).contains(&p.len()) && p.iter().all(|c| (0x20..=0x7e).contains(c))
}

fn parse_bool(v: &str) -> Option<bool> {
    match v {
        "true" | "yes" | "1" => Some(true),
        "false" | "no" | "0" => Some(false),
        _ => None,
    }
}

/// Parse `/etc/wifi/<name>`: `key = value` lines, `#` comments. A
/// `passphrase` is turned into the PSK here and not kept.
pub fn parse_config(name: &str, text: &str) -> Result<Network, ConfigError> {
    let mut ssid = None;
    let mut psk = None;
    let mut passphrase: Option<&str> = None;
    let mut net = Network {
        name: String::from(name),
        ssid: Ssid::EMPTY,
        psk: None,
        priority: 0,
        autoconnect: true,
        bssid: None,
        prefer_5ghz: true,
    };
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else { return Err(ConfigError::UnknownKey) };
        let (k, v) = (k.trim(), v.trim());
        match k {
            // The SSID as written: an SSID may contain spaces and `#`, so the
            // whole rest of the line counts (only surrounding blanks trimmed).
            "ssid" => ssid = Some(Ssid::new(v.as_bytes()).filter(|s| !s.is_empty()).ok_or(ConfigError::BadSsid)?),
            // Any SSID, including bytes that are not text or blanks at either
            // end, which `ssid =` cannot carry. `to_config` picks this form
            // exactly when the plain one would not round-trip.
            "ssid_hex" => {
                let mut raw = [0u8; akuma_wifi::SSID_MAX];
                if v.len() > 2 * akuma_wifi::SSID_MAX {
                    return Err(ConfigError::BadSsid);
                }
                let n = hex::decode(v.as_bytes(), &mut raw).ok_or(ConfigError::BadSsid)?;
                ssid = Some(Ssid::new(&raw[..n]).filter(|s| !s.is_empty()).ok_or(ConfigError::BadSsid)?);
            }
            "psk" => {
                let mut k = [0u8; PSK_LEN];
                if v.len() != 2 * PSK_LEN || hex::decode(v.as_bytes(), &mut k) != Some(PSK_LEN) {
                    return Err(ConfigError::BadPsk);
                }
                psk = Some(k);
            }
            "passphrase" => {
                if !valid_passphrase(v.as_bytes()) {
                    return Err(ConfigError::BadPassphrase);
                }
                passphrase = Some(v);
            }
            "priority" => net.priority = v.parse().map_err(|_| ConfigError::BadPriority)?,
            "autoconnect" => net.autoconnect = parse_bool(v).ok_or(ConfigError::BadAutoconnect)?,
            "prefer_5ghz" => net.prefer_5ghz = parse_bool(v).ok_or(ConfigError::BadPrefer5ghz)?,
            "bssid" => net.bssid = Some(hex::decode_mac(v.as_bytes()).ok_or(ConfigError::BadBssid)?),
            _ => return Err(ConfigError::UnknownKey),
        }
    }
    net.ssid = ssid.ok_or(ConfigError::NoSsid)?;
    net.psk = match (psk, passphrase) {
        (Some(_), Some(_)) => return Err(ConfigError::TwoKeys),
        (Some(k), None) => Some(k),
        (None, Some(p)) => Some(derive_psk(p.as_bytes(), net.ssid.as_bytes())),
        (None, None) => None,
    };
    Ok(net)
}

impl Network {
    /// The file contents: always the PSK, never a passphrase.
    #[must_use]
    pub fn to_config(&self) -> String {
        let mut s = String::from("# /etc/wifi/");
        s.push_str(&self.name);
        s.push_str(" — written by `wifi`. root-only (0600): the psk is the network's key.\n");
        match core::str::from_utf8(self.ssid.as_bytes()) {
            Ok(t) if t.trim() == t && !t.chars().any(char::is_control) => {
                s.push_str("ssid = ");
                s.push_str(t);
            }
            _ => {
                let mut h = [0u8; 2 * akuma_wifi::SSID_MAX];
                let n = hex::encode(self.ssid.as_bytes(), &mut h).unwrap_or(0);
                s.push_str("ssid_hex = ");
                s.push_str(core::str::from_utf8(&h[..n]).unwrap_or(""));
            }
        }
        s.push('\n');
        if let Some(k) = self.psk {
            let mut h = [0u8; 2 * PSK_LEN];
            if let Some(n) = hex::encode(&k, &mut h) {
                s.push_str("psk = ");
                s.push_str(core::str::from_utf8(&h[..n]).unwrap_or(""));
                s.push('\n');
            }
        }
        s.push_str("priority = ");
        s.push_str(&alloc::format!("{}", self.priority));
        s.push_str("\nautoconnect = ");
        s.push_str(if self.autoconnect { "true" } else { "false" });
        s.push('\n');
        if !self.prefer_5ghz {
            s.push_str("prefer_5ghz = false\n");
        }
        if let Some(b) = self.bssid {
            let mut m = [0u8; 17];
            if hex::encode_mac(&b, &mut m).is_some() {
                s.push_str("bssid = ");
                s.push_str(core::str::from_utf8(&m).unwrap_or(""));
                s.push('\n');
            }
        }
        s
    }

    /// Can this network be joined over `b`, security-wise?
    #[must_use]
    pub fn can_join(&self, b: &Bss) -> bool {
        b.ssid == self.ssid
            && self.bssid.is_none_or(|want| want == b.bssid)
            && matches!((b.security, self.psk), (Security::Open, None) | (Security::Wpa2Psk, Some(_)))
    }
}

/// The network `wifi add` writes when `/etc/wifi/<name>` may already exist:
/// the new SSID and key, with the old file's `priority` and `autoconnect`
/// kept, and its `bssid` pin kept only while the SSID is the same.
///
/// `wifi add home` over an existing `home` (say, to change a password) used
/// to reset the network to priority 0, autoconnect on and no pin, silently
/// undoing what had been set by hand.
#[must_use]
pub fn replacing(new: Network, old: Option<&Network>) -> Network {
    match old {
        None => new,
        Some(o) => Network {
            priority: o.priority,
            autoconnect: o.autoconnect,
            prefer_5ghz: o.prefer_5ghz,
            bssid: if o.ssid == new.ssid { o.bssid } else { None },
            ..new
        },
    }
}

/// The mark `wifi scan` puts beside a network in range: `*` for a known
/// network that can be joined over it, `!` for a known SSID whose security
/// does not match the stored key (an open network stored, WPA2 in the air, or
/// the reverse: `wifi connect` would fail), blank otherwise. Matching on the
/// SSID alone used to star networks `wifi connect` then could not join.
#[must_use]
pub fn scan_mark(known: &[Network], b: &Bss) -> char {
    if known.iter().any(|n| n.can_join(b)) {
        '*'
    } else if known.iter().any(|n| n.ssid == b.ssid) {
        '!'
    } else {
        ' '
    }
}

/// Which known network to join: `autoconnect`, in the scan, joinable; then
/// highest `priority`, then 5 GHz for a network that prefers it, then
/// strongest signal.
#[must_use]
pub fn choose<'a>(known: &'a [Network], scan: &[Bss]) -> Option<(&'a Network, Bss)> {
    let mut best: Option<(&Network, Bss)> = None;
    for n in known.iter().filter(|n| n.autoconnect) {
        for b in scan.iter().filter(|b| n.can_join(b)) {
            let better = match &best {
                None => true,
                Some((bn, bb)) => {
                    let key = |n: &Network, b: &Bss| (n.priority, n.prefer_5ghz && b.chan > 14, b.signal);
                    key(n, b) > key(bn, bb)
                }
            };
            if better {
                best = Some((n, *b));
            }
        }
    }
    best
}

/// The network `wifi auto` joins first, before any scan: the one it joined
/// last (`name`, from [`LAST_FILE`]), if it is still known and `autoconnect`.
/// The kernel scans for it itself and retries a miss quickly; a scan of the
/// tool's own that missed it would otherwise send `wifi auto` into its backoff.
#[must_use]
pub fn last_choice<'a>(known: &'a [Network], name: &str) -> Option<&'a Network> {
    known.iter().find(|n| n.autoconnect && n.name == name.trim())
}

/// Where `wifi auto` records the name of the last network it joined.
pub const LAST_FILE: &str = "/var/lib/wifi/last";

/// What `wifi auto` does on one look at the device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AutoStep {
    /// Joined: nothing to do.
    Keep,
    /// No radio behind the device: say so and wait.
    NoRadio,
    /// The kernel is busy — scanning, or joining (which, on a real radio,
    /// includes rejoining a dropped link by itself): let it, and look again.
    Wait,
    /// Down or failed: scan, choose and join.
    Join,
}

/// The `wifi auto` policy for one status read. The point of [`AutoStep::Wait`]
/// is the rtw89 station: after a lost link it rejoins the network it was told
/// to join on its own, reporting `associating` meanwhile, and a `scan` or a
/// `connect` sent then only restarts what it is already doing (a sweep of all
/// thirteen channels, ~5 s, and the three-attempt join). The tool steps in only
/// once the kernel reports `failed` or `down`.
#[must_use]
pub const fn auto_step(link: Link) -> AutoStep {
    match link {
        Link::Connected => AutoStep::Keep,
        Link::NoRadio => AutoStep::NoRadio,
        Link::Scanning | Link::Associating => AutoStep::Wait,
        Link::Down | Link::Failed => AutoStep::Join,
    }
}

const PROFILE_COOLDOWN_US: u64 = 60_000_000;

/// How long the kernel may chase a network its own scans no longer show
/// (`failed`/`not-found` with a retry pending) before `wifi auto` moves to a
/// known network those scans do show. Long enough to ride out one missed scan,
/// short enough that a network that went away (a neighbour's access point
/// switched off) does not keep the box offline: yoga7 boot 54 chased one for
/// about 15 minutes with the home network in range.
pub const SWITCH_GRACE_US: u64 = 10_000_000;
const LEGACY_RETRY_GRACE_US: u64 = 35_000_000;

/// Tracks the profile submitted by this manager through autonomous retries.
#[derive(Default)]
pub struct AutoProfiles {
    active: Option<(Network, Option<u32>)>,
    cooldown: Vec<(Network, u64)>,
    legacy_retry_until: Option<u64>,
    /// Since when the kernel has been retrying a network its scans miss.
    missing_since: Option<(Ssid, Option<u32>, u64)>,
    /// `wifi auto` has made its first join (the last network, without a scan).
    pub started: bool,
}

impl AutoProfiles {
    pub fn submitted(&mut self, network: Network, generation: Option<u32>) {
        self.missing_since = None;
        self.active = Some((network, generation));
        self.legacy_retry_until = None;
    }

    pub fn observe(&mut self, now: u64, status: &Status) -> AutoStep {
        if status.command_pending == Some(true) {
            return AutoStep::Wait;
        }
        if self.active.as_ref().is_some_and(|(profile, generation)| {
            *generation != status.connects || profile.ssid != status.ssid
        }) {
            self.active = None;
        }
        if matches!(status.link, Link::Connected | Link::Down) {
            self.legacy_retry_until = None;
        }
        if status.link != Link::Failed {
            return auto_step(status.link);
        }
        if status.retry_pending == Some(true) {
            return AutoStep::Wait;
        }
        if status.retry_pending.is_none()
            && status.radio == "mt7925"
            && matches!(status.error, Error::NotFound | Error::Timeout)
            && now < *self.legacy_retry_until.get_or_insert(now.saturating_add(LEGACY_RETRY_GRACE_US))
        {
            return AutoStep::Wait;
        }
        if matches!(status.error, Error::AuthFailed | Error::Unsupported)
            && let Some((profile, _)) = self.active.take()
        {
            self.cooldown.push((profile, now.saturating_add(PROFILE_COOLDOWN_US)));
        }
        AutoStep::Join
    }

    /// While the kernel retries a network its scans do not find, which known
    /// network to join instead: after [`SWITCH_GRACE_US`] of that, the best
    /// eligible one in the kernel's latest scan, if it is another network.
    /// `known` should already be [`Self::retain_eligible`]-filtered.
    pub fn switch_target<'a>(&mut self, now: u64, status: &Status, known: &'a [Network]) -> Option<(&'a Network, Bss)> {
        let chasing = status.link == Link::Failed
            && status.retry_pending == Some(true)
            && status.error == Error::NotFound;
        if !chasing {
            self.missing_since = None;
            return None;
        }
        let since = match self.missing_since {
            Some((ssid, generation, since)) if ssid == status.ssid && generation == status.connects => since,
            _ => {
                self.missing_since = Some((status.ssid, status.connects, now));
                now
            }
        };
        if now.saturating_sub(since) < SWITCH_GRACE_US {
            return None;
        }
        let (n, b) = choose(known, status.results())?;
        if n.ssid == status.ssid {
            return None;
        }
        self.missing_since = None;
        Some((n, b))
    }

    pub fn retain_eligible(&mut self, now: u64, profiles: &mut Vec<Network>) {
        self.cooldown.retain(|(failed, until)| *until > now && profiles.contains(failed));
        profiles.retain(|n| n.autoconnect && !self.cooldown.iter().any(|(failed, _)| failed == n));
    }
}

/// How long `wifi auto` waits before looking again, after a look that
/// `joined` (or found the link up) or did not: 5 s, doubling after each
/// failure to a minute, so a network that is gone is not scanned for every
/// 5 s for ever.
#[must_use]
pub const fn auto_backoff(previous_s: u64, joined: bool) -> u64 {
    if joined { 5 } else if previous_s * 2 > 60 { 60 } else { previous_s * 2 }
}

/// A safe `/etc/wifi` file name: 1..=64 of `[A-Za-z0-9._-]`, not starting with
/// a dot.
#[must_use]
pub fn valid_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 64
        && !name.starts_with('.')
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'_' | b'-'))
}

/// The `/etc/wifi` file name for a network called `ssid` when the user gave no
/// other: the SSID itself when that is already a [`valid_name`], otherwise its
/// ASCII letters, digits and `_` (runs of anything else become one `-`, at most
/// 40 bytes) plus `-` and 8 hex digits of an FNV-1a hash of the exact SSID bytes.
///
/// An SSID is up to 32 arbitrary bytes — UTF-8 names, spaces, symbols, emoji —
/// and none of that belongs in a path. The hash keeps two SSIDs that slug alike
/// (`Café` / `Cafe`, or two names in a script with no ASCII at all) in separate
/// files, and makes the name a pure function of the SSID, so adding the same
/// network again updates its file (and keeps its priority) instead of making a
/// second one.
#[must_use]
pub fn name_for_ssid(ssid: &[u8]) -> String {
    if let Ok(t) = core::str::from_utf8(ssid)
        && valid_name(t)
    {
        return String::from(t);
    }
    let mut slug = String::new();
    let mut gap = false;
    for &b in ssid {
        if b.is_ascii_alphanumeric() || b == b'_' {
            if gap && !slug.is_empty() {
                slug.push('-');
            }
            gap = false;
            if slug.len() < 40 {
                slug.push(b as char);
            }
        } else {
            gap = true;
        }
    }
    let mut hash: u32 = 0x811c_9dc5;
    for &b in ssid {
        hash = (hash ^ u32::from(b)).wrapping_mul(0x0100_0193);
    }
    if slug.is_empty() {
        alloc::format!("net-{hash:08x}")
    } else {
        alloc::format!("{slug}-{hash:08x}")
    }
}

/// An SSID for a terminal: printable text as is (UTF-8 included, so `Café` and
/// `家のWiFi` read as written), control characters, backslashes and bytes that
/// are not UTF-8 as `\xNN`.
#[must_use]
pub fn printable_ssid(s: &Ssid) -> String {
    let mut out = String::new();
    for chunk in s.as_bytes().utf8_chunks() {
        for c in chunk.valid().chars() {
            if c.is_control() || c == '\\' {
                let mut b = [0u8; 4];
                for &x in c.encode_utf8(&mut b).as_bytes() {
                    out.push_str(&alloc::format!("\\x{x:02x}"));
                }
            } else {
                out.push(c);
            }
        }
        for &x in chunk.invalid() {
            out.push_str(&alloc::format!("\\x{x:02x}"));
        }
    }
    out
}

pub mod debug;

#[cfg(test)]
mod tests;
