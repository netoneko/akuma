//! The HIP runtime's decisions, for the `libamdhip64` shim over Akuma's userspace GPU driver.
//!
//! Everything here is a pure function of its inputs, so it is host-tested; the shim
//! (`userspace/hip`) keeps the C entry points, the device and the copies.
//!
//! - [`Arena`]: device memory. Every pointer a HIP call names as device memory is checked
//!   against the live allocations, so a stale or foreign pointer is refused rather than copied
//!   through.
//! - [`bundle_extent`]: how long a fat binary is, read a little at a time from the address the
//!   compiler registers (the shim cannot know a length otherwise).
//! - [`Registry`]: fat binaries and the host stubs that launch their kernels.
//! - [`Configs`]: the `<<<grid, block>>>` stack the compiler's launch code pushes and pops.
//! - [`pack_args`]: a launch's kernel arguments, the caller's then the hidden ones.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;

use akuma_amdgpu::GpuAddr;
use akuma_amdgpu::hsameta::{self, Kind, Shape};

#[cfg(test)]
mod tests;

/// `hipError_t` (`hip_runtime_api.h`, MIT): the values the shim returns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum HipError {
    Success = 0,
    InvalidValue = 1,
    OutOfMemory = 2,
    NotInitialized = 3,
    InvalidConfiguration = 9,
    InvalidDevicePointer = 17,
    InvalidDeviceFunction = 98,
    NoDevice = 100,
    InvalidDevice = 101,
    InvalidHandle = 400,
    PeerAccessUnsupported = 217,
    LaunchFailure = 719,
    NotSupported = 801,
    Unknown = 999,
}

impl HipError {
    /// `hipGetErrorName`'s answer.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Success => "hipSuccess",
            Self::InvalidValue => "hipErrorInvalidValue",
            Self::OutOfMemory => "hipErrorOutOfMemory",
            Self::NotInitialized => "hipErrorNotInitialized",
            Self::InvalidConfiguration => "hipErrorInvalidConfiguration",
            Self::InvalidDevicePointer => "hipErrorInvalidDevicePointer",
            Self::InvalidDeviceFunction => "hipErrorInvalidDeviceFunction",
            Self::NoDevice => "hipErrorNoDevice",
            Self::InvalidDevice => "hipErrorInvalidDevice",
            Self::InvalidHandle => "hipErrorInvalidHandle",
            Self::PeerAccessUnsupported => "hipErrorPeerAccessUnsupported",
            Self::LaunchFailure => "hipErrorLaunchFailure",
            Self::NotSupported => "hipErrorNotSupported",
            Self::Unknown => "hipErrorUnknown",
        }
    }
}

/// Device allocations inside one contiguous range (the `gpumem=` block at its GPU address).
///
/// First fit over a free list, every block aligned to [`Arena::ALIGN`]; frees coalesce.
#[derive(Debug)]
pub struct Arena {
    base: GpuAddr,
    len: u64,
    /// start -> (bytes asked for, bytes taken), of live allocations: checks use the first,
    /// the free list the second.
    live: BTreeMap<GpuAddr, (u64, u64)>,
    /// start -> size, of free runs, coalesced.
    free: BTreeMap<GpuAddr, u64>,
}

impl Arena {
    /// Every allocation starts on this boundary (what HIP promises: 256 bytes).
    pub const ALIGN: u64 = 256;

    /// An arena over `[base, base + len)`; `base` must be [`ALIGN`](Self::ALIGN)ed.
    #[must_use]
    pub fn new(base: GpuAddr, len: u64) -> Self {
        let mut free = BTreeMap::new();
        let len = len & !(Self::ALIGN - 1);
        if len > 0 && base.get().is_multiple_of(Self::ALIGN) {
            free.insert(base, len);
        }
        Self { base, len, live: BTreeMap::new(), free }
    }

