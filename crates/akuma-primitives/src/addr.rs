//! Kernel address translation and the fixed device-mapping window.
//!
//! # Why these are here
//!
//! `akuma-virtio` needed exactly three things from `akuma-exec`'s `mmu` — the two
//! translators and [`DEV_VIRTIO_VA`] — and that dependency is what kept
//! `akuma-net` compiling the 23.8k-line execution crate even after
//! `PreemptGuard` moved out (`akuma-net → akuma-virtio → akuma-exec`). Counting
//! `use` statements said the edge was gone; `cargo tree` said otherwise.
//!
//! # These must stay `#[inline(always)]` functions, not hooks
//!
//! Both translators are the identity, and that is load-bearing history rather
//! than an accident. `akuma-net` used to reach the kernel's translators through
//! `NetRuntime` function pointers precisely so it could avoid depending on
//! `akuma-exec` — and Phase 3 of
//! `docs/archive/TRIM_FAT_EMBARASSING_DUPLICATIONS.md` **deleted** that
//! indirection because it "cost a spinlocked struct read on the per-packet DMA
//! path to reach two identity functions".
//!
//! So this module must not reintroduce a hook. It relocates the identity-map
//! assumption into the leaf crate rather than introducing it — the assumption was
//! already baked into `#[inline(always)] fn virt_to_phys(v) -> usize { v }`.
//!
//! **If the kernel ever gains a non-identity kernel map, this is one of the
//! places that has to change**, and it cannot become a runtime hook without
//! re-paying the cost Phase 3 measured away. The honest options at that point are
//! a compile-time offset constant or a per-region translation the caller passes
//! in — not a registered function pointer.
//!
//! # That happened, 2026-09-04
//!
//! The amd64 kernel runs in the upper half: RAM is reached through a physmap at
//! `0xFFFF_8000_0000_0000 + pa`, not the identity. So this module took the first
//! of the two options its own paragraph above prescribed — **a compile-time
//! offset constant**, `cfg`'d per architecture, still `#[inline(always)]`, still
//! not a hook. On AArch64 the offset is zero and every function below compiles to
//! exactly what it did before.
//!
//! Two things fell out of doing it, and both are the point rather than incidental:
//!
//! * **The gate is the conjunction**, `all(target_os = "none", target_arch = ...)`.
//!   `target_arch = "x86_64"` alone would fire under `cargo test` on an x86_64
//!   host and silently offset every translation in a host test. That is exactly
//!   the bug `docs/archive/REDUCING_PLATFORM_DEPENDENCY.md` §0 was written about;
//!   it is one gate away in either direction.
//! * **MMIO is a different question from RAM.** [`phys_to_virt`] answers "where is
//!   this *page of memory*"; [`mmio_phys_to_virt`] answers "where is this *device
//!   register*". On AArch64 both are the identity and the distinction is
//!   invisible, which is why there was only one function. On amd64 they are
//!   different windows with different cacheability — RAM is writeback in the
//!   physmap, MMIO is uncached in a device window — and conflating them hands a
//!   driver a cached alias of a register file.

use core::sync::atomic::{AtomicUsize, Ordering};

use crate::mmio::MmioWindow;

/// Offset between a kernel RAM pointer and the physical address behind it.
///
/// Zero on AArch64: the kernel map is the identity there, and every function
/// below folds to a no-op exactly as it did before this constant existed.
pub use crate::addr_types::{PAGE_SHIFT, PAGE_SIZE, Pfn, PhysAddr, VirtAddr};

#[cfg(not(all(target_os = "none", target_arch = "x86_64")))]
pub const PHYSMAP_OFFSET: usize = 0;

/// Base of the amd64 kernel's physmap window (PML4 slot 256).
///
/// Duplicated in `crates/akuma-kernel-amd64/src/phys.rs` as `PHYSMAP_BASE` — which re-exports this
/// rather than restating it, so there is one value. It cannot live only there:
/// `akuma-primitives` is a leaf crate and cannot depend on a binary.
#[cfg(all(target_os = "none", target_arch = "x86_64"))]
pub const PHYSMAP_OFFSET: usize = 0xFFFF_8000_0000_0000;

