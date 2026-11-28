//! The AArch64 `rt_sigframe`, as `#[repr(C)]` structs instead of hand-written
//! byte offsets.
//!
//! `exceptions.rs` used to build this frame with ~130 `core::ptr::write(base.add(N))`
//! calls and tear it down with ~40 matching `read`s, each offset spelled as a literal
//! next to a comment naming the field it was supposed to be. Every one of those
//! literals was an unchecked claim: nothing connected `mc.add(256)` to "sp" except the
//! comment beside it, and the frame is ABI — a wrong offset is a corrupted userspace
//! context, not a compile error.
//!
//! Here the layout is the type, the offsets are derived from it with `offset_of!`, and
//! the `const _: () = assert!(...)` block below turns any drift into a build failure on
//! every profile. `UNSAFE_AUDIT.md` §4 P1 is the plan; the phase record is
//! `TRIM_FAT_EMBARASSING_DUPLICATIONS.md` Phase 7.
//!
//! # The layout is Linux's, with one deliberate divergence
//!
//! `siginfo_t` (128) + `ucontext_t` header (176) + `sigcontext` (280) + an FPSIMD
//! extension record (528) + an `_aarch64_ctx` null terminator (8) = **1120 bytes**.
//! Linux's `struct sigcontext` ends with `__u8 __reserved[4096]
//! __attribute__((__aligned__(16)))`, which means two things this frame does
//! differently, both pre-existing and both preserved here rather than "fixed":
//!
//! 1. **The FPSIMD record sits at frame+584, not +592.** Linux's `aligned(16)` pads
//!    `sigcontext` from 280 to 288 before `__reserved` begins; this frame packs it at
//!    280. A handler that walks the `_aarch64_ctx` chain from
//!    `&uc.uc_mcontext.__reserved` finds the record 8 bytes early.
//! 2. **`__reserved` is 536 bytes, not 4096.** The frame is sized for exactly the
//!    FPSIMD record plus its terminator, so it costs 1120 bytes of user stack instead
//!    of ~4.7 KB.
//!
//! Neither is changed by this module — changing either is an ABI change with its own
//! A/B, and every offset here reproduces byte-for-byte what the hand-written writes
//! produced. They are recorded so the next reader does not have to re-derive them from
//! the Linux headers, which is how they were found.

pub use akuma_sigframe_aarch64::*;

use super::types::{UserTrapFrame, IRQ_FRAME_SIZE};
use akuma_trap_aarch64::FrameHandle;
use core::mem::{offset_of, size_of};

/// The trap-frame forms of [`RtSigFrame::save`] / [`RtSigFrame::saved`].
pub trait SigFrameRegs {
    /// Save the interrupted user context into `uc_mcontext`.
    ///
    /// The 31 assignments are the transcription risk this module exists to bound:
    /// written once, host-tested for a round trip against [`Self::restore_regs`].
    fn save_regs(&mut self, f: &UserTrapFrame, fault_address: u64);

    /// Restore x0–x30, `sp` and `pc` from `uc_mcontext` into the trap frame, and
    /// return the **raw** saved `pstate`.
    ///
    /// `spsr_el1` is deliberately *not* written here: the caller validates the saved
    /// pstate first (a corrupted `M[4:0]` would make `ERET` crash the kernel) and that
    /// decision prints, which is bin-crate work.
    fn restore_regs(&self, f: &mut UserTrapFrame) -> u64;
}

impl SigFrameRegs for RtSigFrame {
    fn save_regs(&mut self, f: &UserTrapFrame, fault_address: u64) {
        let x = [
            f.x0, f.x1, f.x2, f.x3, f.x4, f.x5, f.x6, f.x7,
            f.x8, f.x9, f.x10, f.x11, f.x12, f.x13, f.x14, f.x15,
            f.x16, f.x17, f.x18, f.x19, f.x20, f.x21, f.x22, f.x23,
            f.x24, f.x25, f.x26, f.x27, f.x28, f.x29, f.x30,
        ];
        self.save(&x, f.sp_el0, f.elr_el1, f.spsr_el1, fault_address);
    }

    fn restore_regs(&self, f: &mut UserTrapFrame) -> u64 {
        let (r, sp, pc, pstate) = self.saved();
        f.x0 = r[0]; f.x1 = r[1]; f.x2 = r[2]; f.x3 = r[3];
        f.x4 = r[4]; f.x5 = r[5]; f.x6 = r[6]; f.x7 = r[7];
        f.x8 = r[8]; f.x9 = r[9]; f.x10 = r[10]; f.x11 = r[11];
        f.x12 = r[12]; f.x13 = r[13]; f.x14 = r[14]; f.x15 = r[15];
        f.x16 = r[16]; f.x17 = r[17]; f.x18 = r[18]; f.x19 = r[19];
        f.x20 = r[20]; f.x21 = r[21]; f.x22 = r[22]; f.x23 = r[23];
        f.x24 = r[24]; f.x25 = r[25]; f.x26 = r[26]; f.x27 = r[27];
        f.x28 = r[28]; f.x29 = r[29]; f.x30 = r[30];
        f.sp_el0 = sp;
        f.elr_el1 = pc;
        pstate
    }
}

/// The EL0 **sync** trap frame's NEON/FP save area.
///
/// `sync_el0_handler` saves Q0–Q31 at frame+304, then FPCR and FPSR; the signal path is
/// the only Rust code that reads them, and it did so at three bare literals (`+304`,
/// `+816`, `+824`). The offset is named once here and the field order is checked.
///
/// **Not the EL0 IRQ frame's layout**, which is also 832 bytes but puts its NEON block
/// at +288 with FPCR/FPSR at +800/+808 (`exceptions.rs`'s `irq_el0_handler` comment).
/// Only a sync-frame [`FrameHandle`] reaches [`SyncFrameNeon::read`].
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SyncFrameNeon {
    /// Q0–Q31, two `u64` per register — see [`FpsimdContext::vregs`] on why not `u128`.
    pub vregs: [u64; 64],
    /// The hardware registers are 32-bit; the handler stores each in a 64-bit slot.
    pub fpcr: u64,
    pub fpsr: u64,
}

