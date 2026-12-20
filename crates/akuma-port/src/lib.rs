// `deny`, not `forbid`: the four `in`/`out` instructions live in `raw.rs` behind
// one `#[allow(unsafe_code)]`, and that is the only place in the crate that
// attribute appears. Everything else — every device, every method — is safe.
#![deny(unsafe_code)]
#![no_std]
//! x86 legacy port I/O, as devices.
//!
//! # Why this is a crate
//!
//! `crates/akuma-kernel-amd64/src/port.rs` was four `unsafe fn`s — `inb`, `outb`, `inl`, `outl` —
//! and 22 call sites in seven files, each of which carried an `unsafe` block
//! and a comment saying which device it believed was at that port. That is the
//! wrong shape for the obligation. "This port is the i8042" is a fact about the
//! *machine*, not about the line of code, and it was being re-asserted at every
//! line.
//!
//! Here it is asserted once, by a type: [`COM1`] is the 16550 at `0x3F8`, and
//! its methods can only reach `0x3F8 + 0..=7`. A driver that wants the keyboard
//! controller takes [`I8042`] and has no way to name `0xCF9`. The crate has no
//! public function taking a port number.
//!
//! # What this does and does not claim
//!
//! Memory safety, not harmlessness. [`ResetControl::request_hard_reset`] is a
//! safe function that resets the machine, because it is memory-safe and its
//! name says what it does; it is not a function a driver calls by accident. The
//! wrong design — a safe `outb(port, val)` — would let any code in the tree
//! power the box off or reprogram the interrupt controller with a typo, which is
//! exactly why `akuma-cpu` refuses `msr ttbr0_el1` and `smc`. Here no function
//! takes a port at all.
//!
//! # What is deliberately not here
//!
//! * **Serialisation.** `CMOS` and `PCI_CONFIG` are index/data pairs: two
//!   accesses that mean nothing if another core slips between them. The caller
//!   owns that (the CMOS reads run on one thread; `pci.rs` enumerates under its
//!   registry lock), as it did before. Making the pair atomic here would need a
//!   lock this `no_std` leaf does not have, and an IRQ-masking policy it should
//!   not choose.
//! * **Policy.** What to write to the UART to get 115200 8N1, when to mask the
//!   PICs, how long to wait for the i8042 — those stay with the drivers. This
//!   crate knows registers, not sequences, except where a sequence *is* the
//!   register's definition (the 8254's load-count dance, the CMOS index mask).
//! * **PCI itself.** `akuma-pci` is the config-space decode; this is only the
//!   two ports that move a dword.
//!
//! # Testing
//!
//! Under `cfg(test)` the bus is a per-thread script and log (`raw.rs`), so each
//! device's access sequence — and the fact that it stays inside its own port
//! range — is asserted on the host. A test on an x86 host never executes a real
//! `out`.

mod raw;

/// An inclusive range of I/O ports one device decodes, and how wide the
/// accesses to it are.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PortRange {
    pub name: &'static str,
    pub first: u16,
    pub last: u16,
    /// The access widths this crate uses there, as a mask of byte counts:
    /// 1, 2, 4, or a union (`pci-config-data` is `4 | 2`).
    pub widths: u8,
}

