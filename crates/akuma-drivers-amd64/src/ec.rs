//! The ACPI embedded controller's query events: yoga7's brightness keys (and its lid).
//!
//! `discover` reads the DSDT/SSDTs once — which `_Qxx` notifies the panel with `0x86`/`0x87`
//! and the lid with `0x80` (`akuma_power::ecq::scan`), and whether the EC sits at the
//! standard `0x62`/`0x66` — and logs whether the firmware has the machine in ACPI mode.
//! `poll`, from the console pump, reads the EC status byte; when `SCI_EVT` is up it issues
//! `QR_EC`, reads the query number and hands a mapped one to `power::platform_event`.
//! Akuma runs no AML, so an unmapped query is dropped; every query is still logged,
//! with the device its `_Qxx` notifies and the value (`ecq::for_each_query`), so a
//! power event nobody answers (charger, battery, thermal) shows up in `dmesg`.
//!
//! Command line: `ec=off` disables it; `ec=acpi` asks the firmware for ACPI mode
//! (`SMI_CMD` ← `ACPI_ENABLE`) when the FADT names the FCH's standard ports, for firmware
//! that only raises EC events to an OS that has taken the SCI.

use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};

use akuma_kernel_amd64::drivers::services::{lapic, machine::Physmap, polltime::spin_us, power, serial};
use akuma_port::{ACPI_EC, ACPI_MODE, AcpiModePorts};
use akuma_power::ecq::{self, Event, QueryMap, Target, status};
use akuma_ryzen_amd64::acpi::TableHeader;
use akuma_ryzen_amd64::{MachineDescription, PhysMem};
use spinning_top::Spinlock;

static UP: AtomicBool = AtomicBool::new(false);
static Q_UP: AtomicU8 = AtomicU8::new(0);
static Q_DOWN: AtomicU8 = AtomicU8::new(0);
static Q_LID: AtomicU8 = AtomicU8::new(0);
/// What each `_Qxx` notifies (`Target::pack`, 0 = no handler or no notify), from the tables.
static TARGETS: [AtomicU64; 256] = [const { AtomicU64::new(0) }; 256];
/// Times each query arrived this boot.
static COUNTS: [AtomicU32; 256] = [const { AtomicU32::new(0) }; 256];
/// Consecutive handshakes that timed out; at [`MAX_FAILS`] polling stops, so a wedged EC
/// cannot cost every console-pump pass a millisecond of spinning.
static FAILS: AtomicU8 = AtomicU8::new(0);
const MAX_FAILS: u8 = 16;
/// Serialises the command/data handshake: the pump runs on whichever core holds it.
static HANDSHAKE: Spinlock<()> = Spinlock::new(());

const CHUNK: usize = 4096;
const OVERLAP: usize = 512;
/// Table scratch; `discover` runs once, single-threaded, at boot.
static SCRATCH: Spinlock<[u8; CHUNK]> = Spinlock::new([0; CHUNK]);

fn say(s: &str) {
    serial::puts("  [ec] ");
    serial::puts(s);
    serial::puts("\n");
}

/// Scan one table body in overlapping chunks: a `_Qxx` method is a few dozen bytes and the
/// EC's `_HID`..`_CRS` well under [`OVERLAP`], so nothing straddles a chunk unseen.
fn scan_table(t: &TableHeader, map: &mut QueryMap, ports: &mut bool) {
    let mut buf = SCRATCH.lock();
    let body = t.addr + 36;
    let end = t.addr + u64::from(t.length);
    let mut at = body;
    while at < end {
        let n = ((end - at) as usize).min(CHUNK);
        if !Physmap.read(at, &mut buf[..n]) {
            return;
        }
        ecq::scan(&buf[..n], map);
        // A handler inside the chunk overlap is seen twice; the first record stays.
        ecq::for_each_query(&buf[..n], |q, t| {
            if let Some(t) = t {
                let _ = TARGETS[usize::from(q)].compare_exchange(0, t.pack(), Ordering::Relaxed, Ordering::Relaxed);
            }
        });
        *ports |= ecq::declares_standard_ports(&buf[..n]);
        if at + n as u64 >= end {
            break;
        }
        at += (n - OVERLAP) as u64;
    }
}

