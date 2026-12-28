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

use std::collections::BTreeMap;
use std::format;
use std::sync::atomic::{AtomicBool, Ordering};
use std::vec::Vec;

use akuma_amdgpu::GpuAddr;
use akuma_amdgpu::codeobj::{self, Launch};
use akuma_amdgpu::hsameta::{self, Shape};
use akuma_gpu_map::{Kind, Mapping, store_fence};
use akuma_hip::{Arena, HipError, Registry, check_shape};
use akuma_amdgpu::compute::pm4::gcr;
use gpu_run::{CODE, CODE_BYTES, COMPUTE, GART_CONTROL, GART_VA, Gpu, Launcher, Q_FENCE, Q_KERNARGS, Q_KERNARGS_BYTES, Window};

/// Name used in refusal lines.
const WHO: &str = "hip";
/// A launch that takes longer than this is reported as failed.
const LAUNCH_TIMEOUT_US: u64 = 10_000_000;

/// Log a refused request and return its error.
pub fn refuse(e: HipError, what: &str) -> HipError {
    gpu_run::refusal(WHO, &format!("{what} -> {}", e.name()));
    e
}

/// [`refuse`], logged the first time only: for a capability a caller is expected to probe and
/// fall back from (ggml tries `hipHostRegister` on every batch copy).
pub fn refuse_once(logged: &AtomicBool, e: HipError, what: &str) -> HipError {
    if !logged.swap(true, Ordering::Relaxed) {
        let _ = refuse(e, &format!("{what} (logged once)"));
    }
    e
}

/// Streams and events are handles, not objects: a launch is finished when it returns, so a
/// stream has nothing queued and an event is complete when recorded. They are still checked,
/// so a stale or foreign handle is refused rather than accepted.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Handle {
    Stream,
    Event,
}

/// Scratch wave slots per shader engine: Mesa's `max_scratch_waves`, 32 per CU, over the
/// 840M's 4 CUs (`props::CUS`).
const SCRATCH_WAVES: u32 = 32 * 4;
/// Shader engines the scratch buffer is sized for. The 840M's count is not read from the
/// hardware yet; `TMPRING_SIZE.WAVES` counts per engine, so a buffer for two is safe on one.
const SCRATCH_SES: u64 = 2;

/// Mode 4's ring of kernel-argument blocks in the arena: a block is reused only after the ring
/// wraps, and a wrap waits for every queued launch.
const KA_RING_BYTES: u64 = 1 << 20;
/// Launches queued at most (mode 4): each is under 90 dwords of the 1024-dword command ring.
const MAX_IN_FLIGHT: u64 = 10;
/// How long one park on the fence may last, TSC ticks (~50 us at 2 GHz). The GPU's write of the
/// fence ends it, so this only bounds a missed wake: ~1.2 polls a wait in a decode.
const PARK_TICKS: u32 = 100_000;
/// Launches queued before one doorbell publishes the whole batch. The BAR0 read-back and
/// doorbell write that order the ring are paid once per batch instead of once per launch;
/// the GPU cannot start a batch until its ring, so batches must stay small against
/// [`MAX_IN_FLIGHT`] and any wait for a fence (`wait_for` rings first).
const BATCH_RING: u32 = 4;

/// Handles are fake addresses here, never dereferenced by anyone: below user space's usual
/// mappings, 16 apart, never reused.
const HANDLE_BASE: u64 = 0x0000_7a7a_0000_0000;

