//! The MMIO / DMA half of the MT7925 (yoga7's wifi card) bring-up, over
//! [`akuma_mt7925`].
//!
//! Stage W1 of `docs/archive/AKUMA_WIFI_MT7925.md`: probe the card, set up its
//! DMA rings, download the ROM patch and the RAM code, see `FW_N9_RDY`, ask for
//! the NIC capabilities (the MAC address), report, and shut it down again.
//! `akuma-mt7925` owns the sequence (host-tested against Linux's own probe of
//! this very card, `tests/sim_chip.rs`); this module owns what cannot be decided
//! from bytes: the PCI function, the mapped BAR, DMA memory with a known bus
//! address, and the two firmware files.
//!
//! Opt-in: the `mt7925` boot token, after the root filesystem is up (the
//! firmware is two files on it). Without the token nothing here touches the card.
//!
//! # The DMA contract
//!
//! The five rings' descriptors and the four buffer pools are page-aligned
//! `.bss` statics, translated with `virt_to_phys`, as `rtw89.rs` and `nvme.rs`
//! do; with AMD-Vi off (this kernel never enables it) a physical address is a
//! bus address. The descriptors take **32-bit** addresses, so [`init`] refuses
//! to start if any static ends above 4 GiB. Descriptors are `u32` arrays, so
//! the control word the chip writes (`DMA_DONE`, the length) is read in one
//! volatile access; buffers are byte arrays copied with `read_range` /
//! `write_range`. The bring-up runs once, on the boot CPU, before `init` — the
//! only code that ever touches these statics. x86 is DMA-coherent; the crate
//! fences before each doorbell.
//!
//! # Always ends quiet
//!
//! Success or failure, the card is handed back to its firmware with DMA off and
//! PCI bus mastering off before this returns: W1 has nothing to use running
//! firmware for yet, and a bus master left pointing at this kernel's `.bss`
//! across a warm reset is what crash-looped the xHCI box
//! (`docs/archive/AKUMA_AMD64_XHCI_WEDGED_BOX.md`).

use core::sync::atomic::{Ordering, fence};

use akuma_dma::{DmaArray, align::A4K};
use akuma_mt7925::bringup::{Card, Error};
use akuma_mt7925::dma::{DESC, layout};
use akuma_mt7925::fw::{self, Source};
use akuma_mt7925::{Bus, Mem, Region};
use akuma_primitives::addr::virt_to_phys;
use akuma_primitives::mmio::MmioWindow;

use akuma_kernel_amd64::drivers::services::fs;
use akuma_kernel_amd64::drivers::services::pci;
use akuma_kernel_amd64::drivers::services::polltime::{spin_us, tsc, tsc_hz};
use akuma_kernel_amd64::drivers::services::serial;

const VENDOR: u16 = 0x14c3;
const DEVICE: u16 = 0x7925;
/// BAR0: the 2 MiB register window `__mt7925_reg_addr` translates into.
const REG_BAR: usize = 0;
const REG_BYTES: u64 = 0x20_0000;
const FIRMWARE_DIR: &str = "/lib/firmware/";

// Descriptor rings, in 32-bit words.
const fn words(spec: akuma_mt7925::dma::RingSpec) -> usize {
    spec.ndesc as usize * DESC / 4
}
static TX0_DESC: DmaArray<u32, { words(layout::TX0) }, A4K> = DmaArray::new();
static TX0_BUF: DmaArray<u8, { layout::TX0.buf_bytes() }, A4K> = DmaArray::new();
static WM_DESC: DmaArray<u32, { words(layout::WM) }, A4K> = DmaArray::new();
static FWDL_DESC: DmaArray<u32, { words(layout::FWDL) }, A4K> = DmaArray::new();
static EVT_DESC: DmaArray<u32, { words(layout::EVT) }, A4K> = DmaArray::new();
static RX_DESC: DmaArray<u32, { words(layout::RX) }, A4K> = DmaArray::new();
// Buffer pools.
static WM_BUF: DmaArray<u8, { layout::WM.buf_bytes() }, A4K> = DmaArray::new();
static FWDL_BUF: DmaArray<u8, { layout::FWDL.buf_bytes() }, A4K> = DmaArray::new();
static EVT_BUF: DmaArray<u8, { layout::EVT.buf_bytes() }, A4K> = DmaArray::new();
static RX_BUF: DmaArray<u8, { layout::RX.buf_bytes() }, A4K> = DmaArray::new();

/// BAR0, mapped. Every offset the crate hands in is below 2 MiB: chip
/// addresses above it are translated by `akuma_mt7925::hw` first.
pub struct Regs(MmioWindow);