/// Every I/O port this crate can touch. The registry the types are checked
/// against, and the list to read when asking "who owns port N?".
pub const RANGES: [PortRange; 16] = [
    PortRange { name: "pic-master-mask", first: 0x21, last: 0x21, widths: 1 },
    PortRange { name: "pit", first: 0x40, last: 0x43, widths: 1 },
    PortRange { name: "i8042-data", first: 0x60, last: 0x60, widths: 1 },
    PortRange { name: "system-control-b", first: 0x61, last: 0x61, widths: 1 },
    PortRange { name: "acpi-ec-data", first: 0x62, last: 0x62, widths: 1 },
    PortRange { name: "i8042-status-command", first: 0x64, last: 0x64, widths: 1 },
    PortRange { name: "acpi-ec-status-command", first: 0x66, last: 0x66, widths: 1 },
    PortRange { name: "cmos", first: 0x70, last: 0x71, widths: 1 },
    PortRange { name: "pic-slave-mask", first: 0xA1, last: 0xA1, widths: 1 },
    PortRange { name: "smi-command", first: 0xB0, last: 0xB0, widths: 1 },
    PortRange { name: "debugcon", first: 0xE9, last: 0xE9, widths: 1 },
    PortRange { name: "uart-com1", first: 0x3F8, last: 0x3FF, widths: 1 },
    PortRange { name: "pm1a-control", first: 0x404, last: 0x404, widths: 1 },
    PortRange { name: "pci-config-address", first: 0xCF8, last: 0xCFB, widths: 4 },
    PortRange { name: "reset-control", first: 0xCF9, last: 0xCF9, widths: 1 },
    PortRange { name: "pci-config-data", first: 0xCFC, last: 0xCFF, widths: 4 | 2 },
];

// ---------------------------------------------------------------------------
// 16550 UART
// ---------------------------------------------------------------------------

/// A 16550 UART's register block.
#[derive(Clone, Copy, Debug)]
pub struct Uart16550 {
    base: u16,
}

/// COM1. Fixed by the PC architecture since the IBM PC; not discovered.
pub const COM1: Uart16550 = Uart16550 { base: 0x3F8 };

/// The 16550 registers this kernel uses, as offsets from the block's base.
///
/// With DLAB set in `LineCtrl`, offsets 0 and 1 are the baud divisor's low and
/// high bytes instead of `Data` and `IntEnable`; the driver sequences that.
/// Offset 2 reads as the interrupt-identification register and writes as
/// `FifoCtrl`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u16)]
pub enum UartReg {
    Data = 0,
    IntEnable = 1,
    FifoCtrl = 2,
    LineCtrl = 3,
    ModemCtrl = 4,
    LineStatus = 5,
    /// A byte the chip stores and hands back and does nothing else with: the
    /// probe register, for exactly that reason.
    Scratch = 7,
}

impl Uart16550 {
    #[must_use]
    pub fn read(&self, reg: UartReg) -> u8 {
        raw::inb(self.base + reg as u16)
    }

    pub fn write(&self, reg: UartReg, value: u8) {
        raw::outb(self.base + reg as u16, value);
    }
}

// ---------------------------------------------------------------------------
// CMOS / RTC
// ---------------------------------------------------------------------------

/// The CMOS RAM and real-time clock, behind its index/data port pair.
#[derive(Clone, Copy, Debug)]
pub struct Cmos;

/// `0x70`/`0x71` on every PC.
pub const CMOS: Cmos = Cmos;

impl Cmos {
    const INDEX: u16 = 0x70;
    const DATA: u16 = 0x71;
    /// Bit 7 of the index port disables NMI. It is stripped here so no caller
    /// can switch NMI off by passing a register number with the high bit set.
    const NMI_DISABLE: u8 = 0x80;

    /// Read register `reg` (0–0x7F).
    #[must_use]
    pub fn read(&self, reg: u8) -> u8 {
        raw::outb(Self::INDEX, reg & !Self::NMI_DISABLE);
        raw::inb(Self::DATA)
    }

    /// Write register `reg` (0–0x7F).
    pub fn write(&self, reg: u8, value: u8) {
        raw::outb(Self::INDEX, reg & !Self::NMI_DISABLE);
        raw::outb(Self::DATA, value);
    }
}

// ---------------------------------------------------------------------------
// 8259 PICs
// ---------------------------------------------------------------------------

/// The legacy pair of 8259 interrupt controllers.
#[derive(Clone, Copy, Debug)]
pub struct Pic8259;

pub const PIC: Pic8259 = Pic8259;

impl Pic8259 {
    const MASTER_MASK: u16 = 0x21;
    const SLAVE_MASK: u16 = 0xA1;

    /// Mask every line on both controllers: the conservative direction. They
    /// power up able to deliver on vectors that overlap the CPU exception range.
    pub fn mask_all(&self) {
        raw::outb(Self::MASTER_MASK, 0xFF);
        raw::outb(Self::SLAVE_MASK, 0xFF);
    }
}

