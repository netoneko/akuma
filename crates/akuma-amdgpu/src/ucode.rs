//! Firmware files (linux-firmware's `amdgpu/*.bin`) cut into the pieces the PSP loads.
//!
//! Every file starts with `common_firmware_header`; a per-kind header follows. Which
//! pieces a file holds, where each starts and how long it is, and the PSP's type number
//! for each, follow AMD's `amdgpu_ucode.h` (layouts), `amdgpu_ucode.c`
//! (`amdgpu_ucode_init_single_fw`: slicing), `amdgpu_rlc.c` (which RLC pieces exist),
//! `gfx_v11_0.c` (which files GC 11 loads) and `amdgpu_psp.c` (`psp_get_fw_type`), all
//! MIT, via OpenBSD's import.
//!
//! The order of [`gc11_load_list`] is the order of `enum AMDGPU_UCODE_ID`, which is the
//! order `psp_load_non_psp_fw` walks; `AUTOLOAD_RLC` follows the last piece (RLC_G).

/// The PSP's `psp_gfx_fw_type` numbers for the pieces GC 11 (non-RS64) loads.
pub mod fw_type {
    pub const CP_ME: u32 = 1;
    pub const CP_PFP: u32 = 2;
    pub const CP_MEC: u32 = 4;
    pub const RLC_V: u32 = 7;
    pub const RLC_G: u32 = 8;
    pub const RLC_RESTORE_LIST_GPM_MEM: u32 = 20;
    pub const RLC_RESTORE_LIST_SRM_MEM: u32 = 21;
    pub const RLC_RESTORE_LIST_SRM_CNTL: u32 = 22;
    pub const RLC_P: u32 = 25;
    pub const RLC_IRAM: u32 = 26;
    pub const RLC_DRAM_BOOT: u32 = 48;
    pub const IMU_I: u32 = 68;
    pub const IMU_D: u32 = 69;
    pub const SDMA_UCODE_TH0: u32 = 71;
    pub const SDMA_UCODE_TH1: u32 = 72;
}

/// One piece of firmware for `LOAD_IP_FW`.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Piece<'a> {
    pub name: &'static str,
    pub fw_type: u32,
    pub bytes: &'a [u8],
}

/// Why a file was refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// A header or a piece runs past the end of the file.
    Short(&'static str),
    /// The header version is not one this parser knows for that kind of file.
    Version { file: &'static str, major: u16, minor: u16 },
}

/// `common_firmware_header` (32 bytes; the per-kind fields start at 32).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Common {
    pub size_bytes: u32,
    pub header_size_bytes: u32,
    pub header_major: u16,
    pub header_minor: u16,
    pub ucode_version: u32,
    pub ucode_size_bytes: u32,
    pub ucode_array_offset_bytes: u32,
}

fn u16_at(b: &[u8], at: usize, file: &'static str) -> Result<u16, Error> {
    b.get(at..at + 2).map(|s| u16::from_le_bytes([s[0], s[1]])).ok_or(Error::Short(file))
}

fn u32_at(b: &[u8], at: usize, file: &'static str) -> Result<u32, Error> {
    b.get(at..at + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]])).ok_or(Error::Short(file))
}

fn slice<'a>(b: &'a [u8], off: u32, len: u32, file: &'static str) -> Result<&'a [u8], Error> {
    let (off, len) = (off as usize, len as usize);
    b.get(off..off.checked_add(len).ok_or(Error::Short(file))?).ok_or(Error::Short(file))
}

/// Parse the common header.
///
/// # Errors
/// A file shorter than the header.
pub fn common(b: &[u8], file: &'static str) -> Result<Common, Error> {
    Ok(Common {
        size_bytes: u32_at(b, 0, file)?,
        header_size_bytes: u32_at(b, 4, file)?,
        header_major: u16_at(b, 8, file)?,
        header_minor: u16_at(b, 10, file)?,
        ucode_version: u32_at(b, 16, file)?,
        ucode_size_bytes: u32_at(b, 20, file)?,
        ucode_array_offset_bytes: u32_at(b, 24, file)?,
    })
}

