//! The AArch64 `rt_sigframe` as `#[repr(C)]` types: the bytes a signal handler finds at its `sp`.
//!
//! Moved out of `akuma-threading::sigframe` (2026-11-26) so a kernel without that crate's scheduler (the wasm64
//! machine half, `akuma-kernel-wasm`) builds the same frame: the layout and its asserted offsets were already
//! pure, only `save_regs`/`restore_regs` named the EL0 trap frame. Here they take the register file as values
//! ([`RtSigFrame::save`], [`RtSigFrame::saved`]); `akuma-threading` re-exports this crate and keeps the
//! trap-frame forms as `SigFrameRegs`.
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

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

use core::mem::{offset_of, size_of};

/// `_aarch64_ctx.magic` identifying the FPSIMD extension record.
pub const FPSIMD_MAGIC: u32 = 0x4650_8001;

/// `_sifields._sigchld`. Reached at `siginfo_t + 16` — on LP64 the union is 8-byte
/// aligned, so it starts in `si_addr`'s slot.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SigchldFields {
    pub si_pid: u32,
    pub si_uid: u32,
    pub si_status: i32,
    _pad: u32,
}
akuma_pod::pod!(SigchldFields { si_pid: u32, si_uid: u32, si_status: i32, _pad: u32 });

impl SigchldFields {
    /// The three fields a `SIGCHLD` delivery fills; the union's remaining bytes stay
    /// zero. A constructor rather than a literal because the trailing pad is private —
    /// it is layout, not payload.
    #[must_use]
    pub const fn new(si_pid: u32, si_uid: u32, si_status: i32) -> Self {
        Self { si_pid, si_uid, si_status, _pad: 0 }
    }
}

/// `_sifields._sigfault`, the arm every non-`SIGCHLD` delivery fills.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SigfaultFields {
    pub si_addr: u64,
}
akuma_pod::pod!(SigfaultFields { si_addr: u64 });

/// `siginfo_t::_sifields`: 112 bytes shared by its payloads.
///
/// A C union, held here as plain words rather than a Rust `union`. The frame is
/// copied to user space as bytes, so every byte must be initialised; a Rust
/// `union` built from its 8-byte `fault` arm leaves the other 104 uninitialised,
/// and the type could not say otherwise. Words plus the setters keep the same
/// layout and make the frame [`akuma_pod::Pod`]. A setter overwrites only its arm's
/// bytes, exactly as assigning a union field did.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SiFields {
    words: [u64; 14],
}
akuma_pod::pod!(SiFields { words: [u64; 14] });

impl SiFields {
    /// All zero.
    #[must_use]
    pub const fn zeroed() -> Self {
        Self { words: [0; 14] }
    }

    fn put(&mut self, arm: &[u8]) {
        akuma_pod::bytes_of_mut(&mut self.words)[..arm.len()].copy_from_slice(arm);
    }

    /// Fill the `_sigchld` arm.
    pub fn set_chld(&mut self, chld: SigchldFields) {
        self.put(akuma_pod::bytes_of(&chld));
    }

    /// Fill the `_sigsys` arm.
    pub fn set_sigsys(&mut self, addr: u64, nr: i32, arch: u32) {
        self.words[0] = addr;
        let bytes = akuma_pod::bytes_of_mut(&mut self.words[1]);
        bytes[..4].copy_from_slice(&nr.to_ne_bytes());
        bytes[4..].copy_from_slice(&arch.to_ne_bytes());
    }

    /// Fill the `_sigfault` arm.
    pub fn set_fault(&mut self, fault: SigfaultFields) {
        self.put(akuma_pod::bytes_of(&fault));
    }
}

/// `siginfo_t` (128 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SigInfo {
    pub si_signo: i32,
    pub si_errno: i32,
    pub si_code: i32,
    /// C gets this from the union's 8-byte alignment; spelled out so the layout does
    /// not depend on what the compiler chooses to insert.
    _pad0: u32,
    pub fields: SiFields,
}
akuma_pod::pod!(SigInfo { si_signo: i32, si_errno: i32, si_code: i32, _pad0: u32, fields: SiFields });

/// `stack_t` (24 bytes), `ucontext_t::uc_stack`. Go reads it to decide whether the
/// signal arrived on the sigaltstack.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct StackT {
    pub ss_sp: u64,
    pub ss_flags: i32,
    _pad: u32,
    pub ss_size: u64,
}
akuma_pod::pod!(StackT { ss_sp: u64, ss_flags: i32, _pad: u32, ss_size: u64 });

