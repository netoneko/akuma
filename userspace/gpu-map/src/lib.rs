//! The GPU driver's mappings of `/dev/gpu0`, as owned, bounds-checked windows.
//!
//! This crate is where the userspace GPU driver's `unsafe` lives, and the reason it is
//! sound is one fact: a [`Mapping`] is made only by asking the kernel for one (`mmap` of the
//! device file), and the kernel's answer is the proof that `len` bytes at that address are
//! mapped for this process. The value owns the mapping (dropping it unmaps it), so the
//! address cannot outlive it, and every access through it is checked against `len` and the
//! access's alignment, panicking like a slice index otherwise.
//!
//! Two kinds of memory come out of `/dev/gpu0` (`akuma-gpudev`):
//!
//! - [`Kind::Device`]: a BAR (registers, doorbells, the VRAM window). Every access is volatile
//!   and has the width asked for, because the device sees each one.
//! - [`Kind::Ram`]: the `gpumem=` block, ordinary write-back RAM the GPU reaches through its
//!   page table, snooping the CPU's caches. Copies in and out are plain `memcpy`s.
//!
//! What no check here can rule out is the GPU writing the same bytes the CPU is copying: read
//! a result only after the fence that says the GPU finished writing it. A torn read is the
//! worst that does; no Rust reference to this memory is ever made.

#![no_std]

extern crate alloc;

pub mod sys;

use core::marker::PhantomData;

const PROT_READ: u32 = 0x1;
const PROT_WRITE: u32 = 0x2;
const MAP_SHARED: u32 = 0x1;
const MAP_FIXED_NOREPLACE: u32 = 0x10_0000;
const PAGE: usize = 4096;

/// How the mapped memory is reached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    /// A BAR: volatile accesses of the width asked for.
    Device,
    /// RAM: plain copies.
    Ram,
}

/// One mapping of `/dev/gpu0`, unmapped on drop.
///
/// `Send`, not `Sync`: two threads copying into the same RAM through `&self` would race.
/// Share one behind a lock.
#[derive(Debug)]
pub struct Mapping {
    base: usize,
    len: usize,
    kind: Kind,
    /// `Send` (a mapping may move to another thread) but not `Sync`.
    _not_sync: PhantomData<core::cell::Cell<()>>,
}

/// Whether the CPU has `MONITORX`/`MWAITX` (CPUID `8000_0001` ECX bit 29).
#[must_use]
pub fn has_mwaitx() -> bool {
    use core::sync::atomic::{AtomicU8, Ordering};
    static KNOWN: AtomicU8 = AtomicU8::new(0);
    match KNOWN.load(Ordering::Relaxed) {
        0 => {
            let yes = core::arch::x86_64::__cpuid(0x8000_0001).ecx & (1 << 29) != 0;
            KNOWN.store(1 + u8::from(yes), Ordering::Relaxed);
            yes
        }
        v => v == 2,
    }
}

impl Mapping {
    /// Map `len` bytes (rounded up to whole pages) at `offset` of the device file `fd`,
    /// `MAP_SHARED`, readable and, if `writable`, writable.
    ///
    /// # Errors
    /// The kernel's errno (positive), or `EINVAL` for an empty length.
    pub fn new(fd: i32, offset: u64, len: usize, writable: bool, kind: Kind) -> Result<Self, u64> {
        Self::map(None, fd, offset, len, writable, kind)
    }

    /// As [`new`](Self::new), but at CPU address `at` exactly, or not at all: the kernel is
    /// asked for `MAP_FIXED_NOREPLACE`, so an existing mapping there is never replaced, and an
    /// answer at any other address is unmapped and refused (`EEXIST`). This is how the HIP
    /// shim puts the `gpumem=` block at the same address the GPU's page table gives it, so a
    /// device pointer is also the CPU's pointer to the same byte.
    ///
    /// # Errors
    /// As [`new`](Self::new); `EEXIST` if `at` is taken; `EINVAL` if `at` is not page aligned.
    pub fn new_at(at: usize, fd: i32, offset: u64, len: usize, writable: bool, kind: Kind) -> Result<Self, u64> {
        Self::map(Some(at), fd, offset, len, writable, kind)
    }