/// The staging chunk a device-to-device copy goes through, bytes.
const D2D_CHUNK: usize = 1 << 16;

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
    /// `AKUMA_HIP_LAUNCH` (default 4), for A/B measurement: 0 the one-shot
    /// `dispatch_and_wait` (21.7 us a launch); 1 a persistent [`Launcher`], fence in VRAM, full
    /// acquire (11.5); 2 as 1 with the fence in RAM (6.5); 3 as 2 with the kernel arguments in
    /// RAM and the full acquire only after new code (6.0). The fence and arguments
    /// are in [`GART_CONTROL`], which the GPU maps uncached, so a CPU write there is never stale
    /// in GL2 and the narrow acquire (L0/L1/scalar) is enough (`host_wrote` covers the rest); new code in VRAM gets the full one. 4 as 3 without waiting:
    /// launches queue back to back (each behind a `CS_PARTIAL_FLUSH`), arguments in a ring, and
    /// the host waits ([`Runtime::drain`]) only before it touches device memory or syncs.
    mode: u8,
    /// The last fence sequence queued, and the last one seen written.
    last_seq: u64,
    done_seq: u64,
    /// Mode 4's argument ring (arena address) and the next free byte in it.
    ka_ring: u64,
    ka_next: u64,
    /// The host wrote device memory since the last launch: the next acquire writes back and
    /// invalidates GL2 too.
    host_wrote: bool,
    /// Launches queued since the last doorbell ([`BATCH_RING`] batches them).
    unrung: u32,
    launcher: Option<Launcher>,
    /// A wait timed out: the queue is stuck and nothing queued after it will run. Every later
    /// launch and wait fails at once rather than after its own [`LAUNCH_TIMEOUT_US`].
    wedged: bool,
    /// A kernel of this process missed a page. What it computed is not to be trusted, so every
    /// later wait fails too (the GPU itself reports a fault once).
    faulted: bool,
    /// `AKUMA_HIP_WAIT=<TSC ticks>` ([`PARK_TICKS`]): park on the fence (`MWAITX`) for up to that
    /// long between polls; 0 spins.
    park: u32,
    /// A page of the arena for the fence (offset 0) and the kernel arguments (offset 256).
    scratch: u64,
    /// New code since the last full acquire.
    code_dirty: bool,
    handles: BTreeMap<u64, Handle>,
    next_handle: u64,
    /// The scratch buffer: its address and bytes per wave slot. Launches are synchronous, so it
    /// is replaced, never resized under a running kernel.
    scratch_buf: Option<(u64, u32)>,
    /// Kernels parsed so far, by (module, host stub): a stub address reused by a later module
    /// cannot find an earlier module's kernel.
    kernels: BTreeMap<(usize, usize), std::sync::Arc<Parsed>>,
    /// Device-to-device copies stage through this buffer, grown once, reused across calls.
    d2d: std::vec::Vec<u8>,
    /// Kernel-argument blocks are packed into this buffer, grown once per kernel, reused
    /// across launches (a fresh `Vec` was a heap round trip a launch).
    ka_buf: std::vec::Vec<u8>,
    stats: Stats,
}

/// `AKUMA_HIP_STATS=N`: every N launches, one line on stderr of where the time went since the
/// last one (host-side launch work, waiting for the GPU, copies), and the kernels that waited
/// longest. Off (0) by default; costs two clock reads a launch when on.
#[derive(Default)]
struct Stats {
    every: u64,
    launches: u64,
    host_us: u64,
    wait_us: u64,
    /// Waits that found the fence behind, and how often they read it.
    waits: u64,
    polls: u64,
    copies: u64,
    copy_bytes: u64,
    copy_us: u64,
    kernels: BTreeMap<(usize, usize), (std::string::String, u64, u64)>,
}

impl Stats {
    fn launch(&mut self, key: (usize, usize), name: &str, host_us: u64, wait_us: u64) {
        self.launches += 1;
        self.host_us += host_us;
        self.wait_us += wait_us;
        let e = self.kernels.entry(key).or_insert_with(|| (std::string::String::from(name), 0, 0));
        e.1 += 1;
        e.2 += wait_us;
        if self.launches >= self.every {
            self.report();
        }
    }

    fn report(&mut self) {
        let n = self.launches.max(1);
        std::eprintln!(
            "hip-stats: {} launches, host {} us ({} a launch), gpu wait {} us ({} a launch), {} waits {} polls, {} copies {} B {} us",
            self.launches, self.host_us, self.host_us / n, self.wait_us, self.wait_us / n, self.waits, self.polls, self.copies, self.copy_bytes, self.copy_us
        );
        let mut top: std::vec::Vec<_> = self.kernels.values().collect();
        top.sort_by_key(|k| core::cmp::Reverse(k.2));
        for (name, count, wait) in top.into_iter().take(6) {
            let short: std::string::String = name.chars().take(70).collect();
            std::eprintln!("hip-stats:   {wait:>9} us {count:>6} x {short}");
        }
        let every = self.every;
        *self = Self { every, ..Self::default() };
    }
}

