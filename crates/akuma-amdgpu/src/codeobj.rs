//! AMDGPU code objects (HSA, `amdgcn-amd-amdhsa` ELF) and the PM4 that launches one kernel.
//!
//! A code object is an `ET_DYN` ELF for `EM_AMDGPU`. Each kernel `k` has its code and a 64-byte
//! kernel descriptor, the symbol `k.kd`; the descriptor says how many registers the kernel uses,
//! which values the hardware preloads into them, and where its code starts. This module places
//! the image (`akuma-elf-exec`'s `PT_LOAD` facts), finds `k.kd` in `.dynsym`, decodes the
//! descriptor, and encodes the dispatch.
//!
//! Descriptor layout: LLVM's `AMDGPUUsage` "Kernel Descriptor" (also tinygrad's
//! `amdgpu_kd.py`, MIT). Dispatch sequence: tinygrad's `ops_amd.py` `mec_exec` (MIT): the
//! `COMPUTE_*` shader registers by `SET_SH_REG`, then `DISPATCH_DIRECT`. Register offsets from
//! AMD's `gc_11_5_0_offset.h`, `SET_SH_REG`/`DISPATCH_DIRECT` from `nvd.h` (MIT, via OpenBSD).

use akuma_elf_exec::{LoadSeg, load_segments};

/// `EM_AMDGPU`.
pub const EM_AMDGPU: u16 = 224;
const SHT_DYNSYM: u32 = 11;
const SHT_RELA: u32 = 4;
const SHT_REL: u32 = 9;

/// The image's segments are placed at most this many.
pub const MAX_SEGMENTS: usize = 8;

/// Why a code object was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    NotElf,
    NotAmdgpu(u16),
    /// The image has relocations; this loader places images that need none.
    Relocations,
    Segments,
    NoSymbol,
    /// The descriptor asks for something this driver does not set up (the bits named).
    Unsupported(&'static str),
    BadDescriptor,
}

fn u16_at(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(at..at + 2)?.try_into().ok()?))
}
fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at + 4)?.try_into().ok()?))
}
fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at + 8)?.try_into().ok()?))
}

/// The 64-byte kernel descriptor.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Descriptor {
    pub group_segment_fixed_size: u32,
    pub private_segment_fixed_size: u32,
    pub kernarg_size: u32,
    /// From the descriptor's own address to the first instruction.
    pub kernel_code_entry_byte_offset: i64,
    pub compute_pgm_rsrc3: u32,
    pub compute_pgm_rsrc1: u32,
    pub compute_pgm_rsrc2: u32,
    pub kernel_code_properties: u16,
}

/// `kernel_code_properties` bits (`AMDGPUUsage`).
pub mod props {
    pub const SGPR_PRIVATE_SEGMENT_BUFFER: u16 = 1 << 0;
    pub const SGPR_DISPATCH_PTR: u16 = 1 << 1;
    pub const SGPR_QUEUE_PTR: u16 = 1 << 2;
    pub const SGPR_KERNARG_SEGMENT_PTR: u16 = 1 << 3;
    pub const SGPR_DISPATCH_ID: u16 = 1 << 4;
    pub const SGPR_FLAT_SCRATCH_INIT: u16 = 1 << 5;
    pub const SGPR_PRIVATE_SEGMENT_SIZE: u16 = 1 << 6;
    pub const WAVEFRONT_SIZE32: u16 = 1 << 10;
    pub const USES_DYNAMIC_STACK: u16 = 1 << 11;
}

impl Descriptor {
    pub const BYTES: usize = 64;

    /// # Errors
    /// Fewer than 64 bytes.
    pub fn parse(b: &[u8]) -> Result<Self, Error> {
        let f = || -> Option<Self> {
            Some(Self {
                group_segment_fixed_size: u32_at(b, 0)?,
                private_segment_fixed_size: u32_at(b, 4)?,
                kernarg_size: u32_at(b, 8)?,
                kernel_code_entry_byte_offset: u64_at(b, 16)?.cast_signed(),
                compute_pgm_rsrc3: u32_at(b, 44)?,
                compute_pgm_rsrc1: u32_at(b, 48)?,
                compute_pgm_rsrc2: u32_at(b, 52)?,
                kernel_code_properties: u16_at(b, 56)?,
            })
        };
        if b.len() < Self::BYTES {
            return Err(Error::BadDescriptor);
        }
        f().ok_or(Error::BadDescriptor)
    }