/// How much physical memory the amd64 physmap covers: the first 64 GiB.
///
/// The one value; `crates/akuma-kernel-amd64/src/phys.rs` takes its `PHYSMAP_LIMIT` from here, and
/// `boot.s` builds that many page directories from it. Unconditional (not
/// `cfg`-gated like [`PHYSMAP_OFFSET`]) so [`physmap_contains`] can be tested on
/// the host; it means nothing on AArch64, where the kernel map is the identity.
pub const PHYSMAP_LIMIT: usize = 64 << 30;

/// Does the physmap reach `paddr`?
///
/// Always true on AArch64. On amd64 it is `paddr < PHYSMAP_LIMIT`, and it is the
/// check that stops a table walker following a garbage frame field into
/// `PHYSMAP_OFFSET + paddr` — an unmapped address, so a ring-0 `#PF` with no
/// hint of which table was bad. Walking a page table something else is freeing
/// reads exactly such frames (`docs/archive/PROC_MAPS_WALK_FREED_TABLES.md`).
#[inline(always)]
#[must_use]
pub const fn physmap_contains(paddr: usize) -> bool {
    !cfg!(all(target_os = "none", target_arch = "x86_64")) || below_physmap_limit(paddr)
}

/// The amd64 arm of [`physmap_contains`], separate so the host can test it.
#[inline(always)]
const fn below_physmap_limit(paddr: usize) -> bool {
    paddr < PHYSMAP_LIMIT
}

/// Base of the amd64 kernel's device (MMIO) window, PML4 slot 257.
///
/// A second window rather than a range inside the physmap, because device
/// registers must be mapped uncached and RAM must not be. See `crates/akuma-kernel-amd64/src/phys.rs`.
#[cfg(all(target_os = "none", target_arch = "x86_64"))]
pub const DEVMAP_OFFSET: usize = 0xFFFF_8080_0000_0000;

/// Base the amd64 kernel image is linked at (PML4 slot 511).
///
/// The `-2 GiB` range `-C code-model=kernel` assumes:
/// `.text`/`.rodata`/`.data`/`.bss` all live here, linked high and loaded low
/// via `AT(ADDR(sec) - KERNEL_VMA)` in `crates/akuma-kernel-amd64/linker.ld` — so the physical
/// address of a kernel object is its virtual address minus this. It is a
/// **second alias of RAM**, distinct from the physmap: a `static` DMA buffer
/// (`akuma-net-nic`'s frame arenas) has an address in this window, not the
/// physmap, and [`virt_to_phys`] has to know both. Mirrors
/// `crates/akuma-kernel-amd64/src/phys.rs::KERNEL_VMA`.
#[cfg(all(target_os = "none", target_arch = "x86_64"))]
pub const KERNEL_IMAGE_OFFSET: usize = 0xFFFF_FFFF_8000_0000;

/// MMIO offset on every other target: the identity, as for RAM.
#[cfg(not(all(target_os = "none", target_arch = "x86_64")))]
pub const DEVMAP_OFFSET: usize = 0;

