//! What a HIP-built binary says about its GPU kernels: the offload bundle that carries the code
//! object, the code object's `amdhsa.kernels` metadata, and the hidden kernel arguments a
//! launcher writes.
//!
//! - **Offload bundle.** A HIP object's `.hip_fatbin` section is a `__CLANG_OFFLOAD_BUNDLE__`:
//!   the magic, an entry count, then per entry its offset, size and target id
//!   (`hipv4-amdgcn-amd-amdhsa--gfx1153`). Format: clang's `ClangOffloadBundler` documentation
//!   (LLVM, Apache-2.0 WITH LLVM-exception). Compressed bundles (`CCOB`) are refused: build
//!   without `--offload-compress`.
//! - **Metadata.** The code object's `NT_AMDGPU_METADATA` note (owner `AMDGPU`, type 32) is a
//!   MessagePack map; `amdhsa.kernels` lists each kernel's name, descriptor symbol, kernarg
//!   segment size and its arguments (offset, size, `.value_kind`). Layout: LLVM's
//!   `AMDGPUUsage`, "Code Object V5 Metadata".
//! - **Hidden arguments.** After a kernel's own arguments come the ones its code reads from
//!   the kernarg segment but no caller passes: block counts, group sizes, remainders, global
//!   offsets, the grid's dimension count. In HIP `blockDim` and `gridDim` are read from these,
//!   so a launch that leaves them zero computes wrong results without faulting. [`fill_hidden`]
//!   writes them from the launch; it refuses the ones that name a runtime service this driver
//!   does not provide (`printf`'s hostcall buffer, the device heap, queue pointers).

use crate::msgpack::{self, Item, Reader};

/// Why a bundle, a metadata note or a launch was refused.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// Not a `__CLANG_OFFLOAD_BUNDLE__`.
    NotBundle,
    /// A compressed (`CCOB`) bundle.
    Compressed,
    /// An entry whose offset or size lies outside the bundle.
    BadEntry,
    /// Not an ELF, or its program headers lie outside the image.
    NotElf,
    /// No `NT_AMDGPU_METADATA` note.
    NoMetadata,
    /// The note is not the expected MessagePack shape (the key named).
    BadMetadata(&'static str),
    Msgpack(msgpack::Error),
    /// A hidden argument this driver cannot supply (its `.value_kind`).
    Unsupported(Hidden),
    /// The kernarg buffer is shorter than the kernel's segment.
    Kernargs,
}

impl From<msgpack::Error> for Error {
    fn from(e: msgpack::Error) -> Self {
        Self::Msgpack(e)
    }
}

const BUNDLE_MAGIC: &[u8; 24] = b"__CLANG_OFFLOAD_BUNDLE__";
const COMPRESSED_MAGIC: &[u8; 4] = b"CCOB";

/// Is `id` the HIP bundle entry for `gpu`? Compared without building a string.
///
/// Two offload kinds name a HIP code object: `hipv4` (what AMD's ROCm clang writes:
/// `hipv4-amdgcn-amd-amdhsa--gfx1153`) and `hip` (upstream clang 23, Alpine's:
/// `hip-amdgcn-amd-amdhsa--gfx1153`). Which code object version it is, is the code object's
/// own business (its ELF header and metadata note), so both are accepted. A target id with
/// feature settings (`gfx1153:xnack+`) is not this GPU's plain target and does not match.
#[must_use]
pub fn is_hip_target(id: &str, gpu: &str) -> bool {
    ["hipv4-amdgcn-amd-amdhsa--", "hip-amdgcn-amd-amdhsa--"]
        .iter()
        .any(|kind| id.strip_prefix(kind).is_some_and(|rest| rest == gpu))
}

fn u32_at(b: &[u8], at: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(at..at.checked_add(4)?)?.try_into().ok()?))
}
fn u64_at(b: &[u8], at: usize) -> Option<u64> {
    Some(u64::from_le_bytes(b.get(at..at.checked_add(8)?)?.try_into().ok()?))
}

