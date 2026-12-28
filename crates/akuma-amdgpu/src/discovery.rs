//! The IP discovery table: where each of the GPU's IP blocks keeps its registers.
//!
//! The firmware leaves a copy at the top of VRAM (the last 64 KiB, the table itself is
//! 10 KiB). It lists every IP block — hardware id, instance, version — with the dword
//! base of each of its register segments. A register named in AMD's headers as
//! "segment `s`, offset `o`" lives at dword `bases[s] + o` of the register BAR.
//!
//! Layouts from AMD's `include/discovery.h` (MIT, via OpenBSD's import): `binary_header`,
//! `ip_discovery_header` (version 4: optional 64-bit bases), `die_header`, `ip_v4`.

/// `binary_header.binary_signature`.
pub const BINARY_SIGNATURE: u32 = 0x2821_1407;
/// `ip_discovery_header.signature`, "IPDS".
pub const IP_DISCOVERY_SIGNATURE: u32 = 0x5344_5049;
/// Offset of the table from the end of VRAM.
pub const OFFSET_FROM_TOP: u64 = 64 << 10;
/// The table's size: what a caller reads.
pub const TABLE_BYTES: usize = 10 << 10;
/// The most register segments one IP lists that this parser keeps.
pub const MAX_BASES: usize = 8;

/// Hardware ids (`soc15_hw_ip.h` names) of the blocks this driver touches.
pub mod hw_id {
    pub const MP1: u16 = 1;
    pub const GC: u16 = 11;
    pub const MMHUB: u16 = 34;
    pub const ATHUB: u16 = 35;
    pub const OSSSYS: u16 = 40;
    pub const HDP: u16 = 41;
    pub const SDMA0: u16 = 42;
    pub const NBIF: u16 = 108;
    pub const MP0: u16 = 255;
}

/// One IP block instance.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Ip {
    pub hw_id: u16,
    pub instance: u8,
    pub major: u8,
    pub minor: u8,
    pub revision: u8,
    /// Dword bases of the register segments; `count` of them are meaningful.
    pub bases: [u32; MAX_BASES],
    pub count: u8,
}

impl Ip {
    /// The dword index of register `offset` in segment `segment`, if the segment exists.
    #[must_use]
    pub fn reg(&self, segment: usize, offset: u32) -> Option<u32> {
        (segment < usize::from(self.count)).then(|| self.bases[segment] + offset)
    }
}

/// Why a table was refused.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Error {
    /// The bytes end before a structure the headers point at.
    Short,
    /// `binary_header` signature is not [`BINARY_SIGNATURE`].
    BadBinarySignature(u32),
    /// The IP-discovery table's signature is not [`IP_DISCOVERY_SIGNATURE`].
    BadTableSignature(u32),
    /// A 64-bit base address does not fit the 32-bit dword index this driver uses.
    BaseTooLarge,
}

fn u16_at(b: &[u8], at: usize) -> Result<u16, Error> {
    b.get(at..at + 2).map(|s| u16::from_le_bytes([s[0], s[1]])).ok_or(Error::Short)
}

fn u32_at(b: &[u8], at: usize) -> Result<u32, Error> {
    b.get(at..at + 4).map(|s| u32::from_le_bytes([s[0], s[1], s[2], s[3]])).ok_or(Error::Short)
}

/// `binary_header`: signature at 0, then `table_list[6]` of 8-byte `table_info` at 12;
/// `table_info.offset` (u16) is its first field. Table 0 is `IP_DISCOVERY`.
const TABLE_LIST: usize = 12;
/// `ip_discovery_header`: `num_dies` at 12, `die_info[16]` (u16 id, u16 offset) at 14,
/// then the version-4 flag byte at 78 (bit 0: 64-bit bases).
const NUM_DIES: usize = 12;
const DIE_INFO: usize = 14;
const MAX_DIES: usize = 16;
const FLAGS_V4: usize = 78;

/// Call `f` for every IP instance in `table`, in table order.
///
/// # Errors
/// A bad signature, a truncated table or a base address over 32 bits.
pub fn for_each_ip(table: &[u8], mut f: impl FnMut(&Ip)) -> Result<(), Error> {
    let sig = u32_at(table, 0)?;
    if sig != BINARY_SIGNATURE {
        return Err(Error::BadBinarySignature(sig));
    }
    let ipd = usize::from(u16_at(table, TABLE_LIST)?);
    let sig = u32_at(table, ipd)?;
    if sig != IP_DISCOVERY_SIGNATURE {
        return Err(Error::BadTableSignature(sig));
    }
    let version = u16_at(table, ipd + 4)?;
    let wide = version >= 4 && table.get(ipd + FLAGS_V4).ok_or(Error::Short)? & 1 != 0;
    let dies = usize::from(u16_at(table, ipd + NUM_DIES)?).min(MAX_DIES);
    for die in 0..dies {
        let die_off = usize::from(u16_at(table, ipd + DIE_INFO + die * 4 + 2)?);
        let num_ips = u16_at(table, die_off + 2)?;
        let mut at = die_off + 4;
        for _ in 0..num_ips {
            let n = *table.get(at + 3).ok_or(Error::Short)?;
            let mut ip = Ip {
                hw_id: u16_at(table, at)?,
                instance: *table.get(at + 2).ok_or(Error::Short)?,
                major: *table.get(at + 4).ok_or(Error::Short)?,
                minor: *table.get(at + 5).ok_or(Error::Short)?,
                revision: *table.get(at + 6).ok_or(Error::Short)?,
                bases: [0; MAX_BASES],
                count: n.min(MAX_BASES as u8),
            };
            let width = if wide { 8 } else { 4 };
            for i in 0..usize::from(n) {
                let lo = u32_at(table, at + 8 + i * width)?;
                if wide && u32_at(table, at + 8 + i * width + 4)? != 0 {
                    return Err(Error::BaseTooLarge);
                }
                if let Some(slot) = ip.bases.get_mut(i) {
                    *slot = lo;
                }
            }
            f(&ip);
            at += 8 + usize::from(n) * width;
        }
    }
    Ok(())
}

/// The first instance `instance` of hardware block `hw_id`.
///
/// # Errors
/// As [`for_each_ip`].
pub fn find(table: &[u8], hw_id: u16, instance: u8) -> Result<Option<Ip>, Error> {
    let mut found = None;
    for_each_ip(table, |ip| {
        if found.is_none() && ip.hw_id == hw_id && ip.instance == instance {
            found = Some(*ip);
        }
    })?;
    Ok(found)
}