/// `SS_ONSTACK` — the signal was delivered on the alternate stack.
pub const SS_ONSTACK: i32 = 1;

/// `struct sigcontext` (280 bytes), `ucontext_t::uc_mcontext`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct SigContext {
    pub fault_address: u64,
    /// x0–x30.
    pub regs: [u64; 31],
    pub sp: u64,
    pub pc: u64,
    pub pstate: u64,
}
akuma_pod::pod!(SigContext { fault_address: u64, regs: [u64; 31], sp: u64, pc: u64, pstate: u64 });

/// `ucontext_t` header + `uc_mcontext` (176 + 280 bytes).
#[repr(C)]
#[derive(Clone, Copy)]
pub struct UContext {
    pub uc_flags: u64,
    pub uc_link: u64,
    pub uc_stack: StackT,
    pub uc_sigmask: u64,
    /// `__u8 __unused[1024/8 - sizeof(sigset_t)]` — glibc's 1024-bit `sigset_t`.
    _unused: [u8; 120],
    /// Linux gets these 8 bytes from `sigcontext`'s `aligned(16)`; spelled out for the
    /// same reason as `SigInfo::_pad0`.
    _pad_mcontext_align: [u8; 8],
    pub uc_mcontext: SigContext,
}
akuma_pod::pod!(UContext {
    uc_flags: u64,
    uc_link: u64,
    uc_stack: StackT,
    uc_sigmask: u64,
    _unused: [u8; 120],
    _pad_mcontext_align: [u8; 8],
    uc_mcontext: SigContext,
});

/// `struct fpsimd_context` (528 bytes).
///
/// `vregs` is `[u64; 64]` rather than `[u128; 32]` **on purpose**: `u128` carries
/// 16-byte alignment, which would pad this record and move every offset after it.
/// The record lands at frame+584, which is 8 (mod 16) — the old code's comment about
/// `vregs_dst` being only 8-byte aligned was describing exactly this.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct FpsimdContext {
    pub magic: u32,
    pub size: u32,
    pub fpsr: u32,
    pub fpcr: u32,
    pub vregs: [u64; 64],
}
akuma_pod::pod!(FpsimdContext { magic: u32, size: u32, fpsr: u32, fpcr: u32, vregs: [u64; 64] });

/// The whole `rt_sigframe` as userspace sees it, 1120 bytes at the new `sp`.
#[repr(C)]
#[derive(Clone, Copy)]
pub struct RtSigFrame {
    pub info: SigInfo,
    pub uc: UContext,
    pub fpsimd: FpsimdContext,
    /// `_aarch64_ctx{magic: 0, size: 0}` terminating the extension chain.
    pub end_magic: u32,
    pub end_size: u32,
}
akuma_pod::pod!(RtSigFrame { info: SigInfo, uc: UContext, fpsimd: FpsimdContext, end_magic: u32, end_size: u32 });

/// Size of the frame pushed onto the user stack.
pub const SIGFRAME_SIZE: usize = size_of::<RtSigFrame>();
/// Offset of `siginfo_t` — what `x1` points at under `SA_SIGINFO`.
pub const SIGFRAME_SIGINFO: usize = offset_of!(RtSigFrame, info);
/// Offset of `ucontext_t` — what `x2` points at under `SA_SIGINFO`.
pub const SIGFRAME_UCONTEXT: usize = offset_of!(RtSigFrame, uc);
/// Offset of `uc_mcontext`.
pub const SIGFRAME_MCONTEXT: usize = SIGFRAME_UCONTEXT + offset_of!(UContext, uc_mcontext);
/// Offset of the FPSIMD extension record.
pub const SIGFRAME_FPSIMD: usize = offset_of!(RtSigFrame, fpsimd);
/// Offset of `uc_sigmask`, the mask `rt_sigreturn` restores.
pub const SIGFRAME_UC_SIGMASK: usize = SIGFRAME_UCONTEXT + offset_of!(UContext, uc_sigmask);

