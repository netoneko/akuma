//! Legacy x86 PCI configuration access and device enumeration.

use crate::{self as akuma_pci, Address, Bar, Header, command};
use akuma_port::PCI_CONFIG;
use spinning_top::Spinlock;

/// How many PCI functions the registry holds. The reference machine enumerates
/// 15; 48 is headroom for an add-in card or two without ever allocating.
pub const MAX_DEVICES: usize = 48;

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
#[must_use]
pub fn read_u32(addr: Address, offset: u8) -> u32 {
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

/// Brute-force every `(bus, device, function)` and record the functions that answer.
///
/// Legacy `0xCF8` config reaches all 256 buses, so no bridge walk is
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
    akuma_boot_amd64::paging::map_device_window(address, len)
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
    PCI_CONFIG.read_word(addr.config_address(0), offset & !1)
}

/// Write a config-space word with a 16-bit access.
///
/// The other half of its dword is not written: Status beside Command and Link
/// Status beside Link Control hold write-1-to-clear bits that a dword
/// read-modify-write would clear.
pub fn write_u16_config(addr: Address, offset: u8, value: u16) {
    PCI_CONFIG.write_word(addr.config_address(0), offset & !1, value);
}

