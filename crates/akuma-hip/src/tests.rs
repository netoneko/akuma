extern crate std;

use super::*;
use std::vec;

const BASE: GpuAddr = GpuAddr::new(0x100_0000_0000);
const BUNDLE: &[u8] = include_bytes!("../../akuma-amdgpu/src/testdata/vadd.bundle");
const VADD: &str = "_Z4vaddPKfS0_Pfi";

#[test]
fn arena_allocates_aligned_and_reuses_freed_space() {
    let mut a = Arena::new(BASE, 1 << 20);
    let x = a.alloc(100).unwrap();
    let y = a.alloc(1000).unwrap();
    assert_eq!(x, BASE);
    assert_eq!(y, BASE + 256, "100 bytes take one 256-byte granule");
    assert!(y.get().is_multiple_of(Arena::ALIGN));
    assert_eq!(a.used(), 256 + 1024);
    assert_eq!(a.free(x), Some(256));
    assert_eq!(a.alloc(200), Some(x), "first fit reuses the hole");
    assert_eq!(a.alloc(0), None);
    assert_eq!(a.alloc(2 << 20), None, "larger than the arena");
}

#[test]
fn frees_coalesce_back_to_one_run() {
    let mut a = Arena::new(BASE, 1 << 20);
    let p: std::vec::Vec<GpuAddr> = (0..8).map(|_| a.alloc(4096).unwrap()).collect();
    for q in [p[1], p[3], p[2], p[0], p[7], p[5], p[6], p[4]] {
        a.free(q).unwrap();
    }
    assert_eq!(a.available(), 1 << 20);
    assert_eq!(a.alloc(1 << 20), Some(BASE), "one whole run again");
}

/// What makes a device pointer valid: it lies inside one live allocation, with its length.
#[test]
fn pointers_are_checked_against_live_allocations() {
    let mut a = Arena::new(BASE, 1 << 20);
    let x = a.alloc(4096).unwrap();
    let y = a.alloc(4096).unwrap();
    assert_eq!(a.check(x, 4096), Some(0));
    assert_eq!(a.check(x + 100, 100), Some(100), "interior pointer, in bounds");
    assert_eq!(a.check(x + 4000, 200), None, "runs past the end into the next allocation");
    assert_eq!(a.check(y + 4096, 1), None, "past the last allocation");
    let z = a.alloc(4000).unwrap();
    assert_eq!(a.check(z + 3984, 16), Some(z - BASE + 3984), "the last bytes asked for");
    assert_eq!(a.check(z + 3984, 64), None, "into the rounding: not the caller's");
    assert_eq!(a.check(GpuAddr::new(BASE.get() - 1), 1), None, "below the arena");
    assert_eq!(a.check(GpuAddr::new(0xdead_0000), 4), None, "a host pointer");
    assert_eq!(a.check(GpuAddr::new(u64::MAX - 2), 8), None, "wrapping");
    a.free(x).unwrap();
    assert_eq!(a.check(x, 4), None, "freed: a stale pointer is refused");
    assert_eq!(a.free(x), None, "double free");
    assert_eq!(a.free(y + 256), None, "an interior pointer frees nothing");
    assert!(a.in_range(x) && !a.in_range(BASE + (1 << 20)));
}

#[test]
fn bundle_extent_reads_a_prefix_at_a_time() {
    let mut have = 0;
    let len = loop {
        match bundle_extent(&BUNDLE[..have]).unwrap() {
            Extent::Need(n) => {
                assert!(n > have, "every round asks for more");
                have = n;
            }
            Extent::Len(n) => break n,
        }
    };
    assert_eq!(len, BUNDLE.len(), "the furthest entry ends where the file does");
    assert!(have < 200, "the header and the entry table are all it read");
    assert_eq!(bundle_extent(b"CCOB____________________________").err(), Some(HipError::InvalidValue));
    let mut huge = BUNDLE.to_vec();
    huge[24..32].copy_from_slice(&1000u64.to_le_bytes());
    assert_eq!(bundle_extent(&huge).err(), Some(HipError::InvalidValue), "absurd entry count");
}

#[test]
fn registry_maps_stubs_to_kernels() {
    let mut r = Registry::new();
    let m = r.add_module(BUNDLE.to_vec());
    r.add_function(m, 0x4010, VADD).unwrap();
    r.add_function(m, 0x4010, VADD).unwrap();
    assert_eq!(r.function(0x4010), Some((m, VADD)));
    assert_eq!(r.add_function(m, 0x4010, "other"), Err(HipError::InvalidValue));
    assert_eq!(r.add_function(m, 0, VADD), Err(HipError::InvalidValue));
    assert_eq!(r.add_function(7, 0x5000, VADD), Err(HipError::InvalidHandle));
    r.remove_module(m);
    assert_eq!(r.function(0x4010), None);
    assert!(r.module(m).is_none());
}

#[test]
fn configs_push_and_pop() {
    let mut c = Configs::new();
    let cfg = Config { grid: [4, 1, 1], block: [64, 1, 1], shared: 0, stream: 0 };
    assert_eq!(c.pop(), Err(HipError::InvalidConfiguration));
    c.push(cfg).unwrap();
    assert_eq!(c.pop(), Ok(cfg));
    for _ in 0..Configs::MAX_DEPTH {
        c.push(cfg).unwrap();
    }
    assert_eq!(c.push(cfg), Err(HipError::InvalidConfiguration));
}

#[test]
fn shapes_are_checked() {
    check_shape([4, 1, 1], [64, 1, 1]).unwrap();
    check_shape([1, 1, 1], [32, 32, 1]).unwrap();
    assert_eq!(check_shape([0, 1, 1], [64, 1, 1]), Err(HipError::InvalidConfiguration));
    assert_eq!(check_shape([1, 1, 1], [64, 32, 1]), Err(HipError::InvalidConfiguration));
}

#[test]
fn pack_args_places_the_callers_then_the_hidden() {
    let elf = hsameta::bundle_code_object(BUNDLE, "gfx1153").unwrap().unwrap();
    let shape = Shape { grid: [4, 1, 1], block: [64, 1, 1], dynamic_lds: 0 };
    let vals: [&[u8]; 4] = [&0x111u64.to_le_bytes(), &0x222u64.to_le_bytes(), &0x333u64.to_le_bytes(), &256u32.to_le_bytes()];
    let mut seen = vec![];
    let ka = pack_args(elf, VADD, &shape, |i, dst| {
        seen.push((i, dst.len()));
        dst.copy_from_slice(vals[i]);
    })
    .unwrap();
    assert_eq!(seen, [(0, 8), (1, 8), (2, 8), (3, 4)]);
    assert_eq!(ka.len(), 288);
    assert_eq!(&ka[16..24], &0x333u64.to_le_bytes());
    assert_eq!(&ka[24..28], &256u32.to_le_bytes());
    assert_eq!(&ka[32..36], &4u32.to_le_bytes(), "hidden block count x");
    assert_eq!(&ka[44..46], &64u16.to_le_bytes(), "hidden group size x");
    assert_eq!(pack_args(elf, "nope", &shape, |_, _| {}), Err(HipError::InvalidDeviceFunction));
}