    fn map(at: Option<usize>, fd: i32, offset: u64, len: usize, writable: bool, kind: Kind) -> Result<Self, u64> {
        const EINVAL: u64 = 22;
        const EEXIST: u64 = 17;
        let len = len.checked_next_multiple_of(PAGE).ok_or(EINVAL)?;
        if len == 0 || at.is_some_and(|a| a == 0 || !a.is_multiple_of(PAGE)) {
            return Err(EINVAL);
        }
        let prot = PROT_READ | if writable { PROT_WRITE } else { 0 };
        let flags = MAP_SHARED | if at.is_some() { MAP_FIXED_NOREPLACE } else { 0 };
        let args = [at.unwrap_or(0) as u64, len as u64, u64::from(prot), u64::from(flags), fd as u64, offset];
        // SAFETY: `mmap` of a device file creates a new mapping; with `MAP_FIXED_NOREPLACE`, or
        // no address, it never replaces an existing one, so no memory Rust knows of changes.
        let p = sys::result(unsafe { sys::syscall6(sys::MMAP, args) })? as usize;
        if p == 0 || !p.is_multiple_of(PAGE) || p.checked_add(len).is_none() {
            return Err(EINVAL);
        }
        let m = Self { base: p, len, kind, _not_sync: PhantomData };
        if at.is_some_and(|a| a != p) {
            // A kernel that took the address as a hint: ours to give back, and refused.
            return Err(EEXIST);
        }
        Ok(m)
    }

