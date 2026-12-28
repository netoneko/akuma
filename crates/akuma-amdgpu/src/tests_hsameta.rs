//! `hsameta` and `msgpack` against a real HIP build.
//!
//! `testdata/vadd.bundle` is `testdata/vadd.hip` compiled by the gfx1153 ROCm SDK
//! (TheRock 10.2.0, AMD clang 24):
//! `clang++ -x hip --offload-arch=gfx1153 -O3 --cuda-device-only -c vadd.hip -o vadd.bundle`.
//! It is the offload bundle a HIP object's `.hip_fatbin` section holds.
//!
//! `testdata/vadd-clang23.bundle` is the same source built natively on Akuma by Alpine's
//! clang 23.1.6 (`clang++ -x hip --offload-arch=gfx1153 -O2 -nogpulib -c vadd.hip`, then
//! `llvm-objcopy --only-section=.hip_fatbin`): upstream clang names its entry `hip-...`
//! rather than `hipv4-...`.

extern crate std;

use crate::codeobj;
use crate::hsameta::{self, Error, Hidden, Kind, Shape};
use crate::msgpack::{self, Item, Reader};

const BUNDLE: &[u8] = include_bytes!("testdata/vadd.bundle");
const VADD: &str = "_Z4vaddPKfS0_Pfi";

fn vadd_elf() -> &'static [u8] {
    hsameta::bundle_code_object(BUNDLE, "gfx1153").unwrap().unwrap()
}

#[test]
fn bundle_lists_host_and_gfx1153() {
    let ids: std::vec::Vec<_> = hsameta::bundle_entries(BUNDLE).unwrap().map(|e| e.unwrap().0).collect();
    assert_eq!(ids, ["host-x86_64-unknown-linux-gnu-", "hipv4-amdgcn-amd-amdhsa--gfx1153"]);
    assert!(vadd_elf().starts_with(b"\x7fELF"));
    assert_eq!(hsameta::bundle_code_object(BUNDLE, "gfx1151").unwrap(), None);
}

const BUNDLE_CLANG23: &[u8] = include_bytes!("testdata/vadd-clang23.bundle");

/// Upstream clang's bundle reads like AMD's: same kernel, same argument layout, a launchable
/// descriptor.
#[test]
fn upstream_clang_bundle_reads_the_same() {
    let ids: std::vec::Vec<_> = hsameta::bundle_entries(BUNDLE_CLANG23).unwrap().map(|e| e.unwrap().0).collect();
    assert_eq!(ids, ["host-x86_64-alpine-linux-musl-", "hip-amdgcn-amd-amdhsa--gfx1153"]);
    let elf = hsameta::bundle_code_object(BUNDLE_CLANG23, "gfx1153").unwrap().unwrap();
    let k = hsameta::kernel(elf, VADD).unwrap().unwrap();
    let own: std::vec::Vec<_> =
        k.args().map(Result::unwrap).filter(|a| !matches!(a.kind, Kind::Hidden(_))).map(|a| (a.offset, a.size)).collect();
    assert_eq!(own, [(0, 8), (8, 8), (16, 8), (24, 4)]);
    let shape = Shape { grid: [4, 1, 1], block: [64, 1, 1], dynamic_lds: 0 };
    let mut ka = std::vec![0u8; k.kernarg_segment_size as usize];
    hsameta::fill_hidden(&k, &shape, &mut ka).unwrap();
    let d = codeobj::kernel(elf, VADD).unwrap();
    d.desc.check().unwrap();
    assert!(d.desc.wave32());
}

#[test]
fn target_ids_match_exactly() {
    assert!(hsameta::is_hip_target("hipv4-amdgcn-amd-amdhsa--gfx1153", "gfx1153"));
    assert!(hsameta::is_hip_target("hip-amdgcn-amd-amdhsa--gfx1153", "gfx1153"));
    assert!(!hsameta::is_hip_target("hip-amdgcn-amd-amdhsa--gfx1153:xnack+", "gfx1153"));
    assert!(!hsameta::is_hip_target("hip-amdgcn-amd-amdhsa--gfx11530", "gfx1153"));
    assert!(!hsameta::is_hip_target("openmp-amdgcn-amd-amdhsa--gfx1153", "gfx1153"));
    assert!(!hsameta::is_hip_target("host-x86_64-alpine-linux-musl-", "gfx1153"));
}

#[test]
fn bundle_refusals() {
    assert_eq!(hsameta::bundle_entries(b"CCOB....").err(), Some(Error::Compressed));
    assert_eq!(hsameta::bundle_entries(b"not a bundle").err(), Some(Error::NotBundle));
    // An entry pointing past the end.
    let mut b = BUNDLE.to_vec();
    b[32..40].copy_from_slice(&u64::MAX.to_le_bytes());
    assert_eq!(hsameta::bundle_entries(&b).unwrap().next(), Some(Err(Error::BadEntry)));
}