impl Bus for Regs {
    fn rr(&mut self, off: u32) -> u32 {
        self.0.read::<u32>(off as usize)
    }
    fn wr(&mut self, off: u32, v: u32) {
        self.0.write::<u32>(off as usize, v);
    }
    fn delay_us(&mut self, us: u32) {
        spin_us(u64::from(us));
    }
}

/// The statics as the crate's [`Mem`].
pub struct Statics;

fn desc(r: Region) -> Option<&'static dyn DescRing> {
    Some(match r {
        Region::Tx0Desc => &TX0_DESC,
        Region::WmDesc => &WM_DESC,
        Region::FwdlDesc => &FWDL_DESC,
        Region::EvtDesc => &EVT_DESC,
        Region::RxDesc => &RX_DESC,
        _ => return None,
    })
}

fn pool(r: Region) -> Option<&'static dyn BufPool> {
    Some(match r {
        Region::Tx0Buf => &TX0_BUF,
        Region::WmBuf => &WM_BUF,
        Region::FwdlBuf => &FWDL_BUF,
        Region::EvtBuf => &EVT_BUF,
        Region::RxBuf => &RX_BUF,
        _ => return None,
    })
}

/// A descriptor ring of any length, word-addressed.
trait DescRing: Sync {
    fn base(&self) -> usize;
    fn bytes(&self) -> usize;
    fn get(&self, i: usize) -> u32;
    fn set(&self, i: usize, v: u32);
}
impl<const N: usize> DescRing for DmaArray<u32, N, A4K> {
    fn base(&self) -> usize {
        self.addr()
    }
    fn bytes(&self) -> usize {
        self.size_bytes()
    }
    fn get(&self, i: usize) -> u32 {
        Self::get(self, i)
    }
    fn set(&self, i: usize, v: u32) {
        Self::set(self, i, v);
    }
}

/// A buffer pool of any length, byte-addressed.
trait BufPool: Sync {
    fn base(&self) -> usize;
    fn bytes(&self) -> usize;
    fn read(&self, off: usize, out: &mut [u8]);
    fn write(&self, off: usize, data: &[u8]);
}
impl<const N: usize> BufPool for DmaArray<u8, N, A4K> {
    fn base(&self) -> usize {
        self.addr()
    }
    fn bytes(&self) -> usize {
        self.size_bytes()
    }
    fn read(&self, off: usize, out: &mut [u8]) {
        self.read_range(off, out.len(), |s| out.copy_from_slice(s));
    }
    fn write(&self, off: usize, data: &[u8]) {
        self.write_range(off, data.len(), |s| s.copy_from_slice(data));
    }
}

fn base(r: Region) -> usize {
    desc(r).map_or_else(|| pool(r).map_or(0, BufPool::base), DescRing::base)
}

fn bytes(r: Region) -> usize {
    desc(r).map_or_else(|| pool(r).map_or(0, BufPool::bytes), DescRing::bytes)
}

/// The crate only ever addresses descriptors by word and buffers by byte;
/// the other two combinations are a crate bug, and panic.
impl Mem for Statics {
    fn addr(&self, r: Region, off: usize) -> u32 {
        // `init` checked every static ends below 4 GiB.
        (virt_to_phys(base(r)) as u64 + off as u64) as u32
    }
    fn read32(&self, r: Region, off: usize) -> u32 {
        desc(r).expect("word read of a buffer pool").get(off / 4)
    }
    fn write32(&mut self, r: Region, off: usize, v: u32) {
        desc(r).expect("word write of a buffer pool").set(off / 4, v);
    }
    fn read(&self, r: Region, off: usize, out: &mut [u8]) {
        pool(r).expect("byte read of a descriptor ring").read(off, out);
    }
    fn write(&mut self, r: Region, off: usize, data: &[u8]) {
        pool(r).expect("byte write of a descriptor ring").write(off, data);
    }
    fn fence(&mut self) {
        // `mfence` on x86: every descriptor and buffer store is visible
        // before the doorbell write that follows.
        fence(Ordering::SeqCst);
    }
}

const ALL: [Region; 10] = [
    Region::Tx0Desc,
    Region::Tx0Buf,
    Region::WmDesc,
    Region::FwdlDesc,
    Region::EvtDesc,
    Region::RxDesc,
    Region::WmBuf,
    Region::FwdlBuf,
    Region::EvtBuf,
    Region::RxBuf,
];

/// A firmware file, read in place through the VFS — never loaded whole.
/// `path` is the symlink-resolved name (`read_at` does not follow links).
struct File {
    path: alloc::string::String,
    len: usize,
}

