//! yoga7's panel backlight: eDP luminance over the AMD display engine's AUX channel.
//!
//! The register sequence and its meaning are `akuma-dcn-aux`'s (measured off `amdgpu` on this
//! machine, `docs/archive/AKUMA_YOGA7_BACKLIGHT.md`); this file finds the GPU, maps its
//! register BAR, checks what the panel says it is, and turns percent into a write. It is
//! deliberately narrow: one PCI id (the Radeon 840M, `1002:1902`, DCN 3.6, whose register
//! offsets were measured), one panel shape (eDP 1.5 with AUX brightness). Anything else is
//! logged and left alone. `backlight=off` on the command line skips it.
//!
//! The panel is never written at probe: the boot firmware's level is read and adopted as
//! the user's, so a kernel that cannot drive the light changes nothing.

use akuma_dcn_aux::{AuxError, Bus, Engine, dcn36, dpcd};
use akuma_kernel_amd64::drivers::services::{pci, polltime::spin_us, serial};
use akuma_power::backlight::{Range, millinits, pct_of};
use akuma_primitives::mmio::MmioWindow;
use spinning_top::Spinlock;

const VENDOR: u16 = 0x1002;
const DEVICE: u16 = 0x1902;
/// The 512 KiB register BAR (`MMIO` in Linux's `lspci -v`: 32-bit, non-prefetchable).
const REG_BAR: usize = 5;
const REG_BYTES: u64 = ((dcn36::MAX_INDEX as u64 + 1) * 4 + 0xFFF) & !0xFFF;

/// The engine, once [`init`] found a panel it may drive. The lock serialises AUX transactions
/// between the console pump (keys) and `/dev/power` writers.
static ENGINE: Spinlock<Option<Engine<Window>>> = Spinlock::new(None);

/// The GPU's register BAR as the `akuma-dcn-aux` bus: dword index × 4 = byte offset.
struct Window(MmioWindow);

impl Bus for Window {
    fn read(&mut self, index: u32) -> u32 {
        self.0.try_read::<u32>(index as usize * 4).unwrap_or(0)
    }
    fn write(&mut self, index: u32, value: u32) {
        let _ = self.0.try_write::<u32>(index as usize * 4, value);
    }
    fn delay_us(&mut self, us: u32) {
        spin_us(u64::from(us));
    }
}

fn say(s: &str) {
    serial::puts("  [backlight] ");
    serial::puts(s);
    serial::puts("\n");
}

fn say_err(what: &str, e: AuxError) {
    serial::puts("  [backlight] ");
    serial::puts(what);
    serial::puts(": ");
    serial::puts(match e {
        AuxError::Disabled => "AUX engine disabled",
        AuxError::ArbitrationTimeout => "display firmware holds the AUX engine",
        AuxError::Timeout => "no reply",
        AuxError::Nack => "panel NACKed",
        AuxError::Deferred => "panel kept deferring",
        AuxError::BadReply => "malformed reply",
        AuxError::BadRequest => "bad request",
    });
    serial::puts("\n");
}

fn put_reg(name: &str, w: &mut Window, index: u32) {
    serial::puts(" ");
    serial::puts(name);
    serial::puts("=");
    serial::put_hexn(u64::from(w.read(index)), 8);
}

fn read1(e: &mut Engine<Window>, addr: u32) -> Result<u8, AuxError> {
    let mut b = [0u8; 1];
    e.read(addr, &mut b)?;
    Ok(b[0])
}

fn read_luminance(e: &mut Engine<Window>) -> Result<u32, AuxError> {
    let mut b = [0u8; 3];
    e.read(dpcd::TARGET_LUMINANCE, &mut b)?;
    Ok(dpcd::luminance(b))
}

