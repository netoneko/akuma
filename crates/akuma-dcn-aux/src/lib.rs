//! The DisplayPort AUX channel of an AMD display engine (DCN), and what an eDP panel's
//! backlight answers on it.
//!
//! # Where the facts come from
//!
//! **Measurement only.** The register offsets and bit fields are read off a capture of
//! Linux's `amdgpu` driving yoga7's panel (Yoga Slim 7 14AGP11, Radeon 840M `1002:1902`,
//! DCN 3.6), taken 2026-11-29 with the driver's own `amdgpu_dm:amdgpu_dc_{rreg,wreg}`
//! tracepoints while the backlight was set and a DPCD byte was read through
//! `/dev/drm_dp_aux0` (`docs/archive/AKUMA_YOGA7_BACKLIGHT.md`). Nothing here was taken from
//! a driver's source. A field is named for what the capture shows it doing; a bit the
//! capture never exercised is not named, and [`Engine`] never writes one.
//!
//! The DPCD side ([`dpcd`]) is the panel's own register file, read from the panel on the
//! same machine.
//!
//! # Shape
//!
//! [`Engine`] runs one AUX transaction over a [`Bus`] (dword register reads and writes plus
//! a delay). The kernel's bus is an MMIO window on the GPU's register BAR; the tests' bus
//! replays the capture and checks every write. No allocation, no `unsafe`, no I/O of its own.

#![no_std]
#![forbid(unsafe_code)]

#[cfg(test)]
extern crate std;

pub mod dpcd;

#[cfg(test)]
mod tests;

/// The AUX instance-0 register block on DCN 3.6, as **dword** indices into the GPU's
/// register BAR (byte offset = index × 4). Instance 0 is the eDP panel's channel on yoga7
/// (Linux's `AMDGPU DM aux hw bus 0`).
pub mod dcn36 {
    /// Read-only here: `0x0104_0001` on a live panel. Bit 0 set is the engine enabled; the
    /// engine is only used when it reads so.
    pub const AUX_CONTROL: u32 = 0x5410;
    /// Byte count to send in bits 16.., `GO` in bit 0.
    pub const AUX_SW_CONTROL: u32 = 0x5411;
    /// Software's claim on the engine (shared with the display firmware).
    pub const AUX_ARB_CONTROL: u32 = 0x5412;
    /// Bit 1 acknowledges the previous transaction's done flag.
    pub const AUX_INTERRUPT_CONTROL: u32 = 0x5413;
    /// Done in bit 0, reply byte count in bits 24..=28.
    pub const AUX_SW_STATUS: u32 = 0x5414;
    /// The request/reply FIFO, one byte per access.
    pub const AUX_SW_DATA: u32 = 0x5416;

    /// The display firmware's idle-power exit handshake.
    ///
    /// `amdgpu` writes the first (`0x380`) and polls the second until it echoes, before
    /// register access. Akuma never loads that firmware; the driver only reads these to log the
    /// state the boot firmware left.
    pub const IPS_REQUEST: u32 = 0x3696;
    pub const IPS_ACK: u32 = 0x3697;

    /// The highest dword index this crate touches, so the kernel maps just enough.
    pub const MAX_INDEX: u32 = AUX_SW_DATA;
}

/// Bit fields, as the capture shows them used.
pub mod field {
    /// `AUX_CONTROL`: the engine is enabled.
    pub const CONTROL_EN: u32 = 1 << 0;
    /// `AUX_ARB_CONTROL` write: software requests the engine.
    pub const ARB_SW_REQUEST: u32 = 1 << 16;
    /// `AUX_ARB_CONTROL` write: software is done with it.
    pub const ARB_SW_DONE: u32 = 1 << 17;
    /// `AUX_ARB_CONTROL` read: who holds the engine (bits 2..=3); [`ARB_OWNER_SW`] is us.
    pub const ARB_OWNER_MASK: u32 = 0b11 << 2;
    pub const ARB_OWNER_SW: u32 = 0b01 << 2;
    /// `AUX_INTERRUPT_CONTROL`: acknowledge the done flag.
    pub const INT_SW_DONE_ACK: u32 = 1 << 1;
    /// `AUX_SW_CONTROL`: start.
    pub const SW_GO: u32 = 1 << 0;
    /// `AUX_SW_CONTROL`: bytes to send (header + payload).
    pub const SW_WR_BYTES_SHIFT: u32 = 16;
    pub const SW_WR_BYTES_MASK: u32 = 0x1F << SW_WR_BYTES_SHIFT;
    /// `AUX_SW_STATUS`: the transaction finished.
    pub const STATUS_DONE: u32 = 1 << 0;
    /// `AUX_SW_STATUS`: bytes received, reply command included.
    pub const STATUS_REPLY_BYTES_SHIFT: u32 = 24;
    pub const STATUS_REPLY_BYTES_MASK: u32 = 0x1F << STATUS_REPLY_BYTES_SHIFT;
    /// `AUX_SW_DATA`: set the FIFO index from bits 16..=20 with this write.
    pub const DATA_INDEX_WRITE: u32 = 1 << 31;
    /// `AUX_SW_DATA`: the byte, bits 8..=15.
    pub const DATA_BYTE_SHIFT: u32 = 8;
    /// `AUX_SW_DATA`: the FIFO is read (reply), not written (request).
    pub const DATA_RW_READ: u32 = 1 << 0;
}

