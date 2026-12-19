//! AMD integrated GPU power control, with no graphics driver.
//!
//! Akuma drives the panel through the boot firmware's framebuffer and never
//! initialises the GPU, so nothing asks the GPU's power-management firmware
//! (PMFW, running on the SMU, "MP1") to power the graphics engine down
//! (GFXOFF). This crate is the part of that conversation that is pure: the
//! driver mailbox protocol over a register bus the caller supplies, and the
//! messages Akuma sends. Mapping the register BAR and finding the device is the
//! kernel's (`crates/akuma-drivers-amd64/src/amdgpu.rs`).
//!
//! # Sources
//!
//! The SMU 14.0.0 message numbers, the mailbox register offsets and the
//! protocol are AMD's, as carried in OpenBSD's import of the amdgpu driver
//! (`sys/dev/pci/drm/amd/pm/swsmu/inc/pmfw_if/smu_v14_0_0_ppsmc.h`,
//! `pm/swsmu/smu14/smu_v14_0_0_ppt.c`, `pm/swsmu/smu_cmn.c`), each file
//! AMD-copyright under the MIT licence (`THIRD_PARTY_NOTICES.md`). FreeBSD's
//! `sys/dev/amdsmu/amdsmu_reg.h` (BSD-2-Clause) names the yoga7's host bridge
//! `1022:1122` Krackan Point.

#![no_std]
#![forbid(unsafe_code)]

/// The GPU's register BAR as dword-indexed 32-bit registers (index × 4 = byte
/// offset), plus a delay. The same shape as `akuma_dcn_aux::Bus`.
pub trait Regs {
    fn read(&mut self, index: u32) -> u32;
    fn write(&mut self, index: u32, value: u32);
    fn delay_us(&mut self, us: u32);
}

/// SMU 14.0.0 (`smu_v14_0_0_ppsmc.h`): the messages Akuma sends.
pub mod smu14 {
    /// Answers 1 if the firmware is alive.
    pub const MSG_TEST: u16 = 0x01;
    /// The PMFW version in the argument register.
    pub const MSG_GET_PMFW_VERSION: u16 = 0x02;
    /// Allow the firmware to power the graphics engine off when it is idle.
    pub const MSG_ALLOW_GFXOFF: u16 = 0x19;
    /// Keep the graphics engine powered.
    pub const MSG_DISALLOW_GFXOFF: u16 = 0x1A;

    /// Mailbox registers, dword offsets inside MP1's first register segment
    /// (`smu_v14_0_0_ppt.c`): message, argument, response.
    pub const C2PMSG_66_MSG: u32 = 0x282;
    pub const C2PMSG_82_ARG: u32 = 0x292;
    pub const C2PMSG_90_RESP: u32 = 0x29a;
}

/// What the response register said, when it was not "OK".
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum SmuError {
    /// No answer within the poll budget (the register stayed 0).
    Timeout,
    /// `0xFF`: the command ran and failed.
    Failed,
    /// `0xFE`: not a command this firmware knows.
    UnknownCmd,
    /// `0xFD`: a valid command whose prerequisites are not met.
    BadPrereq,
    /// `0xFC`: busy with other work; retry.
    Busy,
    /// Anything else (a debug code, or not a mailbox at all).
    Other(u32),
}

/// Decode a non-zero response register value.
pub const fn decode(resp: u32) -> Result<(), SmuError> {
    match resp {
        0 => Err(SmuError::Timeout),
        1 => Ok(()),
        0xFF => Err(SmuError::Failed),
        0xFE => Err(SmuError::UnknownCmd),
        0xFD => Err(SmuError::BadPrereq),
        0xFC => Err(SmuError::Busy),
        other => Err(SmuError::Other(other)),
    }
}

/// How long one message may take: amdgpu polls for 2 s in 1 µs steps; this
/// polls in 10 µs steps for the same 2 s.
pub const POLL_STEP_US: u32 = 10;
pub const POLL_STEPS: u32 = 200_000;

/// The driver mailbox of one SMU.
pub struct Mailbox<R: Regs> {
    regs: R,
    /// MP1's first register segment, in dwords (from the GPU's IP discovery
    /// table; measured per chip, see the kernel side).
    mp1_base: u32,
    /// The first message ignores the response register: nothing has answered
    /// anything yet, and amdgpu does the same on its first message.
    first: bool,
}

impl<R: Regs> Mailbox<R> {
    pub const fn new(regs: R, mp1_base: u32) -> Self {
        Self { regs, mp1_base, first: true }
    }

    fn poll(&mut self) -> u32 {
        let resp = self.mp1_base + smu14::C2PMSG_90_RESP;
        for _ in 0..POLL_STEPS {
            let v = self.regs.read(resp);
            if v != 0 {
                return v;
            }
            self.regs.delay_us(POLL_STEP_US);
        }
        0
    }

    /// Send `msg` with `arg`; `Ok` carries the argument register afterwards
    /// (the reply value of messages that return one).
    ///
    /// # Errors
    /// The previous message never answered ([`SmuError::Timeout`] before
    /// anything is written), or the firmware's own refusal.
    pub fn send(&mut self, msg: u16, arg: u32) -> Result<u32, SmuError> {
        let (m, a, r) = (
            self.mp1_base + smu14::C2PMSG_66_MSG,
            self.mp1_base + smu14::C2PMSG_82_ARG,
            self.mp1_base + smu14::C2PMSG_90_RESP,
        );
        if self.first {
            self.first = false;
        } else if self.poll() == 0 {
            // Still executing the last one: writing now would clobber it.
            return Err(SmuError::Timeout);
        }
        self.regs.write(r, 0);
        self.regs.write(a, arg);
        self.regs.write(m, u32::from(msg));
        decode(self.poll())?;
        Ok(self.regs.read(a))
    }

    /// Give the bus back.
    pub fn into_regs(self) -> R {
        self.regs
    }
}

/// `/proc/power`'s GPU lines: `smu_fw=0x<version>` once the SMU answered, and
/// `gfxoff=0|1|boot` (`boot`: never set, the firmware's own state). Nothing
/// without a GPU power driver.
pub fn render(out: &mut [u8], smu_fw: Option<u32>, gfxoff: Option<bool>) -> usize {
    use akuma_primitives::console::FmtBuf;
    use core::fmt::Write;
    let Some(fw) = smu_fw else { return 0 };
    let mut pos = 0;
    let mut w = FmtBuf { buf: out, pos: &mut pos };
    let _ = writeln!(w, "smu_fw=0x{fw:08x}");
    let _ = match gfxoff {
        Some(on) => writeln!(w, "gfxoff={}", u8::from(on)),
        None => writeln!(w, "gfxoff=boot"),
    };
    pos
}

#[cfg(test)]
mod tests;
