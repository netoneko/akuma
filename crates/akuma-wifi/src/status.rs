//! What userspace reads from `/dev/wifi0`: the driver's state as `key=value`
//! lines, then one `bss` line per scan result.
//!
//! ```text
//! iface=wlan0
//! radio=sim
//! state=connected
//! ssid=616b756d612d73696d2d77706132
//! bssid=02:00:00:00:00:02
//! chan=6
//! signal=-55
//! security=wpa2-psk
//! error=none
//! scans=1
//! bss ssid=616b756d612d73696d2d6f70656e bssid=02:00:00:00:00:01 chan=1 signal=-40 security=open
//! ```
//!
//! A reader ignores keys it does not know, so the kernel can add some.

use crate::{Bssid, IfName, MAX_BSS, Security, Ssid, hex};

/// The link, as the driver sees it.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Link {
    /// No radio behind this device (no driver, or none bound yet).
    NoRadio,
    /// Radio up, not associated, nothing in progress.
    Down,
    Scanning,
    Associating,
    Connected,
    /// The last `connect` failed; [`Status::error`] says why.
    Failed,
}

impl Link {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::NoRadio => "no-radio",
            Self::Down => "down",
            Self::Scanning => "scanning",
            Self::Associating => "associating",
            Self::Connected => "connected",
            Self::Failed => "failed",
        }
    }

    #[must_use]
    pub fn from_name(s: &str) -> Option<Self> {
        [Self::NoRadio, Self::Down, Self::Scanning, Self::Associating, Self::Connected, Self::Failed]
            .into_iter()
            .find(|l| l.name() == s)
    }
}

/// Why the last `connect` failed.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    None,
    /// No such network in range.
    NotFound,
    /// The key was wrong (the 4-way handshake failed).
    AuthFailed,
    /// The network's security is not one this driver joins.
    Unsupported,
    Timeout,
}

impl Error {
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::NotFound => "not-found",
            Self::AuthFailed => "auth-failed",
            Self::Unsupported => "unsupported",
            Self::Timeout => "timeout",
        }
    }

    #[must_use]
    pub fn from_name(s: &str) -> Option<Self> {
        [Self::None, Self::NotFound, Self::AuthFailed, Self::Unsupported, Self::Timeout]
            .into_iter()
            .find(|e| e.name() == s)
    }
}

/// One scan result.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Bss {
    pub ssid: Ssid,
    pub bssid: Bssid,
    pub chan: u16,
    /// dBm.
    pub signal: i8,
    pub security: Security,
}

impl Bss {
    pub const EMPTY: Self =
        Self { ssid: Ssid::EMPTY, bssid: [0; 6], chan: 0, signal: 0, security: Security::Open };
}

/// Where a newly heard access point goes in a scan table of `cap` entries.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Admit {
    Append,
    Replace(usize),
    Drop,
}