// ---------------------------------------------------------------------------
// 8254 PIT
// ---------------------------------------------------------------------------

/// The 8254 programmable interval timer. Only channel 0 is driven.
#[derive(Clone, Copy, Debug)]
pub struct Pit;

pub const PIT: Pit = Pit;

impl Pit {
    const CH0_DATA: u16 = 0x40;
    const CH2_DATA: u16 = 0x42;
    /// Channel 2, lobyte then hibyte, mode 0, binary.
    const CH2_LOAD_MODE0: u8 = 0b1011_0000;
    const COMMAND: u16 = 0x43;
    /// Channel 0, lobyte then hibyte, mode 0 (interrupt on terminal count),
    /// binary.
    const CH0_LOAD_MODE0: u8 = 0b0011_0000;
    /// Read-back command (`11` in bits 7:6) for channel 0's status only: bit 5
    /// set = don't latch a count, bit 4 clear = do latch status, bit 1 =
    /// channel 0. Standard 8254, defined by the chip and not by board glue.
    const CH0_STATUS_LATCH: u8 = 0b1110_0010;
    /// The OUTPUT bit in a latched status byte. Mode 0 holds it low until the
    /// count reaches zero, then it latches high.
    const STATUS_OUTPUT: u8 = 1 << 7;

    /// Load `count` into channel 0 in mode 0. The gate is hardwired high, so
    /// the load itself starts the countdown — there is no separate arm step.
    pub fn load_channel0_oneshot(&self, count: u16) {
        raw::outb(Self::COMMAND, Self::CH0_LOAD_MODE0);
        raw::outb(Self::CH0_DATA, (count & 0xFF) as u8);
        raw::outb(Self::CH0_DATA, (count >> 8) as u8);
    }

    /// Load `count` into channel 2 in mode 0 (the channel the PC speaker and TSC calibration use). Unlike channel 0
    /// the gate is NOT hardwired high: the countdown starts when [`SystemControlB::begin_channel2`] raises it.
    pub fn load_channel2_oneshot(&self, count: u16) {
        raw::outb(Self::COMMAND, Self::CH2_LOAD_MODE0);
        raw::outb(Self::CH2_DATA, (count & 0xFF) as u8);
        raw::outb(Self::CH2_DATA, (count >> 8) as u8);
    }

    /// Latch and return channel 0's status byte.
    #[must_use]
    pub fn channel0_status(&self) -> u8 {
        raw::outb(Self::COMMAND, Self::CH0_STATUS_LATCH);
        raw::inb(Self::CH0_DATA)
    }

    /// Has channel 0's count expired (OUTPUT high)?
    ///
    /// **`inb` on an unimplemented port reads `0xFF`, not zero**, so a machine
    /// with no PIT answers "expired" at once. A caller that needs to tell a
    /// real expiry from an absent chip checks this *immediately after loading*,
    /// when a live channel must still read low.
    #[must_use]
    pub fn channel0_output_high(&self) -> bool {
        self.channel0_status() & Self::STATUS_OUTPUT != 0
    }
}

// ---------------------------------------------------------------------------
// System control port B (0x61)
// ---------------------------------------------------------------------------

/// System control port B (0x61).
///
/// Bit 0 gates PIT channel 2, bit 1 is the speaker data line, bit 5 (read-only) is channel 2's
/// OUT pin. Bits 2-3 enable the parity / I/O-channel NMIs and 6-7 are read-only status, so this device **never writes
/// any bit but 0 and 1** - there is no method that could disable an NMI source by accident.
#[derive(Clone, Copy, Debug)]
pub struct SystemControlB;

pub const SYSTEM_CONTROL_B: SystemControlB = SystemControlB;

impl SystemControlB {
    const PORT: u16 = 0x61;
    const GATE: u8 = 1 << 0;
    const SPEAKER: u8 = 1 << 1;
    const CH2_OUT: u8 = 1 << 5;