/// `drivers::Backlight::init`: find the panel, return what it shows as a percent.
pub fn init(cmdline: &str) -> Option<u8> {
    if cmdline.split_ascii_whitespace().any(|t| t == "backlight=off") {
        say("off (backlight=off)");
        return None;
    }
    let mut found = None;
    pci::for_each(|d| {
        if d.header.vendor_id == VENDOR && d.header.device_id == DEVICE {
            found = Some(*d);
        }
    });
    let Some(dev) = found else {
        say("no Radeon 840M (1002:1902); no backlight");
        return None;
    };
    let Some(bar) = dev.bars[REG_BAR] else {
        say("GPU register BAR5 not decoded");
        return None;
    };
    let (size, _) = pci::probe_bar_size(dev.addr, REG_BAR as u8);
    if size < REG_BYTES {
        serial::puts("  [backlight] BAR5 is 0x");
        serial::put_hex(size);
        serial::puts(" bytes, too small for the display registers\n");
        return None;
    }
    let Some(win) = pci::map_bar_window(bar, REG_BYTES) else {
        say("could not map BAR5");
        return None;
    };
    let mut w = Window(win);
    // The state the boot firmware left, for the first boot's log: the AUX block and
    // the display firmware's idle handshake (which Akuma never drives).
    serial::puts("  [backlight] regs");
    put_reg("aux_ctl", &mut w, dcn36::AUX_CONTROL);
    put_reg("arb", &mut w, dcn36::AUX_ARB_CONTROL);
    put_reg("int", &mut w, dcn36::AUX_INTERRUPT_CONTROL);
    put_reg("status", &mut w, dcn36::AUX_SW_STATUS);
    put_reg("ips_req", &mut w, dcn36::IPS_REQUEST);
    put_reg("ips_ack", &mut w, dcn36::IPS_ACK);
    serial::puts("\n");
    if w.read(dcn36::AUX_CONTROL) == 0xFFFF_FFFF {
        say("register BAR reads all-ones (GPU powered down?); not touching it");
        return None;
    }
    let mut e = Engine::new(w);
    if !e.enabled() {
        say("AUX engine 0 not enabled by the firmware; not starting it");
        return None;
    }
    let caps = (|| -> Result<dpcd::Caps, AuxError> {
        Ok(dpcd::Caps {
            dpcd_rev: read1(&mut e, dpcd::DPCD_REV)?,
            edp_rev: read1(&mut e, dpcd::EDP_DPCD_REV)?,
            cap1: read1(&mut e, dpcd::EDP_GENERAL_CAP_1)?,
            bl_cap: read1(&mut e, dpcd::EDP_BACKLIGHT_ADJUSTMENT_CAP)?,
            mode: read1(&mut e, dpcd::EDP_BACKLIGHT_MODE_SET)?,
        })
    })();
    let caps = match caps {
        Ok(c) => c,
        Err(err) => {
            say_err("reading the panel's DPCD", err);
            return None;
        }
    };
    serial::puts("  [backlight] dpcd rev=");
    serial::put_hexn(u64::from(caps.dpcd_rev), 2);
    serial::puts(" edp=");
    serial::put_hexn(u64::from(caps.edp_rev), 2);
    serial::puts(" cap1=");
    serial::put_hexn(u64::from(caps.cap1), 2);
    serial::puts(" bl_cap=");
    serial::put_hexn(u64::from(caps.bl_cap), 2);
    serial::puts(" mode=");
    serial::put_hexn(u64::from(caps.mode), 2);
    serial::puts("\n");
    if !caps.aux_luminance() {
        say("panel does not take its brightness over AUX; leaving it alone");
        return None;
    }
    let now = match read_luminance(&mut e) {
        Ok(v) => v,
        Err(err) => {
            say_err("reading the panel's luminance", err);
            return None;
        }
    };
    let pct = pct_of(now, Range::YOGA7);
    serial::puts("  [backlight] eDP AUX luminance ");
    serial::put_dec(u64::from(now));
    serial::puts(" mnits = ");
    serial::put_dec(u64::from(pct));
    serial::puts("% (keys, backlight=<pct> on /dev/power)\n");
    *ENGINE.lock() = Some(e);
    Some(pct)
}

/// Remembered so a failed write is logged once per run of failures, not per key press.
static LAST_FAILED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// `drivers::Backlight::set_pct`.
pub fn set_pct(pct: u8) -> bool {
    use core::sync::atomic::Ordering;
    let mut g = ENGINE.lock();
    let Some(e) = g.as_mut() else { return false };
    let target = millinits(pct, Range::YOGA7);
    match e.write(dpcd::SOURCE_LUMINANCE, &dpcd::source_luminance(target)) {
        Ok(()) => {
            LAST_FAILED.store(false, Ordering::Relaxed);
            true
        }
        Err(err) => {
            if !LAST_FAILED.swap(true, Ordering::Relaxed) {
                say_err("setting the luminance", err);
            }
            false
        }
    }
}
