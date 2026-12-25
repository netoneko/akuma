//! The FPU/SSE/AVX state of one thread while it is not running, and the instructions
//! that move it. The byte algebra (sizes, offsets, the power-on image, the sanitising
//! rule) is `akuma-fpu-amd64`; this file owns the area, the asm and the statics a
//! kernel sets at boot.

use core::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering};

/// Whether `xsave`/`xrstor` (AVX state) are on, set once at boot by [`set_xsave`].
/// Off: the legacy `fxsave`/`fxrstor` pair, 512 bytes.
pub static XSAVE_ON: AtomicBool = AtomicBool::new(false);

/// The `XCR0` this machine runs with, which is also the feature set `xsave`/`xrstor` are
/// asked for: `XCR0_AVX`, plus AVX-512's state where the part has it. Set once at boot by
/// [`set_xsave`], before the scheduler can switch.
static XCR0: AtomicU64 = AtomicU64::new(akuma_fpu_amd64::XCR0_AVX);
/// Bytes `xsave` writes for [`XCR0`] (cpuid leaf `0xD` subleaf 0 `EBX`).
static XSAVE_LEN: AtomicUsize = AtomicUsize::new(akuma_fpu_amd64::XSAVE_SIZE);

/// Record what the kernel enabled with `enable_xsave`: `xcr0`, and the `len` bytes its
/// image takes. Then turns `xsave` on ([`XSAVE_ON`]). `len` must fit [`FxArea::SIZE`]
/// (`akuma_fpu_amd64::fits`); the kernel checks it before enabling AVX-512.
pub fn set_xsave(xcr0: u64, len: usize) {
    assert!(akuma_fpu_amd64::fits(len), "xsave image larger than FxArea");
    XCR0.store(xcr0, Ordering::Relaxed);
    XSAVE_LEN.store(len, Ordering::Relaxed);
    XSAVE_ON.store(true, Ordering::Release);
}

/// The `XCR0` mask `xsave`/`xrstor` use.
#[must_use]
pub fn xcr0() -> u64 {
    XCR0.load(Ordering::Relaxed)
}

/// Bytes a save on this machine writes: 512 with `fxsave`, the cpuid-reported image size
/// with `xsave` (832 for AVX, 2,432 or 2,688 with AVX-512). This is what a signal frame
/// carries.
#[must_use]
pub fn image_len() -> usize {
    if XSAVE_ON.load(Ordering::Relaxed) { XSAVE_LEN.load(Ordering::Relaxed) } else { akuma_fpu_amd64::LEGACY_SIZE }
}

/// Saved FP state with room for `N` bytes: 64-byte aligned (`xsave` requires it).
/// `fxsave` uses the first 512 bytes, `xsave` the first [`image_len`]. A save or restore
/// through an area smaller than [`image_len`] panics instead of overrunning it.
#[repr(C, align(64))]
#[derive(Clone, Copy)]
pub struct FxBuf<const N: usize>([u8; N]);

/// The area for any machine this kernel enables: AVX-512 included
/// (`akuma_fpu_amd64::XSAVE_MAX_SIZE`). Every thread slot has one.
pub type FxArea = FxBuf<{ akuma_fpu_amd64::XSAVE_MAX_SIZE }>;

/// An area for a kernel that never enables AVX-512 (taoxichuan saves with `fxsave`): the
/// AVX image's 832 bytes, small enough to keep on a kernel stack.
pub type FxAreaAvx = FxBuf<{ akuma_fpu_amd64::XSAVE_SIZE }>;

impl<const N: usize> Default for FxBuf<N> {
    fn default() -> Self {
        Self::zeroed()
    }
}

impl<const N: usize> FxBuf<N> {
    /// Capacity. What a save actually holds is [`len`](Self::len).
    pub const SIZE: usize = N;
    const MXCSR_MASK: usize = akuma_fpu_amd64::MXCSR_MASK;
    const MXCSR_MASK_DEFAULT: u32 = akuma_fpu_amd64::MXCSR_MASK_DEFAULT;

    /// All zero: not a valid `xrstor` input until initialised.
    #[must_use]
    pub const fn zeroed() -> Self {
        Self([0; N])
    }

    /// The power-on state (`FCW = 0x037F`, `MXCSR = 0x1F80`, every SSE exception masked).
    #[must_use]
    pub const fn initial() -> Self {
        let mut a = Self::zeroed();
        a.copy_initial_head();
        a
    }

    /// The state a guest or a fresh program starts with (an alias of [`FxBuf::initial`]).
    #[must_use]
    pub const fn reset_state() -> Self {
        Self::initial()
    }

    /// Put this area back to [`initial`](Self::initial) in place, without building a
    /// second one on the stack.
    pub fn reset(&mut self) {
        self.0.fill(0);
        self.copy_initial_head();
    }

    const fn copy_initial_head(&mut self) {
        let head = akuma_fpu_amd64::initial_xsave();
        let mut i = 0;
        while i < head.len() && i < N {
            self.0[i] = head[i];
            i += 1;
        }
    }

    /// Bytes a save on this machine writes ([`image_len`]).
    #[must_use]
    pub fn len() -> usize {
        image_len()
    }

    /// The legacy 512-byte area, for a signal frame or `ptrace`.
    pub fn legacy_mut(&mut self) -> &mut [u8] {
        &mut self.0[..512]
    }