#[test]
fn vadd_metadata() {
    let k = hsameta::kernel(vadd_elf(), VADD).unwrap().unwrap();
    assert_eq!(k.symbol, "_Z4vaddPKfS0_Pfi.kd");
    assert_eq!((k.kernarg_segment_size, k.kernarg_segment_align), (288, 8));
    assert_eq!((k.group_segment_fixed_size, k.private_segment_fixed_size, k.wavefront_size), (0, 0, 32));
    let args: std::vec::Vec<_> = k.args().map(Result::unwrap).collect();
    let own: std::vec::Vec<_> = args.iter().filter(|a| !matches!(a.kind, Kind::Hidden(_))).map(|a| (a.offset, a.size, a.kind)).collect();
    assert_eq!(own, [(0, 8, Kind::GlobalBuffer), (8, 8, Kind::GlobalBuffer), (16, 8, Kind::GlobalBuffer), (24, 4, Kind::ByValue)]);
    let hidden = |h| args.iter().find(|a| a.kind == Kind::Hidden(h)).map(|a| (a.offset, a.size));
    assert_eq!(hidden(Hidden::BlockCount(0)), Some((32, 4)));
    assert_eq!(hidden(Hidden::GroupSize(0)), Some((44, 2)));
    assert_eq!(hidden(Hidden::Remainder(2)), Some((54, 2)));
    assert_eq!(hidden(Hidden::GlobalOffset(0)), Some((72, 8)));
    assert_eq!(hidden(Hidden::GridDims), Some((96, 2)));
    assert_eq!(hsameta::kernel(vadd_elf(), "nope").unwrap().map(|k| k.name), None);
}

#[test]
fn vadd_descriptor_is_launchable() {
    // The same descriptor rules as the Rust-built iota: a kernarg pointer, wave32, no scratch.
    let k = codeobj::kernel(vadd_elf(), VADD).unwrap();
    k.desc.check().unwrap();
    assert!(k.desc.wave32());
    assert_eq!(k.desc.user_sgprs(), 2);
    assert_eq!(k.desc.kernarg_size, 288);
}

#[test]
fn fill_hidden_writes_the_launch_shape() {
    let k = hsameta::kernel(vadd_elf(), VADD).unwrap().unwrap();
    let mut ka = [0u8; 288];
    ka[..8].copy_from_slice(&0x1111u64.to_le_bytes());
    let shape = Shape { grid: [4, 1, 1], block: [64, 1, 1], dynamic_lds: 0 };
    hsameta::fill_hidden(&k, &shape, &mut ka).unwrap();
    let u16_at = |at: usize| u16::from_le_bytes([ka[at], ka[at + 1]]);
    let u32_at = |at: usize| u32::from_le_bytes(ka[at..at + 4].try_into().unwrap());
    assert_eq!(&ka[..8], &0x1111u64.to_le_bytes(), "the caller's own arguments are kept");
    assert_eq!([u32_at(32), u32_at(36), u32_at(40)], [4, 1, 1]);
    assert_eq!([u16_at(44), u16_at(46), u16_at(48)], [64, 1, 1]);
    assert_eq!([u16_at(50), u16_at(52), u16_at(54)], [0, 0, 0]);
    assert_eq!(u16_at(96), 3);
    assert!(ka[98..].iter().all(|&b| b == 0));
    assert_eq!(hsameta::fill_hidden(&k, &shape, &mut [0u8; 100]), Err(Error::Kernargs));
}

#[test]
fn hidden_kinds_that_need_a_runtime_are_refused() {
    // A hand-made note: one kernel whose only argument is the hostcall buffer (printf).
    let note = msgpack_note();
    let mut r = Reader::new(&note);
    assert_eq!(r.item().unwrap(), Item::Map(1));
    let elf = elf_with_note(&note);
    let k = hsameta::kernel(&elf, "k").unwrap().unwrap();
    let shape = Shape { grid: [1; 3], block: [1; 3], dynamic_lds: 0 };
    assert_eq!(hsameta::fill_hidden(&k, &shape, &mut [0u8; 64]), Err(Error::Unsupported(Hidden::HostcallBuffer)));
}