    /// Is something behind the port? Flip the gate bit and read it back; a bus with no device behind it reads back
    /// what was last written to *any* port (or all ones), so a stuck value reads as absent. The original byte is
    /// restored. QEMU's `microvm` wires nothing here.
    #[must_use]
    pub fn present(&self) -> bool {
        let orig = raw::inb(Self::PORT);
        raw::outb(Self::PORT, orig ^ Self::GATE);
        let readback = raw::inb(Self::PORT);
        raw::outb(Self::PORT, orig);
        readback & Self::GATE == (orig ^ Self::GATE) & Self::GATE
    }

    /// Raise channel 2's gate and silence the speaker, so a loaded count starts down. Returns the byte as it was, for
    /// [`SystemControlB::end_channel2`].
    #[must_use]
    pub fn begin_channel2(&self) -> u8 {
        let orig = raw::inb(Self::PORT);
        raw::outb(Self::PORT, (orig & !Self::SPEAKER) | Self::GATE);
        orig
    }

    /// Has channel 2's count expired (OUT high)?
    #[must_use]
    pub fn channel2_output_high(&self) -> bool {
        raw::inb(Self::PORT) & Self::CH2_OUT != 0
    }

    /// Lower the gate and put the speaker bit back as `saved` had it; every other bit is left as it is now.
    pub fn end_channel2(&self, saved: u8) {
        let now = raw::inb(Self::PORT);
        let low = Self::GATE | Self::SPEAKER;
        raw::outb(Self::PORT, (now & !low) | (saved & Self::SPEAKER));
    }
}

// ---------------------------------------------------------------------------
// i8042
// ---------------------------------------------------------------------------

/// The PS/2 controller.
#[derive(Clone, Copy, Debug)]
pub struct I8042Controller;

pub const I8042: I8042Controller = I8042Controller;

impl I8042Controller {
    const DATA: u16 = 0x60;
    const STATUS_COMMAND: u16 = 0x64;

    /// The status register. Reading it has no side effect.
    #[must_use]
    pub fn status(&self) -> u8 {
        raw::inb(Self::STATUS_COMMAND)
    }

    /// Take one byte from the output buffer, clearing its full flag.
    #[must_use]
    pub fn read_data(&self) -> u8 {
        raw::inb(Self::DATA)
    }

    /// Send a controller command. The caller waits for the input buffer to
    /// drain first (status bit 1).
    pub fn write_command(&self, command: u8) {
        raw::outb(Self::STATUS_COMMAND, command);
    }
}

// ---------------------------------------------------------------------------
// ACPI embedded controller
// ---------------------------------------------------------------------------

/// The ACPI embedded controller's host interface (ACPI 6.x §12.2): a data port and a
/// status/command port.
///
/// Not fixed by the PC architecture the way the i8042 is: the EC's
/// `_CRS` declares them. `0x62`/`0x66` is the near-universal pair and is what yoga7's
/// DSDT `EC0._CRS` says. A driver checks its DSDT before taking this device
/// (`akuma_power::ecq::declares_standard_ports`).
#[derive(Clone, Copy, Debug)]
pub struct AcpiEc;

pub const ACPI_EC: AcpiEc = AcpiEc;

impl AcpiEc {
    const DATA: u16 = 0x62;
    const STATUS_COMMAND: u16 = 0x66;

    /// `EC_SC` read: the status register (`OBF`, `IBF`, `CMD`, `BURST`, `SCI_EVT`).
    /// Reading it has no side effect.
    #[must_use]
    pub fn status(&self) -> u8 {
        raw::inb(Self::STATUS_COMMAND)
    }

    /// `EC_DATA` read: take one byte, clearing `OBF`.
    #[must_use]
    pub fn read_data(&self) -> u8 {
        raw::inb(Self::DATA)
    }

    /// `EC_SC` write: a command (`RD_EC`, `WR_EC`, `QR_EC`, ...). The caller waits for
    /// `IBF` to clear first.
    pub fn write_command(&self, command: u8) {
        raw::outb(Self::STATUS_COMMAND, command);
    }