/// Kernel virtual address → physical address.
///
/// A subtraction rather than a no-op since 2026-09-04; see the module header. On
/// AArch64 [`PHYSMAP_OFFSET`] is zero and this is the identity it always was.
///
/// On amd64 there are **two** aliases of RAM and a DMA buffer can be in either:
/// the physmap ([`PHYSMAP_OFFSET`], where the heap and page frames live) and the
/// kernel image window ([`KERNEL_IMAGE_OFFSET`], where `.data`/`.bss` statics
/// live — `akuma-net-nic`'s frame arenas among them). The image window is the
/// higher base, so it is checked first. Getting this wrong is not loud: a
/// `.bss` buffer translated through the physmap offset yields a plausible,
/// non-zero, ~550 GiB physical address that the device rejects as a bogus
/// descriptor rather than a fault the kernel sees.
///
/// # Panics
/// If `vaddr` is below the physmap base — i.e. not in any kernel RAM window.
/// This is a DMA path and the header warns against cost, so it is worth saying
/// what the cost is: one or two compares and a not-taken branch, against a
/// device round trip.
#[inline(always)]
#[must_use]
pub fn virt_to_phys(vaddr: usize) -> usize {
    #[cfg(all(target_os = "none", target_arch = "x86_64"))]
    {
        if vaddr >= KERNEL_IMAGE_OFFSET {
            return vaddr - KERNEL_IMAGE_OFFSET;
        }
    }
    // `checked_sub().expect()` rather than `assert!(vaddr >= PHYSMAP_OFFSET)`:
    // on AArch64 the offset is 0, and clippy correctly points out that a
    // `>= 0` comparison on a `usize` is always true. Written this way the check
    // says the same thing on both architectures, folds to nothing where the
    // offset is zero, and does not need a `cfg` to silence a lint.
    vaddr
        .checked_sub(PHYSMAP_OFFSET)
        .expect("virt_to_phys on an address outside the kernel RAM window")
}

/// Physical address → kernel-mapped pointer, **for RAM**.
///
/// For device registers use [`mmio_phys_to_virt`]: on amd64 they are different
/// windows with different cacheability, and on AArch64 both are the identity.
#[inline(always)]
#[must_use]
pub fn phys_to_virt(paddr: usize) -> *mut u8 {
    (paddr + PHYSMAP_OFFSET) as *mut u8
}

/// Physical address → kernel-mapped pointer, **for MMIO**.
///
/// Separate from [`phys_to_virt`] because the two are separate questions the
/// moment the kernel stops being identity-mapped: RAM is writeback-cached in the
/// physmap, device registers are uncached in a window of their own. On AArch64
/// both offsets are zero, so this is the identity and costs nothing.
#[inline(always)]
#[must_use]
pub fn mmio_phys_to_virt(paddr: usize) -> *mut u8 {
    (paddr + DEVMAP_OFFSET) as *mut u8
}

// =============================================================================
// Fixed device-mapping window (L0[1])
// =============================================================================
//
// One 4 KB page per device, mapped Device-nGnRnE at boot. These are *virtual*
// addresses in the kernel's device window, deliberately outside the identity
// region so a stray Normal-memory access cannot land on MMIO.
//
// This is the weaker half of the case for living in a leaf crate: the window is
// the L0[1] device mapping, which is genuinely `mmu`'s business, and only
// `DEV_VIRTIO_VA` is actually needed outside `akuma-exec`. They move as one table
// rather than one constant because splitting a fixed layout across two crates is
// how layouts drift. `akuma_exec::mmu` re-exports them, so no call site moved.
//
// The alternative — passing the virtio base in as a parameter — was rejected:
// Phase 3 removed the `mmio_addrs` parameter from `akuma_net::init` /
// `smoltcp_net::init` / `rump_tap::init` precisely because every caller passed
// the same table.

// Each device gets a *span*, not a single page. The one-page-per-device version
// of this table is what made every `GICD_IROUTER` write land on the
// redistributor: `GICD_IROUTER` is at distributor offset 0x6000, and
// `DEV_GIC_DIST_VA + 0x6000` was exactly `DEV_GICR_SGI_VA`. See
// `docs/archive/GICD_IROUTER_ALIASING.md`. Spans are asserted non-overlapping
// by `device_window_spans_do_not_overlap` below and by `DEV_WINDOW_NO_OVERLAP`.