/// The entries of an offload bundle, as `(target id, bytes)`.
///
/// # Errors
/// Not a bundle, compressed, or an entry outside it.
pub fn bundle_entries(bundle: &[u8]) -> Result<BundleEntries<'_>, Error> {
    if bundle.starts_with(COMPRESSED_MAGIC) {
        return Err(Error::Compressed);
    }
    if !bundle.starts_with(BUNDLE_MAGIC) {
        return Err(Error::NotBundle);
    }
    let count = u64_at(bundle, 24).ok_or(Error::NotBundle)?;
    Ok(BundleEntries { bundle, at: 32, left: count })
}

/// The bytes of the entry for `gpu` (`gfx1153`).
///
/// # Errors
/// As [`bundle_entries`]; `Ok(None)` when no entry is for `gpu`.
pub fn bundle_code_object<'a>(bundle: &'a [u8], gpu: &str) -> Result<Option<&'a [u8]>, Error> {
    for e in bundle_entries(bundle)? {
        let (id, bytes) = e?;
        if is_hip_target(id, gpu) {
            return Ok(Some(bytes));
        }
    }
    Ok(None)
}

/// Iterator over a bundle's entries.
pub struct BundleEntries<'a> {
    bundle: &'a [u8],
    at: usize,
    left: u64,
}

impl<'a> Iterator for BundleEntries<'a> {
    type Item = Result<(&'a str, &'a [u8]), Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.left == 0 {
            return None;
        }
        self.left -= 1;
        let entry = || -> Option<(&'a str, &'a [u8], usize)> {
            let b = self.bundle;
            let off = usize::try_from(u64_at(b, self.at)?).ok()?;
            let size = usize::try_from(u64_at(b, self.at + 8)?).ok()?;
            let idlen = usize::try_from(u64_at(b, self.at + 16)?).ok()?;
            let id_at = self.at + 24;
            let id = core::str::from_utf8(b.get(id_at..id_at.checked_add(idlen)?)?).ok()?;
            let bytes = b.get(off..off.checked_add(size)?)?;
            Some((id, bytes, id_at + idlen))
        };
        let Some((id, bytes, next)) = entry() else {
            self.left = 0;
            return Some(Err(Error::BadEntry));
        };
        self.at = next;
        Some(Ok((id, bytes)))
    }
}

const PT_NOTE: u32 = 4;
const NT_AMDGPU_METADATA: u32 = 32;

/// The MessagePack bytes of a code object's `NT_AMDGPU_METADATA` note.
///
/// # Errors
/// Not an ELF, or no such note.
pub fn metadata_note(image: &[u8]) -> Result<&[u8], Error> {
    if image.get(..4) != Some(b"\x7fELF".as_slice()) || image.get(4) != Some(&2) {
        return Err(Error::NotElf);
    }
    let phoff = usize::try_from(u64_at(image, 0x20).ok_or(Error::NotElf)?).map_err(|_| Error::NotElf)?;
    let phentsize = usize::from(u16::from_le_bytes(image.get(0x36..0x38).ok_or(Error::NotElf)?.try_into().map_err(|_| Error::NotElf)?));
    let phnum = usize::from(u16::from_le_bytes(image.get(0x38..0x3a).ok_or(Error::NotElf)?.try_into().map_err(|_| Error::NotElf)?));
    for i in 0..phnum {
        let ph = phoff + i * phentsize;
        if u32_at(image, ph).ok_or(Error::NotElf)? != PT_NOTE {
            continue;
        }
        let off = usize::try_from(u64_at(image, ph + 8).ok_or(Error::NotElf)?).map_err(|_| Error::NotElf)?;
        let size = usize::try_from(u64_at(image, ph + 32).ok_or(Error::NotElf)?).map_err(|_| Error::NotElf)?;
        let notes = image.get(off..off.checked_add(size).ok_or(Error::NotElf)?).ok_or(Error::NotElf)?;
        if let Some(desc) = find_note(notes) {
            return Ok(desc);
        }
    }
    Err(Error::NoMetadata)
}

