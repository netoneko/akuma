//! AP selection and reconnect policy used by the PCIe station.

use akuma_wifi::status::{Bss, Error};
use akuma_wifi::{Bssid, MAX_BSS, PSK_LEN, Security, Ssid};

const FIRST_RETRY_MS: u64 = 1_000;
const MAX_RETRY_MS: u64 = 30_000;

/// Extra scans a join makes when the SSID was seen only on 2.4 GHz and the
/// network prefers 5 GHz.
///
/// A 5 GHz DFS channel is scanned passively, so one
/// sweep can miss its beacon (yoga7 boot 29: the first scan saw only ch 11,
/// the next one ch 56 too).
pub const RESCANS_FOR_5GHZ: u8 = 2;

/// The 2.4 GHz band's channels are 1..=14; everything above is 5 GHz or higher.
#[must_use]
pub const fn is_5ghz(b: &Bss) -> bool {
    b.chan > 14
}

#[derive(Clone, Copy)]
pub struct Wanted {
    pub ssid: Ssid,
    pub psk: Option<[u8; PSK_LEN]>,
    pub bssid: Option<Bssid>,
    /// Rank a 5 GHz access point above any 2.4 GHz one, and rescan before
    /// settling for 2.4 GHz (`cmd::Command::Connect::prefer_5ghz`).
    pub prefer_5ghz: bool,
}

type Candidate = (Bssid, u16);

pub struct Reconnect {
    wanted: Option<Wanted>,
    at_us: Option<u64>,
    last_delay_ms: u64,
    tried: [Candidate; MAX_BSS],
    ntried: usize,
}

impl Default for Reconnect {
    fn default() -> Self {
        Self {
            wanted: None,
            at_us: None,
            last_delay_ms: 0,
            tried: [([0; 6], 0); MAX_BSS],
            ntried: 0,
        }
    }
}

impl Reconnect {
    pub fn connect(&mut self, wanted: Wanted) {
        self.disconnect();
        self.wanted = Some(wanted);
    }

    #[must_use]
    pub const fn wanted(&self) -> Option<Wanted> {
        self.wanted
    }

    pub fn disconnect(&mut self) {
        self.connected();
        self.wanted = None;
    }

    /// Prefer WPA2, then 5 GHz (unless `prefer_5ghz` is off) and signal. Retain an unsupported match so the
    /// driver can report its security error. A pin follows that BSSID across
    /// channels. An unpinned retry gives other compatible APs a turn.
    pub fn select_ap(&mut self, results: &[Bss]) -> Option<Bss> {
        let wanted = self.wanted?;
        let matches = |b: &&Bss| {
            b.ssid == wanted.ssid && wanted.bssid.is_none_or(|pin| pin == b.bssid)
        };
        let rank = |b: &&Bss| (wanted.prefer_5ghz && is_5ghz(b), b.signal);
        let compatible = || results.iter().filter(matches).filter(|b| b.security == Security::Wpa2Psk);
        let next = compatible()
            .filter(|b| !self.tried[..self.ntried].contains(&(b.bssid, b.chan)))
            .max_by_key(rank);
        if let Some(b) = next {
            return Some(*b);
        }
        let best = compatible().max_by_key(rank);
        if best.is_some() {
            self.ntried = 0;
        }
        best.or_else(|| results.iter().filter(matches).max_by_key(rank)).copied()
    }

    /// Should the join scan again before taking `picked`? Only when the network
    /// prefers 5 GHz, is not pinned to a BSSID, `picked` is 2.4 GHz, and the
    /// scan holds no 5 GHz access point of the SSID at all (one that is there
    /// but already failed is not a reason to look again).
    #[must_use]
    pub fn wants_5ghz_rescan(&self, results: &[Bss], picked: Option<&Bss>) -> bool {
        let Some(wanted) = self.wanted else { return false };
        wanted.prefer_5ghz
            && wanted.bssid.is_none()
            && picked.is_some_and(|b| !is_5ghz(b))
            && !results.iter().any(|b| b.ssid == wanted.ssid && is_5ghz(b))
    }

    pub fn connected(&mut self) {
        self.at_us = None;
        self.last_delay_ms = 0;
        self.ntried = 0;
    }

    pub fn link_lost(&mut self, now_us: u64) {
        self.connected();
        self.at_us = self.wanted.map(|_| now_us);
    }

    /// Terminal failures release ownership to userspace. Transient failures
    /// rescan and try again with exponential backoff.
    pub fn failed(&mut self, now_us: u64, error: Error, ap: Option<Bss>) -> Option<u64> {
        let wanted = self.wanted?;
        if !matches!(error, Error::NotFound | Error::Timeout) {
            self.disconnect();
            return None;
        }
        if let Some(ap) = ap
            && wanted.bssid.is_none()
            && self.ntried < self.tried.len()
        {
            self.tried[self.ntried] = (ap.bssid, ap.chan);
            self.ntried += 1;
        }
        let delay = (self.last_delay_ms * 2).clamp(FIRST_RETRY_MS, MAX_RETRY_MS);
        self.last_delay_ms = delay;
        self.at_us = Some(now_us.saturating_add(delay * 1000));
        Some(delay)
    }

    #[must_use]
    pub fn due(&self, now_us: u64) -> bool {
        self.at_us.is_some_and(|at| now_us >= at)
    }
}