impl File {
    fn open(name: &str) -> Option<Self> {
        let mut full = alloc::string::String::new();
        full.try_reserve(FIRMWARE_DIR.len() + name.len()).ok()?;
        full.push_str(FIRMWARE_DIR);
        full.push_str(name);
        let path = fs::resolve_symlinks(&full);
        let len = usize::try_from(fs::metadata(&path).ok()?.size).ok()?;
        Some(Self { path, len })
    }
}

impl Source for File {
    fn len(&self) -> usize {
        self.len
    }
    fn read_at(&mut self, off: usize, out: &mut [u8]) -> bool {
        let mut done = 0;
        while done < out.len() {
            match fs::read_at(&self.path, off + done, &mut out[done..]) {
                Ok(0) | Err(_) => return false,
                Ok(n) => done += n,
            }
        }
        true
    }
}

fn say(what: &str) {
    serial::puts("[mt7925] ");
    serial::puts(what);
    serial::puts("\n");
}

fn say_hex(what: &str, v: u64) {
    serial::puts("[mt7925] ");
    serial::puts(what);
    serial::puts(" 0x");
    serial::put_hex(v);
    serial::puts("\n");
}

/// A firmware build stamp (`yyyymmddhhmmss`, NUL- or newline-padded).
fn put_build(b: &[u8; 16]) {
    for &c in b {
        if !c.is_ascii_graphic() {
            break;
        }
        let ch = [c];
        serial::puts(core::str::from_utf8(&ch).unwrap_or("?"));
    }
}

fn report_error(e: Error) {
    serial::puts("[mt7925] bring-up failed at ");
    let (stage, detail) = match e {
        Error::Poll(s, v) => (s, Some(("poll gave up, last read", u64::from(v)))),
        Error::Timeout(s, _) => (s, Some(("no answer from the firmware", 0))),
        Error::RingFull(s) => (s, Some(("command ring stayed full", 0))),
        Error::TooLong(s) => (s, Some(("command longer than a buffer", 0))),
        Error::Refused(s, st) => (s, Some(("firmware refused, status", u64::from(st)))),
        Error::File(s, _) => (s, Some(("malformed firmware file", 0))),
        Error::Read(s) => (s, Some(("firmware file read failed", 0))),
        Error::BadEvent(s) => (s, Some(("unexpected answer", 0))),
    };
    serial::puts(stage.name());
    if let Some((what, v)) = detail {
        serial::puts(": ");
        serial::puts(what);
        serial::puts(" 0x");
        serial::put_hex(v);
    }
    serial::puts("\n");
}

/// One access point a scan heard.
#[derive(Clone, Copy)]
struct Seen {
    bssid: [u8; 6],
    ssid_hash: u32,
    ssid_len: u8,
    channel: u8,
    rcpi: u8,
    /// Bit 0: RSN present; bit 1: PSK; bit 2: CCMP pairwise.
    rsn: u8,
    frames: u32,
}

const MAX_SEEN: usize = 48;
/// How long a scan may take before this gives up on `SCAN_DONE` (Linux's
/// took 2.2 s on yoga7, 39 channels).
const SCAN_WAIT_MS: u64 = 10_000;

