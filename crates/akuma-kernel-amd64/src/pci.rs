//! PCI boot reporting and link power policy.

use akuma_pci::{Address, Bar};
#[cfg(not(feature = "no-tests"))]
use akuma_selftest::Suite;
use spinning_top::Spinlock;

use crate::serial;

pub use akuma_pci::amd64::*;

/// Print the enumerated devices — the amd64 equivalent of an `lspci`, worth
/// having every bare-metal boot for the same reason `machine::report` is.
pub fn report() {
    let n = device_count();
    serial::puts("  pci:  ");
    serial::put_dec(n as u64);
    serial::puts(" function(s)\n");
    for_each(|d| {
        serial::puts("    ");
        put_bdf(d.addr);
        serial::puts("  ");
        serial::put_hexn(u64::from(d.header.vendor_id), 4);
        serial::puts(":");
        serial::put_hexn(u64::from(d.header.device_id), 4);
        serial::puts("  class ");
        serial::put_hexn(u64::from(d.header.class_code), 2);
        serial::puts("/");
        serial::put_hexn(u64::from(d.header.subclass), 2);
        serial::puts("/");
        serial::put_hexn(u64::from(d.header.prog_if), 2);
        if d.header.is_xhci() {
            serial::puts("  [xHCI]");
        } else if d.header.is_ehci() {
            serial::puts("  [EHCI]");
        } else if d.header.is_ethernet() {
            serial::puts("  [ethernet]");
        } else if d.header.is_ahci() {
            serial::puts("  [AHCI]");
        } else if d.header.is_bridge() {
            serial::puts("  [bridge]");
        }
        for (i, bar) in d.bars.iter().enumerate() {
            match bar {
                Some(Bar::Memory { address, is_64bit, .. }) => {
                    serial::puts("  bar");
                    serial::put_dec(i as u64);
                    serial::puts("=mem:0x");
                    serial::put_hex(*address);
                    if *is_64bit {
                        serial::puts("(64)");
                    }
                }
                Some(Bar::Io { port, .. }) => {
                    serial::puts("  bar");
                    serial::put_dec(i as u64);
                    serial::puts("=io:0x");
                    serial::put_hex(u64::from(*port));
                }
                None => {}
            }
        }
        if let Some(l) = link_end(d) {
            note_boot_link(d.addr, l.control);
            serial::puts("  aspm ");
            serial::puts(l.supported.name());
            serial::puts(" on ");
            serial::puts(l.enabled().name());
            if l.clock_pm_capable {
                serial::puts(if l.clock_pm_enabled() { " clkpm on" } else { " clkpm off" });
            }
        }
        serial::puts("\n");
    });
}

// ============================================================================
// PCIe ASPM (`/dev/power`'s `aspm=`)
// ============================================================================

/// Link Control as the firmware left it, per function with a link: what
/// `aspm=boot` puts back. `(bus << 8 | device << 3 | function, control)`.
static ASPM_BOOT: Spinlock<([(u16, u16); MAX_DEVICES], usize)> = Spinlock::new(([(0, 0); MAX_DEVICES], 0));
/// The last `aspm=` applied, for `/proc/power`; `None` until one is.
static ASPM_MODE: Spinlock<Option<akuma_power::ctl::AspmCtl>> = Spinlock::new(None);

fn bdf(addr: Address) -> u16 {
    u16::from(addr.bus) << 8 | u16::from(addr.device) << 3 | u16::from(addr.function)
}

/// What [`set_aspm`] needs of a function, small enough to copy out of the
/// registry (whose lock `for_each` holds) for the whole table.
#[derive(Clone, Copy)]
struct Fn {
    addr: Address,
    caps: u8,
    bridge: bool,
}

impl Fn {
    fn of(d: &Device) -> Self {
        Self { addr: d.addr, caps: d.header.capabilities_pointer, bridge: d.header.is_bridge() }
    }
}

fn link_end(d: &Device) -> Option<akuma_pci::aspm::LinkEnd> {
    link_end_of(Fn::of(d))
}

