//! `/dev/wifi0`: the wifi control device (`proposals/AKUMA_WIFI_CONTROL.md`).
//!
//! Akuma has no supplicant — the WPA2 handshake will run in the kernel — so the
//! whole userspace/kernel boundary for wifi is this device: **write** a command
//! line (`scan wlan0`, `connect wlan0 <ssid-hex> <psk-hex | -> [bssid]`,
//! `disconnect wlan0`), **read** the driver's state as `key=value` lines plus
//! one `bss` line per scan result. The grammar and the text are `akuma-wifi`'s,
//! shared with the `wifi` tool so the two cannot drift.
//!
//! # Backends
//!
//! | backend | selected by | |
//! |---|---|---|
//! | none | default | no `/dev/wifi0` node at all |
//! | simulated | `wifisim` on the command line | `akuma_wifi::sim`: fixed networks, deterministic connect rules — tests the tool, device and protocol anywhere, QEMU included. `wifisim=lossy` adds its seeded fault model (scans that miss networks, slow and failed joins, a link that drops and comes back) for `wifi auto` |
//! | rtw89 | `rtw89wifi` on the command line (feature `rtw89`) | ryzen's RTL8852CE, kept up after its bring-up; the station in `rtw89_sta.rs` (stages W3/W4) |
//! | mt7925 | `mt7925wifi` on the command line (feature `mt7925`) | yoga7's MT7925, kept up as a station interface; the station in `mt7925_sta.rs` |
//!
//! The radios are features of their own (`rtw89`, `mt7925`; both in `all`). The
//! machine half has one wireless slot, so [`WIRELESS`] dispatches: every compiled
//! radio's `card_init` runs (each looks for its own PCI id and boot token), and
//! the station hooks go to whichever radio adopted the card.
//!
//! # Reads: a snapshot per descriptor
//!
//! `cat /dev/wifi0` must see the state once and then EOF, so each open
//! descriptor has a read cursor over a snapshot taken at its first read. When
//! the cursor reaches the end, that read returns 0 and the next one takes a
//! fresh snapshot — a poller just reads to EOF each time. Cursors live in a
//! fixed table keyed by (thread group, fd), **no allocation**: `SLOTS` of 8 KiB,
//! which holds the largest status (`MAX_BSS` results of 32-byte SSIDs; `STATUS_TEXT_MAX`, 48 KiB). A table
//! that is full evicts the oldest cursor (its reader merely restarts at a fresh
//! snapshot). A `fork`ed child's copy of the fd is a different key — its own
//! cursor, which is the sane answer for a state device.
//!
//! # Permissions
//!
//! The node is `0600` because a write hands the driver a network key. Today
//! every Akuma process is uid 0 (`geteuid` answers 0), so the mode states the
//! intent rather than enforcing it.

use core::sync::atomic::{AtomicBool, Ordering};

use akuma_wifi::cmd::{self, CmdError};
use akuma_wifi::sim::SimRadio;
use akuma_wifi::IfName;
use spinning_top::Spinlock;

use akuma_kernel_amd64::drivers::services::errno;
use akuma_kernel_amd64::drivers::services::serial;

/// The one interface name this kernel answers to.
const IFACE: &[u8] = b"wlan0";
/// Bytes one snapshot may take; the largest status fits (`akuma-wifi` tests it).
const SNAP: usize = akuma_wifi::STATUS_TEXT_MAX;
/// Concurrent readers with a cursor.
const SLOTS: usize = 8;
/// Longest command a single `write` is parsed from.
const MAX_WRITE: usize = 512;

// In a `static`, one of it: boxing the simulator's status to shrink the enum
// would only add an allocation.
#[allow(clippy::large_enum_variant)]
enum Backend {
    Sim(SimRadio),
    /// The station daemon owns its status; commands go to its queue.
    #[cfg(feature = "rtw89")]
    Rtw89,
    #[cfg(feature = "mt7925")]
    Mt7925,
}

impl Backend {
    fn write_status(&mut self, out: &mut [u8]) -> Option<usize> {
        match self {
            Self::Sim(r) => r.observe().write(out),
            #[cfg(feature = "rtw89")]
            Self::Rtw89 => crate::rtw89_sta::write_status(out),
            #[cfg(feature = "mt7925")]
            Self::Mt7925 => crate::mt7925_sta::write_status(out),
        }
    }

    fn submit(&mut self, c: cmd::Command) -> bool {
        match self {
            Self::Sim(r) => {
                r.apply(&c);
                true
            }
            #[cfg(feature = "rtw89")]
            Self::Rtw89 => crate::rtw89_sta::request(c),
            #[cfg(feature = "mt7925")]
            Self::Mt7925 => crate::mt7925_sta::request(c),
        }
    }
}

static BACKEND: Spinlock<Option<Backend>> = Spinlock::new(None);

/// The link to the network stack (`ExternalDevice::Queued`), for whichever
/// radio is the station: received data frames go in as Ethernet, the stack's
/// frames come out to be sent. Frames pass only while joined; otherwise
/// transmits are dropped.
pub static LINK: akuma_net::queued::FrameQueues = akuma_net::queued::FrameQueues::new();
static PRESENT: AtomicBool = AtomicBool::new(false);

