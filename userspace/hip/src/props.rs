//! `hipDeviceProp_tR0600` for the Radeon 840M, and `hipDeviceGetAttribute`'s answers.
//!
//! The struct is 1472 bytes of C; the shim fills a byte image of it at the offsets AMD's
//! `hip_runtime_api.h` (MIT) gives, printed by `tools/props.cpp` rather than copied by hand.
//! Fields not set stay zero.

/// Offsets into `hipDeviceProp_tR0600` (from `tools/props.cpp`, HIP 7.1 headers).
pub mod off {
    pub const SIZE: usize = 1472;
    pub const NAME: usize = 0;
    pub const TOTAL_GLOBAL_MEM: usize = 288;
    pub const SHARED_MEM_PER_BLOCK: usize = 296;
    pub const REGS_PER_BLOCK: usize = 304;
    pub const WARP_SIZE: usize = 308;
    pub const MAX_THREADS_PER_BLOCK: usize = 320;
    pub const MAX_THREADS_DIM: usize = 324;
    pub const MAX_GRID_SIZE: usize = 336;
    pub const CLOCK_RATE: usize = 348;
    pub const MAJOR: usize = 360;
    pub const MINOR: usize = 364;
    pub const MULTI_PROCESSOR_COUNT: usize = 388;
    pub const INTEGRATED: usize = 396;
    pub const CAN_MAP_HOST_MEMORY: usize = 400;
    pub const PCI_BUS_ID: usize = 584;
    pub const PCI_DEVICE_ID: usize = 588;
    pub const PCI_DOMAIN_ID: usize = 592;
    pub const UNIFIED_ADDRESSING: usize = 604;
    pub const MEMORY_CLOCK_RATE: usize = 608;
    pub const MEMORY_BUS_WIDTH: usize = 612;
    pub const L2_CACHE_SIZE: usize = 616;
    pub const MAX_THREADS_PER_MULTI_PROCESSOR: usize = 624;
    pub const SHARED_MEM_PER_MULTIPROCESSOR: usize = 640;
    pub const REGS_PER_MULTIPROCESSOR: usize = 648;
    pub const MANAGED_MEMORY: usize = 652;
    pub const SHARED_MEM_PER_BLOCK_OPTIN: usize = 696;
    pub const GCN_ARCH_NAME: usize = 1160;
    pub const MAX_SHARED_MEMORY_PER_MULTI_PROCESSOR: usize = 1416;
}

/// `hipDeviceAttribute_t` values the shim answers (from `tools/props.cpp`).
pub mod attr {
    pub const CLOCK_RATE: i32 = 5;
    pub const CONCURRENT_MANAGED_ACCESS: i32 = 9;
    pub const COOPERATIVE_LAUNCH: i32 = 10;
    pub const INTEGRATED: i32 = 16;
    pub const L2_CACHE_SIZE: i32 = 19;
    pub const COMPUTE_CAPABILITY_MAJOR: i32 = 23;
    pub const MANAGED_MEMORY: i32 = 24;
    pub const MAX_THREADS_PER_BLOCK: i32 = 56;
    pub const MEMORY_BUS_WIDTH: i32 = 59;
    pub const COMPUTE_CAPABILITY_MINOR: i32 = 61;
    pub const MULTIPROCESSOR_COUNT: i32 = 63;
    pub const PAGEABLE_MEMORY_ACCESS: i32 = 65;
    pub const MAX_SHARED_MEMORY_PER_BLOCK: i32 = 74;
    pub const SHARED_MEM_PER_BLOCK_OPTIN: i32 = 75;
    pub const WARP_SIZE: i32 = 87;
    pub const VIRTUAL_MEMORY_MANAGEMENT_SUPPORTED: i32 = 89;
    pub const MAX_SHARED_MEMORY_PER_MULTIPROCESSOR: i32 = 10002;
}

/// Compute units. AMD's published figure for the Radeon 840M, not yet read from the hardware;
/// ggml sizes grids by it, so a wrong value costs speed, not correctness.
pub const CUS: i32 = 4;
/// LDS a workgroup may have (`codeobj::MAX_LDS`).
pub const LDS: i32 = 64 << 10;
/// The GPU's top clock, kHz (the firmware ramps to it; no floor is set).
pub const CLOCK_KHZ: i32 = 2_900_000;
pub const L2_BYTES: i32 = 2 << 20;
pub const BUS_BITS: i32 = 128;