/// Where [`SyncFrameNeon`] begins within the EL0 sync trap frame.
pub const SYNC_FRAME_NEON_OFFSET: usize = 304;

const _: () = assert!(size_of::<SyncFrameNeon>() == 528);
const _: () = assert!(offset_of!(SyncFrameNeon, fpcr) == 512);
// The GPR block, its padding and the NEON block are the whole 832-byte frame.
const _: () = assert!(SYNC_FRAME_NEON_OFFSET + size_of::<SyncFrameNeon>() == IRQ_FRAME_SIZE);
const _: () = assert!(size_of::<UserTrapFrame>() <= SYNC_FRAME_NEON_OFFSET);

impl SyncFrameNeon {
    const WORDS: usize = size_of::<Self>() / 8;

    /// Read the NEON save area of the EL0 **sync** trap frame `frame` names. A
    /// [`FrameHandle`] exists only for the sync handler's frame, so the IRQ
    /// frame's different offset cannot be passed here.
    #[must_use]
    pub fn read(frame: FrameHandle) -> Self {
        let w = frame.read_save_words::<{ Self::WORDS }>(SYNC_FRAME_NEON_OFFSET);
        let mut vregs = [0u64; 64];
        vregs.copy_from_slice(&w[..64]);
        Self { vregs, fpcr: w[64], fpsr: w[65] }
    }

    /// Write this area back into `frame`'s save area, where `sync_el0_handler`
    /// restores Q0-Q31, FPCR and FPSR from after the handler returns.
    pub fn store(&self, frame: FrameHandle) {
        let mut w = [0u64; Self::WORDS];
        w[..64].copy_from_slice(&self.vregs);
        w[64] = self.fpcr;
        w[65] = self.fpsr;
        frame.write_save_words(SYNC_FRAME_NEON_OFFSET, &w);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// `xN` = `MARK | (N+1)`, written out by field name rather than through
    /// `restore_regs`, so a transposition in the code under test cannot be cancelled
    /// out by the same transposition in the fixture. That is the whole failure mode of
    /// 31 hand-written assignments.
    const MARK: u64 = 0xAA00_0000_0000_0000;

    fn frame_with_marked_regs() -> UserTrapFrame {
        UserTrapFrame {
            x0: MARK | 1, x1: MARK | 2, x2: MARK | 3, x3: MARK | 4,
            x4: MARK | 5, x5: MARK | 6, x6: MARK | 7, x7: MARK | 8,
            x8: MARK | 9, x9: MARK | 10, x10: MARK | 11, x11: MARK | 12,
            x12: MARK | 13, x13: MARK | 14, x14: MARK | 15, x15: MARK | 16,
            x16: MARK | 17, x17: MARK | 18, x18: MARK | 19, x19: MARK | 20,
            x20: MARK | 21, x21: MARK | 22, x22: MARK | 23, x23: MARK | 24,
            x24: MARK | 25, x25: MARK | 26, x26: MARK | 27, x27: MARK | 28,
            x28: MARK | 29, x29: MARK | 30, x30: MARK | 31,
            sp_el0: 0x7FFF_0000, elr_el1: 0x40_0000, spsr_el1: 0x3c0,
            tpidr_el0: 0x71D_0000, _padding: 0,
        }
    }

    #[test]
    fn regs_round_trip_through_mcontext() {
        let f = frame_with_marked_regs();
        let mut sf = RtSigFrame::zeroed();
        sf.save_regs(&f, 0xDEAD_BEEF);

        assert_eq!(sf.uc.uc_mcontext.fault_address, 0xDEAD_BEEF);
        assert_eq!(sf.uc.uc_mcontext.regs[0], f.x0);
        assert_eq!(sf.uc.uc_mcontext.regs[8], f.x8);
        assert_eq!(sf.uc.uc_mcontext.regs[30], f.x30);
        assert_eq!(sf.uc.uc_mcontext.sp, f.sp_el0);
        assert_eq!(sf.uc.uc_mcontext.pc, f.elr_el1);
        assert_eq!(sf.uc.uc_mcontext.pstate, f.spsr_el1);

        let mut back = frame_with_marked_regs();
        back.x0 = 0;
        back.x30 = 0;
        back.sp_el0 = 0;
        back.spsr_el1 = 0xDEAD;
        let pstate = sf.restore_regs(&mut back);
        assert_eq!(pstate, f.spsr_el1);
        assert_eq!(back.x0, f.x0);
        assert_eq!(back.x30, f.x30);
        assert_eq!(back.sp_el0, f.sp_el0);
        assert_eq!(back.elr_el1, f.elr_el1);
        // `restore_regs` returns the saved pstate and leaves `spsr_el1` alone: the
        // caller validates `M[4:0]` before committing it.
        assert_eq!(back.spsr_el1, 0xDEAD);
    }

    /// Every GPR reaches its own slot: the whole array, not three spot checks.
    #[test]
    fn every_gpr_lands_in_its_own_slot() {
        let f = frame_with_marked_regs();
        let mut sf = RtSigFrame::zeroed();
        sf.save_regs(&f, 0);
        for (i, r) in sf.uc.uc_mcontext.regs.iter().enumerate() {
            assert_eq!(*r, 0xAA00_0000_0000_0000 | (i as u64 + 1), "regs[{i}]");
        }
    }
}