/// The descriptor of the `AMDGPU` note of type `NT_AMDGPU_METADATA` in a run of notes (each
/// name and descriptor padded to 4 bytes).
fn find_note(mut notes: &[u8]) -> Option<&[u8]> {
    while notes.len() >= 12 {
        let namesz = u32_at(notes, 0)? as usize;
        let descsz = u32_at(notes, 4)? as usize;
        let ty = u32_at(notes, 8)?;
        let name = notes.get(12..12 + namesz)?;
        let desc_at = 12 + namesz.next_multiple_of(4);
        let desc = notes.get(desc_at..desc_at + descsz)?;
        if ty == NT_AMDGPU_METADATA && name == b"AMDGPU\0" {
            return Some(desc);
        }
        notes = notes.get(desc_at + descsz.next_multiple_of(4)..)?;
    }
    None
}

/// What one kernel argument is (`.value_kind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    ByValue,
    GlobalBuffer,
    DynamicSharedPointer,
    Image,
    Sampler,
    Pipe,
    Queue,
    Hidden(Hidden),
    /// A kind this parser does not know.
    Other,
}

/// The hidden argument kinds of code object v5.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Hidden {
    BlockCount(u8),
    GroupSize(u8),
    Remainder(u8),
    GlobalOffset(u8),
    GridDims,
    DynamicLdsSize,
    /// `hidden_none`: padding, left zero.
    None,
    /// `hidden_private_base` / `hidden_shared_base`: apertures, not used on GFX9 and later.
    Aperture,
    PrintfBuffer,
    HostcallBuffer,
    HeapV1,
    DefaultQueue,
    CompletionAction,
    MultigridSyncArg,
    QueuePtr,
    /// Another `hidden_*` kind.
    Other,
}

fn kind(name: &str) -> Kind {
    let axis = |s: &str| match s {
        "x" => Some(0u8),
        "y" => Some(1),
        "z" => Some(2),
        _ => None,
    };
    let Some(h) = name.strip_prefix("hidden_") else {
        return match name {
            "by_value" => Kind::ByValue,
            "global_buffer" => Kind::GlobalBuffer,
            "dynamic_shared_pointer" => Kind::DynamicSharedPointer,
            "image" => Kind::Image,
            "sampler" => Kind::Sampler,
            "pipe" => Kind::Pipe,
            "queue" => Kind::Queue,
            _ => Kind::Other,
        };
    };
    let per_axis = |prefix: &str, make: fn(u8) -> Hidden| h.strip_prefix(prefix).and_then(axis).map(make);
    Kind::Hidden(
        per_axis("block_count_", Hidden::BlockCount)
            .or_else(|| per_axis("group_size_", Hidden::GroupSize))
            .or_else(|| per_axis("remainder_", Hidden::Remainder))
            .or_else(|| per_axis("global_offset_", Hidden::GlobalOffset))
            .unwrap_or(match h {
                "grid_dims" => Hidden::GridDims,
                "dynamic_lds_size" => Hidden::DynamicLdsSize,
                "none" => Hidden::None,
                "private_base" | "shared_base" => Hidden::Aperture,
                "printf_buffer" => Hidden::PrintfBuffer,
                "hostcall_buffer" => Hidden::HostcallBuffer,
                "heap_v1" => Hidden::HeapV1,
                "default_queue" => Hidden::DefaultQueue,
                "completion_action" => Hidden::CompletionAction,
                "multigrid_sync_arg" => Hidden::MultigridSyncArg,
                "queue_ptr" => Hidden::QueuePtr,
                _ => Hidden::Other,
            }),
    )
}

/// One kernel argument.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arg {
    pub offset: u32,
    pub size: u32,
    pub kind: Kind,
}

/// One kernel's metadata.
#[derive(Clone, Copy, Debug)]
pub struct KernelMeta<'a> {
    /// `.name`: the (mangled) kernel name.
    pub name: &'a str,
    /// `.symbol`: its descriptor, `name.kd`.
    pub symbol: &'a str,
    pub kernarg_segment_size: u32,
    pub kernarg_segment_align: u32,
    pub group_segment_fixed_size: u32,
    pub private_segment_fixed_size: u32,
    pub wavefront_size: u32,
    /// The `.args` array, positioned at its first element.
    args: Option<(Reader<'a>, u32)>,
}

