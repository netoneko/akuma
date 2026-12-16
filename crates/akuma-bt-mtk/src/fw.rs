// SPDX-License-Identifier: ISC
// Copyright (C) 2021 MediaTek Inc.
//
// Adapted from Linux v6.18: drivers/bluetooth/btmtk.c (struct
// btmtk_patch_header, struct btmtk_global_desc, struct btmtk_section_map, the
// MTK_FW_ROM_PATCH_* sizes, btmtk_fw_get_filename) and btmtk.h (the firmware
// names). Rust translation and Akuma integration: the structs became parsers
// over bytes that can fail, and the name is written into a caller's buffer.
//! The MT79xx Bluetooth firmware container (`*_hdr.bin`).
//!
//! ```text
//! 0x00  patch header   32 B  datetime[16] platform[4] hwver swver magic
//! 0x20  global desc    64 B  patch_ver sub_sys feature_opt section_num ...
//! 0x60  section map    64 B  x section_num
//!         +0  sectype  +4 secoffset  +8 secsize
//!         +12 bin_info_spec: dlAddr dlsize seckeyidx alignlen sectype
//!             dlmodecrctype crc reserved[6]
//! ```
//!
//! Each section with a non-zero `dlsize` is sent from file offset
//! `secoffset`; its 52-byte `bin_info_spec` is what the download query sends
//! first.

/// `MTK_FW_ROM_PATCH_HEADER_SIZE`.
pub const HEADER_SIZE: usize = 32;
/// `MTK_FW_ROM_PATCH_GD_SIZE`.
pub const GLOBAL_DESC_SIZE: usize = 64;
/// `MTK_FW_ROM_PATCH_SEC_MAP_SIZE`.
pub const SECTION_MAP_SIZE: usize = 64;
/// `MTK_SEC_MAP_COMMON_SIZE`: `sectype`, `secoffset`, `secsize`.
pub const SECTION_MAP_COMMON: usize = 12;
/// `MTK_SEC_MAP_NEED_SEND_SIZE`: the `bin_info_spec` bytes the query sends.
pub const SECTION_MAP_NEED_SEND: usize = 52;
/// A section is downloaded in WMT commands of at most this many bytes.
pub const CHUNK: usize = 250;

/// More sections than this is taken as a corrupt file, not a big one.
pub const MAX_SECTIONS: u32 = 64;

fn le32(b: &[u8], at: usize) -> u32 {
    u32::from_le_bytes([b[at], b[at + 1], b[at + 2], b[at + 3]])
}

/// The patch header and global descriptor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Header {
    /// Build time, ASCII, NUL-padded.
    pub datetime: [u8; 16],
    pub hw_version: u16,
    pub sw_version: u16,
    pub patch_version: u32,
    pub section_count: u32,
}

impl Header {
    /// Parse the first `HEADER_SIZE + GLOBAL_DESC_SIZE` bytes.
    ///
    /// # Errors
    /// Too short, or an implausible section count.
    pub fn parse(b: &[u8]) -> Result<Self, &'static str> {
        let b = b.get(..HEADER_SIZE + GLOBAL_DESC_SIZE).ok_or("firmware shorter than its header")?;
        let mut datetime = [0u8; 16];
        datetime.copy_from_slice(&b[..16]);
        let g = HEADER_SIZE;
        let section_count = le32(b, g + 12);
        if section_count > MAX_SECTIONS {
            return Err("firmware claims too many sections");
        }
        Ok(Self {
            datetime,
            hw_version: u16::from_le_bytes([b[20], b[21]]),
            sw_version: u16::from_le_bytes([b[22], b[23]]),
            patch_version: le32(b, g),
            section_count,
        })
    }

    /// The build time as text, up to its first NUL.
    #[must_use]
    pub fn datetime_str(&self) -> &str {
        let n = self.datetime.iter().position(|&c| c == 0).unwrap_or(16);
        core::str::from_utf8(&self.datetime[..n]).unwrap_or("?")
    }
}

/// The file offset of section map `i`.
#[must_use]
pub const fn section_map_offset(i: u32) -> usize {
    HEADER_SIZE + GLOBAL_DESC_SIZE + SECTION_MAP_SIZE * i as usize
}

/// One section map entry.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Section {
    /// Where the section's bytes start in the file.
    pub offset: u32,
    /// `bin_info_spec.dlsize`: how many bytes to send (0: nothing to send).
    pub download_size: u32,
    /// `bin_info_spec`'s 52 bytes, sent by the download query.
    pub spec: [u8; SECTION_MAP_NEED_SEND],
}

impl Section {
    /// Parse one 64-byte section map.
    ///
    /// # Errors
    /// Too short.
    pub fn parse(b: &[u8]) -> Result<Self, &'static str> {
        let b = b.get(..SECTION_MAP_SIZE).ok_or("section map truncated")?;
        let mut spec = [0u8; SECTION_MAP_NEED_SEND];
        spec.copy_from_slice(&b[SECTION_MAP_COMMON..SECTION_MAP_COMMON + SECTION_MAP_NEED_SEND]);
        Ok(Self { offset: le32(b, 4), download_size: le32(b, SECTION_MAP_COMMON + 4), spec })
    }

    /// Check the section's bytes lie inside a file of `file_len` bytes.
    ///
    /// # Errors
    /// The section runs past the end of the file.
    pub fn check(&self, file_len: usize) -> Result<(), &'static str> {
        let end = (self.offset as usize).checked_add(self.download_size as usize).ok_or("section overflows")?;
        if end > file_len {
            return Err("section runs past the end of the firmware");
        }
        Ok(())
    }
}