/// `{"amdhsa.kernels": [{".name": "k", ".symbol": "k.kd", ".kernarg_segment_size": 8,
/// ".args": [{".offset": 0, ".size": 8, ".value_kind": "hidden_hostcall_buffer"}]}]}`.
fn msgpack_note() -> std::vec::Vec<u8> {
    let mut v = std::vec::Vec::new();
    let s = |v: &mut std::vec::Vec<u8>, t: &str| {
        v.push(0xa0 | t.len() as u8);
        v.extend_from_slice(t.as_bytes());
    };
    v.push(0x81);
    s(&mut v, "amdhsa.kernels");
    v.push(0x91);
    v.push(0x84);
    s(&mut v, ".name");
    s(&mut v, "k");
    s(&mut v, ".symbol");
    s(&mut v, "k.kd");
    s(&mut v, ".kernarg_segment_size");
    v.push(8);
    s(&mut v, ".args");
    v.push(0x91);
    v.push(0x83);
    s(&mut v, ".offset");
    v.push(0);
    s(&mut v, ".size");
    v.push(8);
    s(&mut v, ".value_kind");
    s(&mut v, "hidden_hostcall_buffer");
    v
}

/// A minimal ELF64 with one `PT_NOTE` holding `AMDGPU` / `NT_AMDGPU_METADATA` = `desc`.
fn elf_with_note(desc: &[u8]) -> std::vec::Vec<u8> {
    let mut e = std::vec![0u8; 64 + 56];
    e[..4].copy_from_slice(b"\x7fELF");
    e[4] = 2;
    e[5] = 1;
    e[0x20..0x28].copy_from_slice(&64u64.to_le_bytes());
    e[0x36..0x38].copy_from_slice(&56u16.to_le_bytes());
    e[0x38..0x3a].copy_from_slice(&1u16.to_le_bytes());
    let note_at = e.len();
    let mut note = std::vec::Vec::new();
    note.extend_from_slice(&7u32.to_le_bytes());
    note.extend_from_slice(&(desc.len() as u32).to_le_bytes());
    note.extend_from_slice(&32u32.to_le_bytes());
    note.extend_from_slice(b"AMDGPU\0\0");
    note.extend_from_slice(desc);
    e[64..68].copy_from_slice(&4u32.to_le_bytes());
    e[64 + 8..64 + 16].copy_from_slice(&(note_at as u64).to_le_bytes());
    e[64 + 32..64 + 40].copy_from_slice(&(note.len() as u64).to_le_bytes());
    e.extend_from_slice(&note);
    e
}

#[test]
fn msgpack_items() {
    let bytes = [
        0x05, 0xe0, 0xc0, 0xc3, 0xcc, 0xff, 0xcd, 0x01, 0x00, 0xd0, 0x80, 0xd1, 0x00, 0x05, 0xa2, b'h', b'i', 0x92, 0x01,
        0x02, 0x81, 0xa1, b'k', 0x93, 0x01, 0x02, 0x03, 0xc4, 0x02, 0xaa, 0xbb, 0xca, 0, 0, 0, 0, 0xd4, 0x07, 0x09,
    ];
    let mut r = Reader::new(&bytes);
    assert_eq!(r.item().unwrap(), Item::UInt(5));
    assert_eq!(r.item().unwrap(), Item::Int(-32));
    assert_eq!(r.item().unwrap(), Item::Nil);
    assert_eq!(r.item().unwrap(), Item::Bool(true));
    assert_eq!(r.item().unwrap(), Item::UInt(255));
    assert_eq!(r.item().unwrap(), Item::UInt(256));
    assert_eq!(r.item().unwrap(), Item::Int(-128));
    assert_eq!(r.item().unwrap(), Item::UInt(5), "a non-negative int16 reads as UInt");
    assert_eq!(r.item().unwrap(), Item::Str("hi"));
    assert_eq!(r.item().unwrap(), Item::Array(2));
    r.skip().unwrap();
    r.skip().unwrap();
    // A map whose value is an array: skip steps over the whole map.
    r.skip().unwrap();
    assert_eq!(r.item().unwrap(), Item::Bin(&[0xaa, 0xbb]));
    assert_eq!(r.item().unwrap(), Item::Float(&[0, 0, 0, 0]));
    assert_eq!(r.item().unwrap(), Item::Ext(7, &[0x09]));
    assert_eq!(r.item(), Err(msgpack::Error::Truncated));
    assert_eq!(r.position(), bytes.len());
}

#[test]
fn msgpack_refusals() {
    assert_eq!(Reader::new(&[0xc1]).item(), Err(msgpack::Error::Reserved));
    assert_eq!(Reader::new(&[0xa3, b'a']).item(), Err(msgpack::Error::Truncated));
    assert_eq!(Reader::new(&[0xa1, 0xff]).item(), Err(msgpack::Error::Utf8));
    // A length that overflows usize arithmetic must not panic.
    assert_eq!(Reader::new(&[0xdb, 0xff, 0xff, 0xff, 0xff]).item(), Err(msgpack::Error::Truncated));
    let deep = [0x91u8; msgpack::MAX_DEPTH + 1];
    assert_eq!(Reader::new(&deep).skip(), Err(msgpack::Error::TooDeep));
}
