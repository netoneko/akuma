//! The runtime: the GPU, device memory, modules and launches, with no `unsafe`.
//!
//! One `Runtime` per process, made on the first HIP call. It needs the GPU already brought up
//! by `gpu` (`psp ring`, `psp load`, `queue`, `gart`) and holds `/dev/gpu0` while it lives, so
//! the `gpu` tool cannot run beside a HIP program.
//!
//! **Device memory is the `gpumem=` block, mapped at its GPU address** ([`GART_VA`]): a device
//! pointer is also the CPU's pointer to the same byte. Every pointer a call names as device
//! memory is still checked against the live allocations ([`Arena::check`]) before a byte moves;
//! a refusal is logged to stderr and `/var/log/gpu-refusals.log`.
//!
//! Launches are synchronous for now: each waits for its fence, so a copy after a launch sees
//! its results and `hipDeviceSynchronize` has nothing to wait for.

use std::format;
use std::vec::Vec;

use akuma_amdgpu::codeobj::{self, Launch};
use akuma_amdgpu::hsameta::{self, Shape};
use akuma_gpu_map::{Kind, Mapping, store_fence};
use akuma_hip::{Arena, Configs, HipError, Registry, check_shape};
use gpu_run::{CODE, CODE_BYTES, COMPUTE, GART_VA, Gpu, Q_KERNARGS, Q_KERNARGS_BYTES, Window};

/// Name used in refusal lines.
const WHO: &str = "hip";
/// A launch that takes longer than this is reported as failed.
const LAUNCH_TIMEOUT_US: u64 = 10_000_000;

/// Log a refused request and return its error.
pub fn refuse(e: HipError, what: &str) -> HipError {
    gpu_run::refusal(WHO, &format!("{what} -> {}", e.name()));
    e
}

pub struct Runtime {
    gpu: Gpu,
    compute: Window,
    code: Window,
    /// Next free byte of the code area, relative to [`CODE`].
    code_next: u64,
    /// The `gpumem=` block at [`GART_VA`].
    ram: Mapping,
    arena: Arena,
    mc_base: u64,
    pub registry: Registry,
    pub configs: Configs,
}

impl Runtime {
    /// Open the GPU and check it is ready for work.
    ///
    /// # Errors
    /// [`HipError::NoDevice`] if `/dev/gpu0` will not open or is not brought up (logged with
    /// the reason).
    pub fn init() -> Result<Self, HipError> {
        let no_device = |e: gpu_run::Error| refuse(HipError::NoDevice, &format!("init: {e}"));
        let mut gpu = Gpu::open().map_err(no_device)?;
        let gart = gpu.ready().map_err(no_device)?;
        let mc_base = gpu.addressing().map_err(no_device)?.mc_base;
        let compute = gpu.compute_window().map_err(no_device)?;
        let code = gpu.vram_window(CODE, CODE_BYTES).map_err(no_device)?;
        let len = usize::try_from(gart.bytes).map_err(|_| HipError::NoDevice)?;
        let offset = akuma_gpudev::bar_offset(akuma_gpudev::SYSMEM, 0);
        let ram = Mapping::new_at(GART_VA as usize, gpu.fd.raw(), offset, len, true, Kind::Ram)
            .map_err(|e| refuse(HipError::NoDevice, &format!("init: gpumem at {GART_VA:#x} refused: errno {e}")))?;
        Ok(Self {
            gpu,
            compute,
            code,
            code_next: 0,
            ram,
            arena: Arena::new(gart.va, gart.bytes),
            mc_base,
            registry: Registry::new(),
            configs: Configs::new(),
        })
    }

    /// The device's memory: (free, total).
    #[must_use]
    pub fn mem_info(&self) -> (u64, u64) {
        (self.arena.available(), self.arena.available() + self.arena.used())
    }

    /// `hipMalloc`.
    ///
    /// # Errors
    /// [`HipError::OutOfMemory`].
    pub fn malloc(&mut self, size: u64) -> Result<u64, HipError> {
        self.arena.alloc(size).ok_or(HipError::OutOfMemory)
    }