fn link_end_of(f: Fn) -> Option<akuma_pci::aspm::LinkEnd> {
    if f.caps == 0 {
        return None;
    }
    akuma_pci::aspm::LinkEnd::parse(&config_space(f.addr), f.caps)
}

fn note_boot_link(addr: Address, control: u16) {
    let key = bdf(addr);
    let mut g = ASPM_BOOT.lock();
    let (table, n) = &mut *g;
    if table[..*n].iter().any(|&(k, _)| k == key) || *n == table.len() {
        return;
    }
    table[*n] = (key, control);
    *n += 1;
}

fn boot_link_control(addr: Address) -> Option<u16> {
    let key = bdf(addr);
    let g = ASPM_BOOT.lock();
    g.0[..g.1].iter().find(|&&(k, _)| k == key).map(|&(_, c)| c)
}

/// The port above `bus` in `fns`: the root or switch port whose secondary bus it is.
fn port_above(fns: &[Fn], bus: u8) -> Option<Fn> {
    fns.iter().copied().find(|f| f.bridge && (read_u32(f.addr, 0x18) >> 8) as u8 == bus)
}

/// `/dev/power`'s `aspm=`: apply `mode` to every link between a port and the
/// function below it. Returns how many functions' links it wrote. Enabling
/// writes the port first, disabling the function first
/// (`akuma_pci::aspm::order`).
pub fn set_aspm(mode: akuma_power::ctl::AspmCtl) -> u32 {
    use akuma_pci::aspm::{Want, order, plan, LINK_CONTROL};
    use akuma_power::ctl::AspmCtl;
    let mut fns = [Fn { addr: Address::new(0, 0, 0), caps: 0, bridge: false }; MAX_DEVICES];
    let mut n = 0;
    for_each(|d| {
        if n < fns.len() {
            fns[n] = Fn::of(d);
            n += 1;
        }
    });
    let fns = &fns[..n];
    let mut written = 0;
    for d in fns {
        let Some(dev) = link_end_of(*d) else { continue };
        if dev.faces_down() {
            continue;
        }
        let Some(p) = port_above(fns, d.addr.bus) else { continue };
        let Some(port) = link_end_of(p) else { continue };
        if !port.faces_down() {
            continue;
        }
        let (up, down) = match mode {
            AspmCtl::Boot => (
                boot_link_control(p.addr).unwrap_or(port.control),
                boot_link_control(d.addr).unwrap_or(dev.control),
            ),
            AspmCtl::Off => plan(&port, &dev, Want::Off),
            AspmCtl::L1 => plan(&port, &dev, Want::L1),
        };
        let at_port = port.cap + LINK_CONTROL;
        let at_dev = dev.cap + LINK_CONTROL;
        if order(up, port.control) {
            write_u16_config(p.addr, at_port, up);
            write_u16_config(d.addr, at_dev, down);
        } else {
            write_u16_config(d.addr, at_dev, down);
            write_u16_config(p.addr, at_port, up);
        }
        written += 1;
    }
    *ASPM_MODE.lock() = Some(mode);
    written
}

/// The last `aspm=` applied (`boot` before any), for `/proc/power`.
#[must_use]
pub fn aspm_mode() -> &'static str {
    ASPM_MODE.lock().map_or("boot", akuma_power::ctl::AspmCtl::name)
}

fn put_bdf(addr: Address) {
    serial::put_hexn(u64::from(addr.bus), 2);
    serial::puts(":");
    serial::put_hexn(u64::from(addr.device), 2);
    serial::puts(".");
    serial::put_hexn(u64::from(addr.function), 1);
}

