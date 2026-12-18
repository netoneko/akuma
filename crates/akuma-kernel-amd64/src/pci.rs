//! PCI enumeration — the `0xCF8`/`0xCFC` mechanism half of [`akuma_pci`].
//!
//! On the VMM targets (`microvm`, Firecracker) there is no PCI bus at all;
//! every device is a virtio-MMIO transport announced on the command line and
//! this module finds nothing, which is correct. On real hardware nothing is
//! announced — [`scan`] is how the kernel discovers the xHCI/EHCI controllers,
//! the Realtek NIC and the AHCI disk. The bare-metal entry (`multiboot2.rs`)
//! calls it right after the machine description is parsed.
//!
//! What lives here is only what has to: the `unsafe` port I/O, and the
//! fixed-size registry the scan fills. The header/BAR/capability *decoding* is
//! `akuma-pci`, host-tested against config space read off the reference
//! machine.

use akuma_pci::{Address, Bar, Header, command};
#[cfg(not(feature = "no-tests"))]
use akuma_selftest::Suite;
use spinning_top::Spinlock;

use crate::paging;
use akuma_port::PCI_CONFIG;
use crate::serial;

/// How many PCI functions the registry holds. The reference machine enumerates
/// 15; 48 is headroom for an add-in card or two without ever allocating.
const MAX_DEVICES: usize = 48;

/// One enumerated PCI function.
#[derive(Clone, Copy)]
pub struct Device {
    pub addr: Address,
    pub header: Header,
    /// Address-decoded BARs; sizes are `0` until [`probe_bar_size`] fills one.
    pub bars: [Option<Bar>; 6],
}

struct Registry {
    devices: [Option<Device>; MAX_DEVICES],
    count: usize,
    scanned: bool,
}

static REGISTRY: Spinlock<Registry> =
    Spinlock::new(Registry { devices: [None; MAX_DEVICES], count: 0, scanned: false });

/// Read a config-space dword. `offset` is aligned down to 4 bytes.
fn read_u32(addr: Address, offset: u8) -> u32 {
    PCI_CONFIG.read_dword(addr.config_address(offset))
}

fn write_u32(addr: Address, offset: u8, value: u32) {
    // The caller owns the meaning of writing `value` to this register (BAR
    // probing disables decode first; `enable` only sets command bits).
    PCI_CONFIG.write_dword(addr.config_address(offset), value);
}

/// Read the first 256 bytes of a function's config space.
fn read_config_space(addr: Address, out: &mut [u8; 256]) {
    for dword in 0..64u8 {
        let v = read_u32(addr, dword * 4);
        out[dword as usize * 4..dword as usize * 4 + 4].copy_from_slice(&v.to_le_bytes());
    }
}

/// Brute-force every `(bus, device, function)` and record the functions that
/// answer. Legacy `0xCF8` config reaches all 256 buses, so no bridge walk is
/// needed; a full sweep is ~64 K port reads, tens of milliseconds once at boot.
///
/// BAR *sizes* are not probed here — that writes to a device's config space,
/// and doing it to the GPU whose BAR is our only console is a risk with no
/// payoff. A driver calls [`probe_bar_size`] on its own device.
pub fn scan() {
    let mut reg = REGISTRY.lock();
    if reg.scanned {
        return;
    }
    reg.scanned = true;

    for bus in 0..=255u8 {
        for device in 0..32u8 {
            // Function 0 first: if it is absent or not multifunction, skip 1..8.
            let base = Address::new(bus, device, 0);
            if read_u32(base, 0) as u16 == akuma_pci::INVALID_VENDOR {
                continue;
            }
            let mut cfg = [0u8; 256];
            read_config_space(base, &mut cfg);
            let multifunction = cfg[0x0e] & 0x80 != 0;
            let last_fn = if multifunction { 7 } else { 0 };

            for function in 0..=last_fn {
                let addr = Address::new(bus, device, function);
                if function != 0 {
                    if read_u32(addr, 0) as u16 == akuma_pci::INVALID_VENDOR {
                        continue;
                    }
                    read_config_space(addr, &mut cfg);
                }
                let Some(header) = Header::parse(&cfg) else {
                    continue;
                };
                let bars = akuma_pci::raw_bars(&cfg)
                    .map_or([None; 6], |r| akuma_pci::decode_bars(&r));
                if reg.count < MAX_DEVICES {
                    let n = reg.count;
                    reg.devices[n] = Some(Device { addr, header, bars });
                    reg.count = n + 1;
                }
            }
        }
    }
}