/// Admit `new` (a BSSID not already in `table`) to a scan table of `cap` entries.
///
/// Below `cap` it is appended. A full table gives up its weakest
/// entry that is not of the `wanted` network, to an access point of the wanted
/// network or to a stronger one; an entry of the wanted network is never evicted.
///
/// First-come was the rule before, and channels are swept 2.4 GHz first: a
/// neighbourhood with 24 2.4 GHz networks filled the table before any 5 GHz
/// channel was reached, so the station never saw its own network's 5 GHz
/// access points and retried one unanswering 2.4 GHz one for 25 minutes
/// (yoga7 boot 80, `docs/archive/WIFI_RX_STALL.md`).
#[must_use]
pub fn admit(table: &[Bss], cap: usize, new: &Bss, wanted: Option<&Ssid>) -> Admit {
    if table.len() < cap {
        return Admit::Append;
    }
    let ours = |b: &Bss| wanted.is_some_and(|w| *w == b.ssid);
    let weakest = table.iter().enumerate().filter(|(_, b)| !ours(b)).min_by_key(|(_, b)| b.signal);
    match weakest {
        Some((i, w)) if ours(new) || new.signal > w.signal => Admit::Replace(i),
        _ => Admit::Drop,
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ScanResult {
    Fresh,
    Cached,
    Unverified,
    Failed,
}

// One list keeps the optional diagnostic writer and parser in step. All values
// are unsigned decimal; old backends omit the entire block.
macro_rules! diagnostics {
    ($($field:ident),+ $(,)?) => {
        #[derive(Clone, Copy, Default, PartialEq, Eq, Debug)]
        pub struct Diagnostics { $(pub $field: u64,)+ }
        impl Diagnostics {
            fn write(&self, w: &mut Writer<'_>) -> Option<()> {
                $(w.str(concat!(stringify!($field), "="))?;
                  w.unsigned(self.$field)?; w.str("\n")?;)+
                Some(())
            }
            fn parse(s: &mut Option<Self>, key: &[u8], value: &str) -> Option<()> {
                match key {
                    $(k if k == stringify!($field).as_bytes() => {
                        s.get_or_insert_with(Self::default).$field = value.parse().ok()?;
                    },)+
                    _ => {}
                }
                Some(())
            }
        }
    }
}
diagnostics!(state_since_us, last_disconnect_us, disconnect_source, disconnect_reason, deauths, disassocs, beacon_losses, local_leaves, rejoins, join_attempts, pairwise_rekeys, group_rekeys, eapol_drops, daemon_laps, daemon_last_lap_us, daemon_parked, rx_data, rx_group, rx_refused, rx_delivered, rx_replayed, rx_clear, rx_undecrypted, tx, tx_failed, tokens_held, tokens_freed, rxq_dropped, txq_dropped, firmware_events, dhcp_enabled, dhcp_configured, dhcp_starts, dhcp_leases, dhcp_deconfigurations, dhcp_last_event_us, resolver_ipv4, net_polls, rx_stalls, last_rx_us, rx_silence_us, rx_beacons, rx_amsdu, rx_actions, rx_bar, rx_tid_seen, rx_replay_tids, rx_last_replay_tid, rx_last_replay_pn, rx_ring_head, rx_ring_tail, rx_ring_dma, rx_ring_ctrl, evt_ring_head, evt_ring_tail, evt_ring_dma, evt_ring_ctrl, rx_dma_packets, evt_dma_packets, daemon_progress_us, scan_elapsed_us, scan_beacons, rx_last_replay_prev_pn, rx_last_replay_key, rx_last_replay_seq, mcu_intr_seen, firmware_last_eid, stall_rx_ring_indices, stall_rx_ring_ctrl, stall_evt_ring_indices, stall_evt_ring_ctrl, stall_rx_silence_us, rx_ring_cpu, evt_ring_cpu, stall_rx_ring_cpu, stall_evt_ring_cpu);

/// Names used by disconnect logs; source 5 has no IEEE reason code.
#[must_use]
pub const fn disconnect_source_name(source: u64) -> &'static str {
    match source {
        1 => "local leave",
        2 => "AP deauthentication",
        3 => "AP disassociation",
        4 => "firmware beacon loss",
        5 => "RX liveness timeout",
        _ => "none/unknown",
    }
}

/// Everything one read of `/dev/wifi0` reports.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Status {
    pub iface: IfName,
    /// `none`, `sim`, `rtw89`, …
    pub radio: &'static str,
    pub link: Link,
    /// The joined (or being-joined) network; empty when down.
    pub ssid: Ssid,
    pub bssid: Bssid,
    pub chan: u16,
    pub signal: i8,
    pub security: Security,
    pub error: Error,
    /// Whether the driver owns a retry after reporting a failed join.
    pub retry_pending: Option<bool>,
    /// Outcome of the last scan request, if the backend reports it.
    pub scan_result: Option<ScanResult>,
    /// Scan requests processed since boot. The outcome, when available, is
    /// reported by `scan_result`.
    pub scans: u32,
    /// Connect requests started and disconnect requests completed.
    pub connects: Option<u32>,
    pub disconnects: Option<u32>,
    /// An explicit command is queued or waiting for its first outcome.
    pub command_pending: Option<bool>,
    pub diagnostics: Option<Diagnostics>,
    pub bss: [Bss; MAX_BSS],
    pub nbss: usize,
}

impl Status {
    /// A device with no radio behind it.
    #[must_use]
    pub fn no_radio(iface: IfName) -> Self {
        Self {
            iface,
            radio: "none",
            link: Link::NoRadio,
            ssid: Ssid::EMPTY,
            bssid: [0; 6],
            chan: 0,
            signal: 0,
            security: Security::Open,
            error: Error::None,
            retry_pending: None,
            scan_result: None,
            scans: 0,
            connects: None,
            disconnects: None,
            command_pending: None,
            diagnostics: None,
            bss: [Bss::EMPTY; MAX_BSS],
            nbss: 0,
        }
    }