fn need(c: &Common, file: &'static str, major: u16, minor: Option<u16>) -> Result<(), Error> {
    if c.header_major == major && minor.is_none_or(|m| c.header_minor == m) {
        Ok(())
    } else {
        Err(Error::Version { file, major: c.header_major, minor: c.header_minor })
    }
}

/// The whole ucode array: PFP and ME (`default:` in `amdgpu_ucode_init_single_fw`).
fn whole<'a>(b: &'a [u8], file: &'static str, name: &'static str, fw_type: u32) -> Result<Piece<'a>, Error> {
    let c = common(b, file)?;
    need(&c, file, 1, Some(0))?;
    Ok(Piece { name, fw_type, bytes: slice(b, c.ucode_array_offset_bytes, c.ucode_size_bytes, file)? })
}

/// `gfx_firmware_header_v1_0` MEC: the ucode less its jump table (`jt_size` dwords at 40),
/// which PSP autoload does not take (`fw_load_skip_check`).
fn mec(b: &[u8]) -> Result<Piece<'_>, Error> {
    const F: &str = "mec";
    let c = common(b, F)?;
    need(&c, F, 1, Some(0))?;
    let jt_size = u32_at(b, 40, F)?;
    let len = c.ucode_size_bytes.checked_sub(jt_size * 4).ok_or(Error::Short(F))?;
    Ok(Piece { name: "CP_MEC", fw_type: fw_type::CP_MEC, bytes: slice(b, c.ucode_array_offset_bytes, len, F)? })
}

/// `sdma_firmware_header_v2_0`: context thread (TH0) from the ucode array,
/// `ctx_ucode_size_bytes` at 36; control thread (TH1) at `ctl_ucode_offset` (48),
/// `ctl_ucode_size_bytes` (52).
fn sdma_v2(b: &[u8]) -> Result<[Piece<'_>; 2], Error> {
    const F: &str = "sdma";
    let c = common(b, F)?;
    need(&c, F, 2, Some(0))?;
    let ctx = slice(b, c.ucode_array_offset_bytes, u32_at(b, 36, F)?, F)?;
    let ctl = slice(b, u32_at(b, 48, F)?, u32_at(b, 52, F)?, F)?;
    Ok([
        Piece { name: "SDMA_TH0", fw_type: fw_type::SDMA_UCODE_TH0, bytes: ctx },
        Piece { name: "SDMA_TH1", fw_type: fw_type::SDMA_UCODE_TH1, bytes: ctl },
    ])
}

/// `imu_firmware_header_v1_0`: IRAM (`imu_iram_ucode_size_bytes` at 32) from the ucode
/// array, DRAM (`imu_dram_ucode_size_bytes` at 40) straight after it.
fn imu(b: &[u8]) -> Result<[Piece<'_>; 2], Error> {
    const F: &str = "imu";
    let c = common(b, F)?;
    need(&c, F, 1, Some(0))?;
    let iram = u32_at(b, 32, F)?;
    let dram = u32_at(b, 40, F)?;
    let i_off = c.ucode_array_offset_bytes;
    Ok([
        Piece { name: "IMU_I", fw_type: fw_type::IMU_I, bytes: slice(b, i_off, iram, F)? },
        Piece { name: "IMU_D", fw_type: fw_type::IMU_D, bytes: slice(b, i_off + iram, dram, F)? },
    ])
}

/// `rlc_firmware_header_v2_x` field offsets (bytes from the start of the file):
/// v2_1's save/restore lists, v2_2's IRAM/DRAM, v2_3's RLCP/RLCV, as (size, offset) pairs.
/// v2_0 is the common header plus 18 dwords (ends at 104); v2_1 adds 13 (156), v2_2 4 (172),
/// v2_3 8 (204, the yoga7's `gc_11_5_3_rlc.bin` header size).
const RLC_SRLC: (usize, usize) = (116, 120);
const RLC_SRLG: (usize, usize) = (132, 136);
const RLC_SRLS: (usize, usize) = (148, 152);
const RLC_IRAM: (usize, usize) = (156, 160);
const RLC_DRAM: (usize, usize) = (164, 168);
const RLC_P: (usize, usize) = (180, 184);
const RLC_V: (usize, usize) = (196, 200);