/// Run `f` over every enumerated device.
pub fn for_each(mut f: impl FnMut(&Device)) {
    let reg = REGISTRY.lock();
    for d in reg.devices[..reg.count].iter().flatten() {
        f(d);
    }
}

/// The first device matching a base class and subclass.
#[must_use]
pub fn find_class(class_code: u8, subclass: u8) -> Option<Device> {
    let reg = REGISTRY.lock();
    reg.devices[..reg.count]
        .iter()
        .flatten()
        .find(|d| d.header.is_class(class_code, subclass))
        .copied()
}

#[must_use]
pub fn device_count() -> usize {
    REGISTRY.lock().count
}

/// Turn on memory-space decode, I/O-space decode and (optionally) bus
/// mastering for a device a driver is about to use.
///
/// `mask_intx` also sets the
/// Interrupt Disable bit — for a **polled** driver (no IDT vector wired for the
/// device), which is every driver on this target: an unmasked legacy INTx from
/// a running controller lands on an unhandled vector and takes the machine down.
pub fn enable(addr: Address, bus_master: bool) {
    enable_full(addr, bus_master, false);
}

/// As [`enable`], plus [`command::INTERRUPT_DISABLE`] when `mask_intx`.
pub fn enable_full(addr: Address, bus_master: bool, mask_intx: bool) {
    let mut cmd = (read_u32(addr, 0x04) & 0xffff) as u16;
    cmd |= command::MEMORY_SPACE | command::IO_SPACE;
    if bus_master {
        cmd |= command::BUS_MASTER;
    }
    if mask_intx {
        cmd |= command::INTERRUPT_DISABLE;
    }
    // Preserve the high 16 bits (status is write-1-to-clear; writing it back as
    // read clears nothing).
    let status = read_u32(addr, 0x04) & 0xffff_0000;
    write_u32(addr, 0x04, status | u32::from(cmd));
}

/// Memory decode and Bus Master Enable on every bridge between `bus` and the root.
///
/// As Linux's `pci_enable_device` -> `pci_enable_bridge` does. Returns
/// the command register of the first bridge (the device's own port) as it was
/// before, or `None` if no bridge leads to `bus`.
///
/// A bridge forwards a device's memory requests upstream only with **its own**
/// Bus Master Enable set. Firmware sets it on the ports it used and may leave
/// the rest at `0x0003`: on ryzen the wifi card's root port arrived that way,
/// so every DMA read the RTL8852CE made was dropped at the port, and its
/// firmware download stalled with `TXMDA_STUCK` through five metal runs
/// (2026-10-06, `docs/archive/AKUMA_AMD64_ON_RYZEN_LAPTOP.md` § 5.2). The
/// NVMe worked all along because firmware booted through its port. A driver
/// that sets [`command::BUS_MASTER`] on its device should call this too.
#[allow(clippy::must_use_candidate, reason = "the previous command value is for a report; a caller may ignore it")]
pub fn enable_bridges_above(mut bus: u8) -> Option<u16> {
    let mut first = None;
    // A tree deeper than this would be a loop in a misread topology.
    for _ in 0..8 {
        if bus == 0 {
            break;
        }
        let mut port = None;
        for_each(|d| {
            if d.header.is_bridge() && (read_u32(d.addr, 0x18) >> 8) as u8 == bus {
                port = Some(d.addr);
            }
        });
        let addr = port?;
        let cmd = (read_u32(addr, 0x04) & 0xffff) as u16;
        first.get_or_insert(cmd);
        let status = read_u32(addr, 0x04) & 0xffff_0000;
        write_u32(addr, 0x04, status | u32::from(cmd | command::MEMORY_SPACE | command::BUS_MASTER));
        bus = addr.bus;
    }
    first
}