/// GICv2/v3 distributor.
///
/// **64 KiB**, not one page: `GICD_IROUTER` starts at offset 0x6000 and the
/// register file runs to 0xE000 for INTID 1020. A 4 KiB mapping here silently
/// aliased the distributor's upper registers onto whatever device followed it.
pub const DEV_GIC_DIST_VA: usize = 0x80_0000_0000;
/// Bytes mapped for the distributor. GICv3 mandates 64 KiB.
pub const DEV_GIC_DIST_SIZE: usize = 0x1_0000;

/// GICv2 CPU interface. Unused under GICv3.
pub const DEV_GIC_CPU_VA: usize = 0x80_0001_0000;
/// PL011 UART — the console.
pub const DEV_UART_VA: usize = 0x80_0001_1000;
// 0x80_0001_2000 is a HOLE. It was `DEV_FW_CFG_VA` (QEMU fw_cfg) until the
// framebuffer path was removed 2026-08-31 — fw_cfg's only consumer was ramfb
// (`docs/archive/FRAMEBUFFER_REMOVED.md`). The window is deliberately not
// re-packed: these are just addresses in a 2 MB span, and shuffling them to
// close a gap would churn every device for nothing. A new device may take it.
/// GICv3 redistributor, CPU0 RD_base frame. `GICR_WAKER` lives here.
///
/// One page is enough: every redistributor register this kernel touches
/// (`GICR_WAKER` at 0x14) is inside the first 4 KiB of the frame.
pub const DEV_GICR_RD_VA: usize = 0x80_0001_3000;
/// GICv3 redistributor, CPU0 SGI_base frame. SGI/PPI enable, priority and group
/// registers live here — all inside the first 4 KiB.
pub const DEV_GICR_SGI_VA: usize = 0x80_0001_4000;

/// Base of the virtio-mmio slot array.
///
/// Slot *n* is at `DEV_VIRTIO_VA + n * virtio_stride()`. The stride is a
/// **runtime** value because it is machine-specific: QEMU virt packs 8 slots
/// 0x200 apart inside a single page, while Firecracker gives each device its own
/// 0x1000 page. [`DEV_VIRTIO_SIZE`] is sized for the larger of the two.
pub const DEV_VIRTIO_VA: usize = 0x80_0002_0000;
/// Bytes reserved for the virtio-mmio slot array — 8 slots at a 0x1000 stride.
pub const DEV_VIRTIO_SIZE: usize = 8 * 0x1000;

/// Runtime virtio-mmio slot geometry.
///
/// The stride is machine-specific — QEMU virt packs eight slots 0x200 apart
/// inside one page, Firecracker gives each device its own 0x1000 page — and the
/// count is what the machine actually instantiated. Both are set once during
/// early boot, before any driver probes, and read-only afterwards, so a plain
/// relaxed atomic is enough: no probe runs on a per-packet path (see the module
/// header on why this file must not grow a *hook*).
static VIRTIO_STRIDE: AtomicUsize = AtomicUsize::new(0x200);
static VIRTIO_SLOTS: AtomicUsize = AtomicUsize::new(8);

/// Where the slot array starts, as a kernel VA.
///
/// Runtime for the same reason the stride is, one architecture later: on AArch64
/// the window is a fixed slot in the kernel's L0[1] device map ([`DEV_VIRTIO_VA`],
/// the default here, so nothing about that kernel changes). On amd64 there is no
/// fixed device map — the machine announces virtio-MMIO on the boot command line
/// (`virtio_mmio.device=4K@0xc0001000:5` under Firecracker,
/// `512@0xfeb00000` under QEMU `microvm`, both measured) and the kernel maps it
/// where it lands. A const cannot express an address the VMM chooses.
///
/// This costs `virtio_slot_va` a second relaxed load, on a path that runs once
/// per probe and never per packet.
static VIRTIO_BASE_VA: AtomicUsize = AtomicUsize::new(DEV_VIRTIO_VA);