    #[must_use]
    pub fn results(&self) -> &[Bss] {
        &self.bss[..self.nbss.min(MAX_BSS)]
    }

    pub fn start_connect(&mut self, ssid: Ssid) {
        self.connects = Some(self.connects.unwrap_or(0).wrapping_add(1));
        self.link = Link::Associating;
        self.ssid = ssid;
        self.bssid = [0; 6];
        self.chan = 0;
        self.signal = 0;
        self.error = Error::None;
        self.retry_pending = Some(false);
    }

    pub fn finish_disconnect(&mut self) {
        self.disconnects = Some(self.disconnects.unwrap_or(0).wrapping_add(1));
        self.link = Link::Down;
        self.ssid = Ssid::EMPTY;
        self.bssid = [0; 6];
        self.chan = 0;
        self.signal = 0;
        self.security = Security::Open;
        self.error = Error::None;
        self.retry_pending = Some(false);
    }

    /// Render into `out`; `None` if it does not fit. 8 KiB fits the full
    /// table plus diagnostics, even at maximum counter values.
    pub fn write(&self, out: &mut [u8]) -> Option<usize> {
        let mut w = Writer::new(out);
        w.kv_str("iface", self.iface.as_str())?;
        w.kv_str("radio", self.radio)?;
        w.kv_str("state", self.link.name())?;
        w.str("ssid=")?;
        w.hex(self.ssid.as_bytes())?;
        w.str("\nbssid=")?;
        w.mac(&self.bssid)?;
        w.str("\n")?;
        w.kv_num("chan", i64::from(self.chan))?;
        w.kv_num("signal", i64::from(self.signal))?;
        w.kv_str("security", self.security.name())?;
        w.kv_str("error", self.error.name())?;
        w.kv_num("scans", i64::from(self.scans))?;
        if let Some(pending) = self.retry_pending {
            w.kv_str("retry_pending", if pending { "yes" } else { "no" })?;
        }
        if let Some(result) = self.scan_result {
            w.kv_str("scan_result", match result {
                ScanResult::Fresh => "fresh",
                ScanResult::Cached => "cached",
                ScanResult::Unverified => "unverified",
                ScanResult::Failed => "failed",
            })?;
        }
        if let Some(count) = self.connects {
            w.kv_num("connects", i64::from(count))?;
        }
        if let Some(count) = self.disconnects {
            w.kv_num("disconnects", i64::from(count))?;
        }
        if let Some(pending) = self.command_pending {
            w.kv_str("command_pending", if pending { "yes" } else { "no" })?;
        }
        if let Some(d) = self.diagnostics { d.write(&mut w)?; }
        for b in self.results() {
            w.str("bss ssid=")?;
            w.hex(b.ssid.as_bytes())?;
            w.str(" bssid=")?;
            w.mac(&b.bssid)?;
            w.str(" chan=")?;
            w.num(i64::from(b.chan))?;
            w.str(" signal=")?;
            w.num(i64::from(b.signal))?;
            w.str(" security=")?;
            w.str(b.security.name())?;
            w.str("\n")?;
        }
        Some(w.len())
    }