    /// `hipFree`.
    ///
    /// # Errors
    /// [`HipError::InvalidDevicePointer`] for a pointer that starts no live allocation (logged).
    pub fn free(&mut self, ptr: u64) -> Result<(), HipError> {
        self.arena.free(ptr).map(|_| ()).ok_or_else(|| refuse(HipError::InvalidDevicePointer, &format!("hipFree({ptr:#x})")))
    }

    /// Is `ptr` in the device range (allocated or not)?
    #[must_use]
    pub const fn is_device(&self, ptr: u64) -> bool {
        self.arena.in_range(ptr)
    }

    /// The offset into the block of a checked device range.
    fn device(&self, ptr: u64, len: u64, what: &str) -> Result<usize, HipError> {
        let off = self.arena.check(ptr, len).ok_or_else(|| {
            refuse(HipError::InvalidDevicePointer, &format!("{what}: [{ptr:#x}, +{len:#x}) is not inside one live allocation"))
        })?;
        usize::try_from(off).map_err(|_| HipError::InvalidValue)
    }

    /// Copy host bytes to device memory at `dst`.
    ///
    /// # Errors
    /// [`HipError::InvalidDevicePointer`].
    pub fn to_device(&self, dst: u64, src: &[u8]) -> Result<(), HipError> {
        let off = self.device(dst, src.len() as u64, "copy to device")?;
        self.ram.write(off, src);
        Ok(())
    }

    /// Copy device memory at `src` into host bytes.
    ///
    /// # Errors
    /// [`HipError::InvalidDevicePointer`].
    pub fn from_device(&self, src: u64, dst: &mut [u8]) -> Result<(), HipError> {
        let off = self.device(src, dst.len() as u64, "copy from device")?;
        self.ram.read(off, dst);
        Ok(())
    }

    /// Copy `n` bytes of device memory.
    ///
    /// # Errors
    /// [`HipError::InvalidDevicePointer`].
    pub fn device_to_device(&self, dst: u64, src: u64, n: u64) -> Result<(), HipError> {
        let s = self.device(src, n, "copy device to device (source)")?;
        let d = self.device(dst, n, "copy device to device (destination)")?;
        let mut buf = std::vec![0u8; 1 << 20];
        let mut done = 0usize;
        let n = usize::try_from(n).map_err(|_| HipError::InvalidValue)?;
        while done < n {
            let k = (n - done).min(buf.len());
            self.ram.read(s + done, &mut buf[..k]);
            self.ram.write(d + done, &buf[..k]);
            done += k;
        }
        Ok(())
    }

    /// `hipMemset`.
    ///
    /// # Errors
    /// [`HipError::InvalidDevicePointer`].
    pub fn memset(&self, dst: u64, byte: u8, n: u64) -> Result<(), HipError> {
        let off = self.device(dst, n, "memset")?;
        self.ram.fill(off, usize::try_from(n).map_err(|_| HipError::InvalidValue)?, byte);
        Ok(())
    }

    /// Load module `m`'s gfx1153 code object into the code area, once; its VRAM offset.
    fn load(&mut self, m: usize) -> Result<u64, HipError> {
        let module = self.registry.module(m).ok_or(HipError::InvalidHandle)?;
        if let Some(at) = module.loaded {
            return Ok(at);
        }
        let elf = hsameta::bundle_code_object(&module.bundle, "gfx1153")
            .ok()
            .flatten()
            .ok_or_else(|| refuse(HipError::InvalidDeviceFunction, &format!("module {m}: no gfx1153 code object")))?;
        let span = codeobj::image_span(elf).map_err(|e| refuse(HipError::InvalidDeviceFunction, &format!("module {m}: {e:?}")))?;
        let at = self.code_next.next_multiple_of(0x1_0000);
        if at + span > CODE_BYTES {
            return Err(refuse(HipError::OutOfMemory, &format!("module {m}: {span} bytes do not fit the code area")));
        }
        let mut placed = std::vec![0u8; span as usize];
        codeobj::place(elf, &mut placed).map_err(|e| refuse(HipError::InvalidDeviceFunction, &format!("module {m}: {e:?}")))?;
        akuma_amdgpu::psp::Vram::write(&mut self.code, CODE + at, &placed);
        akuma_amdgpu::psp::Vram::fence(&mut self.code);
        self.code_next = at + span;
        if let Some(module) = self.registry.module_mut(m) {
            module.loaded = Some(at);
        }
        Ok(at)
    }