// The literals the hand-written version encoded. These are the ABI, so a layout change
// that moves any of them is a build failure rather than a corrupted user context.
const _: () = assert!(SIGFRAME_SIZE == 1120);
const _: () = assert!(SIGFRAME_SIGINFO == 0);
const _: () = assert!(SIGFRAME_UCONTEXT == 128);
const _: () = assert!(SIGFRAME_MCONTEXT == 304);
const _: () = assert!(SIGFRAME_FPSIMD == 584);
const _: () = assert!(SIGFRAME_UC_SIGMASK == 168);
const _: () = assert!(size_of::<SigInfo>() == 128);
const _: () = assert!(size_of::<StackT>() == 24);
const _: () = assert!(size_of::<SigContext>() == 280);
const _: () = assert!(size_of::<FpsimdContext>() == 528);
// Within siginfo_t: si_code at +8, and the union arms both at +16.
const _: () = assert!(offset_of!(SigInfo, si_code) == 8);
const _: () = assert!(offset_of!(SigInfo, fields) == 16);
const _: () = assert!(offset_of!(SigchldFields, si_status) == 8);
// Within ucontext_t: uc_stack at +16 (ss_flags +24, ss_size +32).
const _: () = assert!(offset_of!(UContext, uc_stack) == 16);
const _: () = assert!(offset_of!(StackT, ss_size) == 16);
// Within sigcontext: regs at +8, sp/pc/pstate at +256/+264/+272.
const _: () = assert!(offset_of!(SigContext, regs) == 8);
const _: () = assert!(offset_of!(SigContext, sp) == 256);
const _: () = assert!(offset_of!(SigContext, pc) == 264);
const _: () = assert!(offset_of!(SigContext, pstate) == 272);
// Within the FPSIMD record: fpsr/fpcr at +8/+12, vregs at +16.
const _: () = assert!(offset_of!(FpsimdContext, fpsr) == 8);
const _: () = assert!(offset_of!(FpsimdContext, vregs) == 16);

impl RtSigFrame {
    /// An all-zero frame, matching the `write_bytes(base, 0, SIGFRAME_SIZE)` the
    /// hand-written builder opened with. `const` and unsafe-free: every field is an
    /// integer or an array of them.
    #[must_use]
    pub const fn zeroed() -> Self {
        Self {
            info: SigInfo {
                si_signo: 0,
                si_errno: 0,
                si_code: 0,
                _pad0: 0,
                fields: SiFields::zeroed(),
            },
            uc: UContext {
                uc_flags: 0,
                uc_link: 0,
                uc_stack: StackT { ss_sp: 0, ss_flags: 0, _pad: 0, ss_size: 0 },
                uc_sigmask: 0,
                _unused: [0; 120],
                _pad_mcontext_align: [0; 8],
                uc_mcontext: SigContext {
                    fault_address: 0,
                    regs: [0; 31],
                    sp: 0,
                    pc: 0,
                    pstate: 0,
                },
            },
            fpsimd: FpsimdContext { magic: 0, size: 0, fpsr: 0, fpcr: 0, vregs: [0; 64] },
            end_magic: 0,
            end_size: 0,
        }
    }

    /// Save an interrupted context into `uc_mcontext`: `x0`..`x30`, `sp`, `pc`, `pstate`.
    pub const fn save(&mut self, x: &[u64; 31], sp: u64, pc: u64, pstate: u64, fault_address: u64) {
        let mc = &mut self.uc.uc_mcontext;
        mc.fault_address = fault_address;
        mc.regs = *x;
        mc.sp = sp;
        mc.pc = pc;
        mc.pstate = pstate;
    }