    /// What this driver can launch: only a kernarg pointer in the user SGPRs, no scratch,
    /// no dynamic stack.
    ///
    /// # Errors
    /// The first unsupported request.
    pub fn check(&self) -> Result<(), Error> {
        use props::*;
        let p = self.kernel_code_properties;
        for (bit, name) in [
            (SGPR_PRIVATE_SEGMENT_BUFFER, "private segment buffer"),
            (SGPR_DISPATCH_PTR, "dispatch pointer"),
            (SGPR_QUEUE_PTR, "queue pointer"),
            (SGPR_DISPATCH_ID, "dispatch id"),
            (SGPR_FLAT_SCRATCH_INIT, "flat scratch"),
            (SGPR_PRIVATE_SEGMENT_SIZE, "private segment size"),
            (USES_DYNAMIC_STACK, "dynamic stack"),
        ] {
            if p & bit != 0 {
                return Err(Error::Unsupported(name));
            }
        }
        Ok(())
    }

    /// Bytes of scratch one wave needs: the per-lane private segment times the wave's lanes, in
    /// 256-byte units, plus one unit so the count is odd (spreads waves over memory channels;
    /// Mesa's `ac_compute_scratch_wavesize`, MIT). 0 for a kernel without scratch.
    #[must_use]
    pub const fn scratch_wave_bytes(&self) -> u32 {
        if self.private_segment_fixed_size == 0 {
            return 0;
        }
        let lanes = if self.wave32() { 32 } else { 64 };
        (self.private_segment_fixed_size * lanes).next_multiple_of(SCRATCH_UNIT) | SCRATCH_UNIT
    }

    /// VGPRs each work-item uses: `COMPUTE_PGM_RSRC1.GRANULATED_WORKITEM_VGPR_COUNT` (bits 5:0)
    /// counts granules of 8 for wave32 and 4 for wave64, minus one.
    #[must_use]
    pub const fn vgprs(&self) -> u32 {
        ((self.compute_pgm_rsrc1 & 0x3f) + 1) * if self.wave32() { 8 } else { 4 }
    }

    #[must_use]
    pub const fn wave32(&self) -> bool {
        self.kernel_code_properties & props::WAVEFRONT_SIZE32 != 0
    }

    /// User SGPRs the kernel expects preloaded: the kernarg pointer's two, or none.
    #[must_use]
    pub const fn user_sgprs(&self) -> u32 {
        if self.kernel_code_properties & props::SGPR_KERNARG_SEGMENT_PTR != 0 { 2 } else { 0 }
    }
}

/// A placed code object: how big its image is and where one kernel's pieces are in it.
#[derive(Clone, Copy, Debug)]
pub struct Kernel {
    pub desc: Descriptor,
    /// The descriptor's address in the image.
    pub desc_at: u64,
    /// The first instruction's address in the image.
    pub code_at: u64,
    /// Bytes from 0 to the end of the highest segment.
    pub image_bytes: u64,
}

/// The bytes `image` spans once laid out at address 0: the end of its highest segment, the
/// buffer [`place`] needs.
///
/// # Errors
/// Not an AMDGPU ELF, or unreadable segments.
pub fn image_span(image: &[u8]) -> Result<u64, Error> {
    Ok(segments(image)?.iter().flatten().map(|s| s.vaddr + s.memsz).max().unwrap_or(0))
}

/// Lay `image` out at address 0 into `out` (zeroed first), returning the bytes it spans.
///
/// # Errors
/// Not an AMDGPU ELF, relocations present, or segments that do not fit `out`.
pub fn place(image: &[u8], out: &mut [u8]) -> Result<u64, Error> {
    let segs = segments(image)?;
    let mut end = 0u64;
    for s in segs.iter().flatten() {
        end = end.max(s.vaddr + s.memsz);
    }
    if end > out.len() as u64 {
        return Err(Error::Segments);
    }
    out[..end as usize].fill(0);
    for s in segs.iter().flatten() {
        let src = &image[s.offset as usize..(s.offset + s.filesz) as usize];
        out[s.vaddr as usize..(s.vaddr + s.filesz) as usize].copy_from_slice(src);
    }
    Ok(end)
}

fn segments(image: &[u8]) -> Result<[Option<LoadSeg>; MAX_SEGMENTS], Error> {
    header(image)?;
    let mut raw = [LoadSeg { vaddr: 0, offset: 0, filesz: 0, memsz: 0, flags: 0 }; MAX_SEGMENTS];
    let n = load_segments(image, 0, &mut raw).map_err(|_| Error::Segments)?;
    let mut out = [None; MAX_SEGMENTS];
    for (o, s) in out.iter_mut().zip(&raw[..n]) {
        *o = Some(*s);
    }
    Ok(out)
}

