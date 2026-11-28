//! The two firmware files and what to send of them.
//!
//! - The **ROM patch** (`WIFI_MT7925_PATCH_MCU_1_1_hdr.bin`): a 96-byte
//!   big-endian header (`struct mt76_connac2_patch_hdr`), then `n_region`
//!   64-byte section descriptors (`struct mt76_connac2_patch_sec`), each
//!   naming a run of the file, the address it goes to and its encryption.
//! - The **RAM code** (`WIFI_RAM_CODE_MT7925_1_1.bin`): the regions back to
//!   back from offset 0, described by a 36-byte little-endian trailer at the
//!   end of the file (`struct mt76_connac2_fw_trailer`) and the 40-byte region
//!   descriptors just before it (`struct mt76_connac2_fw_region`).
//!
//! Nothing here holds a file: every read goes through [`Source`], so the glue
//! can stream from the VFS and the tests from a byte array.

/// Where the firmware bytes come from: a file, read at an offset.
pub trait Source {
    /// The file's length in bytes.
    fn len(&self) -> usize;
    /// Whether the file is empty.
    fn is_empty(&self) -> bool {
        self.len() == 0
    }
    /// Fill `out` from `off`. `false` if the file could not supply it.
    fn read_at(&mut self, off: usize, out: &mut [u8]) -> bool;
}

/// The two file names mt76 asks for (`MT7925_ROM_PATCH`, `MT7925_FIRMWARE_WM`).
pub const PATCH_NAME: &str = "mediatek/mt7925/WIFI_MT7925_PATCH_MCU_1_1_hdr.bin";
pub const RAM_NAME: &str = "mediatek/mt7925/WIFI_RAM_CODE_MT7925_1_1.bin";

/// `max_len` of `mt76_connac2_load_patch` / `..._send_ram_firmware` on PCIe.
pub const CHUNK: usize = 4096;

// `DL_MODE_*`, `DL_CONFIG_ENCRY_MODE_SEL` (`mt76_connac_mcu.h`).
pub const DL_MODE_ENCRYPT: u32 = 1 << 0;
pub const DL_MODE_KEY_IDX: u32 = 0b11 << 1;
pub const DL_MODE_RESET_SEC_IV: u32 = 1 << 3;
pub const DL_CONFIG_ENCRY_MODE_SEL: u32 = 1 << 6;
pub const DL_MODE_NEED_RSP: u32 = 1 << 31;

// `FW_FEATURE_*`.
pub const FW_FEATURE_SET_ENCRYPT: u8 = 1 << 0;
pub const FW_FEATURE_SET_KEY_IDX: u8 = 0b11 << 1;
pub const FW_FEATURE_ENCRY_MODE: u8 = 1 << 4;
pub const FW_FEATURE_OVERRIDE_ADDR: u8 = 1 << 5;
pub const FW_FEATURE_NON_DL: u8 = 1 << 6;

/// `FW_START_OVERRIDE`.
pub const FW_START_OVERRIDE: u32 = 1 << 0;

/// Why a file was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Bad {
    /// Shorter than its own header says.
    Short,
    /// A read through [`Source`] failed.
    Read,
    /// A patch section that is not an `INFO` section (`PATCH_SEC_TYPE_INFO`).
    SectionType,
    /// More regions than this parser keeps.
    TooManyRegions,
    /// A region that runs past the file.
    Bounds,
    /// An encryption type mt76 does not know.
    EncType,
}

/// One run of the file to download: `len` bytes from file offset `off` to
/// chip address `addr`, announced with download mode `mode`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Region {
    pub off: usize,
    pub addr: u32,
    pub len: u32,
    pub mode: u32,
}

/// The most regions either file has (the patch has 2, the RAM code 5).
pub const MAX_REGIONS: usize = 8;

/// What to download of one file, in order.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    pub regions: [Region; MAX_REGIONS],
    pub n: usize,
    /// RAM code only: the `FW_START_REQ` address and option.
    pub start_addr: u32,
    pub start_option: u32,
    /// `build_date` from the header or the trailer (for the log).
    pub build: [u8; 16],
}

