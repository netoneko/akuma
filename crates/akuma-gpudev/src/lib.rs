//! `/dev/gpu0`: the kernel's whole share of a **userspace GPU driver**.
//!
//! The driver (the yoga7's Radeon 840M compute bring-up, `proposals/AMDGPU_COMPUTE.md` option K2)
//! runs as a root process. The kernel gives it three things and decides nothing else:
//!
//! * `ioctl(GPU_IOC_INFO)`: the device's ids, its BARs and the ranges it may never map ([`Info`]);
//! * `mmap` of a BAR: the offset names the BAR in its top bits ([`BAR_SHIFT`]) and the byte inside
//!   it below them, so one descriptor reaches the VRAM window, the doorbells and the registers;
//! * one owner at a time ([`open_decision`]);
//! * with `gpumem=<MiB>` on the command line, a block of **system RAM** for the GPU to work in
//!   ([`Device::sysmem`], [`sysmem_request`]): one physically contiguous range taken at boot,
//!   offered as selector [`SYSMEM`] and mapped write-back. The driver points the GPU's page
//!   table at it; the model's weights live there, as the VRAM carveout is too small for them.
//!   **A process that maps it must not `fork`**: the amd64 fork classifies every write-back
//!   leaf as RAM it owns and makes it copy-on-write, so the child's exit would hand a page of
//!   the block to the page allocator (the hypervisor's `mmap_frames` pages share the hazard).
//!
//! This crate is those decisions. The PCI device, the page tables and the fd table stay in the
//! kernel (`crates/akuma-kernel-amd64/src/gpudev.rs`).
//!
//! There is no IOMMU behind this: the owner can point the GPU at any physical memory. That is
//! why the node is the host root's only, and why it is a bring-up tool rather than an interface
//! for programs. The ranges in [`Device::reserved`] are what the kernel itself is using inside a
//! BAR (the console's framebuffer, the SMU's metrics pages), refused to `mmap` so a stray store
//! from the driver cannot reach them through the CPU; the GPU can still write them.

#![no_std]
#![forbid(unsafe_code)]

/// Page size of every mapping this device hands out.
pub const PAGE_SIZE: u64 = 4096;

/// The `mmap` offset's BAR selector.
///
/// `offset >> BAR_SHIFT` is the BAR index (0-5), `offset & BAR_OFFSET_MASK` the byte inside it. 2^40 bytes is larger than any BAR the
/// device has (the VRAM window is 512 MiB) and leaves the offset well inside `off_t`.
pub const BAR_SHIFT: u32 = 40;
/// The `mmap` selector (`offset >> BAR_SHIFT`) of [`Device::sysmem`]: one past the BARs.
pub const SYSMEM: usize = BARS;
/// The most `gpumem=` may ask for, MiB.
pub const SYSMEM_MAX_MIB: u64 = 16 << 10;
/// [`Device::sysmem`]'s start is aligned to this, so the GPU can map it with large fragments.
pub const SYSMEM_ALIGN: u64 = 2 << 20;

/// The bytes `gpumem=<MiB>` asks for on `cmdline`: `None` without one, for 0, or for more than
/// [`SYSMEM_MAX_MIB`].
#[must_use]
pub fn sysmem_request(cmdline: &str) -> Option<u64> {
    let mib = cmdline.split_ascii_whitespace().find_map(|t| t.strip_prefix("gpumem="))?.parse::<u64>().ok()?;
    (mib != 0 && mib <= SYSMEM_MAX_MIB).then_some(mib << 20)
}

/// The in-BAR half of an `mmap` offset.
pub const BAR_OFFSET_MASK: u64 = (1 << BAR_SHIFT) - 1;
/// BARs a PCI function has.
pub const BARS: usize = 6;
/// Reserved ranges [`Device`] carries.
pub const RESERVED: usize = 2;

/// The `mmap` offset of byte `at` in BAR `bar`.
#[must_use]
pub const fn bar_offset(bar: usize, at: u64) -> u64 {
    ((bar as u64) << BAR_SHIFT) | (at & BAR_OFFSET_MASK)
}

/// One memory BAR as the kernel found it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Bar {
    /// CPU physical address.
    pub phys: u64,
    /// Length in bytes (the probed size).
    pub size: u64,
}

/// What the kernel knows about the GPU.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Device {
    pub vendor: u16,
    pub device: u16,
    pub revision: u8,
    /// Memory BARs; `None` for an I/O BAR, an absent one or the upper half of a 64-bit BAR.
    pub bars: [Option<Bar>; BARS],
    /// The BAR mapped write-combining (the VRAM window). Every other BAR is uncached: the
    /// doorbells and the registers must reach the device in program order.
    pub wc_bar: usize,
    /// Physical ranges `[start, end)` the kernel is using; never mapped. `(0, 0)` is unused.
    pub reserved: [(u64, u64); RESERVED],
    /// Where the VRAM window's first byte sits in the GPU's own address space (`0` unknown).
    pub vram_mc_base: u64,
    /// System RAM set aside for the GPU (`gpumem=`): physical, [`SYSMEM_ALIGN`]-aligned,
    /// contiguous, never returned to the page allocator.
    pub sysmem: Option<Bar>,
}

/// How a mapping is cached.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Caching {
    /// Ordinary RAM ([`SYSMEM`]): the GPU's accesses to it snoop the CPU's caches.
    WriteBack,
    WriteCombine,
    Uncached,
}

/// What an accepted `mmap` maps: `pages` pages from `phys`, cached as `caching`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Plan {
    pub phys: u64,
    pub pages: u64,
    pub caching: Caching,
}