/// What `hipDeviceGetAttribute` answers for `a`; `None` for an attribute it does not know.
#[must_use]
pub const fn attribute(a: i32) -> Option<i32> {
    Some(match a {
        attr::CLOCK_RATE => CLOCK_KHZ,
        attr::L2_CACHE_SIZE => L2_BYTES,
        attr::MEMORY_BUS_WIDTH => BUS_BITS,
        attr::MULTIPROCESSOR_COUNT => CUS,
        attr::WARP_SIZE => 32,
        attr::COMPUTE_CAPABILITY_MAJOR => 11,
        attr::COMPUTE_CAPABILITY_MINOR => 5,
        attr::MAX_THREADS_PER_BLOCK => 1024,
        attr::MAX_SHARED_MEMORY_PER_BLOCK | attr::SHARED_MEM_PER_BLOCK_OPTIN | attr::MAX_SHARED_MEMORY_PER_MULTIPROCESSOR => LDS,
        attr::MANAGED_MEMORY => 1,
        // Reported as a discrete GPU: ggml then takes its memory size from the runtime, not
        // /proc/meminfo, and keeps its weights in device allocations.
        attr::INTEGRATED
        // Not offered: a grid-wide barrier needs every workgroup resident, which this runtime
        // does not arrange.
        | attr::COOPERATIVE_LAUNCH
        | attr::CONCURRENT_MANAGED_ACCESS
        | attr::PAGEABLE_MEMORY_ACCESS
        | attr::VIRTUAL_MEMORY_MANAGEMENT_SUPPORTED => 0,
        _ => return None,
    })
}

fn put(b: &mut [u8], at: usize, v: &[u8]) {
    b[at..at + v.len()].copy_from_slice(v);
}

fn put_i32(b: &mut [u8], at: usize, v: i32) {
    put(b, at, &v.to_le_bytes());
}

fn put_u64(b: &mut [u8], at: usize, v: u64) {
    put(b, at, &v.to_le_bytes());
}

/// Fill `b` (a `hipDeviceProp_tR0600`) for the device; `total` is the device memory in bytes.
pub fn fill(b: &mut [u8; off::SIZE], total: u64, pci_device: u16) {
    b.fill(0);
    put(b, off::NAME, b"AMD Radeon 840M (Akuma)");
    put(b, off::GCN_ARCH_NAME, b"gfx1153");
    put_u64(b, off::TOTAL_GLOBAL_MEM, total);
    put_u64(b, off::SHARED_MEM_PER_BLOCK, LDS as u64);
    put_u64(b, off::SHARED_MEM_PER_BLOCK_OPTIN, LDS as u64);
    put_u64(b, off::SHARED_MEM_PER_MULTIPROCESSOR, LDS as u64);
    put_u64(b, off::MAX_SHARED_MEMORY_PER_MULTI_PROCESSOR, LDS as u64);
    put_i32(b, off::REGS_PER_BLOCK, 65536);
    put_i32(b, off::REGS_PER_MULTIPROCESSOR, 65536);
    put_i32(b, off::WARP_SIZE, 32);
    put_i32(b, off::MAX_THREADS_PER_BLOCK, 1024);
    for (i, v) in [1024, 1024, 1024].into_iter().enumerate() {
        put_i32(b, off::MAX_THREADS_DIM + 4 * i, v);
    }
    for (i, v) in [i32::MAX, 65535, 65535].into_iter().enumerate() {
        put_i32(b, off::MAX_GRID_SIZE + 4 * i, v);
    }
    put_i32(b, off::CLOCK_RATE, CLOCK_KHZ);
    put_i32(b, off::MAJOR, 11);
    put_i32(b, off::MINOR, 5);
    put_i32(b, off::MULTI_PROCESSOR_COUNT, CUS);
    put_i32(b, off::MAX_THREADS_PER_MULTI_PROCESSOR, 2048);
    put_i32(b, off::INTEGRATED, 0);
    put_i32(b, off::CAN_MAP_HOST_MEMORY, 1);
    put_i32(b, off::UNIFIED_ADDRESSING, 1);
    put_i32(b, off::MANAGED_MEMORY, 1);
    put_i32(b, off::MEMORY_BUS_WIDTH, BUS_BITS);
    put_i32(b, off::L2_CACHE_SIZE, L2_BYTES);
    put_i32(b, off::PCI_DEVICE_ID, i32::from(pci_device));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fields_land_where_the_header_says() {
        let mut b = [0xaau8; off::SIZE];
        fill(&mut b, 2 << 30, 0x1114);
        assert_eq!(&b[off::GCN_ARCH_NAME..off::GCN_ARCH_NAME + 8], b"gfx1153\0");
        assert_eq!(i32::from_le_bytes(b[off::WARP_SIZE..off::WARP_SIZE + 4].try_into().unwrap()), 32);
        assert_eq!(u64::from_le_bytes(b[off::TOTAL_GLOBAL_MEM..off::TOTAL_GLOBAL_MEM + 8].try_into().unwrap()), 2 << 30);
        assert_eq!(i32::from_le_bytes(b[off::INTEGRATED..off::INTEGRATED + 4].try_into().unwrap()), 0);
        assert_eq!(b[off::SIZE - 1], 0, "the rest is zeroed");
    }

    #[test]
    fn attributes() {
        assert_eq!(attribute(attr::COOPERATIVE_LAUNCH), Some(0));
        assert_eq!(attribute(attr::WARP_SIZE), Some(32));
        assert_eq!(attribute(12345), None);
    }
}