/// Bytes of the window at [`VIRTIO_BASE_VA`] known to be mapped as device memory.
///
/// On AArch64 that is the fixed [`DEV_VIRTIO_VA`] span, which every kernel's
/// device map covers (it is in [`DEV_WINDOW_SPANS`], the table the mapper
/// walks). Anywhere else it is 0 until a kernel hands [`set_virtio_window`] an
/// [`MmioWindow`] — the mapper's own claim — so an unconfigured window yields no
/// slot rather than an address nobody mapped.
static VIRTIO_WINDOW_LEN: AtomicUsize =
    AtomicUsize::new(if cfg!(target_arch = "aarch64") { DEV_VIRTIO_SIZE } else { 0 });

/// Bytes between consecutive virtio-mmio slots.
#[inline]
#[must_use]
pub fn virtio_stride() -> usize {
    VIRTIO_STRIDE.load(Ordering::Relaxed)
}

/// Number of virtio-mmio slots the machine exposes.
#[inline]
#[must_use]
pub fn virtio_slots() -> usize {
    VIRTIO_SLOTS.load(Ordering::Relaxed)
}

/// Kernel VA the virtio-mmio slot array starts at.
#[inline]
#[must_use]
pub fn virtio_base_va() -> usize {
    VIRTIO_BASE_VA.load(Ordering::Relaxed)
}

/// Kernel VA of virtio-mmio slot `i`.
#[inline]
#[must_use]
pub fn virtio_slot_va(i: usize) -> usize {
    virtio_base_va() + i * virtio_stride()
}

/// Install the machine's virtio-mmio geometry. Call during early boot, before
/// any driver probes. `slots * stride` must fit in [`DEV_VIRTIO_SIZE`].
///
/// Leaves the window base at [`DEV_VIRTIO_VA`]; a machine that places the array
/// somewhere else calls [`set_virtio_window`] instead.
pub fn set_virtio_geometry(stride: usize, slots: usize) {
    debug_assert!(stride > 0 && slots > 0, "degenerate virtio geometry");
    debug_assert!(slots.saturating_mul(stride) <= DEV_VIRTIO_SIZE, "virtio slot array does not fit its VA reservation");
    VIRTIO_STRIDE.store(stride, Ordering::Relaxed);
    VIRTIO_SLOTS.store(slots.min(DEV_VIRTIO_SIZE / stride.max(1)), Ordering::Relaxed);
}

/// Install the machine's virtio-mmio window: the mapped slot array, how far
/// apart the slots are, and how many there are.
///
/// Call during early boot, before any driver probes. Taking the [`MmioWindow`]
/// the mapping produced (not a bare address) is what lets
/// [`virtio_slot_window`] be safe: the "this is device memory" claim was made
/// once, where the pages were mapped. A geometry that does not fit the window
/// is clamped to the slots that do.
pub fn set_virtio_window(window: MmioWindow, stride: usize, slots: usize) {
    let base_va = window.base();
    let slots = window.len().checked_div(stride).map_or(0, |n| slots.min(n));
    debug_assert!(stride > 0 && slots > 0, "degenerate virtio geometry");
    debug_assert!(base_va != 0, "virtio window at VA 0");
    debug_assert!(
        slots.saturating_mul(stride) <= DEV_VIRTIO_SIZE,
        "virtio slot array does not fit its VA reservation"
    );
    VIRTIO_BASE_VA.store(base_va, Ordering::Relaxed);
    VIRTIO_WINDOW_LEN.store(window.len(), Ordering::Relaxed);
    VIRTIO_STRIDE.store(stride, Ordering::Relaxed);
    VIRTIO_SLOTS.store(slots, Ordering::Relaxed);
}