    /// The CPU address of byte 0 (for printing, and for the CPU-side address of a buffer).
    #[must_use]
    pub const fn addr(&self) -> usize {
        self.base
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.len
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    #[must_use]
    pub const fn kind(&self) -> Kind {
        self.kind
    }

    /// The address of `[off, off + n)`, which must lie inside the mapping and be aligned to
    /// `align`.
    #[track_caller]
    fn at(&self, off: usize, n: usize, align: usize) -> usize {
        let end = off.checked_add(n);
        assert!(end.is_some_and(|e| e <= self.len), "gpu mapping: [{off:#x}, +{n:#x}) outside {:#x} bytes", self.len);
        assert!(off.is_multiple_of(align), "gpu mapping: offset {off:#x} not {align}-aligned");
        self.base + off
    }

    /// Volatile read of the `u32` at `off`.
    #[track_caller]
    #[must_use]
    pub fn read32(&self, off: usize) -> u32 {
        let p = self.at(off, 4, 4) as *const u32;
        // SAFETY: `at` checked that the 4 aligned bytes are inside the mapping this value owns.
        unsafe { p.read_volatile() }
    }

    /// Volatile write of the `u32` at `off`.
    #[track_caller]
    pub fn write32(&self, off: usize, v: u32) {
        let p = self.at(off, 4, 4) as *mut u32;
        // SAFETY: as `read32`. A read-only mapping faults the process, which is not unsound.
        unsafe { p.write_volatile(v) }
    }

    /// Volatile read of the `u64` at `off`.
    #[track_caller]
    #[must_use]
    pub fn read64(&self, off: usize) -> u64 {
        let p = self.at(off, 8, 8) as *const u64;
        // SAFETY: as `read32`, 8 bytes.
        unsafe { p.read_volatile() }
    }

    /// Park this core until the `u64` at `off` may have changed from `seen`, or `ticks` of the TSC
    /// have passed (AMD `MONITORX`/`MWAITX`, usable from user mode). It can return early for any
    /// reason, so the caller reads the value again. Returns at once without the instructions
    /// ([`has_mwaitx`]). The memory must be write-back RAM: a device's coherent write to the line
    /// ends the wait.
    #[track_caller]
    pub fn park64(&self, off: usize, seen: u64, ticks: u32) {
        let p = self.at(off, 8, 8) as *const u64;
        if self.kind != Kind::Ram || !has_mwaitx() {
            return;
        }
        // SAFETY: `at` checked the address; MONITORX only reads it (as a load), and changes no register or memory.
        unsafe { core::arch::asm!("monitorx", in("rax") p, in("ecx") 0, in("edx") 0, options(nostack, preserves_flags)) };
        // A write between the caller's read and the arming would be missed without this second look.
        if self.read64(off) != seen {
            return;
        }
        // SAFETY: waits, bounded by the timer (ECX bit 1, EBX the TSC ticks). EAX 0 asks for C1. RBX is LLVM's, so
        // it is swapped in and back.
        unsafe {
            core::arch::asm!("xchg rbx, {t}", "mwaitx", "xchg rbx, {t}", t = inout(reg) u64::from(ticks) => _,
                in("eax") 0, in("ecx") 2, options(nostack, preserves_flags));
        }
    }

    /// Volatile write of the `u64` at `off` (a 64-bit doorbell is one store).
    #[track_caller]
    pub fn write64(&self, off: usize, v: u64) {
        let p = self.at(off, 8, 8) as *mut u64;
        // SAFETY: as `write32`, 8 bytes.
        unsafe { p.write_volatile(v) }
    }

    /// Volatile writes of the little-endian dwords in `words` at `off`: one store per dword,
    /// for command rings (BAR0 passes the device's host data path, and a dword store reaches
    /// it as one access where four byte stores would be four).
    #[track_caller]
    pub fn write32s(&self, off: usize, words: &[u32]) {
        let p = self.at(off, words.len() * 4, 4) as *mut u32;
        for (i, v) in words.iter().enumerate() {
            // SAFETY: `at` checked the whole range, which is dword aligned.
            unsafe { p.add(i).write_volatile(v.to_le()) }
        }
    }

    /// Copy `src` to `off`.
    #[track_caller]
    pub fn write(&self, off: usize, src: &[u8]) {
        let p = self.at(off, src.len(), 1) as *mut u8;
        match self.kind {
            // SAFETY: `at` checked the range; `src` is a separate Rust allocation, so the two
            // cannot overlap.
            Kind::Ram => unsafe { core::ptr::copy_nonoverlapping(src.as_ptr(), p, src.len()) },
            Kind::Device => {
                for (i, b) in src.iter().enumerate() {
                    // SAFETY: `at` checked the whole range.
                    unsafe { p.add(i).write_volatile(*b) }
                }
            }
        }
    }

    /// Copy `dst.len()` bytes from `off` into `dst`.
    #[track_caller]
    pub fn read(&self, off: usize, dst: &mut [u8]) {
        let p = self.at(off, dst.len(), 1) as *const u8;
        match self.kind {
            // SAFETY: as `write`, in the other direction.
            Kind::Ram => unsafe { core::ptr::copy_nonoverlapping(p, dst.as_mut_ptr(), dst.len()) },
            Kind::Device => {
                for (i, b) in dst.iter_mut().enumerate() {
                    // SAFETY: `at` checked the whole range.
                    *b = unsafe { p.add(i).read_volatile() };
                }
            }
        }
    }

    /// Set `n` bytes at `off` to `byte`.
    #[track_caller]
    pub fn fill(&self, off: usize, n: usize, byte: u8) {
        let p = self.at(off, n, 1) as *mut u8;
        match self.kind {
            // SAFETY: `at` checked the range.
            Kind::Ram => unsafe { core::ptr::write_bytes(p, byte, n) },
            Kind::Device => {
                for i in 0..n {
                    // SAFETY: `at` checked the whole range.
                    unsafe { p.add(i).write_volatile(byte) }
                }
            }
        }
    }
}

impl Drop for Mapping {
    fn drop(&mut self) {
        // SAFETY: unmapping the range this value mapped and owns; nothing borrows it past here.
        let _ = unsafe { sys::syscall6(sys::MUNMAP, [self.base as u64, self.len as u64, 0, 0, 0, 0]) };
    }
}

impl Mapping {
    /// Write back and drop the CPU's cached copies of `[off, off + n)` (`clflush` per line, then
    /// `mfence`), so the next read comes from memory: for RAM the GPU wrote without snooping.
    #[track_caller]
    pub fn flush_cpu_cache(&self, off: usize, n: usize) {
        let start = self.at(off, n, 1);
        let mut line = start & !63;
        while line < start + n {
            // SAFETY: `clflush` of an address inside this mapping (checked by `at`; the line
            // start may precede `off` but not the page-aligned mapping start).
            unsafe { core::arch::x86_64::_mm_clflush(line as *const u8) };
            line += 64;
        }
        // SAFETY: `mfence` has no preconditions.
        unsafe { core::arch::x86_64::_mm_mfence() };
    }
}

/// Drain the CPU's write-combining buffers and order earlier stores before later ones: call it
/// between filling memory the GPU will read and ringing the doorbell that tells it to.
pub fn store_fence() {
    // SAFETY: `sfence` has no preconditions (SSE is baseline on x86_64).
    unsafe { core::arch::x86_64::_mm_sfence() }
}