/// `drivers::PlatformEvents::discover`.
pub fn discover(machine: &MachineDescription, cmdline: &str) {
    let opt = cmdline.split_ascii_whitespace().find_map(|t| t.strip_prefix("ec="));
    if opt == Some("off") {
        say("off (ec=off)");
        return;
    }
    let Some(rsdp) = machine.rsdp.as_ref() else {
        say("no RSDP; no EC");
        return;
    };
    let mut map = QueryMap::default();
    let mut ports = false;
    if let Some(t) = akuma_ryzen_amd64::acpi::dsdt(&Physmap, rsdp) {
        scan_table(&t, &mut map, &mut ports);
    }
    akuma_ryzen_amd64::acpi::for_each_table(&Physmap, rsdp, |t| {
        if &t.signature == b"SSDT" {
            scan_table(t, &mut map, &mut ports);
        }
    });
    if !ports {
        say("no PNP0C09 at 0x62/0x66 in the tables; not polling");
        return;
    }
    if map.is_empty() {
        say("no _Qxx notifies the panel or the lid; not polling");
        return;
    }
    let show = |name: &str, q: Option<u8>| {
        serial::puts(name);
        match q {
            Some(q) => {
                serial::puts("_Q");
                serial::put_hexn(u64::from(q), 2);
            }
            None => serial::puts("-"),
        }
    };
    serial::puts("  [ec] queries:");
    show(" up=", map.brightness_up);
    show(" down=", map.brightness_down);
    show(" lid=", map.lid);
    serial::puts("\n");
    // Every handler the tables define, eight to a line: what could arrive.
    let mut shown = 0;
    for (q, slot) in TARGETS.iter().enumerate() {
        let Some(t) = Target::unpack(slot.load(Ordering::Relaxed)) else { continue };
        serial::puts(if shown % 8 == 0 { "  [ec] handlers:" } else { "" });
        serial::puts(" _Q");
        serial::put_hexn(q as u64, 2);
        serial::puts("=");
        serial::puts(core::str::from_utf8(&t.device).unwrap_or("????"));
        serial::puts("/");
        serial::put_hexn(u64::from(t.value), 2);
        shown += 1;
        if shown % 8 == 0 {
            serial::puts("\n");
        }
    }
    if shown % 8 != 0 {
        serial::puts("\n");
    }

    match akuma_ryzen_amd64::acpi::acpi_mode(&Physmap, rsdp) {
        Some(m) if m.smi_cmd == u32::from(AcpiModePorts::SMI_CMD) && m.pm1a_cnt == u32::from(AcpiModePorts::PM1A_CNT) => {
            let on = ACPI_MODE.sci_enabled();
            serial::puts(if on { "  [ec] firmware is in ACPI mode (SCI_EN)\n" } else { "  [ec] firmware is in legacy mode (SCI_EN clear)\n" });
            if !on && opt == Some("acpi") && m.acpi_enable != 0 {
                ACPI_MODE.request_acpi_mode(m.acpi_enable);
                let mut ok = false;
                for _ in 0..300 {
                    if ACPI_MODE.sci_enabled() {
                        ok = true;
                        break;
                    }
                    spin_us(1000);
                }
                say(if ok { "ACPI mode on (ec=acpi)" } else { "ACPI_ENABLE written, SCI_EN never set" });
            }
        }
        Some(_) => say("FADT mode switch is not at 0xB0/0x404; mode left as the firmware set it"),
        None => say("no FADT mode switch"),
    }

    Q_UP.store(map.brightness_up.unwrap_or(0), Ordering::Relaxed);
    Q_DOWN.store(map.brightness_down.unwrap_or(0), Ordering::Relaxed);
    Q_LID.store(map.lid.unwrap_or(0), Ordering::Relaxed);
    UP.store(true, Ordering::Release);
}

/// Spin until `cond(status)` or ~1 ms passes.
fn wait(cond: impl Fn(u8) -> bool) -> bool {
    for _ in 0..200 {
        if cond(ACPI_EC.status()) {
            return true;
        }
        spin_us(5);
    }
    false
}

/// One `QR_EC`: the pending query number, `0` for none.
fn query() -> Option<u8> {
    if !wait(|s| s & status::IBF == 0) {
        return None;
    }
    ACPI_EC.write_command(ecq::QR_EC);
    if !wait(|s| s & status::OBF != 0) {
        return None;
    }
    Some(ACPI_EC.read_data())
}

/// `drivers::PlatformEvents::poll`: drain up to eight pending events.
pub fn poll() {
    if !UP.load(Ordering::Acquire) {
        return;
    }
    // One port read on the idle path. All-ones is no device decoding the port.
    let st = ACPI_EC.status();
    if st & status::SCI_EVT == 0 || st == 0xFF {
        return;
    }
    let Some(_g) = HANDSHAKE.try_lock() else { return };
    let map = QueryMap {
        brightness_up: Some(Q_UP.load(Ordering::Relaxed)).filter(|&q| q != 0),
        brightness_down: Some(Q_DOWN.load(Ordering::Relaxed)).filter(|&q| q != 0),
        lid: Some(Q_LID.load(Ordering::Relaxed)).filter(|&q| q != 0),
    };
    for _ in 0..8 {
        if ACPI_EC.status() & status::SCI_EVT == 0 {
            break;
        }
        let Some(q) = query() else {
            if FAILS.fetch_add(1, Ordering::Relaxed) + 1 >= MAX_FAILS {
                UP.store(false, Ordering::Release);
                say("EC handshake kept timing out; stopped polling");
            }
            break;
        };
        FAILS.store(0, Ordering::Relaxed);
        if q == 0 {
            break;
        }
        let n = COUNTS[usize::from(q)].fetch_add(1, Ordering::Relaxed) + 1;
        let event = map.classify(q);
        // Brightness keys auto-repeat: their first press is enough to show the mapping works.
        if !matches!(event, Some(Event::BrightnessUp | Event::BrightnessDown)) || n == 1 {
            log_query(q, event.is_some(), n);
        }
        if let Some(e) = event {
            power::platform_event(e);
        }
    }
}

/// One `dmesg` line per query: `[ec] t=<ms> _Q37 ADP0 0x80 #3 unanswered`.
fn log_query(q: u8, answered: bool, n: u32) {
    serial::puts("  [ec] t=");
    serial::put_dec(lapic::tsc_uptime_us().unwrap_or(0) / 1000);
    serial::puts(" _Q");
    serial::put_hexn(u64::from(q), 2);
    match Target::unpack(TARGETS[usize::from(q)].load(Ordering::Relaxed)) {
        Some(t) => {
            serial::puts(" ");
            serial::puts(core::str::from_utf8(&t.device).unwrap_or("????"));
            serial::puts(" 0x");
            serial::put_hexn(u64::from(t.value), 2);
        }
        None => serial::puts(" (no notify)"),
    }
    serial::puts(" #");
    serial::put_dec(u64::from(n));
    serial::puts(if answered { "\n" } else { " unanswered\n" });
}