    /// The context `uc_mcontext` holds, as `(x0..x30, sp, pc, pstate)`. The **raw** `pstate`: a kernel
    /// validates it before an exception return commits it.
    #[must_use]
    pub const fn saved(&self) -> ([u64; 31], u64, u64, u64) {
        let mc = &self.uc.uc_mcontext;
        (mc.regs, mc.sp, mc.pc, mc.pstate)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn layout_matches_the_hand_written_offsets() {
        assert_eq!(SIGFRAME_SIZE, 1120);
        assert_eq!(SIGFRAME_SIGINFO, 0);
        assert_eq!(SIGFRAME_UCONTEXT, 128);
        assert_eq!(SIGFRAME_MCONTEXT, 304);
        assert_eq!(SIGFRAME_FPSIMD, 584);
        assert_eq!(SIGFRAME_UC_SIGMASK, 168);
        // The null terminator is the last 8 bytes.
        assert_eq!(offset_of!(RtSigFrame, end_magic), 1112);
    }

    #[test]
    fn save_and_saved_round_trip() {
        let mut x = [0u64; 31];
        for (i, r) in x.iter_mut().enumerate() {
            *r = 0xAA00_0000_0000_0000 | (i as u64 + 1);
        }
        let mut sf = RtSigFrame::zeroed();
        sf.save(&x, 0x7FFF_0000, 0x40_0000, 0x3c0, 0xDEAD_BEEF);
        assert_eq!(sf.uc.uc_mcontext.fault_address, 0xDEAD_BEEF);
        assert_eq!(sf.saved(), (x, 0x7FFF_0000, 0x40_0000, 0x3c0));
        let b = frame_bytes(&sf);
        assert_eq!(u64_at(&b, SIGFRAME_MCONTEXT + 8), x[0], "regs[0]");
        assert_eq!(u64_at(&b, SIGFRAME_MCONTEXT + 8 + 30 * 8), x[30], "regs[30]");
        assert_eq!(u64_at(&b, SIGFRAME_MCONTEXT + 264), 0x40_0000, "pc");
    }

    /// The two `_sifields` arms overlap, and both start at `siginfo_t + 16`.
    #[test]
    fn siginfo_union_arms_overlap_at_16() {
        let mut sf = RtSigFrame::zeroed();
        sf.info.fields.set_fault(SigfaultFields { si_addr: 0x1234_5678_9ABC_DEF0 });
        // Both arms are plain integers over the same 112 bytes: where the `SIGCHLD` arm's `si_pid` and `si_uid`
        // sit is a layout fact (`offset_of!`), and the bytes at those offsets are the fault address's halves.
        let bytes = frame_bytes(&sf);
        let chld = 16 + core::mem::offset_of!(SigchldFields, si_pid);
        let pid = u32::from_le_bytes(bytes[chld..chld + 4].try_into().expect("4 bytes"));
        let uid_at = 16 + core::mem::offset_of!(SigchldFields, si_uid);
        let uid = u32::from_le_bytes(bytes[uid_at..uid_at + 4].try_into().expect("4 bytes"));
        assert_eq!(pid, 0x9ABC_DEF0);
        assert_eq!(uid, 0x1234_5678);

        assert_eq!(&bytes[16..24], &0x1234_5678_9ABC_DEF0u64.to_le_bytes());
    }

    /// The frame is copied out as bytes, so what matters is where each write lands in
    /// the buffer — the property the old `base.add(N)` writes asserted by construction.
    #[test]
    fn fields_land_at_the_documented_byte_offsets() {
        let mut sf = RtSigFrame::zeroed();
        sf.info.si_signo = 11;
        sf.info.si_code = 1;
        sf.uc.uc_stack.ss_sp = 0xC0DE_0000;
        sf.uc.uc_stack.ss_flags = SS_ONSTACK;
        sf.uc.uc_stack.ss_size = 0x4000;
        sf.uc.uc_sigmask = 0x8000_0000_0000_0001;
        sf.uc.uc_mcontext.sp = 0x7FFF_0000;
        sf.fpsimd.magic = FPSIMD_MAGIC;
        sf.fpsimd.size = 528;
        sf.fpsimd.fpsr = 0x1234;

        let b = frame_bytes(&sf);
        assert_eq!(u32_at(&b, 0), 11, "si_signo");
        assert_eq!(u32_at(&b, 8), 1, "si_code");
        assert_eq!(u64_at(&b, 144), 0xC0DE_0000, "uc_stack.ss_sp");
        assert_eq!(u32_at(&b, 152), 1, "uc_stack.ss_flags");
        assert_eq!(u64_at(&b, 160), 0x4000, "uc_stack.ss_size");
        assert_eq!(u64_at(&b, 168), 0x8000_0000_0000_0001, "uc_sigmask");
        assert_eq!(u64_at(&b, 560), 0x7FFF_0000, "mcontext.sp");
        assert_eq!(u32_at(&b, 584), FPSIMD_MAGIC, "fpsimd.magic");
        assert_eq!(u32_at(&b, 588), 528, "fpsimd.size");
        assert_eq!(u32_at(&b, 592), 0x1234, "fpsimd.fpsr");
        // The terminator stays zero.
        assert_eq!(&b[1112..1120], &[0u8; 8], "_aarch64_ctx terminator");
    }

    fn frame_bytes(sf: &RtSigFrame) -> [u8; SIGFRAME_SIZE] {
        akuma_pod::bytes_of(sf).try_into().expect("the frame is SIGFRAME_SIZE bytes")
    }

    // The `expect`s below cannot fire — the ranges are constant and in bounds — and a
    // panic in a test is the failure report anyway. They exist once each rather than at
    // every assertion so the offsets stay the readable part.
    fn u32_at(b: &[u8; SIGFRAME_SIZE], at: usize) -> u32 {
        u32::from_le_bytes(b[at..at + 4].try_into().expect("4 bytes"))
    }

    fn u64_at(b: &[u8; SIGFRAME_SIZE], at: usize) -> u64 {
        u64::from_le_bytes(b[at..at + 8].try_into().expect("8 bytes"))
    }
}