fn header(image: &[u8]) -> Result<(), Error> {
    if image.get(..4) != Some(b"\x7fELF".as_slice()) || image.get(4) != Some(&2) || image.get(5) != Some(&1) {
        return Err(Error::NotElf);
    }
    let machine = u16_at(image, 18).ok_or(Error::NotElf)?;
    if machine != EM_AMDGPU {
        return Err(Error::NotAmdgpu(machine));
    }
    Ok(())
}

/// Find kernel `name` (its `name.kd` symbol) in `image`.
///
/// # Errors
/// See [`Error`]; the descriptor is decoded but not [`Descriptor::check`]ed.
pub fn kernel(image: &[u8], name: &str) -> Result<Kernel, Error> {
    let segs = segments(image)?;
    let image_bytes = segs.iter().flatten().map(|s| s.vaddr + s.memsz).max().unwrap_or(0);
    let shoff = u64_at(image, 0x28).ok_or(Error::NotElf)? as usize;
    let shentsize = usize::from(u16_at(image, 0x3a).ok_or(Error::NotElf)?);
    let shnum = usize::from(u16_at(image, 0x3c).ok_or(Error::NotElf)?);
    let sh = |i: usize| shoff + i * shentsize;
    let mut kd = None;
    for i in 0..shnum {
        let at = sh(i);
        let ty = u32_at(image, at + 4).ok_or(Error::NotElf)?;
        let size = u64_at(image, at + 32).ok_or(Error::NotElf)?;
        if (ty == SHT_RELA || ty == SHT_REL) && size != 0 {
            return Err(Error::Relocations);
        }
        if ty != SHT_DYNSYM {
            continue;
        }
        let off = u64_at(image, at + 24).ok_or(Error::NotElf)? as usize;
        let entsize = u64_at(image, at + 56).ok_or(Error::NotElf)? as usize;
        let link = u32_at(image, at + 40).ok_or(Error::NotElf)? as usize;
        let stroff = u64_at(image, sh(link) + 24).ok_or(Error::NotElf)? as usize;
        if entsize < 24 {
            return Err(Error::NotElf);
        }
        for s in 0..size as usize / entsize {
            let e = off + s * entsize;
            let nm = stroff + u32_at(image, e).ok_or(Error::NotElf)? as usize;
            let tail = image.get(nm..).ok_or(Error::NotElf)?;
            let len = tail.iter().position(|&c| c == 0).ok_or(Error::NotElf)?;
            let sym = &tail[..len];
            if sym.len() == name.len() + 3 && sym.starts_with(name.as_bytes()) && sym.ends_with(b".kd") {
                kd = Some(u64_at(image, e + 8).ok_or(Error::NotElf)?);
            }
        }
    }
    let desc_at = kd.ok_or(Error::NoSymbol)?;
    // The descriptor's bytes, from whichever segment file-backs it.
    let seg = segs
        .iter()
        .flatten()
        .find(|s| desc_at >= s.vaddr && desc_at + Descriptor::BYTES as u64 <= s.vaddr + s.filesz)
        .ok_or(Error::BadDescriptor)?;
    let from = (seg.offset + desc_at - seg.vaddr) as usize;
    let desc = Descriptor::parse(&image[from..from + Descriptor::BYTES])?;
    let code_at = desc_at.checked_add_signed(desc.kernel_code_entry_byte_offset).ok_or(Error::BadDescriptor)?;
    if !code_at.is_multiple_of(256) || code_at >= image_bytes {
        return Err(Error::BadDescriptor);
    }
    Ok(Kernel { desc, desc_at, code_at, image_bytes })
}