/// The RLC file's pieces in `AMDGPU_UCODE_ID` order, RLC_G last; a piece whose size is 0
/// is absent (as in `amdgpu_rlc.c`). Up to eight.
fn rlc<'a>(b: &'a [u8], out: &mut [Option<Piece<'a>>; 8]) -> Result<(), Error> {
    const F: &str = "rlc";
    let c = common(b, F)?;
    need(&c, F, 2, None)?;
    let minor = c.header_minor;
    let mut parts: [(&'static str, u32, (usize, usize), u16); 7] = [
        ("RLC_RESTORE_LIST_CNTL", fw_type::RLC_RESTORE_LIST_SRM_CNTL, RLC_SRLC, 1),
        ("RLC_RESTORE_LIST_GPM", fw_type::RLC_RESTORE_LIST_GPM_MEM, RLC_SRLG, 1),
        ("RLC_RESTORE_LIST_SRM", fw_type::RLC_RESTORE_LIST_SRM_MEM, RLC_SRLS, 1),
        ("RLC_IRAM", fw_type::RLC_IRAM, RLC_IRAM, 2),
        ("RLC_DRAM", fw_type::RLC_DRAM_BOOT, RLC_DRAM, 2),
        ("RLC_P", fw_type::RLC_P, RLC_P, 3),
        ("RLC_V", fw_type::RLC_V, RLC_V, 3),
    ];
    let mut n = 0;
    for (name, ty, (size_at, off_at), since) in &mut parts {
        // v2_3 and v2_4 differ after RLC_V; this parser stops at v2_3's fields.
        if minor < *since || (*since == 3 && minor != 3) {
            continue;
        }
        let size = u32_at(b, *size_at, F)?;
        if size == 0 {
            continue;
        }
        out[n] = Some(Piece { name, fw_type: *ty, bytes: slice(b, u32_at(b, *off_at, F)?, size, F)? });
        n += 1;
    }
    out[n] = Some(Piece {
        name: "RLC_G",
        fw_type: fw_type::RLC_G,
        bytes: slice(b, c.ucode_array_offset_bytes, c.ucode_size_bytes, F)?,
    });
    Ok(())
}

/// The firmware files a GC 11 (non-RS64) part with SDMA 6 loads through the PSP.
#[derive(Clone, Copy)]
pub struct Gc11Files<'a> {
    pub sdma: &'a [u8],
    pub pfp: &'a [u8],
    pub me: &'a [u8],
    pub mec: &'a [u8],
    pub imu: &'a [u8],
    pub rlc: &'a [u8],
}

/// The most pieces [`gc11_load_list`] yields.
pub const GC11_MAX_PIECES: usize = 2 + 3 + 2 + 8;

/// Every piece, in the order `psp_load_non_psp_fw` loads them: SDMA TH0/TH1, PFP, ME, MEC,
/// IMU I/D, then the RLC pieces ending with RLC_G. `AUTOLOAD_RLC` follows.
///
/// # Errors
/// A file with an unexpected header version, or one whose pieces run past its end.
pub fn gc11_load_list<'a>(f: &Gc11Files<'a>) -> Result<([Option<Piece<'a>>; GC11_MAX_PIECES], usize), Error> {
    let mut list = [None; GC11_MAX_PIECES];
    let mut n = 0;
    let mut push = |p: Piece<'a>| {
        list[n] = Some(p);
        n += 1;
    };
    for p in sdma_v2(f.sdma)? {
        push(p);
    }
    push(whole(f.pfp, "pfp", "CP_PFP", fw_type::CP_PFP)?);
    push(whole(f.me, "me", "CP_ME", fw_type::CP_ME)?);
    push(mec(f.mec)?);
    for p in imu(f.imu)? {
        push(p);
    }
    let mut r = [None; 8];
    rlc(f.rlc, &mut r)?;
    for p in r.into_iter().flatten() {
        push(p);
    }
    Ok((list, n))
}