/// The WMT download flag for a chunk: 1 for the first, 3 for the last of
/// several, 2 between. A section of one chunk sends it with flag 1, as
/// `btmtk_setup_firmware_79xx` does.
#[must_use]
pub const fn chunk_flag(first: bool, remaining_after: usize) -> u8 {
    if first {
        1
    } else if remaining_after == 0 {
        3
    } else {
        2
    }
}

/// The firmware file name, as `btmtk_fw_get_filename` builds it.
///
/// For chip `dev_id` at firmware version `fw_version` with `flavor`, written
/// into `out`; `mediatek/mt7925/BT_RAM_CODE_MT7925_1_1_hdr.bin` on yoga7.
pub fn file_name(dev_id: u32, fw_version: u32, flavor: u32, out: &mut [u8; 64]) -> &str {
    let mut w = Writer { buf: out, len: 0 };
    let id = dev_id & 0xffff;
    let n = (fw_version & 0xff) + 1;
    if dev_id == 0x7925 {
        w.s("mediatek/mt");
        w.hex4(id);
        w.s("/BT_RAM_CODE_MT");
        w.hex4(id);
        w.s("_1_");
    } else {
        w.s("mediatek/BT_RAM_CODE_MT");
        w.hex4(id);
        w.s(if dev_id == 0x7961 && flavor != 0 { "_1a_" } else { "_1_" });
    }
    w.hex(n);
    w.s("_hdr.bin");
    let len = w.len;
    core::str::from_utf8(&out[..len]).unwrap_or("")
}

struct Writer<'a> {
    buf: &'a mut [u8; 64],
    len: usize,
}

impl Writer<'_> {
    fn b(&mut self, c: u8) {
        if let Some(d) = self.buf.get_mut(self.len) {
            *d = c;
            self.len += 1;
        }
    }

    fn s(&mut self, s: &str) {
        for c in s.bytes() {
            self.b(c);
        }
    }

    fn digit(v: u32) -> u8 {
        b"0123456789abcdef"[(v & 0xf) as usize]
    }

    fn hex4(&mut self, v: u32) {
        for sh in [12, 8, 4, 0] {
            self.b(Self::digit(v >> sh));
        }
    }

    fn hex(&mut self, v: u32) {
        let mut started = false;
        for sh in (0..8).rev() {
            let d = (v >> (sh * 4)) & 0xf;
            if d != 0 || started || sh == 0 {
                started = true;
                self.b(Self::digit(d));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_match_the_upstream_scheme() {
        let mut b = [0u8; 64];
        assert_eq!(file_name(0x7925, 0, 0, &mut b), "mediatek/mt7925/BT_RAM_CODE_MT7925_1_1_hdr.bin");
        assert_eq!(file_name(0x7961, 1, 1, &mut b), "mediatek/BT_RAM_CODE_MT7961_1a_2_hdr.bin");
        assert_eq!(file_name(0x7922, 0x1f, 0, &mut b), "mediatek/BT_RAM_CODE_MT7922_1_20_hdr.bin");
    }

    #[test]
    fn flags() {
        assert_eq!(chunk_flag(true, 0), 1);
        assert_eq!(chunk_flag(true, 10), 1);
        assert_eq!(chunk_flag(false, 10), 2);
        assert_eq!(chunk_flag(false, 0), 3);
    }

    #[test]
    fn header_and_section_parse() {
        let mut f = [0u8; 96 + 64];
        f[..14].copy_from_slice(b"20250305123456");
        f[20..22].copy_from_slice(&0x8a10u16.to_le_bytes());
        f[22..24].copy_from_slice(&0x8a10u16.to_le_bytes());
        f[32..36].copy_from_slice(&7u32.to_le_bytes());
        f[44..48].copy_from_slice(&1u32.to_le_bytes());
        f[96 + 4..96 + 8].copy_from_slice(&0x1000u32.to_le_bytes());
        f[96 + 16..96 + 20].copy_from_slice(&600u32.to_le_bytes());
        let h = Header::parse(&f).unwrap();
        assert_eq!(h.datetime_str(), "20250305123456");
        assert_eq!((h.hw_version, h.patch_version, h.section_count), (0x8a10, 7, 1));
        let s = Section::parse(&f[section_map_offset(0)..]).unwrap();
        assert_eq!((s.offset, s.download_size), (0x1000, 600));
        assert_eq!(&s.spec[..8], &f[96 + 12..96 + 20]);
        assert!(s.check(0x1000 + 600).is_ok());
        assert!(s.check(0x1000 + 599).is_err());
        f[44..48].copy_from_slice(&(MAX_SECTIONS + 1).to_le_bytes());
        assert!(Header::parse(&f).is_err());
        assert!(Header::parse(&f[..95]).is_err());
    }
}
