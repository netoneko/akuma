//! The station: yoga7's MT7925 as `/dev/wifi0`'s backend (`mt7925wifi`),
//! wifi stages W3–W5 of `docs/archive/AKUMA_WIFI_MT7925.md`.
//!
//! `mt7925.rs` brings the card up to a station interface that can scan and
//! hands it over as a [`Card`]; from then on one daemon owns it. Where the
//! rtw89 station replays recorded register scripts, this card is driven by
//! firmware commands, so a join is a handful of UNI records
//! (`akuma_mt7925::join`) around frames this module sends and answers:
//!
//! | step | what |
//! |---|---|
//! | scan | `SCAN_REQ` over every channel, beacons from the event ring until `SCAN_DONE` |
//! | prepare | `BSS_INFO` (the access point, not yet connected), `STA_REC` for it |
//! | channel | `ROC` acquire, until the firmware grants the channel |
//! | authenticate | open system, transaction 1 → 2 |
//! | associate | HT20 or legacy WMM request → response, AID |
//! | joined | `BSS_INFO` connected (20 MHz RLM), `STA_REC` associated, the beacon filter and slot time, `ROC` abort |
//! | 4-way handshake | message 1 → 2, message 3 → 4 ([`Supplicant`]; EAPOL as data frames) |
//! | keys | `BSS_INFO` with the cipher, pairwise then group key (`STA_REC_KEY_V3`), after message 4 left |
//! | HT data | host ADDBA, firmware BA records and host RX reorder before replay checking |
//!
//! The station stays on the primary 20 MHz channel. The card
//! encrypts and decrypts (CCMP); the replay check is here (`ccmp::Replay`,
//! packet numbers from the receive descriptor).
//!
//! Joins WPA2-PSK (CCMP, PSK AKM, no PMF) only; anything else answers
//! `unsupported`. Once joined the daemon is the link's poll loop: received
//! data goes to the stack as Ethernet over [`LINK`], the stack's frames go out
//! as protected QoS data.
//!
//! # Privacy
//!
//! The log carries SSIDs only as FNV-1a hashes and BSSIDs only as their OUI,
//! never a key. `/dev/wifi0` reports the real SSID and BSSID: that is its job,
//! and it is `0600`.

mod aggregation;

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

use akuma_ieee80211::sta::{self, Amsdu, AssocResp, Auth, Data, Goodbye};
use akuma_ieee80211::{ba, beacon, ccmp, fnv1a};
use akuma_mt7925::bringup::{Error as CardError, Stage};
use akuma_mt7925::join::{self, Ap, Band, Key, Phase, StaState};
use akuma_mt7925::mcu::uni;
use akuma_mt7925::scan;
use akuma_mt7925::station::{RESCANS_FOR_5GHZ, Reconnect, Wanted};
use akuma_mt7925::tx::Txd;
use akuma_net::queued::FRAME_MAX;
use akuma_wifi::cmd::{Command, CommandSlot};
use akuma_wifi::status::{Admit, Bss, Diagnostics, Error as JoinError, Link, ScanResult, Status, admit};
use akuma_wifi::{Bssid, IfName, MAX_BSS, PSK_LEN, Security, Ssid};
use akuma_wpa::eapol::{self, Action, Supplicant};
use spinning_top::Spinlock;

use crate::wifi::LINK;
use akuma_kernel_amd64::drivers::services::serial;

pub type Card = akuma_mt7925::bringup::Card<crate::mt7925::Regs, crate::mt7925::Statics>;

/// How long a scan may take before this gives up on `SCAN_DONE`.
const SCAN_MS: u64 = 8000;
static PROGRESS_US: AtomicU64 = AtomicU64::new(0);
/// How long the firmware may take to grant the channel (Linux's took 350 ms).
const ROC_GRANT_MS: u64 = 1500;
/// The channel time asked for, per join step (Linux's `maxinterval`).
const ROC_MS: u32 = 1000;
/// One management frame's wait for its answer, and how many sends.
const MGMT_REPLY_MS: u64 = 300;
const MGMT_TRIES: u32 = 4;
/// The 4-way handshake, from association on.
const HANDSHAKE_MS: u64 = 10_000;
const JOIN_ATTEMPTS: u32 = 3;
const IDLE_MS: u64 = 50;
const POLL_MS: u64 = 2;
/// How long a deauthentication is given to leave the card before a rejoin.
const LEAVE_US: u64 = 20_000;
/// Buffers drained from a ring per look.
const DRAIN: usize = 64;
/// TX status ids: authentication, association, EAPOL.
const PID_AUTH: u8 = 4;
const PID_ASSOC: u8 = 5;
const PID_EAPOL: u8 = 6;
/// The link report's period.
const LINK_REPORT_US: u64 = 60_000_000;

static CARD: Spinlock<Option<Card>> = Spinlock::new(None);
static IDENTITY: Spinlock<([u8; 6], u8)> = Spinlock::new(([0; 6], 0));
static ADOPTED: AtomicBool = AtomicBool::new(false);
static STATUS: Spinlock<Option<Status>> = Spinlock::new(None);

/// The scan being collected, and what the latest good scan's beacons said of
/// each access point. At `MAX_BSS` these occupy several KiB each,
/// too much for the daemon's 32 KiB stack. Only the daemon takes them; the scan
/// takes `SCAN` per beacon, never across a nap.
static SCAN: Spinlock<ScanTable> =
    Spinlock::new(ScanTable { found: [Bss::EMPTY; MAX_BSS], extra: [NO_EXTRA; MAX_BSS] });
static EXTRA: Spinlock<[Extra; MAX_BSS]> = Spinlock::new([NO_EXTRA; MAX_BSS]);

struct ScanTable {
    found: [Bss; MAX_BSS],
    extra: [Extra; MAX_BSS],
}
static REQUEST: Spinlock<CommandSlot> = Spinlock::new(CommandSlot::Idle);
static STOP: AtomicBool = AtomicBool::new(false);
static SLOT: AtomicUsize = AtomicUsize::new(usize::MAX);
/// The daemon's heartbeat: laps of its loop, and when the last one began.
/// A `/dev/wifi0` request that finds it a second stale says so in the log
/// (the yoga7's first all-cores boot lost its daemon after a failed join and
/// nothing recorded where: [`check_heartbeat`]).
static LAPS: AtomicU64 = AtomicU64::new(0);
static LAST_LAP_US: AtomicU64 = AtomicU64::new(0);
/// A heartbeat older than this, when a request arrives, is reported.
const STALE_US: u64 = 1_000_000;
/// Received normal frames the decoder refused (bad FCS, a decrypt failure,
/// a translated header), for the link report.
static RX_REFUSED: AtomicU32 = AtomicU32::new(0);

fn say(what: &str) {
    serial::puts("[mt7925] ");
    serial::puts(what);
    serial::puts("\n");
}

fn say_dec(what: &str, v: u64) {
    serial::puts("[mt7925] ");
    serial::puts(what);
    serial::puts(" ");
    serial::put_dec(v);
    serial::puts("\n");
}

fn put_oui(b: &Bssid) {
    for (i, x) in b[..3].iter().enumerate() {
        if i > 0 {
            serial::puts(":");
        }
        serial::put_hexn(u64::from(*x), 2);
    }
    serial::puts(":xx:xx:xx");
}

fn card_error(what: &str, e: CardError) {
    serial::puts("[mt7925] ");
    serial::puts(what);
    serial::puts(": ");
    let (stage, detail) = match e {
        CardError::Poll(s, v) => (s, u64::from(v)),
        CardError::Refused(s, st) => (s, u64::from(st)),
        CardError::Timeout(s, _)
        | CardError::RingFull(s)
        | CardError::TooLong(s)
        | CardError::File(s, _)
        | CardError::Read(s)
        | CardError::BadEvent(s) => (s, 0),
    };
    serial::puts(stage.name());
    serial::puts(match e {
        CardError::Timeout(..) => " timed out",
        CardError::Refused(..) => " refused, status 0x",
        CardError::RingFull(_) => " ring full",
        CardError::TooLong(_) => " too long",
        CardError::BadEvent(_) => " bad answer",
        _ => " failed 0x",
    });
    if matches!(e, CardError::Refused(..) | CardError::Poll(..)) {
        serial::put_hex(detail);
    }
    serial::puts("\n");
}