impl Plan {
    #[must_use]
    pub fn regions(&self) -> &[Region] {
        &self.regions[..self.n]
    }
    /// Total bytes this plan sends.
    #[must_use]
    pub fn bytes(&self) -> u64 {
        self.regions().iter().map(|r| u64::from(r.len)).sum()
    }
    /// FW_SCATTER chunks this plan sends.
    #[must_use]
    pub fn chunks(&self) -> usize {
        self.regions().iter().map(|r| (r.len as usize).div_ceil(CHUNK)).sum()
    }
}

fn be32(b: &[u8], at: usize) -> u32 {
    u32::from_be_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}
fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// Size of `struct mt76_connac2_patch_hdr` and `..._patch_sec`.
const PATCH_HDR: usize = 96;
const PATCH_SEC: usize = 64;

/// `mt76_connac2_get_data_mode` for the MT7925.
///
/// # Errors
///
/// [`Bad::EncType`] for an encryption type that is not plain, AES or
/// scramble (mt76 logs "Encryption type not support!" and sends it anyway as
/// plain; refusing is the safer reading for a driver that cannot ask anyone).
pub fn patch_mode(sec_key_idx: u32) -> Result<u32, Bad> {
    let mut mode = DL_MODE_NEED_RSP;
    if sec_key_idx == u32::MAX {
        return Ok(mode); // PATCH_SEC_NOT_SUPPORT
    }
    match sec_key_idx >> 24 {
        0 => {}
        1 => {
            mode |= DL_MODE_ENCRYPT;
            mode |= crate::field_prep(DL_MODE_KEY_IDX, sec_key_idx & 0xff) & DL_MODE_KEY_IDX;
            mode |= DL_MODE_RESET_SEC_IV;
        }
        2 => mode |= DL_MODE_ENCRYPT | DL_CONFIG_ENCRY_MODE_SEL | DL_MODE_RESET_SEC_IV,
        _ => return Err(Bad::EncType),
    }
    Ok(mode)
}

/// `mt76_connac_mcu_gen_dl_mode` for the MT7925's WM image.
#[must_use]
pub fn ram_mode(feature_set: u8) -> u32 {
    let mut m = 0;
    if feature_set & FW_FEATURE_SET_ENCRYPT != 0 {
        m |= DL_MODE_ENCRYPT | DL_MODE_RESET_SEC_IV;
    }
    if feature_set & FW_FEATURE_ENCRY_MODE != 0 {
        m |= DL_CONFIG_ENCRY_MODE_SEL;
    }
    m |= crate::field_prep(DL_MODE_KEY_IDX, u32::from((feature_set & FW_FEATURE_SET_KEY_IDX) >> 1));
    m | DL_MODE_NEED_RSP
}

/// Parse the ROM patch: what `mt76_connac2_load_patch` will download.
///
/// # Errors
///
/// As [`Bad`].
pub fn patch_plan(src: &mut impl Source) -> Result<Plan, Bad> {
    let mut hdr = [0u8; PATCH_HDR];
    if src.len() < PATCH_HDR {
        return Err(Bad::Short);
    }
    if !src.read_at(0, &mut hdr) {
        return Err(Bad::Read);
    }
    let n_region = be32(&hdr, 32 + 12) as usize;
    if n_region > MAX_REGIONS {
        return Err(Bad::TooManyRegions);
    }
    let mut plan = Plan::default();
    plan.build.copy_from_slice(&hdr[..16]);
    for (i, slot) in plan.regions.iter_mut().take(n_region).enumerate() {
        let mut s = [0u8; PATCH_SEC];
        let at = PATCH_HDR + i * PATCH_SEC;
        if at + PATCH_SEC > src.len() {
            return Err(Bad::Short);
        }
        if !src.read_at(at, &mut s) {
            return Err(Bad::Read);
        }
        if be32(&s, 0) & 0xffff != 0x2 {
            return Err(Bad::SectionType);
        }
        let off = be32(&s, 4) as usize;
        let addr = be32(&s, 12);
        let len = be32(&s, 16);
        if off.checked_add(len as usize).is_none_or(|end| end > src.len()) {
            return Err(Bad::Bounds);
        }
        *slot = Region { off, addr, len, mode: patch_mode(be32(&s, 20))? };
    }
    plan.n = n_region;
    Ok(plan)
}