/// GC 11.5 shader registers, as offsets in GC segment 0.
pub mod sh {
    pub const COMPUTE_DISPATCH_INITIATOR: u32 = 0x1ba0;
    pub const COMPUTE_START_X: u32 = 0x1ba4;
    pub const COMPUTE_PGM_LO: u32 = 0x1bac;
    pub const COMPUTE_DISPATCH_SCRATCH_BASE_LO: u32 = 0x1bb0;
    pub const COMPUTE_TMPRING_SIZE: u32 = 0x1bb8;
    pub const TMPRING_WAVES_MASK: u32 = 0x0000_0fff;
    pub const TMPRING_WAVESIZE_SHIFT: u32 = 12;
    pub const TMPRING_WAVESIZE_MASK: u32 = 0x07ff_f000;
    pub const COMPUTE_PGM_RSRC1: u32 = 0x1bb2;
    pub const COMPUTE_RESOURCE_LIMITS: u32 = 0x1bb5;
    pub const COMPUTE_STATIC_THREAD_MGMT_SE0: u32 = 0x1bb6;
    pub const COMPUTE_STATIC_THREAD_MGMT_SE2: u32 = 0x1bb9;
    pub const COMPUTE_RESTART_X: u32 = 0x1bbb;
    pub const COMPUTE_PGM_RSRC3: u32 = 0x1bc8;
    pub const COMPUTE_USER_DATA_0: u32 = 0x1be0;
    /// `COMPUTE_DISPATCH_INITIATOR` fields.
    pub const COMPUTE_SHADER_EN: u32 = 1 << 0;
    pub const FORCE_START_AT_000: u32 = 1 << 2;
    pub const CS_W32_EN: u32 = 1 << 15;
    /// `COMPUTE_PGM_RSRC2.LDS_SIZE`, in 512-byte granules.
    pub const RSRC2_LDS_SIZE_SHIFT: u32 = 15;
    pub const RSRC2_LDS_SIZE_MASK: u32 = 0x00ff_8000;
}

/// `PACKET3_SET_SH_REG` and the register window it addresses.
pub const SET_SH_REG: u32 = 0x76;
pub const SH_REG_START: u32 = 0x2c00;
/// `PACKET3_DISPATCH_DIRECT`.
pub const DISPATCH_DIRECT: u32 = 0x15;

/// One launch: the kernel at `code` (GPU address), its arguments at `kernargs`, `grid`
/// workgroups of `block` threads.
#[derive(Clone, Copy, Debug)]
pub struct Launch {
    pub code: u64,
    pub kernargs: u64,
    pub grid: [u32; 3],
    pub block: [u32; 3],
    /// Bytes of LDS the launch asks for beyond the kernel's fixed amount (HIP's dynamic
    /// shared memory).
    pub dynamic_lds: u32,
    /// The scratch buffer, for a kernel with private memory; `None` refuses such a kernel.
    pub scratch: Option<Scratch>,
}

/// LDS one workgroup may have on gfx11.
pub const MAX_LDS: u32 = 64 << 10;

/// `COMPUTE_TMPRING_SIZE.WAVESIZE`'s unit on gfx11, bytes.
pub const SCRATCH_UNIT: u32 = 256;

/// The scratch buffer a dispatch of a kernel with private memory runs on.
///
/// gfx1153 has architected flat scratch (LLVM `AMDGPUUsage`): with the descriptor's
/// `ENABLE_PRIVATE_SEGMENT` set, the hardware points each wave's `FLAT_SCRATCH` at `base` plus
/// that wave's slot, so the driver only supplies the buffer: `COMPUTE_DISPATCH_SCRATCH_BASE`
/// and `COMPUTE_TMPRING_SIZE` (Mesa `radv_emit_compute_scratch`, MIT).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Scratch {
    /// GPU address of the buffer, 256-aligned.
    pub base: u64,
    /// Bytes per wave slot, a multiple of [`SCRATCH_UNIT`].
    pub wave_bytes: u32,
    /// Wave slots per shader engine (`TMPRING_SIZE.WAVES` counts per SE on gfx11); the buffer
    /// holds `waves * shader engines` slots.
    pub waves: u32,
}

/// The dispatch's PM4, written into `out`; returns the dwords used. `gc_seg0` is GC's
/// segment-0 base (IP discovery).
///
/// # Errors
/// An unsupported descriptor, a code address not 256-aligned, an empty grid or block, or
/// `out` too short.
pub fn dispatch(desc: &Descriptor, l: &Launch, gc_seg0: u32, out: &mut [u32]) -> Result<usize, Error> {
    dispatch_with(desc, l, gc_seg0, crate::compute::pm4::gcr::ALL, out)
}

