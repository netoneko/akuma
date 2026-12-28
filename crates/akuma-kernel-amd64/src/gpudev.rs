//! `/dev/gpu0`: the GPU's BARs for a userspace driver (`proposals/AMDGPU_COMPUTE.md`, option K2).
//!
//! The GPU driver (`crates/akuma-drivers-amd64/src/amdgpu.rs`) offers the device here once it has
//! probed it ([`register`]); the host root opens the node, reads [`akuma_gpudev::Info`] with
//! `GPU_IOC_INFO` and maps the BARs it needs, plus the `gpumem=` block of system RAM
//! ([`register`] takes it). Nothing else: no command submission, no memory management, no
//! interrupts. The decisions (offset decoding, caching, the reserved ranges, one
//! owner) are `akuma-gpudev`'s, host-tested; this module is the state and the user copy.

use core::sync::atomic::{AtomicU32, Ordering};

use akuma_gpudev::{Device, Open, GPU_IOC_INFO};
use akuma_primitives::addr::{PhysAddr, VirtAddr};

use crate::fd::errno;

static DEVICE: akuma_primitives::OnceCopy<Device> = akuma_primitives::OnceCopy::new();

/// The owning thread group's id, or 0.
static OWNER: AtomicU32 = AtomicU32::new(0);

/// Offer the GPU. Boot-time, once (`OnceCopy`'s contract).
///
/// With `gpumem=<MiB>` on the command line this also takes that much contiguous RAM from the page
/// allocator, while memory is unfragmented, and keeps it for the device's life: it is offered
/// as `akuma_gpudev::SYSMEM` and never freed. The block is an `akuma_pmm::claims` claim, so the
/// allocator refuses (and logs) any attempt to free or share-count a page of it, and `fork`
/// gives a child the same frames rather than copy-on-write ones.
pub fn register(mut d: Device) {
    use crate::serial;
    if let Some(bytes) = akuma_gpudev::sysmem_request(akuma_params::line()) {
        let align = akuma_gpudev::SYSMEM_ALIGN;
        let pages = usize::try_from((bytes + align) / akuma_gpudev::PAGE_SIZE).unwrap_or(usize::MAX);
        if let Some(pa) = akuma_pmm::claims::claim_contiguous_zeroed(pages, akuma_pmm::claims::Owner::Gpumem) {
            let phys = pa.get().next_multiple_of(align);
            d.sysmem = Some(akuma_gpudev::Bar { phys, size: bytes });
            serial::puts("  [gpu0] gpumem: 0x");
            serial::put_hex(bytes);
            serial::puts(" bytes of RAM at pa 0x");
            serial::put_hex(phys);
            serial::puts("\n");
        } else {
            serial::puts("  [gpu0] gpumem: no contiguous block that large; none reserved\n");
        }
    }
    DEVICE.set(d);
}

/// The GPU, if a driver offered one.
#[must_use]
pub fn device() -> Option<Device> {
    DEVICE.get()
}

/// Take the device for `tgid`: `ENODEV` without one, `EBUSY` while another live process owns it.
/// An owner that died without closing (its exit never reached [`release`]) is replaced.
pub fn open(tgid: u32) -> Result<(), u64> {
    if device().is_none() {
        return Err(errno::ENODEV);
    }
    loop {
        let cur = OWNER.load(Ordering::Acquire);
        if cur != 0 && cur != tgid && akuma_exec::process::lookup_process_shared(cur).is_none() {
            let _ = OWNER.compare_exchange(cur, 0, Ordering::AcqRel, Ordering::Acquire);
            continue;
        }
        match akuma_gpudev::open_decision(cur, tgid) {
            Open::AlreadyOwner => return Ok(()),
            Open::Busy => return Err(errno::EBUSY),
            Open::Acquire => {
                if OWNER.compare_exchange(0, tgid, Ordering::AcqRel, Ordering::Acquire).is_ok() {
                    return Ok(());
                }
            }
        }
    }
}

/// Give the device up if `tgid` owns it. Mappings already made stay; they are the process's.
pub fn release(tgid: u32) {
    if tgid != 0 {
        let _ = OWNER.compare_exchange(tgid, 0, Ordering::AcqRel, Ordering::Acquire);
    }
}

/// `ioctl` on a `/dev/gpu0` descriptor.
pub fn ioctl(req: u32, arg: u64) -> u64 {
    let Some(d) = device() else { return errno::ENODEV };
    match req {
        GPU_IOC_INFO => {
            if crate::uaccess::write_val(arg, d.info()) {
                0
            } else {
                errno::EFAULT
            }
        }
        _ => errno::ENOTTY,
    }
}

/// `mmap` of a `/dev/gpu0` descriptor: a page-aligned piece of one BAR (`akuma_gpudev::mmap_plan`).
pub fn mmap(addr: VirtAddr, len: u64, prot: u32, flags: u32, offset: u64) -> u64 {
    use akuma_gpudev::{Caching, MapRefusal};
    use akuma_syscalls_linux::flags::map::MAP_SHARED;
    use akuma_syscalls_linux::flags::prot::PROT_EXEC;
    let Some(d) = device() else { return errno::ENODEV };
    let plan = match akuma_gpudev::mmap_plan(&d, len, offset, flags & MAP_SHARED != 0, prot & PROT_EXEC != 0) {
        Ok(p) => p,
        Err(MapRefusal::Exec) => return errno::EACCES,
        Err(MapRefusal::Invalid) => return errno::EINVAL,
        Err(MapRefusal::NoBar) => return errno::ENODEV,
        Err(MapRefusal::Reserved) => return errno::EPERM,
    };
    let attr = match plan.caching {
        Caching::WriteBack => akuma_mmu::MemAttr::WriteBack,
        Caching::WriteCombine => akuma_mmu::MemAttr::WriteCombine,
        Caching::Uncached => akuma_mmu::MemAttr::Device,
    };
    crate::mm::mmap_device_range(addr, flags, prot, PhysAddr::new(plan.phys), plan.pages, attr)
}