/// Why an `mmap` was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MapRefusal {
    /// `MAP_PRIVATE`, an unaligned offset, an empty range, or one past the BAR's end: `EINVAL`.
    Invalid,
    /// `PROT_EXEC`: device memory is never code. `EACCES`.
    Exec,
    /// The offset names a BAR the device does not have (or an I/O BAR): `ENODEV`.
    NoBar,
    /// The range covers memory the kernel is using: `EPERM`.
    Reserved,
}

/// Check an `mmap` of `len` bytes at `offset` (see [`BAR_SHIFT`]).
///
/// `MAP_SHARED` only, page-aligned in-BAR offset, `len` rounded up to whole pages and inside the
/// BAR, never executable, never over a [`Device::reserved`] range.
pub fn mmap_plan(dev: &Device, len: u64, offset: u64, shared: bool, exec: bool) -> Result<Plan, MapRefusal> {
    if exec {
        return Err(MapRefusal::Exec);
    }
    let at = offset & BAR_OFFSET_MASK;
    if !shared || len == 0 || !at.is_multiple_of(PAGE_SIZE) {
        return Err(MapRefusal::Invalid);
    }
    let index = usize::try_from(offset >> BAR_SHIFT).map_err(|_| MapRefusal::NoBar)?;
    let bar = if index == SYSMEM { dev.sysmem } else { dev.bars.get(index).copied().flatten() }.ok_or(MapRefusal::NoBar)?;
    // Saturating: `len` and `offset` are ring-3 registers.
    let pages = len.div_ceil(PAGE_SIZE);
    let bytes = pages.saturating_mul(PAGE_SIZE);
    if at.saturating_add(bytes) > bar.size {
        return Err(MapRefusal::Invalid);
    }
    let start = bar.phys.saturating_add(at);
    let end = start.saturating_add(bytes);
    if dev.reserved.iter().any(|&(s, e)| s < e && start < e && s < end) {
        return Err(MapRefusal::Reserved);
    }
    let caching = if index == SYSMEM {
        Caching::WriteBack
    } else if index == dev.wc_bar {
        Caching::WriteCombine
    } else {
        Caching::Uncached
    };
    Ok(Plan { phys: start, pages, caching })
}

/// What `open("/dev/gpu0")` does, given the current owner (`0` = nobody) and the opener's
/// thread-group id.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Open {
    /// Free: the opener now owns the device.
    Acquire,
    /// The opener already owns it (a second `open` from the same process).
    AlreadyOwner,
    /// Another live process owns it: `EBUSY`.
    Busy,
}

/// One owner at a time. `tgid` is never 0.
#[must_use]
pub const fn open_decision(owner: u32, tgid: u32) -> Open {
    if owner == 0 {
        Open::Acquire
    } else if owner == tgid {
        Open::AlreadyOwner
    } else {
        Open::Busy
    }
}

/// One BAR on the wire: `size == 0` means absent.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WireBar {
    pub phys: u64,
    pub size: u64,
}
akuma_pod::pod!(WireBar { phys: u64, size: u64 });

/// `GPU_IOC_INFO`'s answer. 160 bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Info {
    pub vendor: u16,
    pub device: u16,
    pub revision: u8,
    /// [`Device::wc_bar`].
    pub wc_bar: u8,
    pub pad: [u8; 2],
    pub bars: [WireBar; BARS],
    /// [`Device::reserved`] as `[start, end)` pairs.
    pub reserved: [[u64; 2]; RESERVED],
    pub vram_mc_base: u64,
    /// [`Device::sysmem`]; `size == 0` without one.
    pub sysmem: WireBar,
}
akuma_pod::pod!(Info {
    vendor: u16,
    device: u16,
    revision: u8,
    wc_bar: u8,
    pad: [u8; 2],
    bars: [WireBar; BARS],
    reserved: [[u64; 2]; RESERVED],
    vram_mc_base: u64,
    sysmem: WireBar
});

const _: () = {
    assert!(core::mem::size_of::<Info>() == 8 + 16 * BARS + 16 * RESERVED + 8 + 16);
    assert!(core::mem::offset_of!(Info, sysmem) == 8 + 16 * BARS + 16 * RESERVED + 8);
    assert!(core::mem::offset_of!(Info, bars) == 8);
    assert!(core::mem::offset_of!(Info, vram_mc_base) == 8 + 16 * BARS + 16 * RESERVED);
};

/// `_IOR('g', 0, Info)`: the device's facts.
pub const GPU_IOC_INFO: u32 = (2 << 30) | ((core::mem::size_of::<Info>() as u32) << 16) | ((b'g' as u32) << 8);

impl Device {
    /// [`GPU_IOC_INFO`]'s answer.
    #[must_use]
    pub fn info(&self) -> Info {
        let mut bars = [WireBar::default(); BARS];
        for (w, b) in bars.iter_mut().zip(self.bars.iter()) {
            if let Some(b) = b {
                *w = WireBar { phys: b.phys, size: b.size };
            }
        }
        let mut reserved = [[0u64; 2]; RESERVED];
        for (w, &(s, e)) in reserved.iter_mut().zip(self.reserved.iter()) {
            *w = (s, e).into();
        }
        Info {
            vendor: self.vendor,
            device: self.device,
            revision: self.revision,
            wc_bar: u8::try_from(self.wc_bar).unwrap_or(u8::MAX),
            pad: [0; 2],
            bars,
            reserved,
            vram_mc_base: self.vram_mc_base,
            sysmem: self.sysmem.map_or_else(WireBar::default, |b| WireBar { phys: b.phys, size: b.size }),
        }
    }
}

#[cfg(test)]
mod tests;