    /// `size` bytes, or `None` when no free run is large enough. `size` 0 is refused (`hipMalloc`
    /// of 0 answers a null pointer without asking).
    pub fn alloc(&mut self, size: u64) -> Option<GpuAddr> {
        let want = size.checked_next_multiple_of(Self::ALIGN)?;
        if want == 0 {
            return None;
        }
        let (&at, &run) = self.free.iter().find(|&(_, &run)| run >= want)?;
        self.free.remove(&at);
        if run > want {
            self.free.insert(at + want, run - want);
        }
        self.live.insert(at, (size, want));
        Some(at)
    }

    /// Free the allocation that starts at `addr`; the bytes it took. `None` if `addr` starts no
    /// live allocation (a double free, an interior pointer, a foreign pointer).
    pub fn free(&mut self, addr: GpuAddr) -> Option<u64> {
        let (_, size) = self.live.remove(&addr)?;
        let (mut at, mut run) = (addr, size);
        if let Some((&next, &n)) = self.free.range(at + run..).next()
            && next == at + run
        {
            self.free.remove(&next);
            run += n;
        }
        if let Some((&prev, &p)) = self.free.range(..at).next_back()
            && prev + p == at
        {
            self.free.remove(&prev);
            at = prev;
            run += p;
        }
        self.free.insert(at, run);
        Some(size)
    }

    /// Is `[addr, addr + len)` inside one live allocation, as asked for (the rounding is not
    /// the caller's)? Its offset from the arena's base if so. `len` 0 still needs `addr` inside.
    #[must_use]
    pub fn check(&self, addr: GpuAddr, len: u64) -> Option<u64> {
        let (&start, &(size, _)) = self.live.range(..=addr).next_back()?;
        let end = addr.checked_add(len.max(1))?;
        (end <= start + size).then(|| addr - self.base)
    }

    /// Is `addr` inside the arena's range at all (allocated or not)? For telling a device
    /// pointer from a host one when a copy does not say.
    #[must_use]
    pub const fn in_range(&self, addr: GpuAddr) -> bool {
        addr.get() >= self.base.get() && addr.get() - self.base.get() < self.len
    }

    /// Bytes in live allocations.
    #[must_use]
    pub fn used(&self) -> u64 {
        self.live.values().map(|&(_, taken)| taken).sum()
    }

    /// Bytes free.
    #[must_use]
    pub fn available(&self) -> u64 {
        self.free.values().sum()
    }
}

/// What [`bundle_extent`] needs to answer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Extent {
    /// Read this many bytes from the start and ask again.
    Need(usize),
    /// The bundle is this many bytes long.
    Len(usize),
}

/// The largest fat binary accepted (llama.cpp's is tens of MiB).
pub const MAX_BUNDLE: usize = 1 << 30;

/// How long the offload bundle starting with `head` is: the end of its furthest entry.
///
/// The compiler registers only an address, so the shim reads a prefix, asks, and reads more
/// until the answer is a length; the header and entry table come first, so this ends after at
/// most a few rounds.
///
/// # Errors
/// [`HipError::InvalidValue`]: not an uncompressed bundle, or larger than [`MAX_BUNDLE`].
pub fn bundle_extent(head: &[u8]) -> Result<Extent, HipError> {
    const MAGIC: &[u8] = b"__CLANG_OFFLOAD_BUNDLE__";
    if head.len() < 32 {
        return Ok(Extent::Need(32));
    }
    if !head.starts_with(MAGIC) {
        return Err(HipError::InvalidValue);
    }
    let u64_at = |at: usize| head.get(at..at + 8).map(|b| u64::from_le_bytes(b.try_into().unwrap_or([0; 8])));
    let count = u64_at(24).unwrap_or(0);
    if count == 0 || count > 64 {
        return Err(HipError::InvalidValue);
    }
    let mut at = 32;
    let mut end = 0u64;
    for _ in 0..count {
        let (Some(off), Some(size), Some(idlen)) = (u64_at(at), u64_at(at + 8), u64_at(at + 16)) else {
            return Ok(Extent::Need(at + 24));
        };
        if idlen > 4096 {
            return Err(HipError::InvalidValue);
        }
        at += 24 + idlen as usize;
        end = end.max(off.checked_add(size).ok_or(HipError::InvalidValue)?);
    }
    let len = usize::try_from(end).map_err(|_| HipError::InvalidValue)?.max(at);
    if len > MAX_BUNDLE {
        return Err(HipError::InvalidValue);
    }
    Ok(Extent::Len(len))
}