impl<'a> KernelMeta<'a> {
    /// The kernel's arguments, its own first, then the hidden ones.
    #[must_use]
    pub fn args(&self) -> Args<'a> {
        let (r, left) = self.args.unwrap_or((Reader::new(&[]), 0));
        Args { r, left }
    }
}

/// Iterator over a kernel's arguments.
pub struct Args<'a> {
    r: Reader<'a>,
    left: u32,
}

impl Iterator for Args<'_> {
    type Item = Result<Arg, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.left == 0 {
            return None;
        }
        self.left -= 1;
        let r = read_arg(&mut self.r);
        if r.is_err() {
            self.left = 0;
        }
        Some(r)
    }
}

fn uint(r: &mut Reader<'_>, key: &'static str) -> Result<u32, Error> {
    match r.item()? {
        Item::UInt(v) => u32::try_from(v).map_err(|_| Error::BadMetadata(key)),
        _ => Err(Error::BadMetadata(key)),
    }
}

fn read_arg(r: &mut Reader<'_>) -> Result<Arg, Error> {
    let Item::Map(n) = r.item()? else { return Err(Error::BadMetadata(".args")) };
    let (mut offset, mut size, mut k) = (None, None, None);
    for _ in 0..n {
        match r.item()? {
            Item::Str(".offset") => offset = Some(uint(r, ".offset")?),
            Item::Str(".size") => size = Some(uint(r, ".size")?),
            Item::Str(".value_kind") => match r.item()? {
                Item::Str(s) => k = Some(kind(s)),
                _ => return Err(Error::BadMetadata(".value_kind")),
            },
            _ => r.skip()?,
        }
    }
    Ok(Arg {
        offset: offset.ok_or(Error::BadMetadata(".offset"))?,
        size: size.ok_or(Error::BadMetadata(".size"))?,
        kind: k.ok_or(Error::BadMetadata(".value_kind"))?,
    })
}

/// The kernels a code object's metadata lists.
///
/// # Errors
/// No note, or not the `amdhsa.kernels` shape.
pub fn kernels(image: &[u8]) -> Result<Kernels<'_>, Error> {
    let mut r = Reader::new(metadata_note(image)?);
    let Item::Map(n) = r.item()? else { return Err(Error::BadMetadata("root")) };
    for _ in 0..n {
        if r.item()? == Item::Str("amdhsa.kernels") {
            let Item::Array(k) = r.item()? else { return Err(Error::BadMetadata("amdhsa.kernels")) };
            return Ok(Kernels { r, left: k });
        }
        r.skip()?;
    }
    Err(Error::BadMetadata("amdhsa.kernels"))
}

/// Iterator over `amdhsa.kernels`.
pub struct Kernels<'a> {
    r: Reader<'a>,
    left: u32,
}

impl<'a> Iterator for Kernels<'a> {
    type Item = Result<KernelMeta<'a>, Error>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.left == 0 {
            return None;
        }
        self.left -= 1;
        let k = read_kernel(&mut self.r);
        if k.is_err() {
            self.left = 0;
        }
        Some(k)
    }
}

fn read_kernel<'a>(r: &mut Reader<'a>) -> Result<KernelMeta<'a>, Error> {
    let Item::Map(n) = r.item()? else { return Err(Error::BadMetadata("kernel")) };
    let mut k = KernelMeta {
        name: "",
        symbol: "",
        kernarg_segment_size: 0,
        kernarg_segment_align: 0,
        group_segment_fixed_size: 0,
        private_segment_fixed_size: 0,
        wavefront_size: 0,
        args: None,
    };
    let text = |r: &mut Reader<'a>, key| match r.item()? {
        Item::Str(s) => Ok(s),
        _ => Err(Error::BadMetadata(key)),
    };
    for _ in 0..n {
        match r.item()? {
            Item::Str(".name") => k.name = text(r, ".name")?,
            Item::Str(".symbol") => k.symbol = text(r, ".symbol")?,
            Item::Str(".kernarg_segment_size") => k.kernarg_segment_size = uint(r, ".kernarg_segment_size")?,
            Item::Str(".kernarg_segment_align") => k.kernarg_segment_align = uint(r, ".kernarg_segment_align")?,
            Item::Str(".group_segment_fixed_size") => k.group_segment_fixed_size = uint(r, ".group_segment_fixed_size")?,
            Item::Str(".private_segment_fixed_size") => {
                k.private_segment_fixed_size = uint(r, ".private_segment_fixed_size")?;
            }
            Item::Str(".wavefront_size") => k.wavefront_size = uint(r, ".wavefront_size")?,
            Item::Str(".args") => {
                let Item::Array(a) = r.item()? else { return Err(Error::BadMetadata(".args")) };
                k.args = Some((*r, a));
                // Step over the elements; `args()` reads them again from the saved cursor.
                for _ in 0..a {
                    r.skip()?;
                }
            }
            _ => r.skip()?,
        }
    }
    if k.name.is_empty() || k.symbol.is_empty() {
        return Err(Error::BadMetadata(".name"));
    }
    Ok(k)
}