/// The register window of virtio-mmio slot `i`, or `None` past the last slot or
/// outside the mapped window.
///
/// The one place a slot's address becomes an [`MmioWindow`]: drivers read their
/// registers through this rather than forming `base + offset` themselves.
#[must_use]
pub fn virtio_slot_window(i: usize) -> Option<MmioWindow> {
    if i >= virtio_slots() {
        return None;
    }
    let len = VIRTIO_WINDOW_LEN.load(Ordering::Relaxed);
    if len == 0 {
        return None;
    }
    // SAFETY: `(VIRTIO_BASE_VA, VIRTIO_WINDOW_LEN)` is either the base and length
    // of an `MmioWindow` handed to `set_virtio_window` (whose constructor made
    // this claim where the pages were mapped), or AArch64's fixed
    // `DEV_VIRTIO_VA`/`DEV_VIRTIO_SIZE` span, which every kernel maps as device
    // memory from `DEV_WINDOW_SPANS` before any driver runs. Both are written
    // once during early boot, before the first probe reads them.
    let whole = unsafe { MmioWindow::new(virtio_base_va(), len) };
    whole.sub(i.checked_mul(virtio_stride())?, virtio_stride())
}

/// Declare that this machine has **no** virtio-mmio window at all.
///
/// The defaults above are AArch64's real geometry, where the window is a fixed
/// slot in the kernel's L0[1] device map and is therefore always mapped. On a
/// machine that *announces* its transports, "none announced" is a real answer —
/// and leaving those defaults standing points every probe at an AArch64 address
/// this kernel never mapped. The first driver to go looking takes a #PF before
/// it has printed anything, which is what `DISK=none` and a QEMU `q35` boot both
/// did: the fault landed in `akuma_virtio::probe`, reading slot 0 of a window
/// that does not exist.
///
/// Separate from [`set_virtio_window`] rather than a zero passed to it: that
/// function debug-asserts a non-degenerate geometry, which is the right check
/// for a machine describing a window it has. This is the other statement.
pub fn clear_virtio_window() {
    VIRTIO_SLOTS.store(0, Ordering::Relaxed);
    VIRTIO_WINDOW_LEN.store(0, Ordering::Relaxed);
}

/// Every device span in the L0[1] window, as `(base, size)`.
///
/// The single source of truth for the layout above. `akuma_exec::mmu` walks this
/// to build the page tables, so adding a device here is all it takes to get it
/// mapped — and the overlap assertion below then covers it for free.
pub const DEV_WINDOW_SPANS: &[(usize, usize)] = &[
    (DEV_GIC_DIST_VA, DEV_GIC_DIST_SIZE),
    (DEV_GIC_CPU_VA, 0x1000),
    (DEV_UART_VA, 0x1000),
    (DEV_GICR_RD_VA, 0x1000),
    (DEV_GICR_SGI_VA, 0x1000),
    (DEV_VIRTIO_VA, DEV_VIRTIO_SIZE),
];

/// Base of the whole device window. Every span must live inside
/// `[DEV_WINDOW_VA, DEV_WINDOW_VA + DEV_WINDOW_SIZE)`, which is what one L2
/// entry's worth of L3 (512 pages, 2 MiB) covers.
pub const DEV_WINDOW_VA: usize = 0x80_0000_0000;
/// Size of the device window: one L3 table.
pub const DEV_WINDOW_SIZE: usize = 512 * 0x1000;

/// Compile-time proof that no two device spans overlap and all are page-aligned
/// and in-window.
///
/// This is the assertion whose absence let the `GICD_IROUTER` aliasing survive:
/// the old check compared base addresses only, so a 64 KiB device declared as
/// one page passed it. Evaluating this `const` is what enforces the layout —
/// `DEV_WINDOW_NO_OVERLAP` is referenced from `akuma_exec::mmu` so it cannot be
/// optimized into irrelevance.
pub const DEV_WINDOW_NO_OVERLAP: () = {
    let n = DEV_WINDOW_SPANS.len();
    let mut i = 0;
    while i < n {
        let (a_base, a_size) = DEV_WINDOW_SPANS[i];
        assert!(a_base % 4096 == 0, "device span base is not page-aligned");
        assert!(a_size % 4096 == 0, "device span size is not a page multiple");
        assert!(a_size > 0, "device span is empty");
        assert!(
            a_base >= DEV_WINDOW_VA && a_base - DEV_WINDOW_VA + a_size <= DEV_WINDOW_SIZE,
            "device span escapes the L0[1] device window"
        );
        let mut j = i + 1;
        while j < n {
            let (b_base, b_size) = DEV_WINDOW_SPANS[j];
            assert!(
                a_base + a_size <= b_base || b_base + b_size <= a_base,
                "two device spans overlap"
            );
            j += 1;
        }
        i += 1;
    }
};