/// Stage W2: the station interface up, one passive scan of every channel,
/// and what it heard — BSSIDs by OUI only, SSIDs as FNV-1a hashes.
fn scan_and_report(card: &mut Card<Regs, Statics>) {
    let seq = 1;
    if let Err(e) = card.scan(seq, &akuma_mt7925::scan::CHANNELS) {
        report_error(e);
        return;
    }
    let mut seen = [Seen { bssid: [0; 6], ssid_hash: 0, ssid_len: 0, channel: 0, rcpi: 0, rsn: 0, frames: 0 }; MAX_SEEN];
    let mut n = 0;
    let (mut frames, mut other, mut done) = (0u32, 0u32, false);
    let t0 = tsc();
    let ticks_ms = (tsc_hz() / 1000).max(1);
    while (tsc() - t0) / ticks_ms < SCAN_WAIT_MS {
        let Some(ev) = card.next_event() else {
            spin_us(200);
            continue;
        };
        if akuma_mt7925::scan::scan_done(ev).is_some() {
            done = true;
            break;
        }
        let Some(f) = akuma_mt7925::scan::frame(ev) else {
            other += 1;
            continue;
        };
        frames += 1;
        let Some(b) = akuma_ieee80211::beacon::parse(f.body, false) else { continue };
        if let Some(e) = seen[..n].iter_mut().find(|e| e.bssid == b.bssid) {
            e.frames += 1;
            e.rcpi = e.rcpi.max(f.rcpi);
        } else if n < MAX_SEEN {
            let rsn = b.rsn.map_or(0, |r| 1 | (u8::from(r.akm_psk) << 1) | (u8::from(r.pairwise_ccmp) << 2));
            seen[n] = Seen {
                bssid: b.bssid,
                ssid_hash: akuma_ieee80211::fnv1a(b.ssid),
                ssid_len: b.ssid.len() as u8,
                channel: b.channel.unwrap_or(f.channel),
                rcpi: f.rcpi,
                rsn,
                frames: 1,
            };
            n += 1;
        }
    }
    serial::puts("[mt7925] scan: ");
    serial::puts(if done { "done in " } else { "no SCAN_DONE after " });
    serial::put_dec((tsc() - t0) / ticks_ms);
    serial::puts(" ms, ");
    serial::put_dec(u64::from(frames));
    serial::puts(" frames, ");
    serial::put_dec(u64::from(other));
    serial::puts(" other events, ");
    serial::put_dec(n as u64);
    serial::puts(" networks\n");
    for e in &seen[..n] {
        serial::puts("[mt7925]   bss ");
        for (i, b) in e.bssid[..3].iter().enumerate() {
            if i > 0 {
                serial::puts(":");
            }
            serial::put_hexn(u64::from(*b), 2);
        }
        serial::puts(":xx:xx:xx ch ");
        serial::put_dec(u64::from(e.channel));
        serial::puts(" ssid#");
        serial::put_hexn(u64::from(e.ssid_hash), 8);
        serial::puts(" len ");
        serial::put_dec(u64::from(e.ssid_len));
        serial::puts(if e.rsn & 1 == 0 { " open" } else if e.rsn & 6 == 6 { " wpa2-psk-ccmp" } else { " rsn-other" });
        // dBm = (rcpi - 220) / 2
        serial::puts(" rssi -");
        serial::put_dec(u64::from(220u8.saturating_sub(e.rcpi) / 2));
        serial::puts(" frames ");
        serial::put_dec(u64::from(e.frames));
        serial::puts("\n");
    }
}

/// The card kept for the station (`mt7925wifi`): its BAR window and PCI
/// address, for [`shutdown_for_reset`].
static KEPT: spinning_top::Spinlock<Option<(MmioWindow, akuma_pci::Address)>> = spinning_top::Spinlock::new(None);