// Not `Copy`: a slot is 48 KiB, and a copy is a stack temporary on a 32 KiB stack.
struct Slot {
    tgid: u32,
    fd: u32,
    used: bool,
    /// Bytes of the current snapshot; 0 = none taken (next read takes one).
    len: usize,
    pos: usize,
    /// For eviction: higher = more recently used.
    stamp: u64,
    buf: [u8; SNAP],
}

const EMPTY_SLOT: Slot = Slot { tgid: 0, fd: 0, used: false, len: 0, pos: 0, stamp: 0, buf: [0; SNAP] };

static CURSORS: Spinlock<([Slot; SLOTS], u64)> = Spinlock::new(([EMPTY_SLOT; SLOTS], 0));

/// Register the backend the command line asks for. With none, `/dev/wifi0`
/// does not exist. `wifisim` is the deterministic radio; `wifisim=lossy` the
/// one with the fault model (`akuma_wifi::sim`), whose sequence is fixed so
/// two `wifitest` transcripts are comparable.
pub fn init(cmdline: &str) {
    let Some(iface) = IfName::new(IFACE) else { return };
    let Some(mode) = cmdline.split_ascii_whitespace().find_map(|t| {
        if t == "wifisim" { Some("") } else { t.strip_prefix("wifisim=") }
    }) else {
        return;
    };
    let radio = match mode {
        "lossy" => {
            serial::puts("  wifi: simulated LOSSY radio on /dev/wifi0 (wlan0) — `wifisim=lossy`\n");
            SimRadio::new_lossy(iface, 0x5eed_0000_0000_0001)
        }
        "" => {
            serial::puts("  wifi: simulated radio on /dev/wifi0 (wlan0) — `wifisim`\n");
            SimRadio::new(iface)
        }
        _ => {
            serial::puts("  wifi: unknown `wifisim=` mode; no /dev/wifi0\n");
            return;
        }
    };
    *BACKEND.lock() = Some(Backend::Sim(radio));
    PRESENT.store(true, Ordering::Release);
    akuma_kernel_amd64::drivers::services::vfs::set_wifi_present(true);
}

/// The RTL8852CE station took the card (`rtw89wifi`): it is the radio behind
/// `/dev/wifi0`, unless `wifisim` already claimed the device.
#[cfg(feature = "rtw89")]
pub fn register_rtw89() {
    let mut b = BACKEND.lock();
    if b.is_some() {
        serial::puts("  wifi: `wifisim` holds /dev/wifi0; the rtw89 radio stays unreachable\n");
        return;
    }
    *b = Some(Backend::Rtw89);
    PRESENT.store(true, Ordering::Release);
    akuma_kernel_amd64::drivers::services::vfs::set_wifi_present(true);
}

/// The MT7925 station took the card (`mt7925wifi`): it is the radio behind
/// `/dev/wifi0`, unless `wifisim` already claimed the device.
#[cfg(feature = "mt7925")]
pub fn register_mt7925() {
    let mut b = BACKEND.lock();
    if b.is_some() {
        serial::puts("  wifi: `wifisim` holds /dev/wifi0; the mt7925 radio stays unreachable\n");
        return;
    }
    *b = Some(Backend::Mt7925);
    PRESENT.store(true, Ordering::Release);
    akuma_kernel_amd64::drivers::services::vfs::set_wifi_present(true);
}

/// Is there a `/dev/wifi0`?
#[must_use]
pub fn present() -> bool {
    PRESENT.load(Ordering::Acquire)
}

/// `read(fd, buf, len)` on a `/dev/wifi0` descriptor: the next bytes of this
/// descriptor's snapshot, or 0 at its end (and a fresh snapshot next time).
pub fn read(tgid: u32, fd: u32, buf: u64, len: usize) -> u64 {
    if len == 0 {
        return 0;
    }
    let mut g = CURSORS.lock();
    let (slots, clock) = &mut *g;
    *clock += 1;
    let now = *clock;
    let idx = if let Some(i) = slots.iter().position(|s| s.used && s.tgid == tgid && s.fd == fd) {
        i
    } else {
        // A free slot, else the least recently used one.
        let i = slots
            .iter()
            .position(|s| !s.used)
            .unwrap_or_else(|| slots.iter().enumerate().min_by_key(|(_, s)| s.stamp).map_or(0, |(i, _)| i));
        // Field by field: `Slot { .., ..EMPTY_SLOT }` builds the whole buffer
        // as a temporary first. The stale bytes are never read: `len` is 0.
        let s = &mut slots[i];
        (s.tgid, s.fd, s.used, s.len, s.pos, s.stamp) = (tgid, fd, true, 0, 0, 0);
        i
    };
    let slot = &mut slots[idx];
    slot.stamp = now;
    if slot.len == 0 {
        let mut b = BACKEND.lock();
        let Some(backend) = b.as_mut() else { return errno::ENODEV };
        match backend.write_status(&mut slot.buf) {
            Some(n) => {
                slot.len = n;
                slot.pos = 0;
            }
            None => return errno::EIO,
        }
    }
    if slot.pos >= slot.len {
        slot.len = 0;
        slot.pos = 0;
        return 0;
    }
    let n = (slot.len - slot.pos).min(len);
    if !akuma_kernel_amd64::drivers::services::uaccess::write_bytes(buf, &slot.buf[slot.pos..slot.pos + n]) {
        return errno::EFAULT;
    }
    slot.pos += n;
    n as u64
}