/// Dword register access plus time: what [`Engine`] needs of the machine.
pub trait Bus {
    fn read(&mut self, index: u32) -> u32;
    fn write(&mut self, index: u32, value: u32);
    fn delay_us(&mut self, us: u32);
}

/// Native AUX request commands (the high nibble of the first header byte).
const CMD_NATIVE_WRITE: u8 = 0x8;
const CMD_NATIVE_READ: u8 = 0x9;
/// Native reply commands (the high nibble of the first reply byte).
const REPLY_ACK: u8 = 0x0;
const REPLY_NACK: u8 = 0x1;
const REPLY_DEFER: u8 = 0x2;

/// Longest payload one AUX transaction carries (DisplayPort's 16-byte burst).
pub const MAX_PAYLOAD: usize = 16;
/// DPCD addresses are 20 bits.
pub const MAX_ADDRESS: u32 = 0xF_FFFF;

/// Why a transaction did not complete.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AuxError {
    /// `AUX_CONTROL` says the engine is off: the boot firmware did not leave it running.
    Disabled,
    /// The display firmware kept the engine.
    ArbitrationTimeout,
    /// No done flag within the poll budget.
    Timeout,
    /// The panel refused the address.
    Nack,
    /// The panel asked to retry more often than [`Engine::DEFER_RETRIES`] allows.
    Deferred,
    /// The reply was not the size the request implied, or not a native reply at all.
    BadReply,
    /// Address beyond 20 bits, or a payload of 0 or more than [`MAX_PAYLOAD`] bytes.
    BadRequest,
}

/// One AUX channel's register block over a [`Bus`].
pub struct Engine<B: Bus> {
    pub bus: B,
}

impl<B: Bus> Engine<B> {
    /// Done-flag polls per attempt; each waits [`Engine::POLL_US`]. The capture saw ~25
    /// polls of a Linux read loop with no delay; 2 ms of budget covers a 16-byte burst at
    /// 1 Mbit/s with room for a slow panel.
    pub const POLLS: u32 = 400;
    pub const POLL_US: u32 = 5;
    /// DisplayPort says a source retries a deferred request; seven tries is the common bound.
    pub const DEFER_RETRIES: u32 = 7;
    /// Arbitration polls, [`Engine::POLL_US`] apart.
    pub const ARB_POLLS: u32 = 2000;

    pub const fn new(bus: B) -> Self {
        Self { bus }
    }

    /// Is the engine enabled (left so by the boot firmware)?
    pub fn enabled(&mut self) -> bool {
        self.bus.read(dcn36::AUX_CONTROL) & field::CONTROL_EN != 0
    }

    /// Native write of `data` at DPCD `addr`.
    ///
    /// # Errors
    /// See [`AuxError`].
    pub fn write(&mut self, addr: u32, data: &[u8]) -> Result<(), AuxError> {
        if data.is_empty() || data.len() > MAX_PAYLOAD || addr > MAX_ADDRESS {
            return Err(AuxError::BadRequest);
        }
        let mut none = [0u8; 0];
        self.transact(CMD_NATIVE_WRITE, addr, data.len(), data, &mut none)
    }

    /// Native read of `out.len()` bytes at DPCD `addr`.
    ///
    /// # Errors
    /// See [`AuxError`].
    pub fn read(&mut self, addr: u32, out: &mut [u8]) -> Result<(), AuxError> {
        if out.is_empty() || out.len() > MAX_PAYLOAD || addr > MAX_ADDRESS {
            return Err(AuxError::BadRequest);
        }
        self.transact(CMD_NATIVE_READ, addr, out.len(), &[], out)
    }