    /// The saved image, [`len`](Self::len) bytes: what a signal frame carries.
    #[must_use]
    pub fn bytes(&self) -> &[u8] {
        &self.0[..Self::checked_len()]
    }

    /// The image's bytes to fill from a program's (a signal frame's), [`len`](Self::len) of
    /// them. Not yet safe to restore: [`sanitize`](Self::sanitize) it.
    pub fn bytes_mut(&mut self) -> &mut [u8] {
        &mut self.0[..Self::checked_len()]
    }

    /// [`len`](Self::len), refusing an area too small for it: the instructions write
    /// that many bytes whatever the area's size.
    fn checked_len() -> usize {
        let len = image_len();
        assert!(len <= N, "FP area of {N} bytes is smaller than the {len}-byte image");
        len
    }

    /// Make a user-supplied image safe to `xrstor`: reserved bits cleared, `MXCSR`
    /// masked to what this CPU implements.
    pub fn sanitize(&mut self) {
        let len = Self::checked_len();
        akuma_fpu_amd64::sanitize(
            &mut self.0[..len],
            mxcsr_mask(),
            akuma_fpu_amd64::SaveFormat::select(XSAVE_ON.load(Ordering::Relaxed)),
            xcr0(),
        );
    }
}

static MXCSR_MASK: AtomicU32 = AtomicU32::new(0);

/// This CPU's `MXCSR_MASK` (the bits it implements), probed once with an `fxsave`; a
/// reported zero means "the default" per the SDM.
#[must_use]
pub fn mxcsr_mask() -> u32 {
    let cached = MXCSR_MASK.load(Ordering::Relaxed);
    if cached != 0 {
        return cached;
    }
    let mut probe = FxBuf::<{ akuma_fpu_amd64::LEGACY_SIZE }>::zeroed();
    // SAFETY: `fxsave64` writes 512 bytes through a pointer to a 64-byte-aligned area
    // that large, and touches no flags.
    unsafe {
        core::arch::asm!("fxsave64 [{out}]", out = in(reg) probe.0.as_mut_ptr(), options(nostack, preserves_flags));
    }
    let off = FxArea::MXCSR_MASK;
    let raw = u32::from_le_bytes(probe.0[off..off + 4].try_into().unwrap_or([0; 4]));
    let mask = if raw == 0 { FxArea::MXCSR_MASK_DEFAULT } else { raw };
    MXCSR_MASK.store(mask, Ordering::Relaxed);
    mask
}

/// Save the live FP state into `out`.
pub fn fpu_save_live<const N: usize>(out: &mut FxBuf<N>) {
    let _ = FxBuf::<N>::checked_len();
    // SAFETY: `out` is a 64-byte-aligned area at least as large as the image the
    // instruction writes (checked above; `set_xsave` bounds it by `FxArea`).
    unsafe {
        if XSAVE_ON.load(Ordering::Relaxed) {
            core::arch::asm!(
                "xsave64 [{out}]",
                out = in(reg) out.0.as_mut_ptr(),
                in("eax") xcr0() as u32,
                in("edx") (xcr0() >> 32) as u32,
                options(nostack, preserves_flags)
            );
        } else {
            core::arch::asm!("fxsave64 [{out}]", out = in(reg) out.0.as_mut_ptr(), options(nostack, preserves_flags));
        }
    }
}

/// Load `inp` into the live FP state. `inp` must be a valid image (`initial`, a prior
/// save, or [`FxBuf::sanitize`]d).
pub fn fpu_restore_live<const N: usize>(inp: &FxBuf<N>) {
    let _ = FxBuf::<N>::checked_len();
    // SAFETY: as above; the caller promises a valid image.
    unsafe {
        if XSAVE_ON.load(Ordering::Relaxed) {
            core::arch::asm!(
                "xrstor64 [{inp}]",
                inp = in(reg) inp.0.as_ptr(),
                in("eax") xcr0() as u32,
                in("edx") (xcr0() >> 32) as u32,
                options(nostack, preserves_flags)
            );
        } else {
            core::arch::asm!("fxrstor64 [{inp}]", inp = in(reg) inp.0.as_ptr(), options(nostack, preserves_flags));
        }
    }
}

/// Put the live FP state back to the power-on image.
pub fn fpu_reset_live() {
    static INITIAL: FxArea = FxArea::initial();
    fpu_restore_live(&INITIAL);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn areas_are_aligned_for_xsave_and_sized_for_their_images() {
        assert_eq!(core::mem::align_of::<FxArea>(), 64);
        assert_eq!(core::mem::size_of::<FxArea>(), 2688);
        assert_eq!(core::mem::size_of::<FxAreaAvx>(), 832);
    }

    #[test]
    fn initial_is_the_power_on_image_in_any_capacity() {
        let big = FxArea::initial();
        let small = FxAreaAvx::initial();
        assert_eq!(big.0[..832], small.0[..]);
        assert_eq!(big.0[..832], akuma_fpu_amd64::initial_xsave()[..]);
        assert!(big.0[832..].iter().all(|&b| b == 0));
    }

    #[test]
    fn reset_in_place_matches_initial() {
        let mut a = FxArea::zeroed();
        a.0.fill(0xAA);
        a.reset();
        assert_eq!(a.0[..], FxArea::initial().0[..]);
    }
}