/// `mt7925` on the command line: bring the card up to running firmware,
/// scan once, report, and shut it down again (stages W1/W2). `mt7925wifi`:
/// bring it up and keep it as `/dev/wifi0`'s radio (`mt7925_sta`).
pub fn init(cmdline: &str) {
    let has = |w: &str| cmdline.split_ascii_whitespace().any(|t| t == w);
    let keep = has("mt7925wifi");
    if !keep && !has("mt7925") {
        return;
    }
    let mut found = None;
    pci::for_each(|d| {
        if d.header.vendor_id == VENDOR && d.header.device_id == DEVICE {
            found = Some(*d);
        }
    });
    let Some(dev) = found else {
        say("no MT7925 (14c3:7925) on the PCI bus");
        return;
    };
    let (Some(mut patch), Some(mut ram)) = (File::open(fw::PATCH_NAME), File::open(fw::RAM_NAME)) else {
        say("no firmware: /lib/firmware/mediatek/mt7925/{WIFI_MT7925_PATCH_MCU_1_1_hdr,WIFI_RAM_CODE_MT7925_1_1}.bin");
        return;
    };
    for f in [&patch, &ram] {
        serial::puts("[mt7925] firmware ");
        serial::puts(&f.path);
        serial::puts(", ");
        serial::put_dec(f.len as u64);
        serial::puts(" bytes\n");
    }
    for r in ALL {
        let end = virt_to_phys(base(r)) as u64 + bytes(r) as u64;
        if end > 1 << 32 {
            say_hex("DMA memory above 4 GiB, which the descriptors cannot reach: ends at", end);
            return;
        }
    }

    // D0 before anything: MMIO is only guaranteed live there. Only written
    // when PMCSR says otherwise (cycling a D0 device wedged the HDA controller).
    let cfg = pci::config_space(dev.addr);
    for cap in akuma_pci::capabilities(&cfg, dev.header.capabilities_pointer) {
        if cap.id == akuma_pci::capability_id::POWER_MANAGEMENT {
            let pmcsr = pci::read_u16_config(dev.addr, cap.offset + 4);
            if akuma_pci::pm::power_state(pmcsr) != akuma_pci::pm::D0 {
                pci::write_u16_config(dev.addr, cap.offset + 4, pmcsr & !akuma_pci::pm::POWER_STATE_MASK);
                spin_us(10_000);
                say("PCI power state was not D0; wrote D0");
            }
            break;
        }
    }
    let Some(bar) = dev.bars[REG_BAR] else {
        say("BAR0 not decoded");
        return;
    };
    let (size, _) = pci::probe_bar_size(dev.addr, REG_BAR as u8);
    if size < REG_BYTES {
        say_hex("BAR0 smaller than the 2 MiB register window:", size);
        return;
    }
    let Some(win) = pci::map_bar_window(bar, REG_BYTES) else {
        say("could not map BAR0");
        return;
    };
    // Bus mastering on the root port as well as the card (`rtw89.rs` found a
    // firmware that leaves the port's off). INTx masked: this driver polls.
    match pci::enable_bridges_above(dev.addr.bus) {
        Some(cmd) => say_hex("root port command was", u64::from(cmd)),
        None => say("no bridge found above the card"),
    }
    pci::enable_full(dev.addr, true, true);

    let mut card = Card::new(Regs(win), Statics);
    // `wifitx=N`: TX frame tokens the card may hold (`akuma_mt7925::tokens`).
    if let Some(n) = crate::wifi::boot_number(cmdline, "wifitx") {
        card.set_tx_tokens(n);
    }
    let kept_win = win;
    say_hex("arrived: CONN_ON_LPCTL", u64::from(card.hw.rr(akuma_mt7925::regs::CONN_ON_LPCTL)));
    say_hex("arrived: CONN_ON_MISC", u64::from(card.hw.rr(akuma_mt7925::regs::CONN_ON_MISC)));

    let t0 = tsc();
    let result = card.bring_up(&mut patch, &mut ram);
    let us = (tsc() - t0) / (tsc_hz() / 1_000_000).max(1);
    match result {
        Ok(r) => {
            serial::puts("[mt7925] fw ready: rev 0x");
            serial::put_hex(u64::from(r.rev));
            serial::puts(if r.patch_was_loaded { ", patch already in" } else { ", patch " });
            if !r.patch_was_loaded {
                put_build(&r.patch_build);
            }
            serial::puts(", ram ");
            put_build(&r.ram_build);
            serial::puts(", ");
            serial::put_dec(us);
            serial::puts(" us\n[mt7925] mac ");
            for (i, b) in r.cap.mac.iter().enumerate() {
                if i > 0 {
                    serial::puts(":");
                }
                if *b < 0x10 {
                    serial::puts("0");
                }
                serial::put_hex(u64::from(*b));
            }
            serial::puts(", ");
            serial::put_dec(u64::from(r.cap.walked));
            serial::puts("/");
            serial::put_dec(u64::from(r.cap.elements));
            serial::puts(" capability elements, ");
            serial::put_dec(u64::from(r.unsolicited));
            serial::puts(" unsolicited events\n");
            match card.start_station(&r.cap.mac) {
                Err(e) => report_error(e),
                Ok(()) if keep => {
                    say("station interface up; card kept for the station (mt7925wifi)");
                    *KEPT.lock() = Some((kept_win, dev.addr));
                    let nss = if has("wifi_ht=0") { 0 } else { r.cap.nss.min(2) };
                    crate::mt7925_sta::adopt(card, r.cap.mac, nss);
                    return;
                }
                Ok(()) => {
                    say("station interface up");
                    scan_and_report(&mut card);
                }
            }
        }
        Err(e) => {
            report_error(e);
            say_hex("CONN_ON_MISC", u64::from(card.hw.rr(akuma_mt7925::regs::CONN_ON_MISC)));
            // Bit 13: a DMA read the card made came back as a master abort.
            say_hex("PCI status", u64::from(pci::read_u16_config(dev.addr, 0x06)));
        }
    }
    card.shutdown();
    pci::quiesce(dev.addr);
    say("card handed back to its firmware, bus mastering off");
}

/// Stop a kept card's DMA before a warm reset: the station daemon told to
/// stop touching it, then the same quiescing as [`init`]'s way out, through
/// a register-only `Card` over the same window.
pub fn shutdown_for_reset() {
    let Some((win, addr)) = KEPT.lock().take() else { return };
    crate::mt7925_sta::stop();
    Card::new(Regs(win), Statics).shutdown();
    pci::quiesce(addr);
    say("card shut down for reset");
}