#[cfg(test)]
mod tests {
    use super::{below_physmap_limit, phys_to_virt, physmap_contains, virt_to_phys, PHYSMAP_LIMIT};

    #[test]
    fn physmap_limit_is_64_gib_and_the_host_build_has_no_window() {
        assert_eq!(PHYSMAP_LIMIT, 64 << 30);
        // Host tests are never `target_os = "none"`, so `physmap_contains` gives
        // the AArch64 answer: no limit.
        assert!(physmap_contains(0));
        assert!(physmap_contains(0x20_0a6d_5000));
        // The amd64 arm: the last byte inside the window, the first outside, and
        // the frame field that faulted ryzen on 2026-10-21 (129 GiB).
        assert!(below_physmap_limit(0));
        assert!(below_physmap_limit(PHYSMAP_LIMIT - 1));
        assert!(!below_physmap_limit(PHYSMAP_LIMIT));
        assert!(!below_physmap_limit(0x20_0a6d_5000));
    }

    #[test]
    fn translation_is_the_identity() {
        // Pinned deliberately: the whole reason these can be `#[inline(always)]`
        // free functions in a leaf crate rather than a registered hook is that
        // they are the identity. If this test has to change, read the module
        // header first — a hook is not the answer.
        assert_eq!(virt_to_phys(0), 0);
        assert_eq!(virt_to_phys(0x4010_0000), 0x4010_0000);
        assert_eq!(virt_to_phys(usize::MAX), usize::MAX);
        assert_eq!(phys_to_virt(0x4010_0000) as usize, 0x4010_0000);
    }

    #[test]
    fn device_window_spans_do_not_overlap() {
        // Forcing the const to be evaluated is the actual check; this test exists
        // so `cargo test` reports it by name rather than only failing a build.
        //
        // The predecessor of this test compared *base addresses* only, which is
        // why it passed for years while `DEV_GIC_DIST_VA + 0x6000` aliased
        // `DEV_GICR_SGI_VA` — the distributor is 64 KiB but was declared as one
        // page. See docs/archive/GICD_IROUTER_ALIASING.md.
        let () = super::DEV_WINDOW_NO_OVERLAP;

        for (i, &(a_base, a_size)) in super::DEV_WINDOW_SPANS.iter().enumerate() {
            assert_eq!(a_base % 4096, 0, "device VA {a_base:#x} is not page-aligned");
            for &(b_base, b_size) in &super::DEV_WINDOW_SPANS[i + 1..] {
                assert!(
                    a_base + a_size <= b_base || b_base + b_size <= a_base,
                    "spans {a_base:#x}+{a_size:#x} and {b_base:#x}+{b_size:#x} overlap"
                );
            }
        }
    }

    #[test]
    fn gicd_irouter_stays_inside_the_distributor_span() {
        // The specific regression: GICD_IROUTER is at distributor offset 0x6000,
        // 8 bytes per INTID from INTID 0. The highest INTID this kernel can pass
        // to enable_irq is 1019, so the last byte touched is 0x6000 + 1019*8 + 8.
        const IROUTER: usize = 0x6000;
        const MAX_INTID: usize = 1019;
        let last = IROUTER + MAX_INTID * 8 + 8;
        assert!(
            last <= super::DEV_GIC_DIST_SIZE,
            "GICD_IROUTER for INTID {MAX_INTID} ends at {last:#x}, past the \
             {:#x}-byte distributor mapping",
            super::DEV_GIC_DIST_SIZE
        );
    }
}