/// A registered fat binary.
#[derive(Debug)]
pub struct Module {
    /// The bundle, copied out of the program.
    pub bundle: Vec<u8>,
    /// Where its code object sits in VRAM, once loaded.
    pub loaded: Option<u64>,
}

/// Fat binaries and the host stubs that name their kernels.
#[derive(Debug, Default)]
pub struct Registry {
    modules: Vec<Option<Module>>,
    /// host stub address -> (module, kernel name).
    functions: BTreeMap<usize, (usize, String)>,
}

impl Registry {
    #[must_use]
    pub const fn new() -> Self {
        Self { modules: Vec::new(), functions: BTreeMap::new() }
    }

    /// Keep `bundle`; its handle.
    pub fn add_module(&mut self, bundle: Vec<u8>) -> usize {
        self.modules.push(Some(Module { bundle, loaded: None }));
        self.modules.len() - 1
    }

    /// Forget module `m` and its functions.
    pub fn remove_module(&mut self, m: usize) {
        if let Some(slot) = self.modules.get_mut(m) {
            *slot = None;
        }
        self.functions.retain(|_, (module, _)| *module != m);
    }

    /// Record that the host stub at `host` launches kernel `name` of module `m`.
    ///
    /// # Errors
    /// [`HipError::InvalidHandle`] for an unknown module; [`HipError::InvalidValue`] for a null
    /// stub or a stub already registered to another kernel.
    pub fn add_function(&mut self, m: usize, host: usize, name: &str) -> Result<(), HipError> {
        if !matches!(self.modules.get(m), Some(Some(_))) {
            return Err(HipError::InvalidHandle);
        }
        if host == 0 {
            return Err(HipError::InvalidValue);
        }
        match self.functions.get(&host) {
            Some((om, on)) if (*om, on.as_str()) != (m, name) => Err(HipError::InvalidValue),
            _ => {
                self.functions.insert(host, (m, String::from(name)));
                Ok(())
            }
        }
    }

    /// The module and kernel name a host stub launches.
    #[must_use]
    pub fn function(&self, host: usize) -> Option<(usize, &str)> {
        self.functions.get(&host).map(|(m, n)| (*m, n.as_str()))
    }

    #[must_use]
    pub fn module(&self, m: usize) -> Option<&Module> {
        self.modules.get(m)?.as_ref()
    }

    pub fn module_mut(&mut self, m: usize) -> Option<&mut Module> {
        self.modules.get_mut(m)?.as_mut()
    }
}

/// One `<<<grid, block, shared, stream>>>`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Config {
    pub grid: [u32; 3],
    pub block: [u32; 3],
    pub shared: u64,
    pub stream: usize,
}

/// The launch-configuration stack: the compiler pushes one before calling a kernel's stub, the
/// stub pops it.
#[derive(Debug, Default)]
pub struct Configs(Vec<Config>);

impl Configs {
    /// Nested launches deeper than this are a bug in the caller.
    pub const MAX_DEPTH: usize = 64;

    #[must_use]
    pub const fn new() -> Self {
        Self(Vec::new())
    }

    /// # Errors
    /// [`HipError::InvalidConfiguration`] past [`MAX_DEPTH`](Self::MAX_DEPTH).
    pub fn push(&mut self, c: Config) -> Result<(), HipError> {
        if self.0.len() >= Self::MAX_DEPTH {
            return Err(HipError::InvalidConfiguration);
        }
        self.0.push(c);
        Ok(())
    }

    /// # Errors
    /// [`HipError::InvalidConfiguration`] with nothing pushed.
    pub fn pop(&mut self) -> Result<Config, HipError> {
        self.0.pop().ok_or(HipError::InvalidConfiguration)
    }
}

