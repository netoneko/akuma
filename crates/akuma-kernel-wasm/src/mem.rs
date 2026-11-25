//! Physical memory: a region of this module's linear memory that the guest's page tables and frames live in.
//!
//! "Physical address" is the linear address (`phys_base = 0`, the same model the Linux kernel on unkernel uses:
//! kernel and emulator share one memory). Frames come from a bump allocator and are never reused in the PoC;
//! fresh linear memory is zero, so no frame needs clearing. Every access is bounds-checked against the region,
//! and that check is what lets the accessors be safe functions.

use akuma_primitives::addr::PhysAddr;
use core::cell::UnsafeCell;

pub const PAGE: u64 = 4096;
const WASM_PAGE: u64 = 65536;

/// A `static` cell for a single-threaded module (this build has no atomics and no second thread).
pub struct Global<T>(UnsafeCell<T>);

// SAFETY: the module is single-threaded: no atomics feature, no shared memory, and the host never re-enters it
// while an export runs.
unsafe impl<T> Sync for Global<T> {}

impl<T> Global<T> {
    pub const fn new(v: T) -> Self {
        Self(UnsafeCell::new(v))
    }

    /// The contents. Callers hold the result only for the length of one operation.
    #[allow(clippy::mut_from_ref)]
    pub fn get(&self) -> &mut T {
        // SAFETY: single-threaded (above), and no caller keeps two results live at once.
        unsafe { &mut *self.0.get() }
    }

    /// The address of the contents, for handing to the host.
    pub fn addr(&self) -> usize {
        self.0.get() as usize
    }
}

struct Ram {
    base: u64,
    len: u64,
    next: u64,
}

static RAM: Global<Ram> = Global::new(Ram { base: 0, len: 0, next: 0 });

/// Claims `bytes` of fresh linear memory as guest RAM. False if the host refuses to grow.
pub fn init(bytes: u64) -> bool {
    let pages = bytes.div_ceil(WASM_PAGE) as usize;
    let old = core::arch::wasm64::memory_grow::<0>(pages);
    if old == usize::MAX {
        return false;
    }
    let r = RAM.get();
    r.base = old as u64 * WASM_PAGE;
    r.len = pages as u64 * WASM_PAGE;
    r.next = 0;
    true
}

/// Frames handed out so far.
pub fn frames_used() -> u64 {
    RAM.get().next / PAGE
}

/// A fresh, zeroed 4 KiB frame.
pub fn alloc_frame() -> Option<PhysAddr> {
    let r = RAM.get();
    if r.next + PAGE > r.len {
        return None;
    }
    let pa = PhysAddr::new(r.base + r.next);
    r.next += PAGE;
    Some(pa)
}

/// The host pointer for `len` bytes of RAM at `pa`, if all of them are inside the region and `pa` is aligned for `T`.
fn host_ptr<T>(pa: PhysAddr, len: u64) -> Option<*mut T> {
    let r = RAM.get();
    let start = pa.get();
    let end = start.checked_add(len)?;
    (start >= r.base && end <= r.base + r.len && start.is_multiple_of(core::mem::align_of::<T>() as u64)).then_some(start as usize as *mut T)
}

/// One PTE-sized word at `pa` (8-aligned, inside RAM). Volatile: the emulator reads and writes this memory too.
#[must_use]
pub fn read64(pa: PhysAddr) -> Option<u64> {
    let p = host_ptr::<u64>(pa, 8)?;
    // SAFETY: inside the RAM region and 8-aligned (both checked by `host_ptr`).
    Some(unsafe { core::ptr::read_volatile(p) })
}

#[must_use]
pub fn write64(pa: PhysAddr, v: u64) -> bool {
    let Some(p) = host_ptr::<u64>(pa, 8) else { return false };
    // SAFETY: inside the RAM region and 8-aligned (both checked by `host_ptr`).
    unsafe { core::ptr::write_volatile(p, v) };
    true
}

/// Copies RAM bytes at `pa` out to `dst`.
#[must_use]
pub fn read_bytes(pa: PhysAddr, dst: &mut [u8]) -> bool {
    let Some(p) = host_ptr::<u8>(pa, dst.len() as u64) else { return false };
    // SAFETY: the source range is inside RAM (checked); `dst` is a distinct kernel buffer.
    unsafe { core::ptr::copy_nonoverlapping(p, dst.as_mut_ptr(), dst.len()) };
    true
}

/// Copies `src` into RAM at `pa`.
#[must_use]
pub fn write_bytes(pa: PhysAddr, src: &[u8]) -> bool {
    let Some(p) = host_ptr::<u8>(pa, src.len() as u64) else { return false };
    // SAFETY: the destination range is inside RAM (checked); `src` is a distinct kernel buffer.
    unsafe { core::ptr::copy_nonoverlapping(src.as_ptr(), p, src.len()) };
    true
}

/// Hands `len` bytes of RAM at `pa` to `f` as a slice (for the console write path, which would otherwise copy).
pub fn with_bytes<R>(pa: PhysAddr, len: usize, f: impl FnOnce(&[u8]) -> R) -> Option<R> {
    let p = host_ptr::<u8>(pa, len as u64)?;
    // SAFETY: inside RAM (checked); nothing writes RAM while `f` runs (single-threaded, and `f` is the host call).
    Some(f(unsafe { core::slice::from_raw_parts(p, len) }))
}