    /// Parse what [`Status::write`] produced. Unknown keys and unknown line
    /// kinds are skipped; `radio` is kept as one of the known names (else
    /// `"other"`), since the type holds a `&'static str`.
    #[must_use]
    pub fn parse(text: &[u8]) -> Option<Self> {
        let mut s = Self::no_radio(IfName::new(b"wlan0")?);
        let mut saw_state = false;
        for line in text.split(|&c| c == b'\n') {
            if let Some(rest) = line.strip_prefix(b"bss ") {
                if s.nbss < MAX_BSS {
                    s.bss[s.nbss] = parse_bss(rest)?;
                    s.nbss += 1;
                }
                continue;
            }
            let Some(eq) = line.iter().position(|&c| c == b'=') else { continue };
            let (k, v) = (&line[..eq], &line[eq + 1..]);
            let vs = core::str::from_utf8(v).ok()?;
            match k {
                b"iface" => s.iface = IfName::new(v)?,
                b"radio" => s.radio = ["none", "sim", "rtw89", "mt7925"].into_iter().find(|r| r.as_bytes() == v).unwrap_or("other"),
                b"state" => {
                    s.link = Link::from_name(vs)?;
                    saw_state = true;
                }
                b"ssid" => s.ssid = parse_ssid(v)?,
                b"bssid" => s.bssid = hex::decode_mac(v)?,
                b"chan" => s.chan = vs.parse().ok()?,
                b"signal" => s.signal = vs.parse().ok()?,
                b"security" => s.security = Security::from_name(vs)?,
                b"error" => s.error = Error::from_name(vs)?,
                b"retry_pending" => s.retry_pending = match v {
                    b"yes" => Some(true),
                    b"no" => Some(false),
                    _ => None,
                },
                b"scan_result" => s.scan_result = match v {
                    b"fresh" => Some(ScanResult::Fresh),
                    b"cached" => Some(ScanResult::Cached),
                    b"unverified" => Some(ScanResult::Unverified),
                    b"failed" => Some(ScanResult::Failed),
                    _ => None,
                },
                b"command_pending" => s.command_pending = match v {
                    b"yes" => Some(true),
                    b"no" => Some(false),
                    _ => None,
                },
                b"connects" => s.connects = Some(vs.parse().ok()?),
                b"disconnects" => s.disconnects = Some(vs.parse().ok()?),
                b"scans" => s.scans = vs.parse().ok()?,
                _ => Diagnostics::parse(&mut s.diagnostics, k, vs)?,
            }
        }
        saw_state.then_some(s)
    }
}

fn parse_ssid(v: &[u8]) -> Option<Ssid> {
    let mut raw = [0u8; crate::SSID_MAX];
    if v.len() > 2 * crate::SSID_MAX {
        return None;
    }
    let n = hex::decode(v, &mut raw)?;
    Ssid::new(&raw[..n])
}

fn parse_bss(rest: &[u8]) -> Option<Bss> {
    let mut b = Bss::EMPTY;
    for field in rest.split(|&c| c == b' ').filter(|f| !f.is_empty()) {
        let eq = field.iter().position(|&c| c == b'=')?;
        let (k, v) = (&field[..eq], &field[eq + 1..]);
        let vs = core::str::from_utf8(v).ok()?;
        match k {
            b"ssid" => b.ssid = parse_ssid(v)?,
            b"bssid" => b.bssid = hex::decode_mac(v)?,
            b"chan" => b.chan = vs.parse().ok()?,
            b"signal" => b.signal = vs.parse().ok()?,
            b"security" => b.security = Security::from_name(vs)?,
            _ => {}
        }
    }
    Some(b)
}

/// A no-allocation text writer into a caller buffer.
pub struct Writer<'a> {
    out: &'a mut [u8],
    n: usize,
}

impl<'a> Writer<'a> {
    pub fn new(out: &'a mut [u8]) -> Self {
        Self { out, n: 0 }
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.n
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.n == 0
    }

    pub fn str(&mut self, s: &str) -> Option<()> {
        let dst = self.out.get_mut(self.n..self.n + s.len())?;
        dst.copy_from_slice(s.as_bytes());
        self.n += s.len();
        Some(())
    }

    pub fn hex(&mut self, b: &[u8]) -> Option<()> {
        let n = hex::encode(b, self.out.get_mut(self.n..)?)?;
        self.n += n;
        Some(())
    }

    pub fn mac(&mut self, m: &Bssid) -> Option<()> {
        let n = hex::encode_mac(m, self.out.get_mut(self.n..)?)?;
        self.n += n;
        Some(())
    }

    pub fn num(&mut self, v: i64) -> Option<()> {
        if v < 0 { self.str("-")?; }
        self.unsigned(v.unsigned_abs())
    }

    pub fn unsigned(&mut self, mut u: u64) -> Option<()> {
        let mut buf = [0u8; 20];
        let mut i = buf.len();
        loop {
            i -= 1;
            buf[i] = b'0' + (u % 10) as u8;
            u /= 10;
            if u == 0 {
                break;
            }
        }
        self.str(core::str::from_utf8(&buf[i..]).ok()?)
    }

    fn kv_str(&mut self, k: &str, v: &str) -> Option<()> {
        self.str(k)?;
        self.str("=")?;
        self.str(v)?;
        self.str("\n")
    }

    fn kv_num(&mut self, k: &str, v: i64) -> Option<()> {
        self.str(k)?;
        self.str("=")?;
        self.num(v)?;
        self.str("\n")
    }
}