/// Size of `struct mt76_connac2_fw_trailer` and `..._fw_region`.
const TRAILER: usize = 36;
const REGION: usize = 40;

/// Parse the RAM code: what `mt76_connac_mcu_send_ram_firmware` will send.
///
/// Regions flagged `FW_FEATURE_NON_DL` skipped, their bytes still
/// counted in the running offset; and the `FW_START_REQ` it ends with.
///
/// # Errors
///
/// As [`Bad`].
pub fn ram_plan(src: &mut impl Source) -> Result<Plan, Bad> {
    let size = src.len();
    if size < TRAILER {
        return Err(Bad::Short);
    }
    let mut t = [0u8; TRAILER];
    if !src.read_at(size - TRAILER, &mut t) {
        return Err(Bad::Read);
    }
    let n_region = t[2] as usize;
    if n_region > MAX_REGIONS {
        return Err(Bad::TooManyRegions);
    }
    if size < TRAILER + n_region * REGION {
        return Err(Bad::Short);
    }
    let mut plan = Plan::default();
    plan.build[..15].copy_from_slice(&t[17..32]);
    let mut offset = 0usize;
    let mut override_addr = 0;
    for i in 0..n_region {
        let mut r = [0u8; REGION];
        if !src.read_at(size - TRAILER - (n_region - i) * REGION, &mut r) {
            return Err(Bad::Read);
        }
        let addr = le32(&r, 16);
        let len = le32(&r, 20);
        let feature_set = r[24];
        if offset.checked_add(len as usize).is_none_or(|end| end > size) {
            return Err(Bad::Bounds);
        }
        if feature_set & FW_FEATURE_NON_DL == 0 {
            if feature_set & FW_FEATURE_OVERRIDE_ADDR != 0 {
                override_addr = addr;
            }
            plan.regions[plan.n] = Region { off: offset, addr, len, mode: ram_mode(feature_set) };
            plan.n += 1;
        }
        offset += len as usize;
    }
    plan.start_addr = override_addr;
    plan.start_option = if override_addr != 0 { FW_START_OVERRIDE } else { 0 };
    Ok(plan)
}

/// `mt76_connac_mcu_init_download`'s choice of command for the MT7925:
/// `PATCH_START_REQ` for the two patch addresses, `TARGET_ADDRESS_LEN_REQ`
/// otherwise.
#[must_use]
pub const fn is_patch_addr(addr: u32) -> bool {
    addr == 0x0090_0000 || addr == 0xe000_2800 || addr == 0x0020_0000
}

#[cfg(test)]
mod tests {
    extern crate std;
    use std::vec;
    use std::vec::Vec;

    use super::*;

    pub struct Bytes(pub Vec<u8>);
    impl Source for Bytes {
        fn len(&self) -> usize {
            self.0.len()
        }
        fn read_at(&mut self, off: usize, out: &mut [u8]) -> bool {
            match self.0.get(off..off + out.len()) {
                Some(s) => {
                    out.copy_from_slice(s);
                    true
                }
                None => false,
            }
        }
    }

    /// A patch shaped like yoga7's (`20260605184651a`): two AES sections
    /// with key 0 at 0x900000 and 0xe0002800.
    fn yoga_patch() -> Vec<u8> {
        let mut f = vec![0u8; 0x9a20 + 0x26bc0];
        f[..16].copy_from_slice(b"20260605184651a\n");
        f[32 + 12..32 + 16].copy_from_slice(&2u32.to_be_bytes());
        for (i, (offs, addr, len)) in [(0xe0u32, 0x90_0000u32, 0x9940u32), (0x9a20, 0xe000_2800, 0x26bc0)].into_iter().enumerate() {
            let s = PATCH_HDR + i * PATCH_SEC;
            f[s..s + 4].copy_from_slice(&0x30002u32.to_be_bytes());
            f[s + 4..s + 8].copy_from_slice(&offs.to_be_bytes());
            f[s + 8..s + 12].copy_from_slice(&len.to_be_bytes());
            f[s + 12..s + 16].copy_from_slice(&addr.to_be_bytes());
            f[s + 16..s + 20].copy_from_slice(&len.to_be_bytes());
            f[s + 20..s + 24].copy_from_slice(&0x0100_0000u32.to_be_bytes());
        }
        f
    }