    fn transact(&mut self, cmd: u8, addr: u32, len: usize, data: &[u8], out: &mut [u8]) -> Result<(), AuxError> {
        if !self.enabled() {
            return Err(AuxError::Disabled);
        }
        self.claim()?;
        let mut r = Err(AuxError::Deferred);
        for _ in 0..Self::DEFER_RETRIES {
            r = self.attempt(cmd, addr, len, data, out);
            if r != Err(AuxError::Deferred) {
                break;
            }
            self.bus.delay_us(400);
        }
        self.release();
        r
    }

    fn claim(&mut self) -> Result<(), AuxError> {
        self.bus.write(dcn36::AUX_ARB_CONTROL, field::ARB_SW_REQUEST);
        for _ in 0..Self::ARB_POLLS {
            if self.bus.read(dcn36::AUX_ARB_CONTROL) & field::ARB_OWNER_MASK == field::ARB_OWNER_SW {
                return Ok(());
            }
            self.bus.delay_us(Self::POLL_US);
        }
        // Withdraw the request so the firmware is not left waiting on us.
        self.release();
        Err(AuxError::ArbitrationTimeout)
    }

    fn release(&mut self) {
        let v = self.bus.read(dcn36::AUX_ARB_CONTROL);
        self.bus.write(dcn36::AUX_ARB_CONTROL, v | field::ARB_SW_DONE);
    }

    fn attempt(&mut self, cmd: u8, addr: u32, len: usize, data: &[u8], out: &mut [u8]) -> Result<(), AuxError> {
        // Clear the previous done flag.
        let ic = self.bus.read(dcn36::AUX_INTERRUPT_CONTROL);
        self.bus.write(dcn36::AUX_INTERRUPT_CONTROL, ic | field::INT_SW_DONE_ACK);

        let header = [cmd << 4 | (addr >> 16) as u8 & 0xF, (addr >> 8) as u8, addr as u8, (len - 1) as u8];
        let wr_bytes = (header.len() + data.len()) as u32;
        let ctl = self.bus.read(dcn36::AUX_SW_CONTROL) & !(field::SW_WR_BYTES_MASK | field::SW_GO);
        let ctl = ctl | wr_bytes << field::SW_WR_BYTES_SHIFT;
        self.bus.write(dcn36::AUX_SW_CONTROL, ctl);
        for (i, &b) in header.iter().chain(data).enumerate() {
            let index = if i == 0 { field::DATA_INDEX_WRITE } else { 0 };
            self.bus.write(dcn36::AUX_SW_DATA, index | u32::from(b) << field::DATA_BYTE_SHIFT);
        }
        self.bus.write(dcn36::AUX_SW_CONTROL, ctl | field::SW_GO);

        let mut status = 0;
        let mut done = false;
        for _ in 0..Self::POLLS {
            status = self.bus.read(dcn36::AUX_SW_STATUS);
            if status & field::STATUS_DONE != 0 {
                done = true;
                break;
            }
            self.bus.delay_us(Self::POLL_US);
        }
        if !done {
            return Err(AuxError::Timeout);
        }
        let got = ((status & field::STATUS_REPLY_BYTES_MASK) >> field::STATUS_REPLY_BYTES_SHIFT) as usize;

        // Reply: direction cleared, index 0, then read direction — the three writes the
        // capture shows, in its order; then one byte per read.
        self.bus.write(dcn36::AUX_SW_DATA, 0);
        self.bus.write(dcn36::AUX_SW_DATA, field::DATA_INDEX_WRITE);
        self.bus.write(dcn36::AUX_SW_DATA, field::DATA_INDEX_WRITE | field::DATA_RW_READ);
        let mut next = || (self.bus.read(dcn36::AUX_SW_DATA) >> field::DATA_BYTE_SHIFT) as u8;
        if got == 0 {
            return Err(AuxError::BadReply);
        }
        let reply = next() >> 4;
        match reply {
            REPLY_ACK => {}
            REPLY_NACK => return Err(AuxError::Nack),
            REPLY_DEFER => return Err(AuxError::Deferred),
            _ => return Err(AuxError::BadReply),
        }
        if got != 1 + out.len() {
            return Err(AuxError::BadReply);
        }
        for b in out.iter_mut() {
            *b = next();
        }
        Ok(())
    }
}
