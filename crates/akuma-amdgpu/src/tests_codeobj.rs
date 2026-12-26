//! The loader and dispatch encoder against a real code object: `iota` (see
//! `userspace/gpu/kernels`), built by rustc's LLVM for gfx1153.
#![allow(clippy::many_single_char_names)]
extern crate std;
use std::vec;

use crate::codeobj::{self, Descriptor, Error, Launch, props};
use crate::compute;

const IOTA: &[u8] = include_bytes!("testdata/iota.elf");
/// GC 11.5.3's segment-0 base on the yoga7.
const GC_SEG0: u32 = 0x1260;

#[test]
fn finds_the_kernel_and_its_descriptor() {
    let k = codeobj::kernel(IOTA, "iota").unwrap();
    assert_eq!(k.desc_at, 0x480);
    assert_eq!(k.code_at, 0x1500);
    assert_eq!(k.desc.kernarg_size, 8);
    assert!(k.desc.wave32());
    assert_eq!(k.desc.user_sgprs(), 2);
    assert_ne!(k.desc.kernel_code_properties & props::SGPR_KERNARG_SEGMENT_PTR, 0);
    k.desc.check().unwrap();
    // USER_SGPR = 2 and TGID_X_EN (the workgroup id in s2), as the assembler's .amdhsa says.
    assert_eq!((k.desc.compute_pgm_rsrc2 >> 1) & 0x1f, 2);
    assert_ne!(k.desc.compute_pgm_rsrc2 & 0x80, 0);
    assert_eq!(codeobj::kernel(IOTA, "iot").unwrap_err(), Error::NoSymbol);
    assert_eq!(codeobj::kernel(IOTA, "iotaa").unwrap_err(), Error::NoSymbol);
}

#[test]
fn places_the_image_with_the_code_at_its_address() {
    let mut out = vec![0xaau8; 0x4000];
    let n = codeobj::place(IOTA, &mut out).unwrap();
    let k = codeobj::kernel(IOTA, "iota").unwrap();
    assert_eq!(n, k.image_bytes);
    // `s_endpgm` (0xbfb00000) ends the 68-byte function.
    assert_eq!(&out[0x1500 + 64..0x1500 + 68], &0xbfb0_0000u32.to_le_bytes());
    assert_eq!(Descriptor::parse(&out[0x480..0x4c0]).unwrap(), k.desc);
    assert!(codeobj::place(IOTA, &mut [0u8; 0x100]).is_err());
}

#[test]
fn refuses_what_it_cannot_load() {
    assert_eq!(codeobj::kernel(b"not an elf", "iota").unwrap_err(), Error::NotElf);
    let mut x86 = IOTA.to_vec();
    x86[18..20].copy_from_slice(&62u16.to_le_bytes());
    assert_eq!(codeobj::kernel(&x86, "iota").unwrap_err(), Error::NotAmdgpu(62));
    let mut d = codeobj::kernel(IOTA, "iota").unwrap().desc;
    d.kernel_code_properties |= props::SGPR_DISPATCH_PTR;
    assert_eq!(d.check(), Err(Error::Unsupported("dispatch pointer")));
    let mut d = codeobj::kernel(IOTA, "iota").unwrap().desc;
    d.private_segment_fixed_size = 16;
    assert_eq!(d.check(), Ok(()), "scratch is the dispatch's question (it needs a buffer), not the descriptor's");
}