    /// `EC_DATA` write: a command's operand. The caller waits for `IBF` to clear first.
    pub fn write_data(&self, value: u8) {
        raw::outb(Self::DATA, value);
    }
}

// ---------------------------------------------------------------------------
// ACPI legacy-to-ACPI mode switch
// ---------------------------------------------------------------------------

/// The FADT's mode switch on an AMD FCH: `SMI_CMD` at `0xB0` and the low byte of
/// `PM1a_CNT` at `0x404` (ACPI 6.x §4.8.2.5).
///
/// Both come from the FADT, so a driver takes
/// this only when `akuma_ryzen_amd64::acpi::acpi_mode` names exactly these ports.
///
/// Writing `ACPI_ENABLE` hands the machine's fixed events (power button, lid on some
/// firmware) and the SCI from SMM to the OS. That is memory-safe and a platform policy
/// change; the driver does it only when the command line asks.
#[derive(Clone, Copy, Debug)]
pub struct AcpiModePorts;

pub const ACPI_MODE: AcpiModePorts = AcpiModePorts;

impl AcpiModePorts {
    pub const SMI_CMD: u16 = 0xB0;
    pub const PM1A_CNT: u16 = 0x404;

    /// `PM1a_CNT.SCI_EN`: the machine is in ACPI mode.
    #[must_use]
    pub fn sci_enabled(&self) -> bool {
        raw::inb(Self::PM1A_CNT) & 1 != 0
    }

    /// Ask the firmware to switch to ACPI mode by writing the FADT's `ACPI_ENABLE`
    /// value to `SMI_CMD`. The caller then waits for [`Self::sci_enabled`].
    pub fn request_acpi_mode(&self, acpi_enable: u8) {
        raw::outb(Self::SMI_CMD, acpi_enable);
    }

    /// Ask the firmware to reset the machine, when the FADT's `RESET_REG` is
    /// `SMI_CMD` (yoga7: `0xB0` <- `0xFB`): the firmware's own reset path, which
    /// restarts without the cold power-on a `0xCF9` full reset goes through.
    pub fn request_firmware_reset(&self, value: u8) {
        raw::outb(Self::SMI_CMD, value);
    }
}

// ---------------------------------------------------------------------------
// Reset control
// ---------------------------------------------------------------------------

/// The chipset reset-control register at `0xCF9`.
#[derive(Clone, Copy, Debug)]
pub struct ResetControl;

pub const RESET_CONTROL: ResetControl = ResetControl;

impl ResetControl {
    /// The reset control register's port, which a FADT `RESET_REG` names when the
    /// firmware resets through it (the usual case on a PC chipset).
    pub const PORT: u16 = 0xCF9;

    /// Write the firmware's own reset value (the FADT's `RESET_VALUE`, when its
    /// `RESET_REG` is this port). On AMD that is usually `0x06`: a warm reset
    /// without the full-reset bit, so the machine restarts without passing
    /// through power-on.
    pub fn request_firmware_reset(&self, value: u8) {
        raw::outb(Self::PORT, value);
    }

    /// Ask the chipset for a hard reset. On a machine that honours it this does
    /// not come back; the caller sequences everything that must happen first
    /// (filesystem flush, watchdog stop) and whatever fallback follows.
    ///
    /// `0x02` selects "system reset" (as opposed to CPU-only), `0x0E` then
    /// requests a full hard reset. Architectural on every PC chipset since ICH.
    pub fn request_hard_reset(&self) {
        raw::outb(Self::PORT, 0x02);
        raw::outb(Self::PORT, 0x0E);
    }
}

// ---------------------------------------------------------------------------
// PCI configuration mechanism #1
// ---------------------------------------------------------------------------

/// The `0xCF8`/`0xCFC` pair that moves one dword of PCI config space.
#[derive(Clone, Copy, Debug)]
pub struct PciConfigPorts;

pub const PCI_CONFIG: PciConfigPorts = PciConfigPorts;

impl PciConfigPorts {
    const ADDRESS: u16 = 0xCF8;
    const DATA: u16 = 0xCFC;