/// One kernel as the launch path needs it.
struct Parsed {
    desc: codeobj::Descriptor,
    code_at: u64,
    layout: akuma_hip::ArgLayout,
    /// The kernel's name, from the registry: stats and error messages need it on every
    /// launch, and the registry lookup alone answers with a borrow, so keep an owned copy
    /// made once instead of a fresh `String` per launch.
    name: std::string::String,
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
        if gart.va != GART_VA {
            return Err(refuse(HipError::NoDevice, &format!("init: the GART maps {:#x}, not {GART_VA:#x}", gart.va)));
        }
        let mut arena = Arena::new(GpuAddr::new(gart.va), gart.bytes);
        let scratch = arena.alloc(4096).ok_or(HipError::OutOfMemory)?.get();
        let ka_ring = arena.alloc(KA_RING_BYTES).ok_or(HipError::OutOfMemory)?.get();
        if ka_ring + KA_RING_BYTES > GART_VA + GART_CONTROL {
            return Err(refuse(HipError::NoDevice, "init: the argument ring is outside the uncached head of gpumem"));
        }
        let mode = std::env::var("AKUMA_HIP_LAUNCH").ok().and_then(|v| v.parse().ok()).unwrap_or(4u8).min(4);
        let mut rt = Self {
            gpu,
            compute,
            code,
            code_next: 0,
            ram,
            arena,
            mc_base,
            registry: Registry::new(),
            mode,
            last_seq: 0,
            done_seq: 0,
            ka_ring,
            ka_next: 0,
            host_wrote: false,
            unrung: 0,
            launcher: None,
            wedged: false,
            faulted: false,
            park: std::env::var("AKUMA_HIP_WAIT").ok().and_then(|v| v.parse().ok()).unwrap_or(PARK_TICKS),
            scratch,
            code_dirty: true,
            handles: BTreeMap::new(),
            next_handle: HANDLE_BASE,
            scratch_buf: None,
            kernels: BTreeMap::new(),
            d2d: std::vec::Vec::new(),
            ka_buf: std::vec::Vec::new(),
            stats: Stats { every: std::env::var("AKUMA_HIP_STATS").ok().and_then(|v| v.parse().ok()).unwrap_or(0), ..Stats::default() },
        };
        if mode >= 2 {
            rt.take_queue()?;
        }
        Ok(rt)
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
        self.arena.alloc(size).map(GpuAddr::get).ok_or(HipError::OutOfMemory)
    }

    /// `hipFree`.
    ///
    /// # Errors
    /// [`HipError::InvalidDevicePointer`] for a pointer that starts no live allocation (logged).
    pub fn free(&mut self, ptr: u64) -> Result<(), HipError> {
        self.drain()?;
        self.arena.free(GpuAddr::new(ptr)).map(|_| ()).ok_or_else(|| refuse(HipError::InvalidDevicePointer, &format!("hipFree({ptr:#x})")))
    }

    /// Is `ptr` in the device range (allocated or not)?
    #[must_use]
    pub const fn is_device(&self, ptr: u64) -> bool {
        self.arena.in_range(GpuAddr::new(ptr))
    }

    /// The offset into the block of a checked device range.
    fn device(&self, ptr: u64, len: u64, what: &str) -> Result<usize, HipError> {
        let off = self.arena.check(GpuAddr::new(ptr), len).ok_or_else(|| {
            refuse(HipError::InvalidDevicePointer, &format!("{what}: [{ptr:#x}, +{len:#x}) is not inside one live allocation"))
        })?;
        usize::try_from(off).map_err(|_| HipError::InvalidValue)
    }

    /// Copy host bytes to device memory at `dst`.
    ///
    /// # Errors
    /// [`HipError::InvalidDevicePointer`].
    pub fn to_device(&mut self, dst: u64, src: &[u8]) -> Result<(), HipError> {
        let off = self.device(dst, src.len() as u64, "copy to device")?;
        self.drain()?;
        self.host_wrote = true;
        self.ram.write(off, src);
        Ok(())
    }

    /// Copy device memory at `src` into host bytes.
    ///
    /// # Errors
    /// [`HipError::InvalidDevicePointer`].
    pub fn from_device(&mut self, src: u64, dst: &mut [u8]) -> Result<(), HipError> {
        let off = self.device(src, dst.len() as u64, "copy from device")?;
        self.drain()?;
        self.ram.read(off, dst);
        Ok(())
    }

    /// Copy `n` bytes of device memory.
    ///
    /// # Errors
    /// [`HipError::InvalidDevicePointer`].
    pub fn device_to_device(&mut self, dst: u64, src: u64, n: u64) -> Result<(), HipError> {
        let s = self.device(src, n, "copy device to device (source)")?;
        let d = self.device(dst, n, "copy device to device (destination)")?;
        self.drain()?;
        self.host_wrote = true;
        let n = usize::try_from(n).map_err(|_| HipError::InvalidValue)?;
        // A staging chunk reused across calls: a fresh `vec![0; 1 MiB]` per copy spent a
        // heap round trip and a megabyte of zeroing on a copy that is often a few kilobytes.
        if self.d2d.len() < n.min(D2D_CHUNK) {
            self.d2d.resize(n.min(D2D_CHUNK), 0);
        }
        let mut done = 0usize;
        while done < n {
            let k = (n - done).min(self.d2d.len());
            self.ram.read(s + done, &mut self.d2d[..k]);
            self.ram.write(d + done, &self.d2d[..k]);
            done += k;
        }
        Ok(())
    }

    /// `hipMemset`.
    ///
    /// # Errors
    /// [`HipError::InvalidDevicePointer`].
    pub fn memset(&mut self, dst: u64, byte: u8, n: u64) -> Result<(), HipError> {
        let off = self.device(dst, n, "memset")?;
        self.drain()?;
        self.host_wrote = true;
        self.ram.fill(off, usize::try_from(n).map_err(|_| HipError::InvalidValue)?, byte);
        Ok(())
    }

    /// Load module `m`'s gfx1153 code object into the code area, once; its VRAM offset.
    /// Host stub `host`'s kernel (`name` in module `m`), parsed on its first launch and cached:
    /// the descriptor, its code offset and the argument layout.
    fn kernel(&mut self, host: usize, m: usize) -> Result<std::sync::Arc<Parsed>, HipError> {
        if let Some(k) = self.kernels.get(&(m, host)) {
            return Ok(k.clone());
        }
        let name = match self.registry.function(host) {
            Some((_, n)) => std::string::String::from(n),
            None => return Err(HipError::InvalidDeviceFunction),
        };
        let module = self.registry.module(m).ok_or(HipError::InvalidHandle)?;
        let elf = hsameta::bundle_code_object(&module.bundle, "gfx1153").ok().flatten().ok_or(HipError::InvalidDeviceFunction)?;
        let k = codeobj::kernel(elf, &name).map_err(|e| refuse(HipError::InvalidDeviceFunction, &format!("{name}: {e:?}")))?;
        let layout = akuma_hip::ArgLayout::new(elf, &name).map_err(|e| refuse(e, &format!("{name}: kernel arguments")))?;
        let parsed = std::sync::Arc::new(Parsed { desc: k.desc, code_at: k.code_at, layout, name });
        self.kernels.insert((m, host), parsed.clone());
        Ok(parsed)
    }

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
        self.code_dirty = true;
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
        let t0 = if self.stats.every > 0 { akuma_gpu_map::sys::monotonic_us() } else { 0 };
        self.check_wedged()?;
        let m = match self.registry.function(host) {
            Some((m, _)) => m,
            None => return Err(refuse(HipError::InvalidDeviceFunction, &format!("launch of unregistered stub {host:#x}"))),
        };
        if let Err(e) = check_shape(grid, block) {
            let name = self.registry.function(host).map_or("", |(_, n)| n);
            return Err(refuse(e, &format!("{name}: grid {grid:?} block {block:?}")));
        }
        let dynamic_lds = u32::try_from(shared)
            .ok()
            .filter(|&d| d <= codeobj::MAX_LDS)
            .ok_or_else(|| {
                let name = self.registry.function(host).map_or("", |(_, n)| n);
                refuse(HipError::InvalidConfiguration, &format!("{name}: {shared} bytes of dynamic shared memory"))
            })?;
        let at = self.load(m)?;
        let kern = self.kernel(host, m)?;
        let shape = Shape { grid, block, dynamic_lds };
        self.ka_buf.resize(kern.layout.size(), 0);
        kern.layout
            .pack_into(&shape, &mut self.ka_buf, read)
            .map_err(|e| refuse(e, &format!("{}: kernel arguments", kern.name)))?;
        if self.ka_buf.len() as u64 > Q_KERNARGS_BYTES {
            return Err(refuse(HipError::NotSupported, &format!("{}: {} bytes of kernel arguments", kern.name, self.ka_buf.len())));
        }
        let scratch = self.scratch_for(&kern.desc, &kern.name)?;
        let base = self.mc_base;
        let code = base + CODE + at + kern.code_at;
        if self.mode == 0 {
            akuma_amdgpu::psp::Vram::write(&mut self.compute, COMPUTE + Q_KERNARGS, &self.ka_buf);
            store_fence();
            let launch = Launch { code, kernargs: base + COMPUTE + Q_KERNARGS, grid, block, dynamic_lds, scratch };
            return self
                .gpu
                .dispatch_and_wait(&mut self.compute, &kern.desc, &launch, LAUNCH_TIMEOUT_US)
                .map(|_| ())
                .map_err(|e| refuse(HipError::LaunchFailure, &format!("{}: {e}", kern.name)));
        }
        let scratch_off = usize::try_from(self.scratch - self.arena_base()).map_err(|_| HipError::Unknown)?;
        if self.launcher.is_none() {
            // A fence value an earlier process (or boot) left must not satisfy a wait of ours.
            self.ram.write(scratch_off, &0u64.to_le_bytes());
            let l = Launcher::new(&mut self.gpu, &mut self.compute)
                .map_err(|e| refuse(HipError::LaunchFailure, &format!("{}: {e}", kern.name)))?;
            self.launcher = Some(l);
        }
        if self.mode >= 4 {
            return self.launch_queued(&kern.name, (m, host), &kern.desc, Launch { code, kernargs: 0, grid, block, dynamic_lds, scratch }, t0);
        }
        let kernargs = if self.mode >= 3 {
            self.ram.write(scratch_off + 256, &self.ka_buf);
            self.scratch + 256
        } else {
            akuma_amdgpu::psp::Vram::write(&mut self.compute, COMPUTE + Q_KERNARGS, &self.ka_buf);
            base + COMPUTE + Q_KERNARGS
        };
        store_fence();
        let fence = if self.mode >= 2 { self.scratch } else { base + COMPUTE + Q_FENCE };
        // GL2_INV: the host writes device memory directly (a device pointer is its own address),
        // so with the GART's pages cached in L2 (all but `GART_CONTROL`) a line read before that
        // write would be stale. The previous fence wrote GL2 back, so this only drops clean lines.
        let mask = if self.mode < 3 || self.code_dirty { gcr::ALL } else { gcr::GLK_INV | gcr::GLV_INV | gcr::GL1_INV | gcr::GL2_INV };
        let launch = Launch { code, kernargs, grid, block, dynamic_lds, scratch };
        let Some(l) = self.launcher.as_mut() else { return Err(HipError::Unknown) };
        let seq = l
            .launch(&self.gpu, &mut self.compute, &kern.desc, &launch, mask, fence, true)
            .map_err(|e| refuse(HipError::LaunchFailure, &format!("{}: {e}", kern.name)))?;
        self.code_dirty = false;
        let start = akuma_gpu_map::sys::monotonic_us();
        loop {
            let got = if self.mode >= 2 {
                self.fence_now()
            } else {
                self.compute.u64_at(COMPUTE + Q_FENCE)
            };
            if got == seq {
                break;
            }
            if akuma_gpu_map::sys::monotonic_us() - start > LAUNCH_TIMEOUT_US {
                let (active, rptr, wptr) = self.gpu.hqd_state();
                let ours = self.launcher.as_ref().map_or(0, Launcher::wptr);
                self.wedged = true;
                return Err(refuse(
                    HipError::LaunchFailure,
                    &format!("{}: timeout, hqd active={active} rptr={rptr:#x} wptr={wptr:#x}, published wptr={ours:#x}", kern.name),
                ));
            }
            core::hint::spin_loop();
        }
        if self.stats.every > 0 {
            let done = akuma_gpu_map::sys::monotonic_us();
            self.stats.launch((m, host), &kern.name, start - t0, done - start);
        }
        if self.mode < 3 {
            return self.check_fault(&kern.name);
        }
        Ok(())
    }

    /// Mode 4: queue the launch and return. Its arguments go to the next block of the ring (a
    /// wrap drains first); at most [`MAX_IN_FLIGHT`] launches are queued.
    fn launch_queued(
        &mut self,
        name: &str,
        key: (usize, usize),
        desc: &codeobj::Descriptor,
        mut launch: Launch,
        t0: u64,
    ) -> Result<(), HipError> {
        let len = (self.ka_buf.len() as u64).max(1);
        let mut at = self.ka_next.next_multiple_of(64);
        if at + len > KA_RING_BYTES {
            self.drain()?;
            at = 0;
        }
        self.ka_next = at + len;
        let ring_off = usize::try_from(self.ka_ring - self.arena_base() + at).map_err(|_| HipError::Unknown)?;
        self.ram.write(ring_off, &self.ka_buf);
        launch.kernargs = self.ka_ring + at;
        if self.last_seq - self.done_seq >= MAX_IN_FLIGHT {
            let want = self.last_seq - (MAX_IN_FLIGHT - 1);
            self.wait_for(want, name)?;
        }
        store_fence();
        let mask = if self.code_dirty {
            gcr::ALL
        } else if self.host_wrote {
            gcr::GLK_INV | gcr::GLV_INV | gcr::GL1_INV | gcr::GL2_WB | gcr::GL2_INV
        } else {
            gcr::GLK_INV | gcr::GLV_INV | gcr::GL1_INV
        };
        let fence = self.scratch;
        // An idle GPU starts now: a held-back doorbell only pays while earlier work covers it.
        let idle = self.last_seq == 0 || self.fence_now() + u64::from(self.unrung) >= self.last_seq;
        let ring_now = idle || self.unrung + 1 >= BATCH_RING;
        let Some(l) = self.launcher.as_mut() else { return Err(HipError::Unknown) };
        let seq = l
            .launch(&self.gpu, &mut self.compute, desc, &launch, mask, fence, ring_now)
            .map_err(|e| refuse(HipError::LaunchFailure, &format!("{name}: {e}")))?;
        // Only now is the invalidation queued: a launch refused above leaves it to the next one.
        self.code_dirty = false;
        self.host_wrote = false;
        self.unrung = if ring_now { 0 } else { self.unrung + 1 };
        if self.done_seq == 0 {
            self.done_seq = seq - 1;
        }
        self.last_seq = seq;
        if self.stats.every > 0 {
            self.stats.launch(key, name, akuma_gpu_map::sys::monotonic_us() - t0, 0);
        }
        Ok(())
    }

    /// The fence's current value (mode 2 and later keep it in the arena).
    fn fence_now(&self) -> u64 {
        // Volatile: the GPU writes it, and a plain copy could be read once and kept across the wait loop.
        u64::from_le(self.ram.read64(usize::try_from(self.scratch - self.arena_base()).unwrap_or(0)))
    }

    /// Publish any batch of queued launches whose doorbell is still held back: the fence they
    /// will write cannot move until the GPU sees their commands. Every wait goes through
    /// here, so this is also where the batching invariant lives.
    fn ring_pending(&mut self) {
        if self.unrung == 0 {
            return;
        }
        if let Some(l) = self.launcher.as_mut() {
            l.ring(&mut self.compute);
        }
        self.unrung = 0;
    }

    const fn check_wedged(&self) -> Result<(), HipError> {
        if self.wedged || self.faulted { Err(HipError::LaunchFailure) } else { Ok(()) }
    }

    /// Open the queue and wait out whatever an earlier process left on it. A killed process's
    /// launches still run, and they write to the arena this one is about to fill.
    ///
    /// # Errors
    /// [`HipError::NoDevice`] if the queue will not open or does not drain (it needs a reload).
    fn take_queue(&mut self) -> Result<(), HipError> {
        let at = usize::try_from(self.scratch - self.arena_base()).map_err(|_| HipError::Unknown)?;
        self.ram.write64(at, 0);
        let mut l = Launcher::new(&mut self.gpu, &mut self.compute).map_err(|e| refuse(HipError::NoDevice, &format!("init: {e}")))?;
        let seq = l.fence(&mut self.compute, self.scratch);
        self.launcher = Some(l);
        self.done_seq = seq - 1;
        self.last_seq = seq;
        self.wait_for(seq, "init, draining the queue")
            .map_err(|_| refuse(HipError::NoDevice, "init: the queue is stuck on an earlier process's launch; reload it: gpu queue; gpu gart"))?;
        // Theirs, not ours: taken here so that this process's first wait does not fail for it.
        if let (status @ 1.., page) = self.gpu.vm_fault() {
            std::eprintln!("akuma-hip: an earlier process left a VM fault, status {status:#x} page {page:#x}; cleared");
        }
        Ok(())
    }

    /// Wait until the fence reaches `seq` (sequences only grow within a process).
    fn wait_for(&mut self, seq: u64, what: &str) -> Result<(), HipError> {
        self.ring_pending();
        if self.done_seq >= seq {
            return Ok(());
        }
        self.check_wedged()?;
        let start = akuma_gpu_map::sys::monotonic_us();
        let mut polls = 0u64;
        loop {
            let got = self.fence_now();
            if got >= seq && got <= self.last_seq {
                self.done_seq = got;
                break;
            }
            // The fence is polled each time round, the clock (for the timeout) every 32nd.
            polls += 1;
            if (self.park > 0 || polls.is_multiple_of(32)) && akuma_gpu_map::sys::monotonic_us() - start > LAUNCH_TIMEOUT_US {
                let (active, rptr, wptr) = self.gpu.hqd_state();
                let ours = self.launcher.as_ref().map_or(0, Launcher::wptr);
                self.wedged = true;
                return Err(refuse(
                    HipError::LaunchFailure,
                    &format!("{what}: timeout waiting for fence {seq:#x} (at {got:#x}), hqd active={active} rptr={rptr:#x} wptr={wptr:#x}, published wptr={ours:#x}"),
                ));
            }
            if self.park > 0 {
                self.ram.park64(usize::try_from(self.scratch - self.arena_base()).unwrap_or(0), got, self.park);
            } else {
                core::hint::spin_loop();
            }
        }
        if self.stats.every > 0 {
            self.stats.wait_us += akuma_gpu_map::sys::monotonic_us() - start;
            self.stats.waits += 1;
            self.stats.polls += polls;
        }
        Ok(())
    }

    /// Wait for every queued launch, then report a VM fault any of them caused. Every host
    /// access to device memory and every sync point goes through here.
    ///
    /// # Errors
    /// [`HipError::LaunchFailure`] for a timeout or a fault (logged).
    pub fn drain(&mut self) -> Result<(), HipError> {
        // After a timeout in the synchronous modes the counters agree while a kernel may still run.
        self.check_wedged()?;
        if self.last_seq > self.done_seq {
            self.wait_for(self.last_seq, "drain")?;
            return self.check_fault("drain");
        }
        Ok(())
    }

    /// Times a copy for `AKUMA_HIP_STATS` (`f` runs either way).
    pub fn timed_copy<T>(&mut self, bytes: usize, f: impl FnOnce(&mut Self) -> T) -> T {
        if self.stats.every == 0 {
            return f(self);
        }
        let t = akuma_gpu_map::sys::monotonic_us();
        let r = f(self);
        self.stats.copies += 1;
        self.stats.copy_bytes += bytes as u64;
        self.stats.copy_us += akuma_gpu_map::sys::monotonic_us() - t;
        r
    }

    /// The scratch buffer for a kernel with private memory, grown (replaced) when this kernel
    /// needs more per wave than any before it.
    fn scratch_for(&mut self, d: &codeobj::Descriptor, name: &str) -> Result<Option<codeobj::Scratch>, HipError> {
        let need = d.scratch_wave_bytes();
        if need == 0 {
            return Ok(None);
        }
        let (base, wave_bytes) = match self.scratch_buf {
            Some((at, have)) if have >= need => (at, have),
            old => {
                if let Some((at, _)) = old {
                    self.drain()?;
                    self.arena.free(GpuAddr::new(at));
                    self.scratch_buf = None;
                }
                let bytes = u64::from(need) * u64::from(SCRATCH_WAVES) * SCRATCH_SES;
                let at = self.arena.alloc(bytes).ok_or_else(|| {
                    refuse(HipError::OutOfMemory, &format!("{name}: {bytes} bytes of scratch ({need} a wave)"))
                })?.get();
                self.scratch_buf = Some((at, need));
                (at, need)
            }
        };
        Ok(Some(codeobj::Scratch { base, wave_bytes, waves: SCRATCH_WAVES }))
    }

    /// The kernel descriptor behind host stub `host`.
    fn descriptor(&self, host: usize, what: &str) -> Result<(std::string::String, codeobj::Descriptor), HipError> {
        let (m, name) = self
            .registry
            .function(host)
            .map(|(m, n)| (m, std::string::String::from(n)))
            .ok_or_else(|| refuse(HipError::InvalidDeviceFunction, &format!("{what} of unregistered stub {host:#x}")))?;
        let module = self.registry.module(m).ok_or(HipError::InvalidHandle)?;
        let elf = hsameta::bundle_code_object(&module.bundle, "gfx1153").ok().flatten().ok_or(HipError::InvalidDeviceFunction)?;
        let kern = codeobj::kernel(elf, &name).map_err(|e| refuse(HipError::InvalidDeviceFunction, &format!("{name}: {e:?}")))?;
        Ok((name, kern.desc))
    }

    /// `hipFuncSetAttribute(MaxDynamicSharedMemorySize)`: can `host` be launched with `bytes`
    /// of dynamic LDS?
    ///
    /// # Errors
    /// [`HipError::InvalidValue`] past the workgroup's 64 KiB (logged).
    pub fn allow_dynamic_lds(&self, host: usize, bytes: i64) -> Result<(), HipError> {
        let (name, d) = self.descriptor(host, "hipFuncSetAttribute")?;
        let fits = u32::try_from(bytes).ok().and_then(|b| b.checked_add(d.group_segment_fixed_size)).is_some_and(|t| t <= codeobj::MAX_LDS);
        if fits { Ok(()) } else { Err(refuse(HipError::InvalidValue, &format!("{name}: {bytes} bytes of dynamic LDS"))) }
    }

    /// `hipOccupancyMaxActiveBlocksPerMultiprocessor`: workgroups of `block` threads with
    /// `dynamic` bytes of LDS that fit on one CU at once, limited by waves (2 SIMDs of 16), by
    /// VGPRs (1024 per SIMD lane, assumed: the smaller RDNA3 register file), and by 64 KiB of
    /// LDS. An estimate for grid sizing; ggml uses it for nothing else.
    ///
    /// # Errors
    /// As [`descriptor`](Self::descriptor).
    pub fn occupancy(&self, host: usize, block: u32, dynamic: u64) -> Result<u32, HipError> {
        let (_, d) = self.descriptor(host, "hipOccupancyMaxActiveBlocksPerMultiprocessor")?;
        let wave = if d.wave32() { 32 } else { 64 };
        let waves_per_block = block.max(1).div_ceil(wave);
        let waves_per_simd = (1024 / d.vgprs().max(1)).min(16);
        let by_waves = 2 * waves_per_simd / waves_per_block;
        let lds = u64::from(d.group_segment_fixed_size) + dynamic;
        let by_lds = u64::from(codeobj::MAX_LDS).checked_div(lds).map_or(u32::MAX, |n| u32::try_from(n).unwrap_or(u32::MAX));
        Ok(by_waves.min(by_lds))
    }

    /// A new stream or event handle.
    pub fn new_handle(&mut self, kind: Handle) -> u64 {
        self.next_handle += 16;
        self.handles.insert(self.next_handle, kind);
        self.next_handle
    }

    /// Check that `h` is a live handle of `kind`. Streams also accept HIP's reserved values: 0
    /// the null stream, 1 `hipStreamLegacy`, 2 `hipStreamPerThread` (`hip_runtime_api.h`).
    ///
    /// # Errors
    /// [`HipError::InvalidHandle`] (logged).
    pub fn check_handle(&self, h: u64, kind: Handle, what: &str) -> Result<(), HipError> {
        if (h <= 2 && kind == Handle::Stream) || self.handles.get(&h) == Some(&kind) {
            Ok(())
        } else {
            Err(refuse(HipError::InvalidHandle, &format!("{what}: {h:#x} is not a live {kind:?}")))
        }
    }

    /// Destroy handle `h` of `kind`.
    ///
    /// # Errors
    /// As [`check_handle`](Self::check_handle).
    pub fn drop_handle(&mut self, h: u64, kind: Handle, what: &str) -> Result<(), HipError> {
        if h > 2 || kind == Handle::Event {
            self.check_handle(h, kind, what)?;
            self.handles.remove(&h);
        }
        Ok(())
    }

    /// The device pointer for host pointer `p`: memory from `hipHostMalloc` is the arena, where
    /// both are the same address. Anything else is not mapped for the GPU.
    ///
    /// # Errors
    /// [`HipError::InvalidValue`] (logged).
    pub fn device_pointer(&self, p: u64) -> Result<u64, HipError> {
        self.arena
            .check(GpuAddr::new(p), 0)
            .map(|_| p)
            .ok_or_else(|| refuse(HipError::InvalidValue, &format!("hipHostGetDevicePointer({p:#x}): not memory from hipHostMalloc")))
    }

    /// `hipMemAdvise`: a hint, accepted for live device memory.
    ///
    /// # Errors
    /// [`HipError::InvalidDevicePointer`].
    pub fn advise(&self, p: u64, len: u64) -> Result<(), HipError> {
        self.device(p, len, "hipMemAdvise").map(|_| ())
    }

    /// `hipGetDeviceProperties`.
    pub fn properties(&self, b: &mut [u8; crate::props::off::SIZE]) {
        let (free, total) = self.mem_info();
        let _ = free;
        crate::props::fill(b, total, self.gpu.info.device);
    }

    fn check_fault(&mut self, name: &str) -> Result<(), HipError> {
        match self.gpu.vm_fault() {
            (0, _) => Ok(()),
            (status, page) => {
                self.faulted = true;
                Err(refuse(HipError::LaunchFailure, &format!("{name}: VM fault status {status:#x} page {page:#x}")))
            }
        }
    }

    /// `hipDeviceSynchronize`: launches have finished; report a VM fault any of them caused.
    ///
    /// # Errors
    /// [`HipError::LaunchFailure`].
    pub fn synchronize(&mut self) -> Result<(), HipError> {
        self.drain()?;
        self.check_fault("synchronize")
    }

    fn arena_base(&self) -> u64 {
        GART_VA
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