    #[test]
    fn patch_plan_is_what_the_trace_sent() {
        let p = patch_plan(&mut Bytes(yoga_patch())).unwrap();
        assert_eq!(p.n, 2);
        // The recorded PATCH_START_REQ bodies: addr, len, mode 0x80000009.
        assert_eq!(p.regions[0], Region { off: 0xe0, addr: 0x90_0000, len: 0x9940, mode: 0x8000_0009 });
        assert_eq!(p.regions[1], Region { off: 0x9a20, addr: 0xe000_2800, len: 0x26bc0, mode: 0x8000_0009 });
        assert_eq!(&p.build[..15], b"20260605184651a");
    }

    #[test]
    fn patch_modes() {
        assert_eq!(patch_mode(u32::MAX), Ok(DL_MODE_NEED_RSP));
        assert_eq!(patch_mode(0), Ok(DL_MODE_NEED_RSP));
        assert_eq!(patch_mode(0x0100_0002), Ok(0x8000_000d), "AES with key 2");
        assert_eq!(patch_mode(0x0200_0000), Ok(0x8000_0049), "scramble");
        assert_eq!(patch_mode(0x0300_0000), Err(Bad::EncType));
    }

    #[test]
    fn a_section_past_the_end_is_refused() {
        let mut f = yoga_patch();
        f.truncate(0x9a20 + 0x100);
        assert_eq!(patch_plan(&mut Bytes(f)), Err(Bad::Bounds));
        assert_eq!(patch_plan(&mut Bytes(vec![0; 10])), Err(Bad::Short));
    }

    /// RAM code shaped like yoga7's: five regions, the first overriding the
    /// start address, the last (the CLC table) not downloaded.
    fn yoga_ram() -> Vec<u8> {
        let regions: [(u32, u32, u8, u8); 5] = [
            (0x90_d000, 0x12d90, 0x21, 0),
            (0x221_2800, 0x5d7d0, 0x01, 0),
            (0x40_4000, 0x7fd0, 0x01, 0),
            (0xe002_9400, 0x8ebd0, 0x01, 0),
            (0, 0x2b360, 0x40, 2),
        ];
        let body: usize = regions.iter().map(|r| r.1 as usize).sum();
        let mut f = vec![0u8; body + 5 * REGION + TRAILER];
        for (i, (addr, len, fs, typ)) in regions.into_iter().enumerate() {
            let r = body + i * REGION;
            f[r + 16..r + 20].copy_from_slice(&addr.to_le_bytes());
            f[r + 20..r + 24].copy_from_slice(&len.to_le_bytes());
            f[r + 24] = fs;
            f[r + 25] = typ;
        }
        let t = body + 5 * REGION;
        f[t] = 24;
        f[t + 2] = 5;
        f[t + 17..t + 31].copy_from_slice(b"20260605184805");
        f
    }

    #[test]
    fn ram_plan_is_what_the_trace_sent() {
        let p = ram_plan(&mut Bytes(yoga_ram())).unwrap();
        assert_eq!(p.n, 4, "the CLC region is not downloaded");
        let want = [
            (0x0, 0x90_d000, 0x12d90),
            (0x12d90, 0x221_2800, 0x5d7d0),
            (0x70560, 0x40_4000, 0x7fd0),
            (0x78530, 0xe002_9400, 0x8ebd0),
        ];
        for (r, (off, addr, len)) in p.regions().iter().zip(want) {
            assert_eq!((r.off, r.addr, r.len, r.mode), (off, addr, len, 0x8000_0009));
        }
        assert_eq!((p.start_addr, p.start_option), (0x90_d000, FW_START_OVERRIDE));
        // Both files together: the 313 chunks / 1 275 392 bytes of ring 16.
        let patch = patch_plan(&mut Bytes(yoga_patch())).unwrap();
        assert_eq!(p.chunks() + patch.chunks(), 313);
        assert_eq!(p.bytes() + patch.bytes(), 1_275_392);
    }

    #[test]
    fn init_download_picks_patch_start_for_the_patch_addresses() {
        assert!(is_patch_addr(0x90_0000));
        assert!(is_patch_addr(0xe000_2800));
        assert!(!is_patch_addr(0x90_d000));
    }
}