/// Submit one complete command in a write. A busy station keeps its
/// accepted command until the daemon publishes the outcome.
pub fn write(buf: u64, len: usize) -> u64 {
    if len == 0 {
        return 0;
    }
    if len > MAX_WRITE {
        return errno::EINVAL;
    }
    let mut text = [0u8; MAX_WRITE];
    if !akuma_kernel_amd64::drivers::services::uaccess::read_bytes(buf, &mut text[..len]) {
        return errno::EFAULT;
    }
    let mut lines = text[..len].split(|&c| c == b'\n').filter(|l| !l.iter().all(u8::is_ascii_whitespace));
    let Some(line) = lines.next() else { return len as u64 };
    if lines.next().is_some() {
        return errno::EINVAL;
    }
    let command = match cmd::parse(line) {
        Ok(c) if c.iface().as_str().as_bytes() == IFACE => c,
        Ok(_) => return errno::ENODEV,
        Err(e) => return refusal(e),
    };
    let mut b = BACKEND.lock();
    let Some(backend) = b.as_mut() else { return errno::ENODEV };
    if !backend.submit(command) {
        return errno::EBUSY;
    }
    len as u64
}

fn refusal(e: CmdError) -> u64 {
    match e {
        CmdError::UnknownVerb => errno::EOPNOTSUPP,
        CmdError::BadInterface => errno::ENODEV,
        CmdError::Empty
        | CmdError::MissingArgument
        | CmdError::TooManyArguments
        | CmdError::BadSsid
        | CmdError::BadKey
        | CmdError::BadBssid
        | CmdError::BadBand => errno::EINVAL,
    }
}

/// Forget the cursor of a closed descriptor.
pub fn release(tgid: u32, fd: u32) {
    let mut g = CURSORS.lock();
    for s in g.0.iter_mut().filter(|s| s.used && s.tgid == tgid && s.fd == fd) {
        // Not `*s = EMPTY_SLOT`, which may stage 48 KiB on the stack.
        (s.tgid, s.fd, s.used, s.len, s.pos, s.stamp) = (0, 0, false, 0, 0, 0);
    }
}

/// Every compiled radio looks for its card (each checks its own PCI id and
/// boot token, so at most one finds anything on a given machine).
fn card_init(cmdline: &str) {
    // `wifiq=N`: frames the link queues hold each way (before any radio
    // adopts the link; `akuma_net::queued::DEFAULT_SLOTS` otherwise).
    if let Some(n) = boot_number(cmdline, "wifiq") {
        LINK.set_capacity(n);
    }
    #[cfg(feature = "rtw89")]
    crate::rtw89::init(cmdline);
    #[cfg(feature = "mt7925")]
    crate::mt7925::init(cmdline);
    let _ = cmdline;
}

/// `key=N` from the boot line, as a number.
pub fn boot_number(cmdline: &str, key: &str) -> Option<usize> {
    cmdline.split_ascii_whitespace().find_map(|t| t.strip_prefix(key)?.strip_prefix('=')?.parse().ok())
}

/// The station daemon of the radio that adopted its card.
fn spawn() {
    #[cfg(feature = "rtw89")]
    crate::rtw89_sta::spawn();
    #[cfg(feature = "mt7925")]
    crate::mt7925_sta::spawn();
}

/// A radio was kept up as a station and is the network link.
fn is_link() -> bool {
    #[cfg(feature = "rtw89")]
    let rtw89 = crate::rtw89_sta::is_link();
    #[cfg(not(feature = "rtw89"))]
    let rtw89 = false;
    #[cfg(feature = "mt7925")]
    let mt7925 = crate::mt7925_sta::is_link();
    #[cfg(not(feature = "mt7925"))]
    let mt7925 = false;
    rtw89 || mt7925
}

/// Stop a kept card's DMA before a warm reset.
fn shutdown_for_reset() {
    #[cfg(feature = "rtw89")]
    crate::rtw89::shutdown_for_reset();
    #[cfg(feature = "mt7925")]
    crate::mt7925::shutdown_for_reset();
}

/// The Wi-Fi driver, as the machine half's wireless class.
pub static WIRELESS: akuma_kernel_amd64::drivers::Wireless = akuma_kernel_amd64::drivers::Wireless {
    init,
    card_init,
    spawn,
    is_link,
    link: &LINK,
    shutdown_for_reset,
    present,
    dev_read: read,
    dev_write: write,
    release,
};