/// The kernel whose `.name` is `name`.
///
/// # Errors
/// As [`kernels`]; `Ok(None)` when it is not listed.
pub fn kernel<'a>(image: &'a [u8], name: &str) -> Result<Option<KernelMeta<'a>>, Error> {
    for k in kernels(image)? {
        let k = k?;
        if k.name == name {
            return Ok(Some(k));
        }
    }
    Ok(None)
}

/// A launch, as HIP states it: `grid` workgroups of `block` threads each.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Shape {
    pub grid: [u32; 3],
    pub block: [u32; 3],
    /// Bytes of LDS the launch asks for beyond the kernel's fixed amount.
    pub dynamic_lds: u32,
}

/// Write `k`'s hidden arguments for `shape` into `kernargs`.
///
/// The first bytes of `kernargs` already hold the caller's own arguments. Padding (`hidden_none`, apertures, unknown kinds) is left as found,
/// so pass a zeroed buffer.
///
/// The values follow HIP's launch semantics: a whole number of workgroups (remainders 0), a
/// three-dimensional grid (`hidden_grid_dims` = 3, as `dim3` launches are), no global offset.
///
/// # Errors
/// A hidden argument that names a runtime service this driver does not provide, metadata errors,
/// or `kernargs` shorter than the kernel's segment.
pub fn fill_hidden(k: &KernelMeta<'_>, shape: &Shape, kernargs: &mut [u8]) -> Result<(), Error> {
    if kernargs.len() < k.kernarg_segment_size as usize {
        return Err(Error::Kernargs);
    }
    fill_hidden_args(k.args(), shape, kernargs)
}

/// [`fill_hidden`] over arguments already decoded (a launcher's cached copy of
/// [`KernelMeta::args`]), so a launch need not walk the metadata again.
///
/// # Errors
/// As [`fill_hidden`], except for the segment size, which the caller sized `kernargs` from.
pub fn fill_hidden_args(args: impl IntoIterator<Item = Result<Arg, Error>>, shape: &Shape, kernargs: &mut [u8]) -> Result<(), Error> {
    for a in args {
        let a = a?;
        let Kind::Hidden(h) = a.kind else { continue };
        let value: u64 = match h {
            Hidden::BlockCount(i) => u64::from(shape.grid[usize::from(i)]),
            Hidden::GroupSize(i) => u64::from(shape.block[usize::from(i)]),
            Hidden::Remainder(_) | Hidden::GlobalOffset(_) => 0,
            Hidden::GridDims => 3,
            Hidden::DynamicLdsSize => u64::from(shape.dynamic_lds),
            Hidden::None | Hidden::Aperture | Hidden::Other => continue,
            Hidden::PrintfBuffer
            | Hidden::HostcallBuffer
            | Hidden::HeapV1
            | Hidden::DefaultQueue
            | Hidden::CompletionAction
            | Hidden::MultigridSyncArg
            | Hidden::QueuePtr => return Err(Error::Unsupported(h)),
        };
        let at = a.offset as usize;
        let size = a.size as usize;
        if size > 8 {
            return Err(Error::BadMetadata(".size"));
        }
        let dst = kernargs.get_mut(at..at + size).ok_or(Error::Kernargs)?;
        dst.copy_from_slice(&value.to_le_bytes()[..size]);
    }
    Ok(())
}
