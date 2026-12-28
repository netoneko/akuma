//! A MessagePack reader over borrowed bytes, enough for an AMDGPU code object's metadata note.
//!
//! No allocation: [`Reader::item`] returns one item at a time, and an array or map arrives as
//! its header ([`Item::Array`], [`Item::Map`] with the element count), its elements following
//! in the stream. [`Reader::skip`] steps over one whole value, nested ones included.
//!
//! Format: the MessagePack specification (msgpack.org, `spec.md`). Every type is decoded;
//! extension and float payloads are returned as bytes and are not interpreted.

/// Why the bytes could not be read.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// The stream ended inside a value.
    Truncated,
    /// A string that is not UTF-8.
    Utf8,
    /// `0xc1`, the one byte the format never uses.
    Reserved,
    /// Nesting deeper than [`MAX_DEPTH`] while skipping.
    TooDeep,
}

/// How deep [`Reader::skip`] follows nested arrays and maps.
pub const MAX_DEPTH: usize = 32;

/// One decoded item.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Item<'a> {
    Nil,
    Bool(bool),
    /// Any non-negative integer.
    UInt(u64),
    /// A negative integer.
    Int(i64),
    /// A float32 or float64, as its big-endian bytes.
    Float(&'a [u8]),
    Str(&'a str),
    Bin(&'a [u8]),
    /// An array header: this many values follow.
    Array(u32),
    /// A map header: this many key/value pairs follow.
    Map(u32),
    /// An extension: its type and payload.
    Ext(i8, &'a [u8]),
}

/// A cursor over MessagePack bytes.
#[derive(Clone, Copy, Debug)]
pub struct Reader<'a> {
    bytes: &'a [u8],
    at: usize,
}

impl<'a> Reader<'a> {
    #[must_use]
    pub const fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, at: 0 }
    }

    /// Bytes consumed so far.
    #[must_use]
    pub const fn position(&self) -> usize {
        self.at
    }

    fn take(&mut self, n: usize) -> Result<&'a [u8], Error> {
        let end = self.at.checked_add(n).ok_or(Error::Truncated)?;
        let s = self.bytes.get(self.at..end).ok_or(Error::Truncated)?;
        self.at = end;
        Ok(s)
    }

    fn be(&mut self, n: usize) -> Result<u64, Error> {
        Ok(self.take(n)?.iter().fold(0u64, |v, &b| (v << 8) | u64::from(b)))
    }

    fn str(&mut self, n: u64) -> Result<Item<'a>, Error> {
        let n = usize::try_from(n).map_err(|_| Error::Truncated)?;
        core::str::from_utf8(self.take(n)?).map(Item::Str).map_err(|_| Error::Utf8)
    }

    fn bin(&mut self, n: u64) -> Result<Item<'a>, Error> {
        let n = usize::try_from(n).map_err(|_| Error::Truncated)?;
        self.take(n).map(Item::Bin)
    }

    fn ext(&mut self, n: u64) -> Result<Item<'a>, Error> {
        let n = usize::try_from(n).map_err(|_| Error::Truncated)?;
        let ty = self.take(1)?[0].cast_signed();
        self.take(n).map(|p| Item::Ext(ty, p))
    }

    /// The next item.
    ///
    /// # Errors
    /// [`Error::Truncated`] at the end of the bytes or inside a value; [`Error::Utf8`];
    /// [`Error::Reserved`].
    pub fn item(&mut self) -> Result<Item<'a>, Error> {
        let b = self.take(1)?[0];
        Ok(match b {
            0x00..=0x7f => Item::UInt(u64::from(b)),
            0x80..=0x8f => Item::Map(u32::from(b & 0x0f)),
            0x90..=0x9f => Item::Array(u32::from(b & 0x0f)),
            0xa0..=0xbf => return self.str(u64::from(b & 0x1f)),
            0xc0 => Item::Nil,
            0xc1 => return Err(Error::Reserved),
            0xc2 => Item::Bool(false),
            0xc3 => Item::Bool(true),
            0xc4 => { let n = self.be(1)?; return self.bin(n) },
            0xc5 => { let n = self.be(2)?; return self.bin(n) },
            0xc6 => { let n = self.be(4)?; return self.bin(n) },
            0xc7 => { let n = self.be(1)?; return self.ext(n) },
            0xc8 => { let n = self.be(2)?; return self.ext(n) },
            0xc9 => { let n = self.be(4)?; return self.ext(n) },
            0xca => Item::Float(self.take(4)?),
            0xcb => Item::Float(self.take(8)?),
            0xcc => Item::UInt(self.be(1)?),
            0xcd => Item::UInt(self.be(2)?),
            0xce => Item::UInt(self.be(4)?),
            0xcf => Item::UInt(self.be(8)?),
            // Signed forms: sign-extend from the encoded width.
            0xd0 => signed(self.be(1)?, 8),
            0xd1 => signed(self.be(2)?, 16),
            0xd2 => signed(self.be(4)?, 32),
            0xd3 => signed(self.be(8)?, 64),
            0xd4 => return self.ext(1),
            0xd5 => return self.ext(2),
            0xd6 => return self.ext(4),
            0xd7 => return self.ext(8),
            0xd8 => return self.ext(16),
            0xd9 => { let n = self.be(1)?; return self.str(n) },
            0xda => { let n = self.be(2)?; return self.str(n) },
            0xdb => { let n = self.be(4)?; return self.str(n) },
            0xdc => Item::Array(self.be(2)? as u32),
            0xdd => Item::Array(self.be(4)? as u32),
            0xde => Item::Map(self.be(2)? as u32),
            0xdf => Item::Map(self.be(4)? as u32),
            0xe0..=0xff => Item::Int(i64::from(b.cast_signed())),
        })
    }

    /// Step over one whole value, the elements of an array or map included.
    ///
    /// # Errors
    /// As [`Reader::item`], and [`Error::TooDeep`].
    pub fn skip(&mut self) -> Result<(), Error> {
        // Values still to read at each open level.
        let mut pending = [0u64; MAX_DEPTH];
        let mut depth = 1;
        pending[0] = 1;
        while depth > 0 {
            if pending[depth - 1] == 0 {
                depth -= 1;
                continue;
            }
            pending[depth - 1] -= 1;
            let inner = match self.item()? {
                Item::Array(n) => u64::from(n),
                Item::Map(n) => 2 * u64::from(n),
                _ => continue,
            };
            if depth == MAX_DEPTH {
                return Err(Error::TooDeep);
            }
            pending[depth] = inner;
            depth += 1;
        }
        Ok(())
    }
}

/// A negative or non-negative value from a two's-complement field `bits` wide.
fn signed(raw: u64, bits: u32) -> Item<'static> {
    let shift = 64 - bits;
    let v = (raw << shift).cast_signed() >> shift;
    u64::try_from(v).map_or(Item::Int(v), Item::UInt)
}