/// Stop a device DMA-ing and stop it asserting a legacy interrupt, leaving its
/// BARs and its decode alone.
///
/// Clearing `BUS_MASTER` is the one write that halts a runaway engine, and it
/// needs nothing but config space — no BAR mapped, no driver, no knowledge of
/// the device. That matters because of how this target fails: a controller a
/// previous boot left running keeps writing its rings into the physical
/// addresses it was handed, and on this target those are `.bss` in a kernel
/// image loaded at 2 MiB. The *next* kernel is loaded into that same memory
/// while the old one's DMA is still in flight, so it is corrupted before its
/// first instruction runs — a crash-loop no amount of care inside the driver
/// can break, because the driver never gets to run. See the "Known-broken" row
/// in `docs/runbooks/amd64-bare-metal-loop.md`.
///
/// Memory-space decode is deliberately left ON: a driver that wants to halt the
/// controller properly afterwards still needs to reach its register file.
pub fn quiesce(addr: Address) {
    let cmd = (read_u32(addr, 0x04) & 0xffff) as u16;
    let quiet = (cmd & !command::BUS_MASTER) | command::INTERRUPT_DISABLE;
    let status = read_u32(addr, 0x04) & 0xffff_0000;
    write_u32(addr, 0x04, status | u32::from(quiet));
}

/// Probe the size of BAR `index` (0..5) by the write-all-ones method, with the
/// device's decode disabled around the write so a half-written base cannot be
/// claimed by the bus.
///
/// Returns `(size, is_64bit)`. `size == 0` means the BAR is unimplemented.
#[must_use]
pub fn probe_bar_size(addr: Address, index: u8) -> (u64, bool) {
    let off = 0x10 + index * 4;
    let original = read_u32(addr, off);
    let is_io = original & 1 != 0;
    let is_64bit = !is_io && (original >> 1) & 0b11 == 0b10;

    let saved_cmd = read_u32(addr, 0x04) & 0xffff;
    write_u32(addr, 0x04, saved_cmd & u32::from(!(command::MEMORY_SPACE | command::IO_SPACE)));

    write_u32(addr, off, 0xffff_ffff);
    let probed_low = read_u32(addr, off);
    write_u32(addr, off, original);

    let (probed_high, original_high) = if is_64bit {
        let oh = read_u32(addr, off + 4);
        write_u32(addr, off + 4, 0xffff_ffff);
        let ph = read_u32(addr, off + 4);
        write_u32(addr, off + 4, oh);
        (ph, oh)
    } else {
        (0, 0)
    };
    let _ = original_high;

    write_u32(addr, 0x04, saved_cmd);
    (akuma_pci::bar_size(probed_low, probed_high, is_io, is_64bit), is_64bit)
}

/// Map a memory BAR into the device window as the register window drivers index
/// by offset. `len` should be the probed BAR size (or a spec-known minimum).
#[must_use]
pub fn map_bar_window(bar: Bar, len: u64) -> Option<akuma_primitives::mmio::MmioWindow> {
    let Bar::Memory { address, .. } = bar else {
        return None;
    };
    paging::map_device_window(address, len)
}

/// The whole 256-byte config image, for capability walks the stored
/// header cannot answer.
#[must_use]
pub fn config_space(addr: Address) -> [u8; 256] {
    let mut out = [0u8; 256];
    read_config_space(addr, &mut out);
    out
}

/// Read a config-space word via its containing dword.
#[must_use]
pub fn read_u16_config(addr: Address, offset: u8) -> u16 {
    let d = read_u32(addr, offset & !3);
    if offset & 2 != 0 { (d >> 16) as u16 } else { d as u16 }
}

/// Write a config-space word as a dword read-modify-write, so the
/// neighbouring half is untouched.
pub fn write_u16_config(addr: Address, offset: u8, value: u16) {
    let base = offset & !3;
    let mut d = read_u32(addr, base);
    if offset & 2 != 0 {
        d = (d & 0x0000_ffff) | (u32::from(value) << 16);
    } else {
        d = (d & 0xffff_0000) | u32::from(value);
    }
    write_u32(addr, base, d);
}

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