/// Check a launch's shape: no empty dimension, at most 1024 threads per block, and a grid the
/// dispatch packet can state.
///
/// # Errors
/// [`HipError::InvalidConfiguration`].
pub fn check_shape(grid: [u32; 3], block: [u32; 3]) -> Result<(), HipError> {
    let threads = u64::from(block[0]) * u64::from(block[1]) * u64::from(block[2]);
    if grid.contains(&0) || block.contains(&0) || threads > 1024 {
        return Err(HipError::InvalidConfiguration);
    }
    Ok(())
}

/// A launch's kernel-argument block.
///
/// The kernel's own arguments, in declaration order, each read by `read(i, dst)` (`dst` is exactly the argument's size), then the hidden ones for
/// `shape`. The block is the kernel's `kernarg_segment_size`.
///
/// # Errors
/// [`HipError::InvalidDeviceFunction`] for metadata this cannot read or a hidden argument that
/// needs a runtime service the shim does not provide (printf, hostcall, device heap).
pub fn pack_args(image: &[u8], kernel: &str, shape: &Shape, read: impl FnMut(usize, &mut [u8])) -> Result<Vec<u8>, HipError> {
    ArgLayout::new(image, kernel)?.pack(shape, read)
}

/// A kernel's argument block, decoded from its metadata once: a launch packs from this rather
/// than walking a code object's msgpack note (thousands of kernels in ggml's) every time.
#[derive(Clone, Debug)]
pub struct ArgLayout {
    size: usize,
    args: Vec<hsameta::Arg>,
}

impl ArgLayout {
    /// The layout of `kernel` in code object `image`.
    ///
    /// # Errors
    /// [`HipError::InvalidDeviceFunction`] for a kernel absent from the metadata, metadata this
    /// cannot read, or an argument outside the segment.
    pub fn new(image: &[u8], kernel: &str) -> Result<Self, HipError> {
        let k = hsameta::kernel(image, kernel).ok().flatten().ok_or(HipError::InvalidDeviceFunction)?;
        let size = k.kernarg_segment_size as usize;
        let args = k.args().collect::<Result<Vec<_>, _>>().map_err(|_| HipError::InvalidDeviceFunction)?;
        if args.iter().any(|a| (a.offset as usize).checked_add(a.size as usize).is_none_or(|end| end > size)) {
            return Err(HipError::InvalidDeviceFunction);
        }
        Ok(Self { size, args })
    }

    /// Bytes in the block (`kernarg_segment_size`).
    #[must_use]
    pub fn size(&self) -> usize {
        self.size
    }

    /// The block for one launch: the kernel's own arguments in declaration order, each read by
    /// `read(i, dst)`, then the hidden ones for `shape`. Packed into `out` (at least
    /// [`size`](Self::size) bytes; the first `size` bytes are overwritten), so the caller can
    /// reuse one buffer across launches instead of a fresh allocation each.
    ///
    /// # Errors
    /// [`HipError::InvalidDeviceFunction`] for a hidden argument needing a runtime service the
    /// shim does not provide, or `out` too small.
    pub fn pack_into(&self, shape: &Shape, out: &mut [u8], mut read: impl FnMut(usize, &mut [u8])) -> Result<(), HipError> {
        let ka = out.get_mut(..self.size).ok_or(HipError::InvalidDeviceFunction)?;
        ka.fill(0);
        for (i, a) in self.args.iter().filter(|a| !matches!(a.kind, Kind::Hidden(_))).enumerate() {
            let (at, n) = (a.offset as usize, a.size as usize);
            let dst = ka.get_mut(at..at + n).ok_or(HipError::InvalidDeviceFunction)?;
            read(i, dst);
        }
        hsameta::fill_hidden_args(self.args.iter().copied().map(Ok), shape, ka).map_err(|_| HipError::InvalidDeviceFunction)?;
        Ok(())
    }

    /// [`pack_into`] into a fresh allocation.
    ///
    /// # Errors
    /// As [`pack_into`](Self::pack_into).
    pub fn pack(&self, shape: &Shape, read: impl FnMut(usize, &mut [u8])) -> Result<Vec<u8>, HipError> {
        let mut ka = alloc::vec![0u8; self.size];
        self.pack_into(shape, &mut ka, read)?;
        Ok(ka)
    }
}