#[cfg(not(feature = "no-tests"))]
/// Verify the enumeration ran and parsed something coherent.
///
/// On a VMM target there is no PCI bus and finding zero devices is a pass —
/// the real coverage is `akuma-pci`'s host tests. On bare metal the scan must
/// have found the host bridge at `00:00.0` and every recorded header must
/// re-parse.
pub fn smoke_test(t: &mut Suite) {
    scan();
    let n = device_count();
    if n == 0 {
        t.note("pci: no bus (VMM target)", 0);
        return;
    }
    t.check("pci: host bridge at 00:00.0", find_class(0x06, 0x00).is_some());
    let mut all_sane = true;
    for_each(|d| {
        if d.header.vendor_id == 0 || d.header.vendor_id == 0xffff {
            all_sane = false;
        }
    });
    t.check("pci: every enumerated function has a real vendor id", all_sane);
    t.note("pci: functions enumerated", n as u64);
    aspm_test(t);
}

/// `aspm=l1` sets L1 exactly where both ends of a link support it, and
/// `aspm=boot` puts every Link Control back as the firmware left it.
#[cfg(not(feature = "no-tests"))]
fn aspm_test(t: &mut Suite) {
    use akuma_power::ctl::AspmCtl;
    // The boot values are recorded by `report`; record any it did not see.
    for_each(|d| {
        if let Some(l) = link_end(d) {
            note_boot_link(d.addr, l.control);
        }
    });
    let links = set_aspm(AspmCtl::L1);
    t.note("pci: aspm=l1 links", u64::from(links));
    let mut l1_right = true;
    let mut fns = [Fn { addr: Address::new(0, 0, 0), caps: 0, bridge: false }; MAX_DEVICES];
    let mut n = 0;
    for_each(|d| {
        if n < fns.len() {
            fns[n] = Fn::of(d);
            n += 1;
        }
    });
    for f in &fns[..n] {
        let Some(dev) = link_end_of(*f) else { continue };
        if dev.faces_down() {
            continue;
        }
        let Some(p) = port_above(&fns[..n], f.addr.bus).and_then(link_end_of) else { continue };
        let both = p.supported.has_l1() && dev.supported.has_l1();
        if dev.enabled().has_l1() != both || p.enabled().has_l1() != both || dev.enabled().has_l0s() {
            l1_right = false;
        }
    }
    t.check("pci: aspm=l1 sets L1 exactly where both ends support it", l1_right);
    set_aspm(AspmCtl::Boot);
    let mut restored = true;
    for f in &fns[..n] {
        if let (Some(l), Some(boot)) = (link_end_of(*f), boot_link_control(f.addr))
            && l.control != boot
        {
            restored = false;
        }
    }
    t.check("pci: aspm=boot restores every link's Link Control", restored);
    *ASPM_MODE.lock() = None;
}

/// Stop every xHCI controller on the bus from DMA-ing, using config space only.
///
/// This runs on **every** boot, before the memory map is trusted and long
/// before anything decides whether to drive USB at all — because the thing it
/// defends against is the *previous* boot. A controller left running keeps
/// writing its rings into the physical addresses that boot handed it, which on
/// this target are `.bss` inside a kernel image loaded at 2 MiB. The next
/// kernel is loaded into that same memory with the old DMA still in flight, so
/// it is corrupted before its first instruction — and the box restarts, and
/// does it again. UEFI does not fully re-initialise a controller the OS took
/// over, so a warm reboot does not clear it; only a full power cycle does.
///
/// Clearing `BUS_MASTER` here is what makes that recoverable in software. It
/// costs one config-space write per controller and needs no driver, no BAR and
/// no knowledge of what the previous boot was doing.
///
/// Scoped to xHCI deliberately. The obvious generalisation — quiesce every
/// bus-master device — would take out the GPU, whose framebuffer is this
/// machine's only console.
///
/// In the machine half, not with the USB driver: a build without that driver still boots on
/// hardware whose firmware left a controller running.
pub fn quiesce_xhci_controllers() {
    let mut found = 0u32;
    for_each(|d| {
        if d.header.is_class(0x0c, 0x03) && d.header.prog_if == 0x30 {
            quiesce(d.addr);
            found += 1;
        }
    });
    if found > 0 {
        crate::serial::puts("  [xhci] quiesced ");
        crate::serial::put_dec(u64::from(found));
        crate::serial::puts(" controller(s): bus-master off, INTx masked\n");
    }
}