/// [`dispatch`], with the caches the leading acquire invalidates as `gcr`.
///
/// `gcr` is a [`gcr`](crate::compute::pm4::gcr) mask; 0 for no acquire. Narrow it only when what the
/// kernel reads (its code, its arguments, memory the CPU wrote) cannot be stale in the caches
/// left out.
///
/// # Errors
/// As [`dispatch`].
pub fn dispatch_with(desc: &Descriptor, l: &Launch, gc_seg0: u32, gcr: u32, out: &mut [u32]) -> Result<usize, Error> {
    desc.check()?;
    if !l.code.is_multiple_of(256) || l.grid.contains(&0) || l.block.contains(&0) {
        return Err(Error::BadDescriptor);
    }
    let mut w = Writer { out, n: 0 };
    let reg = |off: u32| gc_seg0 + off - SH_REG_START;
    // The acquire an HSA dispatch packet carries: the code and arguments may be new.
    if gcr != 0 {
        let acq = crate::compute::pm4::acquire_mem(gcr);
        w.packet(crate::compute::pm4::ACQUIRE_MEM, &acq[1..])?;
    }
    // Every CU in every shader engine may run this queue's waves.
    w.packet(SET_SH_REG, &[reg(sh::COMPUTE_STATIC_THREAD_MGMT_SE0), 0xffff_ffff, 0xffff_ffff])?;
    w.packet(SET_SH_REG, &[reg(sh::COMPUTE_STATIC_THREAD_MGMT_SE2), 0xffff_ffff, 0xffff_ffff])?;
    w.packet(SET_SH_REG, &[reg(sh::COMPUTE_PGM_LO), (l.code >> 8) as u32, (l.code >> 40) as u32])?;
    let need = desc.scratch_wave_bytes();
    if need != 0 {
        let s = l.scratch.ok_or(Error::Unsupported("scratch memory without a scratch buffer"))?;
        let wavesize = s.wave_bytes / SCRATCH_UNIT;
        if s.wave_bytes < need
            || !s.wave_bytes.is_multiple_of(SCRATCH_UNIT)
            || !s.base.is_multiple_of(256)
            || s.waves == 0
            || s.waves > sh::TMPRING_WAVES_MASK
            || wavesize > sh::TMPRING_WAVESIZE_MASK >> sh::TMPRING_WAVESIZE_SHIFT
        {
            return Err(Error::Unsupported("scratch buffer too small or misaligned"));
        }
        w.packet(SET_SH_REG, &[reg(sh::COMPUTE_DISPATCH_SCRATCH_BASE_LO), (s.base >> 8) as u32, (s.base >> 40) as u32])?;
        w.packet(SET_SH_REG, &[reg(sh::COMPUTE_TMPRING_SIZE), s.waves | (wavesize << sh::TMPRING_WAVESIZE_SHIFT)])?;
    }
    let total = desc.group_segment_fixed_size.checked_add(l.dynamic_lds).filter(|&t| t <= MAX_LDS);
    let lds = total.ok_or(Error::Unsupported("LDS over 64 KiB"))?.div_ceil(512);
    let rsrc2 = (desc.compute_pgm_rsrc2 & !sh::RSRC2_LDS_SIZE_MASK) | ((lds << sh::RSRC2_LDS_SIZE_SHIFT) & sh::RSRC2_LDS_SIZE_MASK);
    w.packet(SET_SH_REG, &[reg(sh::COMPUTE_PGM_RSRC1), desc.compute_pgm_rsrc1, rsrc2])?;
    w.packet(SET_SH_REG, &[reg(sh::COMPUTE_PGM_RSRC3), desc.compute_pgm_rsrc3])?;
    w.packet(SET_SH_REG, &[reg(sh::COMPUTE_RESTART_X), 0, 0, 0])?;
    if desc.user_sgprs() == 2 {
        w.packet(SET_SH_REG, &[reg(sh::COMPUTE_USER_DATA_0), l.kernargs as u32, (l.kernargs >> 32) as u32])?;
    }
    w.packet(SET_SH_REG, &[reg(sh::COMPUTE_RESOURCE_LIMITS), 0])?;
    // START_X/Y/Z, NUM_THREAD_X/Y/Z, PIPELINESTAT_ENABLE, PERFCOUNT_ENABLE.
    let [bx, by, bz] = l.block;
    w.packet(SET_SH_REG, &[reg(sh::COMPUTE_START_X), 0, 0, 0, bx, by, bz, 0, 0])?;
    let initiator = sh::COMPUTE_SHADER_EN | sh::FORCE_START_AT_000 | if desc.wave32() { sh::CS_W32_EN } else { 0 };
    let [gx, gy, gz] = l.grid;
    w.packet(DISPATCH_DIRECT, &[gx, gy, gz, initiator])?;
    Ok(w.n)
}

struct Writer<'a> {
    out: &'a mut [u32],
    n: usize,
}

impl Writer<'_> {
    fn packet(&mut self, op: u32, payload: &[u32]) -> Result<(), Error> {
        let need = 1 + payload.len();
        let dst = self.out.get_mut(self.n..self.n + need).ok_or(Error::Segments)?;
        dst[0] = crate::compute::pm4::header(op, payload.len() as u32);
        dst[1..].copy_from_slice(payload);
        self.n += need;
        Ok(())
    }
}