#[test]
fn dispatch_programs_the_shader_registers_then_launches() {
    let k = codeobj::kernel(IOTA, "iota").unwrap();
    let l = Launch { code: 0x80_1101_1500, kernargs: 0x80_1100_3300, grid: [4, 1, 1], block: [64, 1, 1], dynamic_lds: 0, scratch: None };
    let mut out = [0u32; 64];
    let n = codeobj::dispatch(&k.desc, &l, GC_SEG0, &mut out).unwrap();
    let p = &out[..n];
    let sh = |off: u32| GC_SEG0 + off - codeobj::SH_REG_START;
    let set = |off: u32, vals: &[u32]| {
        let mut v = vec![compute::pm4::header(codeobj::SET_SH_REG, 1 + vals.len() as u32), sh(off)];
        v.extend_from_slice(vals);
        v
    };
    let find = |needle: &[u32]| p.windows(needle.len()).position(|w| w == needle);
    // COMPUTE_PGM_LO is SH register 0x20c on this chip: 0x1260 + 0x1bac - 0x2c00.
    assert_eq!(sh(codeobj::sh::COMPUTE_PGM_LO), 0x20c);
    let pgm = find(&set(codeobj::sh::COMPUTE_PGM_LO, &[0x8011_0115, 0])).expect("program address");
    let args = find(&set(codeobj::sh::COMPUTE_USER_DATA_0, &[0x1100_3300, 0x80])).expect("kernarg pointer in s[0:1]");
    let block = find(&set(codeobj::sh::COMPUTE_START_X, &[0, 0, 0, 64, 1, 1, 0, 0])).expect("64-thread workgroups");
    let go = find(&[compute::pm4::header(codeobj::DISPATCH_DIRECT, 4), 4, 1, 1, 0x8005]).expect("4 workgroups, wave32");
    assert!(pgm < go && args < go && block < go);
    assert_eq!(go + 5, n, "DISPATCH_DIRECT is last");
    // First of all, the acquire: every shader cache, the instruction cache above all, is
    // invalidated, so a kernel loaded over another never runs the old one's code.
    let acq = compute::pm4::acquire_mem(compute::pm4::gcr::ALL);
    assert_eq!(&p[..8], &acq);
    assert_eq!(acq[0] >> 8 & 0xff, 0x58);
    assert_ne!(acq[7] & compute::pm4::gcr::GLI_INV, 0);
    assert_ne!(acq[7] & compute::pm4::gcr::GLK_INV, 0);
    assert!(codeobj::dispatch(&k.desc, &Launch { code: l.code + 4, ..l }, GC_SEG0, &mut out).is_err());
    assert!(codeobj::dispatch(&k.desc, &Launch { grid: [0, 1, 1], ..l }, GC_SEG0, &mut out).is_err());
    assert!(codeobj::dispatch(&k.desc, &Launch { dynamic_lds: codeobj::MAX_LDS + 1, ..l }, GC_SEG0, &mut out).is_err(), "LDS over 64 KiB");
    let n = codeobj::dispatch(&k.desc, &Launch { dynamic_lds: 4096, ..l }, GC_SEG0, &mut out).unwrap();
    let lds_granules = |o: &[u32]| o.windows(3).find(|w| w[1] == k.desc.compute_pgm_rsrc1).map(|w| (w[2] >> 15) & 0x1ff);
    assert_eq!(lds_granules(&out[..n]), Some((k.desc.group_segment_fixed_size + 4096).div_ceil(512)), "dynamic LDS counted");
    assert!(codeobj::dispatch(&k.desc, &l, GC_SEG0, &mut [0u32; 8]).is_err());
}

#[test]
fn default_sh_mem_config_matches_amds() {
    // (ADDRESS_MODE_64 << 0) | (UNALIGNED 3 << 2) | (3 << 14).
    assert_eq!(compute::default_sh_mem_config(), 0x0000_c00c);
}

#[test]
fn scratch_needs_a_buffer_and_programs_it() {
    let mut d = codeobj::kernel(IOTA, "iota").unwrap().desc;
    assert_eq!(d.scratch_wave_bytes(), 0, "iota has no scratch");
    d.private_segment_fixed_size = 100; // bytes per lane
    let need = d.scratch_wave_bytes();
    assert_eq!(need % codeobj::SCRATCH_UNIT, 0);
    assert!(need >= 100 * 32 && (need / codeobj::SCRATCH_UNIT) % 2 == 1, "covers the wave and is an odd count: {need}");
    let l = Launch { code: 0x80_1101_1500, kernargs: 0x80_1100_3300, grid: [4, 1, 1], block: [64, 1, 1], dynamic_lds: 0, scratch: None };
    let mut out = [0u32; 96];
    assert!(codeobj::dispatch(&d, &l, GC_SEG0, &mut out).is_err(), "no buffer: refused");
    let s = codeobj::Scratch { base: 0x100_0040_0000, wave_bytes: need, waves: 128 };
    assert!(codeobj::dispatch(&d, &Launch { scratch: Some(codeobj::Scratch { wave_bytes: need - 256, ..s }), ..l }, GC_SEG0, &mut out).is_err());
    assert!(codeobj::dispatch(&d, &Launch { scratch: Some(codeobj::Scratch { base: s.base + 16, ..s }), ..l }, GC_SEG0, &mut out).is_err());
    let n = codeobj::dispatch(&d, &Launch { scratch: Some(s), ..l }, GC_SEG0, &mut out).unwrap();
    let base_lo = GC_SEG0 + codeobj::sh::COMPUTE_DISPATCH_SCRATCH_BASE_LO - codeobj::SH_REG_START;
    let tmpring = GC_SEG0 + codeobj::sh::COMPUTE_TMPRING_SIZE - codeobj::SH_REG_START;
    let pk = &out[..n];
    let at = pk.windows(3).find(|w| w[1] == base_lo).expect("scratch base set");
    assert_eq!(at[2], (s.base >> 8) as u32);
    let t = pk.windows(2).find(|w| w[0] == tmpring).expect("tmpring set")[1];
    assert_eq!(t & 0xfff, 128);
    assert_eq!(t >> 12, need / 256);
}