/// Take the card `mt7925::init` kept up as a station interface with address
/// `mac`, and become `/dev/wifi0`'s backend. The daemon ([`spawn`]) starts
/// once the scheduler runs.
pub fn adopt(card: Card, mac: [u8; 6], ht_nss: u8) {
    *IDENTITY.lock() = (mac, ht_nss);
    LINK.set_mac(mac);
    LINK.on_transmit(wake_daemon);
    ADOPTED.store(true, Ordering::Release);
    *CARD.lock() = Some(card);
    if let Some(iface) = IfName::new(b"wlan0") {
        let mut s = Status::no_radio(iface);
        s.radio = "mt7925";
        s.diagnostics = Some(Diagnostics::default());
        s.connects = Some(0);
        s.disconnects = Some(0);
        s.retry_pending = Some(false);
        *STATUS.lock() = Some(s);
    }
    crate::wifi::register_mt7925();
}

/// Is the wifi station this boot's network link?
#[must_use]
pub fn is_link() -> bool {
    ADOPTED.load(Ordering::Acquire)
}

/// Start the daemon, if a card was adopted. Called once the scheduler runs.
pub fn spawn() {
    if !ADOPTED.load(Ordering::Acquire) {
        return;
    }
    // Pinned to the boot core, where it ran on every `nosmp` boot. Free to
    // migrate, the yoga7's first all-cores boot lost it after a failed join
    // (no lap for tens of seconds while the rest of the kernel ran): until
    // `check_heartbeat` says why, keep it where it is known to work.
    match akuma_kernel_amd64::drivers::services::sched::spawn_daemon_on_large(daemon, 0) {
        Some(slot) => SLOT.store(slot, Ordering::Release),
        None => say("no task slot for the station daemon"),
    }
}

/// Render the status for a `/dev/wifi0` read.
pub fn write_status(out: &mut [u8]) -> Option<usize> {
    // Live values first, outside the status lock: the network calls take the
    // stack's own lock.
    let slot = SLOT.load(Ordering::Acquire);
    let parked = slot != usize::MAX && akuma_kernel_amd64::drivers::services::sched::is_blocked(slot);
    let dhcp_enabled = akuma_net::smoltcp_net::is_dhcp_enabled();
    let dhcp_configured = akuma_net::smoltcp_net::is_dhcp_configured();
    let dhcp = akuma_net::smoltcp_net::dhcp_diagnostics();
    let dns = akuma_net::smoltcp_net::static_ipv4().dns;
    let polls = akuma_net::smoltcp_net::poll_count() as u64;
    let busy = REQUEST.lock().is_busy();
    // Patched and rendered in place: the status carries `MAX_BSS` results
    // (about 11 KiB), and a copy of it would sit on this 32 KiB syscall stack.
    let mut guard = STATUS.lock();
    let status = guard.as_mut()?;
    status.command_pending = Some(busy);
    if let Some(d) = status.diagnostics.as_mut() {
        d.daemon_progress_us = PROGRESS_US.load(Ordering::Acquire);
        d.daemon_laps = LAPS.load(Ordering::Relaxed);
        d.daemon_last_lap_us = LAST_LAP_US.load(Ordering::Acquire);
        d.daemon_parked = u64::from(parked);
        d.dhcp_enabled = u64::from(dhcp_enabled);
        d.dhcp_configured = u64::from(dhcp_configured);
        d.dhcp_starts = dhcp.starts;
        d.dhcp_leases = dhcp.leases;
        d.dhcp_deconfigurations = dhcp.deconfigurations;
        d.dhcp_last_event_us = dhcp.last_event_us;
        d.resolver_ipv4 = u64::from(u32::from_be_bytes(dns));
        d.net_polls = polls;
    }
    status.write(out)
}

/// Queue a command if the previous explicit command has completed.
pub fn request(c: Command) -> bool {
    if !REQUEST.lock().submit(c) {
        return false;
    }
    wake_daemon();
    check_heartbeat();
    true
}

/// Report a daemon that has not started a lap for [`STALE_US`]: how long,
/// how many laps it ran, and whether the scheduler has it parked (a lost
/// wakeup) or not (stuck running, or runnable and never picked).
fn check_heartbeat() {
    let slot = SLOT.load(Ordering::Acquire);
    let last = LAST_LAP_US.load(Ordering::Acquire);
    let now = now_us();
    let progress = PROGRESS_US.load(Ordering::Acquire).max(last);
    if slot == usize::MAX || !akuma_mt7925::station::progress_stale(now, last, progress, STALE_US) {
        return;
    }
    akuma_primitives::safe_print!(192,
        "[mt7925] daemon progress stale: progress {} ms ago, last lap {} ms ago, laps {}, parked={}\n",
        (now - progress) / 1000, (now - last) / 1000, LAPS.load(Ordering::Relaxed),
        akuma_kernel_amd64::drivers::services::sched::is_blocked(slot));
}

fn wake_daemon() {
    let slot = SLOT.load(Ordering::Acquire);
    if slot != usize::MAX {
        akuma_kernel_amd64::drivers::services::sched::wake(slot);
    }
}

/// The reset path is about to power the card off under the daemon.
pub fn stop() {
    STOP.store(true, Ordering::Release);
}

fn with_status(f: impl FnOnce(&mut Status)) {
    if let Some(s) = STATUS.lock().as_mut() {
        let before = s.link;
        f(s);
        if before != s.link && let Some(d) = s.diagnostics.as_mut() {
            d.state_since_us = now_us();
        }
    }
}

// Records survive recovery and explicit commands; no credentials or frames.
fn note_disconnect(source: u64, reason: u16) {
    akuma_primitives::safe_print!(128, "[mt7925] disconnect: {}, reason {}\n",
        akuma_wifi::status::disconnect_source_name(source), reason);
    with_status(|s| {
        if let Some(d) = s.diagnostics.as_mut() {
            d.last_disconnect_us = now_us();
            d.disconnect_source = source;
            d.disconnect_reason = u64::from(reason);
            match source {
                1 => d.local_leaves += 1,
                2 => d.deauths += 1,
                3 => d.disassocs += 1,
                4 => d.beacon_losses += 1,
                _ => {}
            }
        }
    });
}

fn now_us() -> u64 {
    akuma_kernel_amd64::drivers::services::net::uptime_us()
}

fn nap(ms: u64) {
    PROGRESS_US.store(now_us(), Ordering::Release);
    // A park inside a dropped-BKL window breaks the resume protocol: step back into the lock
    // for it when the lap is running unlocked (`unlocked`).
    let relock = UNLOCKED.swap(false, Ordering::Relaxed);
    if relock {
        akuma_kernel_amd64::drivers::services::smp::bkl_window_close();
    }
    akuma_kernel_amd64::drivers::services::sched::block_until_deadline(now_us() + ms * 1000);
    if relock {
        akuma_kernel_amd64::drivers::services::smp::bkl_window_open();
        UNLOCKED.store(true, Ordering::Relaxed);
    }
}