    /// Launch the kernel whose host stub is `host`, `grid` workgroups of `block` threads, and wait
    /// for it. `read(i, dst)` supplies the kernel's own argument `i`.
    ///
    /// # Errors
    /// [`HipError::InvalidDeviceFunction`] for an unregistered stub or an unloadable kernel,
    /// [`HipError::InvalidConfiguration`], [`HipError::NotSupported`] for dynamic shared memory,
    /// [`HipError::LaunchFailure`] for a timeout or a VM fault (all logged).
    pub fn launch(
        &mut self,
        host: usize,
        grid: [u32; 3],
        block: [u32; 3],
        shared: u64,
        read: impl FnMut(usize, &mut [u8]),
    ) -> Result<(), HipError> {
        let (m, name) = self
            .registry
            .function(host)
            .map(|(m, n)| (m, std::string::String::from(n)))
            .ok_or_else(|| refuse(HipError::InvalidDeviceFunction, &format!("launch of unregistered stub {host:#x}")))?;
        check_shape(grid, block).map_err(|e| refuse(e, &format!("{name}: grid {grid:?} block {block:?}")))?;
        if shared != 0 {
            return Err(refuse(HipError::NotSupported, &format!("{name}: {shared} bytes of dynamic shared memory")));
        }
        let at = self.load(m)?;
        let module = self.registry.module(m).ok_or(HipError::InvalidHandle)?;
        let elf = hsameta::bundle_code_object(&module.bundle, "gfx1153").ok().flatten().ok_or(HipError::InvalidDeviceFunction)?;
        let kern = codeobj::kernel(elf, &name).map_err(|e| refuse(HipError::InvalidDeviceFunction, &format!("{name}: {e:?}")))?;
        let shape = Shape { grid, block, dynamic_lds: 0 };
        let ka = akuma_hip::pack_args(elf, &name, &shape, read).map_err(|e| refuse(e, &format!("{name}: kernel arguments")))?;
        if ka.len() as u64 > Q_KERNARGS_BYTES {
            return Err(refuse(HipError::NotSupported, &format!("{name}: {} bytes of kernel arguments", ka.len())));
        }
        akuma_amdgpu::psp::Vram::write(&mut self.compute, COMPUTE + Q_KERNARGS, &ka);
        store_fence();
        let base = self.mc_base;
        let launch = Launch { code: base + CODE + at + kern.code_at, kernargs: base + COMPUTE + Q_KERNARGS, grid, block };
        self.gpu
            .dispatch_and_wait(&mut self.compute, &kern.desc, &launch, LAUNCH_TIMEOUT_US)
            .map(|_| ())
            .map_err(|e| refuse(HipError::LaunchFailure, &format!("{name}: {e}")))
    }

    /// Unused bytes of the code area (for reporting).
    #[must_use]
    pub const fn code_free(&self) -> u64 {
        CODE_BYTES - self.code_next
    }
}

/// The bundle bytes a registration names, gathered by `read(len)` prefix reads.
///
/// # Errors
/// [`HipError::InvalidValue`] for something that is not an uncompressed offload bundle.
pub fn gather_bundle(mut read: impl FnMut(usize) -> Vec<u8>) -> Result<Vec<u8>, HipError> {
    let mut have = Vec::new();
    for _ in 0..16 {
        match akuma_hip::bundle_extent(&have)? {
            akuma_hip::Extent::Need(n) => have = read(n),
            akuma_hip::Extent::Len(n) => return Ok(read(n)),
        }
    }
    Err(HipError::InvalidValue)
}