    /// Select `config_address` (bus/device/function/dword, enable bit set) and
    /// read the dword. Selecting has no effect on any device.
    ///
    /// Not atomic across cores — see the crate docs.
    #[must_use]
    pub fn read_dword(&self, config_address: u32) -> u32 {
        raw::outl(Self::ADDRESS, config_address);
        raw::inl(Self::DATA)
    }

    /// Select `config_address` and write `value` to the dword. The caller owns
    /// the meaning of writing `value` to that register.
    pub fn write_dword(&self, config_address: u32, value: u32) {
        raw::outl(Self::ADDRESS, config_address);
        raw::outl(Self::DATA, value);
    }

    /// Select the dword holding the word at `offset` (even, below 256) of the
    /// function `config_address` names, and read that word alone through
    /// `0xCFC + (offset & 2)`.
    #[must_use]
    pub fn read_word(&self, config_address: u32, offset: u8) -> u16 {
        raw::outl(Self::ADDRESS, config_address | u32::from(offset & 0xFC));
        raw::inw(Self::DATA + u16::from(offset & 2))
    }

    /// Write the word at `offset` alone. Unlike a dword read-modify-write it
    /// leaves the other half of the dword unwritten, which matters wherever that
    /// half holds write-1-to-clear status (Command beside Status, Link Control
    /// beside Link Status). The caller owns the meaning of `value`.
    pub fn write_word(&self, config_address: u32, offset: u8, value: u16) {
        raw::outl(Self::ADDRESS, config_address | u32::from(offset & 0xFC));
        raw::outw(Self::DATA + u16::from(offset & 2), value);
    }
}

// ---------------------------------------------------------------------------
// QEMU debugcon
// ---------------------------------------------------------------------------

/// Port `0xE9`: QEMU's `isa-debugcon`, and nothing on real PC hardware.
#[derive(Clone, Copy, Debug)]
pub struct Debugcon;

pub const DEBUGCON: Debugcon = Debugcon;

impl Debugcon {
    const PORT: u16 = 0xE9;

    /// Emit one byte. Only for a development flag: on real hardware this is a
    /// write to a port nothing owns.
    pub fn write_byte(&self, byte: u8) {
        raw::outb(Self::PORT, byte);
    }
}

#[cfg(test)]
mod tests;

// ---------------------------------------------------------------------------
// C-state entry ports (AMD)
// ---------------------------------------------------------------------------

/// The I/O ports a Zen core traps as C-state entry requests.
///
/// AMD PPR, `MSRC001_0073 CStateBaseAddr`: a read of `base + n` (n = 0..=2) asks the
/// core to enter the C-state `CStateConfig` (`MSRC001_0294`) configures for
/// action `n` — the ACPI `P_LVLx` mechanism, with the address supplied by the
/// core instead of the FADT. The read returns when an interrupt is pending,
/// whether or not `IF` is set, so a caller enters with interrupts masked and
/// takes the interrupt after.
///
/// The base is per machine, so this device is built from it at run time: the
/// constructor refuses a base whose ports would land on any fixed device in
/// [`RANGES`], and a base the core reports as 0 (no trapping).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CStateIo {
    base: u16,
}

impl CStateIo {
    /// Ports `base..base + SPAN` are the three entry actions.
    pub const SPAN: u16 = 3;

    /// `None` for 0 (the core traps nothing), a range that would run past
    /// `0xFFFF`, or one overlapping a fixed device.
    #[must_use]
    pub fn new(base: u16) -> Option<Self> {
        if base == 0 {
            return None;
        }
        let last = base.checked_add(Self::SPAN - 1)?;
        if RANGES.iter().any(|r| base <= r.last && r.first <= last) {
            return None;
        }
        Some(Self { base })
    }

    /// The first port.
    #[must_use]
    pub const fn base(&self) -> u16 {
        self.base
    }

    /// Request C-state entry action `action` (0..=2; anything larger does
    /// nothing): one byte read of `base + action`, value ignored.
    pub fn enter(&self, action: u8) {
        if u16::from(action) < Self::SPAN {
            let _ = raw::inb(self.base + u16::from(action));
        }
    }
}