/// The daemon is inside [`unlocked`]. Only the daemon thread reads or writes it.
static UNLOCKED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Run `f` with the BKL released: the steady-state lap (draining the rings, handing frames to
/// `LINK`, the stats snapshot), whose state sits behind this daemon's own locks (`CARD`, held for
/// its whole life; `LINK`, `aggregation::RX`, `STATUS`). Held, the lap was 8.5% of an idle
/// yoga7's wall time with the BKL taken, 426 laps/s of 200 us, and every idle core's locked lap
/// queued behind it (`/proc/bkl` `runslot=`). Scan, join and connect stay locked: they nap.
fn unlocked<R>(f: impl FnOnce() -> R) -> R {
    akuma_kernel_amd64::drivers::services::smp::bkl_window_open();
    UNLOCKED.store(true, Ordering::Relaxed);
    let r = f();
    UNLOCKED.store(false, Ordering::Relaxed);
    akuma_kernel_amd64::drivers::services::smp::bkl_window_close();
    r
}

fn park_forever() -> ! {
    loop {
        nap(60_000);
    }
}

fn stopped() -> bool {
    STOP.load(Ordering::Acquire)
}

/// What a beacon's RSN element and privacy bit make of a network.
fn security_of(b: &beacon::Bss<'_>) -> Security {
    match b.rsn {
        None if !b.privacy() => Security::Open,
        Some(r)
            if r.akm_psk && r.pairwise_ccmp && r.group == beacon::SUITE_CCMP && r.caps & (1 << 6) == 0 =>
        {
            Security::Wpa2Psk
        }
        _ => Security::Other,
    }
}

/// The join's view of an access point, beyond `Bss`: from its beacon.
#[derive(Clone, Copy)]
struct Extra {
    ht: Option<beacon::Ht20>,
    bssid: Bssid,
    interval: u16,
    basic_rates: u16,
    dtim: u8,
}

const NO_EXTRA: Extra = Extra { ht: None, bssid: [0; 6], interval: 100, basic_rates: 0, dtim: 1 };

/// The rates (Supported and Extended Supported Rates elements) and the DTIM
/// period (TIM element) of a beacon's elements.
fn rates_and_dtim(ies: &[u8], band: Band) -> (u16, u8) {
    let mut rates = [0u8; 16];
    let (mut n, mut dtim, mut at) = (0, 1, 0);
    while at + 2 <= ies.len() {
        let (id, len) = (ies[at], usize::from(ies[at + 1]));
        let Some(v) = ies.get(at + 2..at + 2 + len) else { break };
        match id {
            1 | 50 => {
                for r in v {
                    if n < rates.len() {
                        rates[n] = *r;
                        n += 1;
                    }
                }
            }
            5 if len >= 2 => dtim = v[1].max(1),
            _ => {}
        }
        at += 2 + len;
    }
    (join::basic_rates(band, &rates[..n]), dtim)
}

/// The association the station holds.
struct Peer {
    ap: Ap,
    supplicant: Supplicant,
    /// The pairwise key is in the card: EAPOL goes out protected from here on.
    keyed: bool,
    replay: ccmp::Replay,
    tx_ba: ba::Originator,
}

#[derive(Default)]
struct LinkStats {
    rx_data: u32,
    rx_group: u32,
    rx_replay: u32,
    rx_clear: u32,
    rx_undecrypted: u32,
    delivered: u32,
    tx: u32,
    tx_failed: u32,
    heard: u32,
    beacons: u32,
    amsdu: u32,
    ampdu: u32,
    ba_probes: u32,
    ba_requests: u32,
    actions: u32,
    bar: u32,
    tid_seen: u16,
    replay_tids: u16,
    last_replay_tid: u8,
    last_replay_pn: u64,
    last_replay_prev_pn: u64,
    last_replay_key: u8,
    last_replay_seq: u16,
}

struct Station {
    ht_nss: u8,
    mac: [u8; 6],
    peer: Option<Peer>,
    reconnect: Reconnect,
    roc_token: u8,
    scan_seq: u8,
    scan_fence: scan::CompletionFence,
    beacon_filter: Option<bool>,
    stats: LinkStats,
    next_report: u64,
    liveness: akuma_mt7925::station::RxLiveness,
    /// The access point of the last successful join, with what its beacon said.
    last: Option<(Bss, Extra)>,
    /// Set when a joined link is lost: the next join tries that access point
    /// once, on its channel, before scanning.
    rejoin: Option<Bss>,
}

type Joined = Result<(), JoinError>;

/// Every 802.11 frame waiting on either ring, located; the rings' TX-free
/// notifications and TX statuses are consumed by the card on the way.
fn drain(card: &mut Card, mut f: impl FnMut(&scan::Frame<'_>)) {
    drain_until(card, |fr| {
        f(fr);
        false
    });
}

/// Stop on a BA action so the borrowed DMA frame can be released and the
/// command applied before consuming the next MPDU.
fn drain_until(card: &mut Card, mut f: impl FnMut(&scan::Frame<'_>) -> bool) {
    PROGRESS_US.store(now_us(), Ordering::Release);
    for _ in 0..DRAIN {
        let Some(b) = card.next_rx() else { break };
        match scan::frame(b) {
            Some(fr) => {
                if f(&fr) {
                    return;
                }
            }
            None if akuma_mt7925::tx::pkt_type(b) == Some(2) => {
                RX_REFUSED.fetch_add(1, Ordering::Relaxed);
            }
            None => {}
        }
    }
    for _ in 0..DRAIN {
        let Some(b) = card.next_event() else { break };
        if let Some(fr) = scan::frame(b)
            && f(&fr)
        {
            return;
        }
    }
}

/// Check the PN only after any Block Ack reordering.
fn fresh(replay: &mut ccmp::Replay, f: &[u8], d: &scan::Decrypted, stats: &mut LinkStats) -> bool {
    let qos = f.len() > 25 && f[0] & 0x8c == 0x88;
    let rx = ccmp::Rx { group: f[4] & 1 != 0, tid: if qos { f[24] & 0x0f } else { 0 }, keyid: d.keyid, pn: d.pn };
    stats.tid_seen |= 1 << rx.tid;
    let previous = replay.last_pn(&rx).unwrap_or(0);
    let ok = replay.accept(&rx);
    if !ok {
        stats.rx_replay += 1;
        stats.replay_tids |= 1 << rx.tid;
        stats.last_replay_tid = rx.tid;
        stats.last_replay_pn = rx.pn;
        stats.last_replay_prev_pn = previous;
        stats.last_replay_key = rx.keyid | if rx.group { 4 } else { 0 };
        stats.last_replay_seq = u16::from_le_bytes([f[22], f[23]]);
    }
    ok
}

/// One received frame to the stack as Ethernet.
fn deliver(da: &Bssid, sa: &Bssid, ethertype: u16, payload: &[u8], stats: &mut LinkStats) -> bool {
    let mut eth = [0u8; FRAME_MAX];
    let n = 14 + payload.len();
    if n > FRAME_MAX {
        return false;
    }
    eth[..6].copy_from_slice(da);
    eth[6..12].copy_from_slice(sa);
    eth[12..14].copy_from_slice(&ethertype.to_be_bytes());
    eth[14..n].copy_from_slice(payload);
    let ok = LINK.deliver(&eth[..n]);
    if ok {
        stats.delivered += 1;
    }
    ok
}

extern "C" fn daemon() -> ! {
    // The card stays in its static, locked for good by its one user: moved
    // onto this stack it would cost 4 KiB of the daemon stack that the
    // join's frame buffers also live on (docs/archive/AKUMA_AMD64_ON_RYZEN_LAPTOP.md
    // § 5.6, the 24 KiB value).
    let mut held = CARD.lock();
    let Some(card) = held.as_mut() else {
        drop(held);
        park_forever()
    };
    let (mac, ht_nss) = *IDENTITY.lock();
    let mut st = Station {
        mac,
        ht_nss,
        peer: None,
        reconnect: Reconnect::default(),
        roc_token: 0,
        scan_seq: 1,
        scan_fence: scan::CompletionFence::default(),
        beacon_filter: Some(false),
        stats: LinkStats::default(),
        next_report: 0,
        liveness: akuma_mt7925::station::RxLiveness::default(),
        last: None,
        rejoin: None,
    };
    with_status(|s| s.link = Link::Down);
    say("station daemon running");
    loop {
        LAPS.fetch_add(1, Ordering::Relaxed);
        LAST_LAP_US.store(now_us(), Ordering::Release);
        if stopped() {
            park_forever();
        }
        let req = REQUEST.lock().begin();
        match req {
            Some(Command::Scan { .. }) => st.scan(card, true),
            Some(Command::Connect { ssid, psk, bssid, prefer_5ghz, .. }) => {
                // Joined already: leave first, or the access point still
                // holds the old association and ignores the new
                // authentication (yoga7: "auth: tx acked, no answer" x3).
                st.leave(card);
                st.clear_peer(card);
                st.reconnect.connect(Wanted { ssid, psk, bssid, prefer_5ghz });
                with_status(|s| s.start_connect(ssid));
                st.join_wanted(card);
            }
            Some(Command::Disconnect { .. }) => {
                st.leave(card);
                st.disconnect(card);
            }
            None => {
                unlocked(|| st.idle(card));
                if st.reconnect.due(now_us()) {
                    st.join_wanted(card);
                }
            }
        }
        unlocked(|| st.publish_stats(card));
        if req.is_some() {
            REQUEST.lock().finish();
        }
        nap(if st.peer.is_some() { POLL_MS } else { IDLE_MS });
    }
}

impl Station {
    fn publish_stats(&self, card: &mut Card) {
        let rx = card.rx.snapshot(&mut card.hw.bus, &card.mem);
        let evt = card.evt.snapshot(&mut card.hw.bus, &card.mem);
        with_status(|s| {
            if let Some(d) = s.diagnostics.as_mut() {
                d.last_rx_us = self.liveness.last_rx_us;
                d.rx_silence_us = if self.peer.is_some() { now_us().saturating_sub(d.last_rx_us) } else { 0 };
                d.rx_beacons = u64::from(self.stats.beacons);
                d.rx_amsdu = u64::from(self.stats.amsdu);
                d.rx_actions = u64::from(self.stats.actions);
                d.rx_bar = u64::from(self.stats.bar);
                d.rx_tid_seen = u64::from(self.stats.tid_seen);
                d.rx_replay_tids = u64::from(self.stats.replay_tids);
                d.rx_last_replay_tid = u64::from(self.stats.last_replay_tid);
                d.rx_last_replay_pn = self.stats.last_replay_pn;
                d.rx_last_replay_prev_pn = self.stats.last_replay_prev_pn;
                d.rx_last_replay_key = u64::from(self.stats.last_replay_key);
                d.rx_last_replay_seq = u64::from(self.stats.last_replay_seq);
                d.mcu_intr_seen = u64::from(card.mcu_intr_seen);
                d.firmware_last_eid = u64::from(card.last_eid);
                d.rx_ring_head = u64::from(rx[0]);
                d.rx_ring_tail = u64::from(rx[1]);
                d.rx_ring_dma = u64::from(rx[2]);
                d.rx_ring_ctrl = u64::from(rx[3]);
                d.rx_ring_cpu = u64::from(rx[4]);
                d.evt_ring_head = u64::from(evt[0]);
                d.evt_ring_tail = u64::from(evt[1]);
                d.evt_ring_dma = u64::from(evt[2]);
                d.evt_ring_ctrl = u64::from(evt[3]);
                d.evt_ring_cpu = u64::from(evt[4]);
                d.rx_dma_packets = card.rx_packets;
                d.evt_dma_packets = card.evt_packets;
                d.rx_data = u64::from(self.stats.rx_data);
                d.rx_group = u64::from(self.stats.rx_group);
                d.rx_refused = u64::from(RX_REFUSED.load(Ordering::Relaxed));
                d.rx_delivered = u64::from(self.stats.delivered);
                d.rx_replayed = u64::from(self.stats.rx_replay);
                d.rx_clear = u64::from(self.stats.rx_clear);
                d.rx_undecrypted = u64::from(self.stats.rx_undecrypted);
                d.tx = u64::from(self.stats.tx);
                d.tx_failed = u64::from(self.stats.tx_failed);
                d.tokens_held = u64::from(card.tx_in_flight());
                d.tokens_freed = u64::from(card.tx_freed);
                d.rxq_dropped = u64::from(LINK.rx_dropped.load(Ordering::Relaxed));
                d.txq_dropped = u64::from(LINK.tx_dropped.load(Ordering::Relaxed));
                d.firmware_events = u64::from(card.unsolicited);
            }
        });
    }

    fn set_beacon_filter(&mut self, card: &mut Card, enabled: bool) -> bool {
        if self.beacon_filter == Some(enabled) {
            return true;
        }
        match card.uni(Stage::BssInfo, uni::BAND_CONFIG, &join::beacon_rx_filter(enabled)) {
            Ok(()) => {
                self.beacon_filter = Some(enabled);
                true
            }
            Err(e) => {
                self.beacon_filter = None;
                card_error("beacon RX filter", e);
                false
            }
        }
    }

    /// A passive scan of every channel. Associated, the radio stays on the
    /// access point's channel: the last results stand.
    fn scan(&mut self, card: &mut Card, requested: bool) {
        if self.peer.is_some() {
            with_status(|s| {
                s.scan_result = Some(ScanResult::Cached);
                s.scans = s.scans.wrapping_add(1);
            });
            return;
        }
        if !self.set_beacon_filter(card, false) {
            if requested {
                with_status(|s| {
                    s.scan_result = Some(ScanResult::Failed);
                    s.scans = s.scans.wrapping_add(1);
                });
            }
            return;
        }
        drain(card, |_| {});
        let attributable = self.scan_fence.begin(card.take_scan_done());

        let scan_start = now_us();
        let mut previous = Link::Down;
        with_status(|s| {
            previous = s.link;
            s.link = Link::Scanning;
        });
        self.scan_seq = self.scan_seq.wrapping_add(1) & 0x7f;
        let mut n = 0;
        let mut beacons = 0u32;
        let wanted = self.reconnect.wanted().map(|w| w.ssid);
        let mut needs_cancel = true;
        let accepted = match card.scan(self.scan_seq, &scan::CHANNELS) {
            Ok(()) => true,
            Err(e) => {
                needs_cancel = !matches!(e, akuma_mt7925::bringup::Error::Refused(..));
                card_error("scan", e);
                false
            }
        };
        let done_on_ack = card.take_scan_done();
        let mut saw_done = done_on_ack;
        if accepted {
            let deadline = now_us() + SCAN_MS * 1000;
            while now_us() < deadline && !stopped() {
                PROGRESS_US.store(now_us(), Ordering::Release);
                let mut any = false;
                for _ in 0..DRAIN {
                    let Some(ev) = card.next_event() else { break };
                    any = true;
                    let Some(f) = scan::frame(ev) else { continue };
                    let Some(b) = beacon::parse(f.body, false) else { continue };
                    beacons += 1;
                    let signal = ((i16::from(f.rcpi) - 220) / 2) as i8;
                    let mut table = SCAN.lock();
                    let ScanTable { found, extra } = &mut *table;
                    if let Some(i) = found[..n].iter().position(|e| e.bssid == b.bssid) {
                        found[i].signal = found[i].signal.max(signal);
                        continue;
                    }
                    if b.ssid.is_empty() {
                        continue;
                    }
                    let Some(ssid) = Ssid::new(b.ssid) else { continue };
                    let chan = b.channel.unwrap_or(f.channel);
                    let new = Bss { ssid, bssid: b.bssid, chan: u16::from(chan), signal, security: security_of(&b) };
                    let slot = match admit(&found[..n], MAX_BSS, &new, wanted.as_ref()) {
                        Admit::Append => { n += 1; n - 1 }
                        Admit::Replace(i) => i,
                        Admit::Drop => continue,
                    };
                    let (basic_rates, dtim) = rates_and_dtim(b.ies, Band::of(chan));
                    found[slot] = new;
                    let ht = beacon::Ht20::negotiate(b.ies, chan, self.ht_nss);
                    extra[slot] = Extra { ht, bssid: b.bssid, interval: b.interval, basic_rates, dtim };
                }
                saw_done |= card.take_scan_done();
                if attributable && saw_done {
                    needs_cancel = false;
                    break;
                }
                while card.next_rx().is_some() {}
                if !any {
                    nap(POLL_MS * 5);
                }
            }
        }
        let outcome = if accepted && attributable && saw_done {
            // Frames preceding an early completion were consumed by the
            // synchronous MCU reply wait.
            if done_on_ack { ScanResult::Unverified } else { ScanResult::Fresh }
        } else if accepted && !attributable && (saw_done || n > 0) {
            ScanResult::Unverified
        } else {
            ScanResult::Failed
        };
        if needs_cancel {
            self.scan_fence.missed();
            if !stopped() && let Err(e) = card.cancel_scan(self.scan_seq) {
                card_error("cancel scan", e);
            }
        }
        serial::puts("[mt7925] scan: ");
        serial::put_dec(u64::from(beacons));
        serial::puts(" beacons, ");
        serial::put_dec(n as u64);
        serial::puts(match outcome {
            ScanResult::Fresh => " networks\n",
            ScanResult::Unverified => " networks (scan completion unverified)\n",
            _ => " networks (scan failed)\n",
        });
        if outcome != ScanResult::Failed {
            EXTRA.lock().copy_from_slice(&SCAN.lock().extra);
        }
        with_status(|s| {
            if outcome != ScanResult::Failed {
                s.bss.copy_from_slice(&SCAN.lock().found);
                s.nbss = n;
            }
            if requested {
                s.scan_result = Some(outcome);
                s.scans = s.scans.wrapping_add(1);
            }
            if let Some(d) = s.diagnostics.as_mut() {
                d.scan_elapsed_us = now_us().saturating_sub(scan_start);
                d.scan_beacons = u64::from(beacons);
            }
            s.link = previous;
        });
    }

    fn select_ap(&mut self) -> Option<Bss> {
        let status = STATUS.lock();
        self.reconnect.select_ap(status.as_ref()?.results())
    }

    fn wants_5ghz_rescan(&self, picked: Option<&Bss>) -> bool {
        let status = STATUS.lock();
        status.as_ref().is_some_and(|s| self.reconnect.wants_5ghz_rescan(s.results(), picked))
    }

    /// The network prefers 5 GHz but the scan saw it only on 2.4 GHz: look
    /// again (`RESCANS_FOR_5GHZ` times) before settling for `ap`.
    fn look_for_5ghz(&mut self, card: &mut Card, mut ap: Option<Bss>) -> Option<Bss> {
        for _ in 0..RESCANS_FOR_5GHZ {
            if stopped() || !self.wants_5ghz_rescan(ap.as_ref()) {
                break;
            }
            serial::puts("[mt7925] join: only 2.4 GHz seen; rescanning for 5 GHz\n");
            self.scan(card, false);
            ap = self.select_ap().or(ap);
        }
        ap
    }

    fn join_wanted(&mut self, card: &mut Card) {
        let Some(w) = self.reconnect.wanted() else { return };
        with_status(|s| s.link = Link::Associating);
        // A lost link first tries the access point it had, once and without a
        // scan: a beacon loss is usually a blip, and a sweep costs seconds (more
        // on 5 GHz, whose passive channels can need rescans). No answer, and
        // the scan below runs as before.
        let direct = self.rejoin.take().filter(|b| b.ssid == w.ssid && w.bssid.is_none_or(|pin| pin == b.bssid));
        if let Some(b) = direct {
            serial::puts("[mt7925] rejoin: the lost access point first, no scan\n");
            if self.join(card, &w, b, 1).is_ok() {
                self.joined(b);
                return;
            }
            serial::puts("[mt7925] rejoin: no answer; scanning\n");
        }
        let ap = self.select_ap().or_else(|| {
            self.scan(card, false);
            self.select_ap()
        });
        let ap = self.look_for_5ghz(card, ap);
        let result = ap.ok_or(JoinError::NotFound).and_then(|bss| self.join(card, &w, bss, JOIN_ATTEMPTS));
        match (result, ap) {
            (Ok(()), Some(bss)) => self.joined(bss),
            (Ok(()), None) => self.reconnect.connected(),
            (Err(e), _) => {
                let retry_in_ms = self.reconnect.failed(now_us(), e, ap);
                serial::puts("[mt7925] join failed: ");
                serial::puts(e.name());
                with_status(|s| {
                    s.link = Link::Failed;
                    s.error = e;
                    s.retry_pending = Some(retry_in_ms.is_some());
                    s.bssid = [0; 6];
                    s.chan = 0;
                    s.signal = 0;
                    // Rescan before retrying so the AP can move channels. Not after
                    // `not-found`: that scan did not list the network, so the
                    // retry rescans anyway, and its results are what `wifi auto`
                    // reads to move to another known network
                    // (`AutoProfiles::switch_target`).
                    if retry_in_ms.is_some() && !matches!(e, JoinError::NotFound) {
                        s.nbss = 0;
                    }
                });
                if let Some(delay) = retry_in_ms {
                    serial::puts("; retrying in ");
                    serial::put_dec(delay / 1000);
                    serial::puts(" s\n");
                } else {
                    serial::puts("; not retrying\n");
                }
            }
        }
    }

    /// Joined `bss`: remember it for a direct rejoin.
    fn joined(&mut self, bss: Bss) {
        let extra = self.extra_for(&bss);
        self.last = Some((bss, extra));
        self.reconnect.connected();
    }

    /// What the latest scan's beacon said of `bss`, else what the last join's did.
    fn extra_for(&self, bss: &Bss) -> Extra {
        EXTRA.lock()
            .iter()
            .find(|e| e.bssid == bss.bssid)
            .copied()
            .or_else(|| self.last.filter(|(b, _)| b.bssid == bss.bssid).map(|(_, e)| e))
            .unwrap_or(NO_EXTRA)
    }

    fn join(&mut self, card: &mut Card, wanted: &Wanted, bss: Bss, attempts: u32) -> Joined {
        let ssid = &wanted.ssid;
        let extra = self.extra_for(&bss);
        let psk = match (bss.security, wanted.psk.as_ref()) {
            (Security::Wpa2Psk, Some(k)) => k,
            (Security::Wpa2Psk, None) => return Err(JoinError::AuthFailed),
            _ => return Err(JoinError::Unsupported),
        };
        let chan = u8::try_from(bss.chan).map_err(|_| JoinError::Unsupported)?;
        let ap = Ap {
            ht: extra.ht,
            bssid: bss.bssid,
            channel: chan,
            beacon_interval: extra.interval,
            basic_rates: if extra.basic_rates != 0 { extra.basic_rates } else { 0x15 },
        };
        serial::puts("[mt7925] join: bss ");
        put_oui(&bss.bssid);
        serial::puts(" ch ");
        serial::put_dec(u64::from(chan));
        serial::puts(" ssid#");
        serial::put_hexn(u64::from(fnv1a(ssid.as_bytes())), 8);
        serial::puts(" basic 0x");
        serial::put_hex(u64::from(ap.basic_rates));
        serial::puts(" dtim ");
        serial::put_dec(u64::from(extra.dtim));
        serial::puts("\n");
        with_status(|s| {
            s.link = Link::Associating;
            s.error = JoinError::None;
            s.retry_pending = Some(false);
            s.ssid = *ssid;
            s.bssid = bss.bssid;
            s.chan = bss.chan;
            s.signal = bss.signal;
            s.security = bss.security;
        });
        let mut last = JoinError::Timeout;
        for attempt in 1..=attempts {
            if stopped() {
                break;
            }
            with_status(|s| { if let Some(d) = s.diagnostics.as_mut() { d.join_attempts += 1; } });
            say_dec("join attempt", u64::from(attempt));
            match self.attempt(card, ssid, psk, &ap, extra.dtim) {
                Ok(()) => return Ok(()),
                Err(JoinError::Timeout) => last = JoinError::Timeout,
                Err(e) => return Err(e),
            }
        }
        Err(last)
    }

    fn uni(card: &mut Card, stage: Stage, id: u16, body: &[u8]) -> Result<(), JoinError> {
        card.uni(stage, id, body).map_err(|e| {
            card_error("join", e);
            JoinError::Timeout
        })
    }

    /// The channel for the next join step: `ROC` acquire, then the grant.
    fn roc(&mut self, card: &mut Card, chan: u8) -> Result<(), JoinError> {
        self.roc_token = self.roc_token.wrapping_add(1).max(1);
        card.roc_granted = false;
        let mut b = [0u8; 32];
        let n = join::roc_acquire(&mut b, chan, self.roc_token, ROC_MS).ok_or(JoinError::Timeout)?;
        Self::uni(card, Stage::Roc, uni::ROC, &b[..n])?;
        let t0 = now_us();
        while !card.roc_granted && now_us() < t0 + ROC_GRANT_MS * 1000 {
            drain(card, |_| {});
            nap(POLL_MS);
        }
        if card.roc_granted {
            say_dec("roc: granted after ms", (now_us() - t0) / 1000);
        } else {
            say("roc: no grant; going ahead");
        }
        Ok(())
    }

    fn roc_abort(&self, card: &mut Card) {
        let mut b = [0u8; 16];
        if let Some(n) = join::roc_abort(&mut b, self.roc_token) {
            let _ = Self::uni(card, Stage::Roc, uni::ROC, &b[..n]);
        }
    }

    /// Send a management frame and wait for the answer `want` picks out, up
    /// to [`MGMT_TRIES`] sends.
    fn exchange<T>(
        card: &mut Card,
        what: &str,
        frame: &[u8],
        d: &Txd,
        mut want: impl FnMut(&[u8]) -> Option<T>,
    ) -> Result<Option<T>, JoinError> {
        for _ in 0..MGMT_TRIES {
            card.last_txs = None;
            if let Err(e) = card.send_frame(frame, d) {
                card_error(what, e);
                return Err(JoinError::Timeout);
            }
            let deadline = now_us() + MGMT_REPLY_MS * 1000;
            let mut got = None;
            while now_us() < deadline && got.is_none() {
                drain(card, |fr| {
                    if got.is_none() {
                        got = want(fr.body); // auth/assoc are always clear
                    }
                });
                if got.is_none() {
                    nap(POLL_MS);
                }
            }
            if let Some(s) = card.last_txs {
                serial::puts("[mt7925] ");
                serial::puts(what);
                serial::puts(if s.acked { ": tx acked" } else { ": tx NOT acked" });
                serial::puts(if got.is_some() { ", answered\n" } else { ", no answer\n" });
            }
            if got.is_some() {
                return Ok(got);
            }
        }
        serial::puts("[mt7925] ");
        serial::puts(what);
        serial::puts(": no answer; tx tokens in flight ");
        serial::put_dec(u64::from(card.tx_in_flight()));
        serial::puts(", freed ");
        serial::put_dec(u64::from(card.tx_freed));
        serial::puts("\n");
        Ok(None)
    }

    /// One join: records, authentication, association, records, handshake,
    /// keys.
    fn attempt(&mut self, card: &mut Card, ssid: &Ssid, psk: &[u8; PSK_LEN], ap: &Ap, dtim: u8) -> Joined {
        let mac = self.mac;
        let mut b = [0u8; 192];
        let n = join::bss_info(&mut b, ap, &mac, Phase::Prepare).ok_or(JoinError::Timeout)?;
        Self::uni(card, Stage::BssInfo, uni::BSS_INFO_UPDATE, &b[..n])?;
        let n = join::sta_rec(&mut b, ap, StaState::None).ok_or(JoinError::Timeout)?;
        Self::uni(card, Stage::StaRec, uni::STA_REC_UPDATE, &b[..n])?;
        self.roc(card, ap.channel)?;
        let mut negotiated = *ap;
        let r = self.associate(card, ssid, &mut negotiated, dtim);
        self.roc_abort(card);
        let aid = r?;
        self.handshake(card, psk, &negotiated, dtim, aid)
    }

    /// Authentication and association on the granted channel; the AID. The
    /// records for an associated station follow before the channel is given
    /// back.
    fn associate(&self, card: &mut Card, ssid: &Ssid, ap: &mut Ap, dtim: u8) -> Result<u16, JoinError> {
        let mac = self.mac;
        let band = ap.band();
        let rate = Some(band.basic_rates_idx());
        let mut buf = [0u8; 160];
        let len = sta::auth_request(&mut buf, &ap.bssid, &mac).ok_or(JoinError::Timeout)?;
        let d = Txd { wcid: join::AP_WCID, disable_ba: true, fixed_rate: rate, protect: false, pid: Some(PID_AUTH) };
        let auth = Self::exchange(card, "auth", &buf[..len], &d, |f| {
            Auth::parse(f).filter(|a| a.from == ap.bssid && a.to == mac && a.transaction == 2).map(|a| a.status)
        })?;
        match auth {
            None => return Err(JoinError::Timeout),
            Some(0) => say("auth: accepted"),
            Some(st) => {
                say_dec("auth: refused, status", u64::from(st));
                return Err(JoinError::Timeout);
            }
        }
        let len = sta::assoc_wmm(&mut buf, &ap.bssid, &mac, ssid.as_bytes(), band == Band::G5, ap.ht)
            .ok_or(JoinError::Timeout)?;
        let d = Txd { wcid: join::AP_WCID, disable_ba: true, fixed_rate: rate, protect: false, pid: Some(PID_ASSOC) };
        let (resp, confirmed) = Self::exchange(card, "assoc", &buf[..len], &d, |f| {
            let resp = AssocResp::parse(f).filter(|r| r.from == ap.bssid && r.to == mac)?;
            let ht = ap.ht.and_then(|ht| ht.confirm(f.get(30..)?, ap.channel));
            Some((resp, ht))
        })?
        .ok_or(JoinError::Timeout)?;
        if resp.status != 0 {
            say_dec("assoc: refused, status", u64::from(resp.status));
            return Err(JoinError::Timeout);
        }
        ap.ht = confirmed;
        say_dec("assoc: accepted, aid", u64::from(resp.aid));
        let mut b = [0u8; 192];
        let n = join::bss_info(&mut b, ap, &mac, Phase::Connected { dtim }).ok_or(JoinError::Timeout)?;
        Self::uni(card, Stage::BssInfo, uni::BSS_INFO_UPDATE, &b[..n])?;
        let n = join::sta_rec(&mut b, ap, StaState::Assoc { aid: resp.aid }).ok_or(JoinError::Timeout)?;
        Self::uni(card, Stage::StaRec, uni::STA_REC_UPDATE, &b[..n])?;
        let n = join::bmc_hdr_trans(&mut b).ok_or(JoinError::Timeout)?;
        Self::uni(card, Stage::StaRec, uni::STA_REC_UPDATE, &b[..n])?;
        let n = join::bcnft(&mut b, ap, dtim).ok_or(JoinError::Timeout)?;
        Self::uni(card, Stage::BssInfo, uni::BSS_INFO_UPDATE, &b[..n])?;
        let n = join::ifs(&mut b, band).ok_or(JoinError::Timeout)?;
        Self::uni(card, Stage::BssInfo, uni::BSS_INFO_UPDATE, &b[..n])?;
        Ok(resp.aid)
    }

    fn handshake(&mut self, card: &mut Card, psk: &[u8; PSK_LEN], ap: &Ap, dtim: u8, _aid: u16) -> Joined {
        let mac = self.mac;
        let mut snonce = [0u8; 32];
        if !akuma_kernel_amd64::drivers::services::net::rng_fill_checked(&mut snonce) {
            say("no randomness for the SNonce");
            return Err(JoinError::Timeout);
        }
        let mut peer = Peer {
            ap: *ap,
            supplicant: Supplicant::new(psk, ap.bssid, mac, snonce, &sta::RSN_IE),
            keyed: false,
            replay: ccmp::Replay::new(),
            tx_ba: ba::Originator::default(),
        };
        let deadline = now_us() + HANDSHAKE_MS * 1000;
        let mut mic_failures = 0u32;
        let mut early = ba::EarlyRequests::default();
        while now_us() < deadline {
            if stopped() {
                return Err(JoinError::Timeout);
            }
            let mut out = [0u8; eapol::HDR_LEN + eapol::MAX_KEY_DATA];
            let mut step: Option<Result<Action, eapol::Drop>> = None;
            let mut gone: Option<Goodbye> = None;
            drain(card, |fr| {
                let f = fr.body;
                if ap.ht.is_some() && f[0] == 0xd0 {
                    early.observe(f, &ap.bssid, &mac);
                }
                if step.is_some() {
                    return;
                }
                if let Some(g) = Goodbye::parse(f).filter(|g| g.applies_to(&ap.bssid, &mac)) {
                    gone = Some(g);
                } else if let Some(d) =
                    Data::parse(f, false).filter(|d| !d.protected && d.bssid == ap.bssid && d.ethertype == sta::ETHERTYPE_EAPOL)
                {
                    step = Some(peer.supplicant.handle(d.payload, &mut out));
                }
            });
            if let Some(g) = gone {
                note_disconnect(if g.deauth { 2 } else { 3 }, g.reason);
                say_dec("sent away during the handshake, reason", u64::from(g.reason));
                return Err(if mic_failures > 0 { JoinError::AuthFailed } else { JoinError::Timeout });
            }
            let Some(step) = step else {
                nap(POLL_MS);
                continue;
            };
            match step {
                Ok(Action::Send(len)) => {
                    send_eapol(card, &peer, &mac, &out[..len]).map_err(|()| JoinError::Timeout)?;
                    say("eapol: message 1 answered");
                }
                Ok(Action::Complete { len, tk, gtk, .. }) => {
                    let token = send_eapol(card, &peer, &mac, &out[..len]).map_err(|()| JoinError::Timeout)?;
                    // Message 4 goes out in the clear: it has to have left
                    // before the pairwise key is in the card.
                    let t0 = now_us();
                    while !card.tx_done(token) && now_us() < t0 + 200_000 {
                        // The AP can start RX BA immediately after message 4.
                        drain(card, |fr| {
                            if ap.ht.is_some() {
                                early.observe(fr.body, &ap.bssid, &mac);
                            }
                        });
                        nap(POLL_MS);
                    }
                    if !card.tx_done(token) {
                        say("eapol: message 4 not freed within 200 ms; installing keys anyway");
                    }
                    let mut b = [0u8; 192];
                    let n = join::bss_info(&mut b, ap, &mac, Phase::Keyed { dtim }).ok_or(JoinError::Timeout)?;
                    Self::uni(card, Stage::BssInfo, uni::BSS_INFO_UPDATE, &b[..n])?;
                    install_keys(card, &ap.bssid, &tk, gtk.idx, &gtk.key)?;
                    say_dec("eapol: message 3 answered, keys installed, group key id", u64::from(gtk.idx));
                    // Drop reports latched before enabling loss detection for
                    // this keyed association.
                    let _ = card.take_beacon_loss();
                    self.set_beacon_filter(card, true);
                    peer.keyed = true;
                    if let Some(ht) = ap.ht {
                        akuma_primitives::safe_print!(
                            96,
                            "[mt7925] connected HT20 nss={} tx_mcs={:#06x}\n",
                            ht.nss,
                            ht.tx_mcs
                        );
                        for a in early.pending() {
                            aggregation::handle(card, &mut peer, &mac, &mut aggregation::RX.lock(), a);
                        }
                    } else {
                        akuma_primitives::safe_print!(64, "[mt7925] connected legacy\n");
                    }
                    self.peer = Some(peer);
                    LINK.flush_transmit();
                    LINK.link_changed();
                    with_status(|s| {
                        s.link = Link::Connected;
                        s.error = JoinError::None;
                    });
                    return Ok(());
                }
                Ok(Action::Rekey { .. }) => say("eapol: group message before the pairwise keys; ignored"),
                Err(eapol::Drop::Mic) => {
                    mic_failures += 1;
                    say("eapol: MIC did not verify (wrong key?)");
                }
                Err(e) => say_dec("eapol: dropped, reason", e as u64),
            }
        }
        say("eapol: handshake timed out");
        Err(if mic_failures > 0 { JoinError::AuthFailed } else { JoinError::Timeout })
    }

    fn clear_peer(&mut self, card: &mut Card) -> bool {
        self.liveness = akuma_mt7925::station::RxLiveness::default();
        LINK.flush_transmit();
        if let Some(peer) = self.peer.as_mut() {
            aggregation::clear(card, peer);
        }
        let had_peer = self.peer.take().is_some();
        if had_peer {
            LINK.link_changed();
        }
        had_peer
    }

    fn link_lost(&mut self, card: &mut Card) {
        with_status(|s| { if let Some(d) = s.diagnostics.as_mut() { d.rejoins += 1; } });
        self.clear_peer(card);
        akuma_kernel_amd64::drivers::services::net::wake_netpoll();
        self.reconnect.link_lost(now_us());
        self.rejoin = self.last.map(|(b, _)| b);
        let rejoining = self.reconnect.wanted().is_some();
        with_status(|s| {
            s.link = if rejoining { Link::Associating } else { Link::Down };
            s.retry_pending = Some(rejoining);
            s.bssid = [0; 6];
            s.chan = 0;
            s.signal = 0;
            s.nbss = 0;
        });
    }

    /// Tell the access point the station is going (a deauthentication,
    /// [`sta::REASON_LEAVING`]) and forget the association. Nothing when not
    /// joined. The association itself is dropped by [`Station::clear_peer`].
    fn leave(&self, card: &mut Card) {
        if self.peer.is_none() { return; }
        note_disconnect(1, sta::REASON_LEAVING);
        self.send_leave(card);
    }

    /// Enqueue a leaving frame without replacing the already-recorded cause.
    fn send_leave(&self, card: &mut Card) {
        let Some(peer) = self.peer.as_ref() else { return };
        let (bssid, rate) = (peer.ap.bssid, peer.ap.band().basic_rates_idx());
        let mut f = [0u8; akuma_ieee80211::frame::HDR_LEN + 2];
        if let Some(n) = sta::deauth(&mut f, &bssid, &self.mac, sta::REASON_LEAVING) {
            let d = Txd { wcid: join::AP_WCID, disable_ba: true, fixed_rate: Some(rate), protect: false, pid: None };
            if card.send_frame(&f[..n], &d).is_ok() {
                // Let it go out before the next join resets the records.
                let t0 = now_us();
                while now_us() < t0 + LEAVE_US {
                    drain(card, |_| {});
                    nap(POLL_MS);
                }
            }
        }
    }

    /// Forget the association ([`Station::leave`] has told the access point).
    fn disconnect(&mut self, card: &mut Card) {
        self.reconnect.disconnect();
        if self.clear_peer(card) {
            say("disconnected");
        }
        self.set_beacon_filter(card, false);
        let _ = card.take_beacon_loss();
        with_status(Status::finish_disconnect);
    }

    /// Between requests: drain both rings; joined, deliver data, answer
    /// rekeys, notice being sent away, and send what the stack queued.
    fn idle(&mut self, card: &mut Card) {
        let mac = self.mac;
        let Some(peer) = self.peer.as_mut() else {
            drain(card, |_| {});
            let _ = card.take_beacon_loss();
            let mut sink = [0u8; FRAME_MAX];
            while LINK.next_transmit(&mut sink).is_some() {}
            return;
        };
        let bssid = peer.ap.bssid;
        let mut out = [0u8; eapol::HDR_LEN + eapol::MAX_KEY_DATA];
        let mut step: Option<Result<Action, eapol::Drop>> = None;
        let mut gone: Option<Goodbye> = None;
        let mut delivered = 0u32;
        let stats = &mut self.stats;
        let ht = peer.ap.ht.is_some();
        let mut rx = aggregation::RX.lock();
        let mut control = None;
        let mut expired = 0u8;
        let mut emit = |f: &[u8], decrypted: Option<scan::Decrypted>, stats: &mut LinkStats| {
            let protected = f[1] & 0x40 != 0;
            if let Some(d) = Data::parse_stripped(f).filter(|d| d.bssid == bssid) {
                stats.heard = stats.heard.wrapping_add(1);
                stats.rx_data += 1;
                if d.da[0] & 1 != 0 {
                    stats.rx_group += 1;
                }
                match (protected, decrypted) {
                    (true, None) => stats.rx_undecrypted += 1,
                    (true, Some(dec)) if !fresh(&mut peer.replay, f, &dec, stats) => {}
                    (false, _) if d.ethertype != sta::ETHERTYPE_EAPOL => stats.rx_clear += 1,
                    _ if d.ethertype == sta::ETHERTYPE_EAPOL => {
                        if step.is_none() {
                            step = Some(peer.supplicant.handle(d.payload, &mut out));
                        }
                    }
                    _ => {
                        if deliver(&d.da, &d.sa, d.ethertype, d.payload, stats) {
                            delivered += 1;
                        }
                    }
                }
            } else if let Some(a) = Amsdu::parse_stripped(f).filter(|a| a.bssid == bssid) {
                stats.heard = stats.heard.wrapping_add(1);
                stats.amsdu = stats.amsdu.wrapping_add(1);
                let Some(dec) = decrypted else {
                    stats.rx_undecrypted += 1;
                    return;
                };
                if !fresh(&mut peer.replay, f, &dec, stats) {
                    return;
                }
                for m in a.subframes() {
                    if m.ethertype != sta::ETHERTYPE_EAPOL && deliver(&m.da, &m.sa, m.ethertype, m.payload, stats) {
                        delivered += 1;
                    }
                }
            }
        };
        let now = now_us();
        drain_until(card, |fr| {
            let f = fr.body;
            if let Some(g) = Goodbye::parse(f).filter(|g| g.applies_to(&bssid, &mac)) {
                gone = Some(g);
                return true;
            }
            if beacon::parse(f, false).is_some_and(|b| b.bssid == bssid) {
                stats.beacons = stats.beacons.wrapping_add(1);
            }
            if f[10..16] == bssid {
                if f[0] == 0xd0 {
                    stats.actions = stats.actions.wrapping_add(1);
                    if ht {
                        control = ba::Action::parse(f, &bssid, &mac);
                        aggregation::note_action(f, control.is_some());
                        return control.is_some();
                    }
                }
                if f[0] == 0x84 {
                    stats.bar = stats.bar.wrapping_add(1);
                    if ht
                        && let Some((tid, ssn)) = ba::bar(f, &bssid, &mac)
                        && let Some(w) = rx.get_mut(usize::from(tid))
                    {
                        w.bar(now, ssn, &mut |f, dec| emit(f, Some(dec), stats));
                    }
                    return false;
                }
            }
            if ht
                && let Some(dec) = fr.decrypted
                && let Some((tid, seq)) = ba::qos_sequence(f, &bssid, &mac)
                && let Some(w) = rx.get_mut(usize::from(tid))
            {
                if fr.ampdu {
                    stats.ampdu = stats.ampdu.wrapping_add(1);
                }
                w.receive(now, seq, f, dec, &mut |f, dec| emit(f, Some(dec), stats));
            } else {
                emit(f, fr.decrypted, stats);
            }
            false
        });
        if ht {
            for (tid, w) in rx.iter_mut().enumerate() {
                if w.poll(now, &mut |f, dec| emit(f, Some(dec), stats)) {
                    expired |= 1 << tid;
                }
            }
        }
        let beacon_loss = card.take_beacon_loss().filter(|_| self.beacon_filter == Some(true));
        if let Some(g) = gone {
            note_disconnect(if g.deauth { 2 } else { 3 }, g.reason);
            say_dec("sent away by the access point, reason", u64::from(g.reason));
        } else if let Some(event) = beacon_loss {
            note_disconnect(4, u16::from(event.reason));
            say_dec("firmware reported beacon loss, reason", u64::from(event.reason));
        }
        if gone.is_some() || beacon_loss.is_some() {
            drop(rx);
            link_report(card, &self.stats);
            self.link_lost(card);
            return;
        }
        if ht {
            if expired != 0 {
                aggregation::poll_rx(card, peer, &mac, &mut rx, expired);
            }
            if let Some(a) = control {
                aggregation::handle(card, peer, &mac, &mut rx, a);
            }
            if aggregation::poll_tx(card, peer, &mac) {
                stats.ba_requests = stats.ba_requests.wrapping_add(1);
            }
        }
        drop(rx);
        if delivered > 0 {
            akuma_kernel_amd64::drivers::services::net::wake_netpoll();
        }
        let now = now_us();
        let mut eth = [0u8; FRAME_MAX];
        for _ in 0..LINK.capacity() {
            if peer.tx_ba.waiting() || !card.tx_has_room() {
                break;
            }
            let Some(n) = LINK.next_transmit(&mut eth) else { break };
            if n < 14 {
                continue;
            }
            let mut da = [0u8; 6];
            da.copy_from_slice(&eth[..6]);
            let ethertype = u16::from_be_bytes([eth[12], eth[13]]);
            self.stats.tx += 1;
            let data = ht && ethertype != sta::ETHERTYPE_EAPOL;
            let pid = (data && peer.tx_ba.need_status(now)).then_some(aggregation::PID_DATA);
            if send_data(card, peer, &mac, &da, ethertype, &eth[14..n], pid).is_err() {
                self.stats.tx_failed += 1;
            } else if data {
                if pid.is_some() {
                    self.stats.ba_probes = self.stats.ba_probes.wrapping_add(1);
                }
                peer.tx_ba.sent(now, aggregation::TX_TID);
            }
        }
        if LINK.take_refused() {
            akuma_kernel_amd64::drivers::services::net::wake_netpoll();
        }
        if now_us() >= self.next_report {
            self.next_report = now_us() + LINK_REPORT_US;
            link_report(card, &self.stats);
        }
        if matches!(step, Some(Err(_))) {
            with_status(|s| { if let Some(d) = s.diagnostics.as_mut() { d.eapol_drops += 1; } });
        }
        match step {
            Some(Ok(Action::Complete { len, fresh: false, .. })) => {
                // Message 3 again: the access point missed message 4.
                if send_eapol_as(card, peer, &mac, &out[..len], false).is_ok() {
                    say("eapol: message 3 retransmitted; message 4 sent again, in the clear");
                }
            }
            Some(Ok(Action::Send(len))) => {
                if send_eapol(card, peer, &mac, &out[..len]).is_ok() {
                    say("eapol: pairwise rekey: message 1 answered");
                }
            }
            Some(Ok(Action::Complete { len, tk, gtk, fresh: true })) => {
                if let Ok(token) = send_eapol(card, peer, &mac, &out[..len]) {
                    let t0 = now_us();
                    while !card.tx_done(token) && now_us() < t0 + 200_000 {
                        drain(card, |_| {});
                        nap(POLL_MS);
                    }
                    if install_keys(card, &peer.ap.bssid, &tk, gtk.idx, &gtk.key).is_ok() {
                        with_status(|s| { if let Some(d) = s.diagnostics.as_mut() { d.pairwise_rekeys += 1; } });
                        for w in aggregation::RX.lock().iter_mut() {
                            w.discard();
                        }
                        peer.replay.pairwise_rekeyed();
                        peer.replay.group_rekeyed();
                        say_dec("eapol: pairwise rekey: keys installed, group key id", u64::from(gtk.idx));
                    }
                }
            }
            Some(Ok(Action::Rekey { len, gtk })) if send_eapol(card, peer, &mac, &out[..len]).is_ok() => {
                let mut b = [0u8; 96];
                if let Some(n) = join::key(&mut b, &peer.ap.bssid, Key::Group { keyid: gtk.idx }, &gtk.key)
                    && Self::uni(card, Stage::Key, uni::STA_REC_UPDATE, &b[..n]).is_ok()
                {
                    with_status(|s| { if let Some(d) = s.diagnostics.as_mut() { d.group_rekeys += 1; } });
                    peer.replay.group_rekeyed();
                    say_dec("eapol: group rekey, key id", u64::from(gtk.idx));
                }
            }
            _ => {}
        }
        if self.liveness.observe(now_us(), self.stats.heard, self.stats.tx) {
            note_disconnect(5, 0);
            with_status(|s| { if let Some(d) = s.diagnostics.as_mut() { d.rx_stalls += 1; } });
            self.publish_stats(card);
            with_status(|s| { if let Some(d) = s.diagnostics.as_mut() {
                d.stall_rx_ring_indices = d.rx_ring_head | d.rx_ring_tail << 16 | d.rx_ring_dma << 32;
                d.stall_rx_ring_ctrl = d.rx_ring_ctrl;
                d.stall_rx_ring_cpu = d.rx_ring_cpu;
                d.stall_evt_ring_indices = d.evt_ring_head | d.evt_ring_tail << 16 | d.evt_ring_dma << 32;
                d.stall_evt_ring_ctrl = d.evt_ring_ctrl;
                d.stall_evt_ring_cpu = d.evt_ring_cpu;
                d.stall_rx_silence_us = d.rx_silence_us;
            } });
            akuma_primitives::safe_print!(128, "[mt7925] RX silence for 30 s with sustained TX; rejoining\n");
            self.send_leave(card);
            self.link_lost(card);
        }
    }
}

/// The pairwise key for the access point's entry, then the group key for the
/// interface's own.
fn install_keys(card: &mut Card, bssid: &Bssid, tk: &[u8; 16], gidx: u8, gtk: &[u8; 16]) -> Result<(), JoinError> {
    let mut b = [0u8; 96];
    let n = join::key(&mut b, bssid, Key::Pairwise, tk).ok_or(JoinError::Timeout)?;
    Station::uni(card, Stage::Key, uni::STA_REC_UPDATE, &b[..n])?;
    let n = join::key(&mut b, bssid, Key::Group { keyid: gidx }, gtk).ok_or(JoinError::Timeout)?;
    Station::uni(card, Stage::Key, uni::STA_REC_UPDATE, &b[..n])
}

/// A QoS data frame to `da` through the access point, protected once the
/// pairwise key is in the card: the card adds the CCMP header and MIC.
fn send_data(
    card: &mut Card,
    peer: &Peer,
    mac: &[u8; 6],
    da: &Bssid,
    ethertype: u16,
    payload: &[u8],
    pid: Option<u8>,
) -> Result<u16, ()> {
    send_data_as(card, peer, mac, da, ethertype, payload, pid, peer.keyed)
}

#[allow(clippy::too_many_arguments)]
fn send_data_as(
    card: &mut Card,
    peer: &Peer,
    mac: &[u8; 6],
    da: &Bssid,
    ethertype: u16,
    payload: &[u8],
    pid: Option<u8>,
    protect: bool,
) -> Result<u16, ()> {
    let mut f = [0u8; FRAME_MAX + 64];
    let n =
        sta::data_frame(&mut f, &peer.ap.bssid, mac, da, aggregation::TX_TID, 0, None, ethertype, payload).ok_or(())?;
    if protect {
        f[1] |= 0x40;
    }
    let eapol = ethertype == sta::ETHERTYPE_EAPOL;
    let d = Txd {
        wcid: join::AP_WCID,
        fixed_rate: eapol.then(|| peer.ap.band().basic_rates_idx()),
        protect,
        pid,
        // Preserve the legacy TXD. On HT, guard against a stale firmware
        // agreement even if the most recent disable command failed.
        disable_ba: peer.ap.ht.is_some() && peer.tx_ba.active().is_none(),
    };
    card.send_frame(&f[..n], &d).map_err(|e| card_error("data tx", e))
}

fn send_eapol(card: &mut Card, peer: &Peer, mac: &[u8; 6], body: &[u8]) -> Result<u16, ()> {
    let bssid = peer.ap.bssid;
    send_data(card, peer, mac, &bssid, sta::ETHERTYPE_EAPOL, body, Some(PID_EAPOL))
}

fn send_eapol_as(card: &mut Card, peer: &Peer, mac: &[u8; 6], body: &[u8], protect: bool) -> Result<u16, ()> {
    let bssid = peer.ap.bssid;
    send_data_as(card, peer, mac, &bssid, sta::ETHERTYPE_EAPOL, body, Some(PID_EAPOL), protect)
}

fn link_report(card: &Card, s: &LinkStats) {
    let n = |what: &str, v: u32| {
        serial::puts(what);
        serial::put_dec(u64::from(v));
    };
    if s.ba_probes != 0 || s.ampdu != 0 {
        akuma_primitives::safe_print!(
            128,
            "[mt7925] ba_probes={} addba_sent={} rx_ampdu_mpdu={}\n",
            s.ba_probes,
            s.ba_requests,
            s.ampdu
        );
    }
    serial::puts("[mt7925] link:");
    n(" rx data ", s.rx_data);
    n(" group ", s.rx_group);
    n(" refused ", RX_REFUSED.load(Ordering::Relaxed));
    n(" delivered ", s.delivered);
    n(" replayed ", s.rx_replay);
    n(" clear ", s.rx_clear);
    n(" undecrypted ", s.rx_undecrypted);
    n(" tx ", s.tx);
    n(" tx failed ", s.tx_failed);
    n(" tokens held ", card.tx_in_flight());
    n("/", u32::from(card.tx_token_limit()));
    n(" freed ", card.tx_freed);
    n(" queues ", LINK.capacity() as u32);
    n(" rxq dropped ", LINK.rx_dropped.load(Ordering::Relaxed));
    n(" txq dropped ", LINK.tx_dropped.load(Ordering::Relaxed));
    serial::puts(" laps ");
    serial::put_dec(LAPS.load(Ordering::Relaxed));
    serial::puts("\n");
}
