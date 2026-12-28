//! Running work on the GPU, once `gpu` has brought it up: the device, its register and VRAM
//! windows, the compute queue's submitter, and one dispatch waited on by a fence.
//!
//! Shared by the `gpu` command-line tool and the HIP shim (`libamdhip64`), so the two cannot
//! drift. No `unsafe`: every mapping and system call is `akuma-gpu-map`'s, every decision
//! `akuma-amdgpu`'s. `no_std` + `alloc`, so it links into Akuma's static tools and into a musl
//! process alike.
//!
//! **The VRAM layout** is fixed (the constants below). `gpu` brings the GPU up into it (`gpu psp
//! ring`, `gpu psp load`, `gpu queue`, `gpu gart`); after that, any process that opens
//! `/dev/gpu0` can find the queue, its write pointer and the GART by these addresses.

#![no_std]
#![forbid(unsafe_code)]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use core::fmt;

use akuma_amdgpu::codeobj::{self, Descriptor, Launch};
use akuma_amdgpu::compute::{self, Block, Queue, pm4, regs as cr};
use akuma_amdgpu::{GpuAddr, Regs, discovery, gart, psp};
use akuma_gpu_map::sys::{self, Fd};
use akuma_gpu_map::{Kind, Mapping, store_fence};
use akuma_gpudev::{Info, bar_offset};
use akuma_primitives::addr::PhysAddr;

/// The driver's work area in VRAM: ring, command buffer, fence, firmware staging. Clear of the
/// fbcon framebuffer and the SMU pages (`/dev/gpu0` refuses those anyway).
pub const WORK: u64 = 0x1000_0000;
pub const WORK_BYTES: u64 = 0x20_0000;
pub const LAYOUT: psp::Layout =
    psp::Layout { ring: WORK, cmd: WORK + 0x1_0000, fence: WORK + 0x1_1000, fw: WORK + 0x10_0000 };
/// Where Linux put the PSP TMR on this machine ("reserve 0x1100000 from 0x801c000000").
pub const TMR: u64 = 0x1c00_0000;
/// The MMHUB registers that say where VRAM is: `MMMC_VM_FB_OFFSET`, `_FB_LOCATION_BASE`
/// (`mmhub_3_3_0`, segment 1; both in 16 MiB units).
pub const MMHUB_FB_OFFSET: u32 = 0x9d7;
pub const MMHUB_FB_LOCATION_BASE: u32 = 0x9ec;

/// The compute queue's area in VRAM, apart from the PSP's (whose ring stays live).
pub const COMPUTE: u64 = 0x1100_0000;
pub const COMPUTE_BYTES: u64 = 0x10_0000;
pub const Q_RING: u64 = 0x0000;
pub const Q_RING_BYTES: u32 = 4096;
pub const Q_EOP: u64 = 0x1000;
pub const Q_MQD: u64 = 0x2000;
pub const Q_RPTR: u64 = 0x3000;
/// Where this driver keeps the queue's write pointer (in dwords) between runs; also the
/// HQD's poll address, with polling off.
pub const Q_WPTR: u64 = 0x3008;
/// `WRITE_DATA`'s target.
pub const Q_TEST: u64 = 0x3100;
/// `RELEASE_MEM`'s 64-bit fence.
pub const Q_FENCE: u64 = 0x3200;
/// A kernel's arguments (at most [`Q_KERNARGS_BYTES`]).
pub const Q_KERNARGS: u64 = 0x3300;
pub const Q_KERNARGS_BYTES: u64 = 0x0d00;
/// A small code object's image (at most 64 KiB) and the test kernels' output buffer.
pub const Q_CODE: u64 = 0x1_0000;
pub const Q_CODE_BYTES: usize = 0x1_0000;
pub const Q_OUT: u64 = 0x2_0000;
pub const Q_OUT_BYTES: u64 = 0x1_0000;
pub const HUB_DEFAULT_PAGE: u64 = 0x4000;
pub const HUB_FAULT_PAGE: u64 = 0x5000;
pub const HUB_PAGE_TABLE: u64 = 0x6000;
/// `AMDGPU_NAVI10_DOORBELL_MEC_RING0` (64-bit doorbell 3), in dwords.
pub const Q_DOORBELL_DW: u32 = 3 * 2;

/// Large code objects (a HIP program's, llama.cpp's): 224 MiB of VRAM below [`WORK`], above the
/// framebuffer and the SMU pages.
pub const CODE: u64 = 0x0200_0000;
pub const CODE_BYTES: u64 = 0x0e00_0000;

/// Where the GART's PTE array lives in VRAM: after the compute area, clear of the TMR
/// (0x1c00_0000); room for 128 MiB of PTEs, enough for 64 GiB of RAM.
pub const GART_TABLE: u64 = 0x1200_0000;
pub const GART_TABLE_MAX: u64 = 0x0800_0000;
/// Where the gpumem= block appears in the GPU's address space: 1 TiB, far from VRAM's 512 GiB.
/// The HIP shim maps it at the same CPU address, so one pointer names a byte for both.
pub const GART_VA: u64 = 0x100_0000_0000;
/// The head of the GART block that `gpu gart` maps uncached: what the CPU writes while launches
/// run (the HIP runtime's fence and argument ring) lives here, the rest is cached in GL2. One
/// 2 MiB fragment.
pub const GART_CONTROL: u64 = 2 << 20;

/// Where every guard refusal is kept, so a surprising input is found after the fact even when
/// nobody watched the terminal (p5 is the root; Pop can read it after any reset).
pub const REFUSALS_LOG: &str = "/var/log/gpu-refusals.log";

/// A guard refused something: say it on stderr and append it, timestamped, to [`REFUSALS_LOG`].
pub fn refusal(who: &str, msg: &str) {
    let line = format!("[{} us] {who}: REFUSED {msg}\n", sys::monotonic_us());
    sys::write_stderr(line.as_bytes());
    let _ = sys::append(REFUSALS_LOG, line.as_bytes());
}

/// What went wrong.
#[derive(Debug)]
pub enum Error {
    /// `/dev/gpu0` would not open (errno).
    Open(u64),
    /// `GPU_IOC_INFO` failed (errno).
    Info(u64),
    /// A mapping was refused.
    Map { bar: usize, at: u64, len: u64, errno: u64 },
    Discovery(String),
    /// MMHUB and the kernel disagree on where VRAM is.
    VramBase { mmhub: u64, kernel: u64 },
    /// No `gpumem=` block.
    NoSysmem,
    /// The HQD is not active: `gpu queue` has not run.
    QueueDown,
    /// Context 0 does not map gpumem: `gpu gart` has not run.
    GartDown,
    Dispatch(codeobj::Error),
    /// The fence did not land in time.
    Timeout { active: u32, rptr: u32, wptr: u32 },
    /// The GPU reported a VM fault (status, page).
    VmFault { status: u32, page: u64 },
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Open(e) => write!(f, "cannot open /dev/gpu0 (errno {e}; host root only, one owner at a time)"),
            Self::Info(e) => write!(f, "GPU_IOC_INFO failed (errno {e})"),
            Self::Map { bar, at, len, errno } => write!(f, "mmap of bar{bar} at {at:#x} (+{len:#x}) refused: errno {errno}"),
            Self::Discovery(m) => write!(f, "IP discovery: {m}"),
            Self::VramBase { mmhub, kernel } => write!(f, "MMHUB says VRAM is at {mmhub:#x}, the kernel said {kernel:#x}"),
            Self::NoSysmem => write!(f, "no gpumem= RAM: boot the kernel with gpumem=<MiB>"),
            Self::QueueDown => write!(f, "the HQD is not active: run `gpu queue` first"),
            Self::GartDown => write!(f, "context 0 does not map gpumem: run `gpu gart` first"),
            Self::Dispatch(e) => write!(f, "dispatch: {e:?}"),
            Self::Timeout { active, rptr, wptr } => {
                write!(f, "fence not signalled after 2 s (hqd active={active} rptr={rptr} wptr={wptr})")
            }
            Self::VmFault { status, page } => write!(f, "vm fault: status {status:#010x}, page {page:#x}"),
        }
    }
}

/// BAR5, the registers, as dword-indexed `Regs`, with the PSP's mailbox fenced.
pub struct Mmio {
    pub map: Mapping,
    /// MP0's register base, once IP discovery has found it; until then no write is allowed.
    pub mp0: Option<u32>,
}

impl Regs for Mmio {
    fn read(&mut self, index: u32) -> u32 {
        self.map.read32(index as usize * 4)
    }
    fn write(&mut self, index: u32, value: u32) {
        // `psp::mailbox_write_allowed`: outside the PSP ring's own registers no C2PMSG write
        // happens, so nothing this driver does can reach the PSP bootloader or its flash
        // paths. A refusal is a bug worth seeing: log exactly what was attempted, then stop.
        let allowed = self.mp0.is_some_and(|mp0| psp::mailbox_write_allowed(mp0, index));
        if !allowed {
            let what = match self.mp0 {
                Some(mp0) => format!("PSP mailbox C2PMSG_{}", index - psp::c2pmsg(mp0, 0)),
                None => String::from("a register write before IP discovery"),
            };
            refusal("gpu", &format!("register write {value:#010x} to dword {index:#x} ({what}); stopping"));
            panic!("refused register write");
        }
        self.map.write32(index as usize * 4, value);
    }
    fn delay_us(&mut self, us: u32) {
        let until = sys::monotonic_us() + u64::from(us);
        while sys::monotonic_us() < until {
            core::hint::spin_loop();
        }
    }
}

/// A window `[start, start + len)` of VRAM, mapped write-combining.
pub struct Window {
    pub map: Mapping,
    /// The VRAM offset of the mapping's first byte.
    pub start: u64,
}

impl Window {
    #[track_caller]
    fn off(&self, offset: u64) -> usize {
        let rel = offset.checked_sub(self.start);
        let rel = rel.unwrap_or_else(|| panic!("VRAM {offset:#x} below the window at {:#x}", self.start));
        usize::try_from(rel).unwrap_or(usize::MAX)
    }

    /// The little-endian `u32` at VRAM `off`.
    pub fn u32_at(&mut self, off: u64) -> u32 {
        let mut b = [0u8; 4];
        psp::Vram::read(self, off, &mut b);
        u32::from_le_bytes(b)
    }

    /// The `u64` at VRAM `off`, as two dword reads (low first).
    pub fn u64_at(&mut self, off: u64) -> u64 {
        u64::from(self.u32_at(off)) | (u64::from(self.u32_at(off + 4)) << 32)
    }

    /// `v` at VRAM `off` (8-byte aligned), as one store.
    pub fn write_u64(&mut self, off: u64, v: u64) {
        self.map.write64(self.off(off), v);
    }

    /// The little-endian dwords in `words`, at VRAM `off`.
    pub fn write_u32s(&mut self, off: u64, words: &[u32]) {
        self.map.write32s(self.off(off), words);
    }
}

impl psp::Vram for Window {
    fn write(&mut self, offset: u64, bytes: &[u8]) {
        self.map.write(self.off(offset), bytes);
    }
    fn read(&mut self, offset: u64, out: &mut [u8]) {
        self.map.read(self.off(offset), out);
    }
    fn fence(&mut self) {
        // Drain the write-combining buffers before the doorbell-like register write.
        store_fence();
    }
}

/// The opened device and the IP blocks the driver uses.
pub struct Gpu {
    pub fd: Fd,
    pub info: Info,
    pub regs: Mmio,
    pub vram_bytes: u64,
    pub mp0: u32,
    pub gc: discovery::Ip,
    pub mmhub: discovery::Ip,
    pub nbif: discovery::Ip,
}

impl Gpu {
    /// Open `/dev/gpu0`, map the registers and find the IP blocks in the discovery table.
    ///
    /// # Errors
    /// [`Error::Open`], [`Error::Info`], [`Error::Map`], [`Error::Discovery`].
    pub fn open() -> Result<Self, Error> {
        let fd = Fd::open("/dev/gpu0", sys::O_RDWR | sys::O_CLOEXEC).map_err(Error::Open)?;
        let info = sys::gpu_info(&fd).map_err(Error::Info)?;
        let regs_bar = info.bars[5];
        let vram = info.bars[usize::from(info.wc_bar)];
        let mut regs = Mmio { map: map(&fd, 5, 0, regs_bar.size, true)?, mp0: None };
        let vram_bytes = vram.size;
        // The discovery table: the top 64 KiB of VRAM, read only.
        let top =
            map(&fd, usize::from(info.wc_bar), vram_bytes - discovery::OFFSET_FROM_TOP, discovery::OFFSET_FROM_TOP, false)?;
        let mut table = alloc::vec![0u8; discovery::TABLE_BYTES];
        top.read(0, &mut table);
        let find = |id, name| match discovery::find(&table, id, 0) {
            Ok(Some(ip)) => Ok(ip),
            Ok(None) => Err(Error::Discovery(format!("no {name}"))),
            Err(e) => Err(Error::Discovery(format!("{e:?}"))),
        };
        let mp0 = find(discovery::hw_id::MP0, "MP0")?;
        let gc = find(discovery::hw_id::GC, "GC")?;
        let mmhub = find(discovery::hw_id::MMHUB, "MMHUB")?;
        let nbif = find(discovery::hw_id::NBIF, "NBIF")?;
        regs.mp0 = Some(mp0.bases[0]);
        Ok(Self { fd, info, regs, vram_bytes, mp0: mp0.bases[0], gc, mmhub, nbif })
    }

    /// Map `len` bytes at `at` of BAR `bar` (or `akuma_gpudev::SYSMEM`).
    ///
    /// # Errors
    /// [`Error::Map`].
    pub fn map(&self, bar: usize, at: u64, len: u64, writable: bool) -> Result<Mapping, Error> {
        map(&self.fd, bar, at, len, writable)
    }

    /// A window of VRAM.
    ///
    /// # Errors
    /// [`Error::Map`].
    pub fn vram_window(&self, start: u64, len: u64) -> Result<Window, Error> {
        Ok(Window { map: self.map(usize::from(self.info.wc_bar), start, len, true)?, start })
    }

    /// The PSP's work area.
    ///
    /// # Errors
    /// [`Error::Map`].
    pub fn work_window(&self) -> Result<Window, Error> {
        self.vram_window(WORK, WORK_BYTES)
    }

    /// The compute queue's area.
    ///
    /// # Errors
    /// [`Error::Map`].
    pub fn compute_window(&self) -> Result<Window, Error> {
        self.vram_window(COMPUTE, COMPUTE_BYTES)
    }

    /// Where VRAM is, for the GPU (MC) and for the CPU (system physical).
    ///
    /// # Errors
    /// [`Error::VramBase`] if MMHUB disagrees with the kernel; [`Error::Discovery`].
    pub fn addressing(&mut self) -> Result<psp::Addressing, Error> {
        let reg = |seg, off| self.mmhub.reg(seg, off).ok_or_else(|| Error::Discovery(String::from("MMHUB segment missing")));
        let (off_reg, base_reg) = (reg(1, MMHUB_FB_OFFSET)?, reg(1, MMHUB_FB_LOCATION_BASE)?);
        let sys = u64::from(self.regs.read(off_reg)) << 24;
        let mc = u64::from(self.regs.read(base_reg) & 0x00ff_ffff) << 24;
        if mc != self.info.vram_mc_base {
            return Err(Error::VramBase { mmhub: mc, kernel: self.info.vram_mc_base });
        }
        Ok(psp::Addressing { mc_base: mc, sys_base: sys })
    }

    /// Read a GC register.
    ///
    /// # Panics
    /// If discovery gave GC no such segment (the register tables and the chip disagree).
    pub fn gc_read(&mut self, (seg, off): (usize, u32)) -> u32 {
        let i = self.gc.reg(seg, off).expect("GC segment missing");
        self.regs.read(i)
    }

    /// The compute queue as `gpu queue` loads it.
    ///
    /// # Errors
    /// As [`addressing`](Self::addressing).
    pub fn queue_desc(&mut self) -> Result<Queue, Error> {
        let mc = self.addressing()?.mc_base + COMPUTE;
        Ok(Queue {
            me: 1,
            pipe: 0,
            queue: 0,
            ring: mc + Q_RING,
            ring_bytes: Q_RING_BYTES,
            eop: mc + Q_EOP,
            mqd: mc + Q_MQD,
            rptr_report: mc + Q_RPTR,
            wptr_poll: mc + Q_WPTR,
            doorbell_dw: Q_DOORBELL_DW,
        })
    }

    /// `(CP_HQD_ACTIVE, rptr, wptr)` of ME1 pipe 0 queue 0.
    pub fn hqd_state(&mut self) -> (u32, u32, u32) {
        let gc = self.gc;
        let mut b = Block { regs: &mut self.regs, ip: &gc };
        compute::grbm_select(&mut b, 1, 0, 0);
        let s = (b.read(cr::CP_HQD_ACTIVE), b.read(cr::CP_HQD_PQ_RPTR), b.read(cr::CP_HQD_PQ_WPTR_LO));
        compute::grbm_select(&mut b, 0, 0, 0);
        s
    }

    /// The GART over the `gpumem=` block, as `gpu gart` sets it up.
    ///
    /// # Errors
    /// [`Error::NoSysmem`]; as [`addressing`](Self::addressing).
    pub fn gart_desc(&mut self) -> Result<gart::Gart, Error> {
        let sm = self.info.sysmem;
        if sm.size == 0 {
            return Err(Error::NoSysmem);
        }
        let table = self.addressing()?.sys_base + GART_TABLE;
        let frag = if sm.phys.is_multiple_of(2 << 20) && sm.size.is_multiple_of(2 << 20) { 9 } else { 0 };
        Ok(gart::Gart { va: GART_VA, ram: PhysAddr::new(sm.phys), bytes: sm.size, table, mtype: gart::Mtype::Uncached, frag })
    }

    /// The VM fault status and the faulting page, taken from the GPU ([`gart::take_fault`]); status 0 means no GPU
    /// access has missed since the last call.
    pub fn vm_fault(&mut self) -> (u32, u64) {
        let gc = self.gc;
        gart::take_fault(&mut Block { regs: &mut self.regs, ip: &gc }).unwrap_or((0, 0))
    }

    /// Is the GPU ready for work: queue active, gpumem mapped by context 0?
    ///
    /// # Errors
    /// [`Error::QueueDown`], [`Error::GartDown`], and those of [`gart_desc`](Self::gart_desc).
    pub fn ready(&mut self) -> Result<gart::Gart, Error> {
        if self.hqd_state().0 & 1 == 0 {
            return Err(Error::QueueDown);
        }
        let desc = self.gart_desc()?;
        if self.gc_read(cr::GCVM_CONTEXT0_PAGE_TABLE_START_ADDR_LO32) != (desc.va >> 12) as u32 {
            return Err(Error::GartDown);
        }
        Ok(desc)
    }

    /// Submit one dispatch of the kernel `desc` (`launch`), then a fence, and wait for it.
    /// Returns the microseconds the fence took. The kernel's code and arguments must already be
    /// where `launch` says.
    ///
    /// # Errors
    /// [`Error::Dispatch`], [`Error::Timeout`] (after `timeout_us`), [`Error::VmFault`],
    /// [`Error::Map`].
    pub fn dispatch_and_wait(
        &mut self,
        win: &mut Window,
        desc: &Descriptor,
        launch: &Launch,
        timeout_us: u64,
    ) -> Result<u64, Error> {
        let mc = self.addressing()?.mc_base + COMPUTE;
        let gc = self.gc;
        {
            let mut b = Block { regs: &mut self.regs, ip: &gc };
            compute::shader_setup(&mut b);
        }
        let mut pkt = [0u32; 64];
        let used = codeobj::dispatch(desc, launch, gc.bases[0], &mut pkt).map_err(Error::Dispatch)?;
        let seq = 0x4_0000_0000 | (sys::monotonic_us() & 0xffff_ffff);
        psp::Vram::write(win, COMPUTE + Q_FENCE, &0u64.to_le_bytes());
        psp::Vram::fence(win);
        let mut sub = Submitter::new(self, win)?;
        sub.submit(win, &pkt[..used]);
        sub.submit(win, &pm4::release_mem(GpuAddr::new(mc + Q_FENCE), seq));
        let start = sys::monotonic_us();
        loop {
            if win.u64_at(COMPUTE + Q_FENCE) == seq {
                break;
            }
            if sys::monotonic_us() - start > timeout_us {
                let (active, rptr, wptr) = self.hqd_state();
                return Err(Error::Timeout { active, rptr, wptr });
            }
        }
        let took = sys::monotonic_us() - start;
        match self.vm_fault() {
            (0, _) => Ok(took),
            (status, page) => Err(Error::VmFault { status, page }),
        }
    }
}

fn map(fd: &Fd, bar: usize, at: u64, len: u64, writable: bool) -> Result<Mapping, Error> {
    let kind = if bar == akuma_gpudev::SYSMEM { Kind::Ram } else { Kind::Device };
    let n = usize::try_from(len).unwrap_or(usize::MAX);
    Mapping::new(fd.raw(), bar_offset(bar, at), n, writable, kind).map_err(|errno| Error::Map { bar, at, len, errno })
}

/// The queue's write pointer, kept in VRAM between runs, and a submit that rings the doorbell.
pub struct Submitter {
    doorbell: Mapping,
    wptr: u64,
}

impl Submitter {
    /// # Errors
    /// [`Error::Map`] for the doorbell page.
    pub fn new(g: &Gpu, w: &mut Window) -> Result<Self, Error> {
        let doorbell = g.map(2, 0, 4096, true)?;
        let wptr = w.u64_at(COMPUTE + Q_WPTR);
        Ok(Self { doorbell, wptr })
    }

    pub fn submit(&mut self, w: &mut Window, words: &[u32]) {
        self.put(w, words);
        self.ring(w);
    }

    /// Copy `words` into the ring without telling the GPU (one dword store per dword).
    pub fn put(&mut self, w: &mut Window, words: &[u32]) {
        let ring_dw = u64::from(Q_RING_BYTES / 4);
        let mut rest = words;
        while !rest.is_empty() {
            let at = self.wptr % ring_dw;
            let n = rest.len().min((ring_dw - at) as usize);
            w.write_u32s(COMPUTE + Q_RING + at * 4, &rest[..n]);
            self.wptr += n as u64;
            rest = &rest[n..];
        }
    }

    /// Publish the write pointer and ring the doorbell once.
    ///
    /// The ring, the arguments and the write pointer are written through BAR0, which passes
    /// the GPU's host data path (HDP): a read back through the same BAR makes the writes
    /// before it land before the doorbell does.
    pub fn ring(&mut self, w: &mut Window) {
        // One store: the next process adopts this value, and a kill between byte stores would leave it torn.
        w.write_u64(COMPUTE + Q_WPTR, self.wptr);
        psp::Vram::fence(w);
        let _ = w.u32_at(COMPUTE + Q_WPTR);
        self.doorbell.write64(Q_DOORBELL_DW as usize * 4, self.wptr);
    }
}

/// A queue kept open across launches: the doorbell mapped and the shader registers set once,
/// each launch one burst into the ring and (unless deferred) one doorbell.
pub struct Launcher {
    sub: Submitter,
    seq: u64,
    /// A `launch(.., ring: false)` has left a burst in the ring, unpublished.
    unrung: bool,
}

impl Launcher {
    /// # Errors
    /// [`Error::Map`] for the doorbell page.
    pub fn new(g: &mut Gpu, win: &mut Window) -> Result<Self, Error> {
        Self::setup(g);
        let sub = Submitter::new(g, win)?;
        // Unique per process: the fence's memory outlives the process, so a sequence that
        // restarts would match a fence an earlier run left behind.
        let seq = 0x5_0000_0000_0000 | (sys::monotonic_us() & 0xffff_ffff) << 16;
        Ok(Self { sub, seq, unrung: false })
    }

    /// Write the shader registers a launch depends on (`compute::shader_setup`) again.
    pub fn setup(g: &mut Gpu) {
        let gc = g.gc;
        let mut b = Block { regs: &mut g.regs, ip: &gc };
        compute::shader_setup(&mut b);
    }

    /// The queue's write pointer as this launcher last published it.
    pub fn wptr(&self) -> u64 {
        self.sub.wptr
    }

    /// Queue one dispatch followed by a fence that writes the returned sequence number to
    /// `fence` (a GPU address); does not wait. `gcr`: the caches to invalidate first
    /// ([`codeobj::dispatch_with`]). The dispatch starts only after every earlier one on the
    /// queue has finished (`CS_PARTIAL_FLUSH`), so launches may be queued back to back.
    ///
    /// `ring`: publish the write pointer and ring the doorbell now. `false` leaves the burst
    /// in the ring for [`Launcher::ring`] to publish with one doorbell for a batch of
    /// launches — the GPU cannot see any of them until then, and nothing may wait for their
    /// fences before that ring.
    ///
    /// # Errors
    /// [`Error::Dispatch`].
    pub fn launch(&mut self, g: &Gpu, win: &mut Window, desc: &Descriptor, launch: &Launch, gcr: u32, fence: u64, ring: bool) -> Result<u64, Error> {
        let mut pkt = [0u32; 2 + 72 + 8];
        pkt[..2].copy_from_slice(&pm4::cs_partial_flush());
        let used = 2 + codeobj::dispatch_with(desc, launch, g.gc.bases[0], gcr, &mut pkt[2..2 + 72]).map_err(Error::Dispatch)?;
        self.seq += 1;
        pkt[used..used + 8].copy_from_slice(&pm4::release_mem(GpuAddr::new(fence), self.seq));
        self.sub.put(win, &pkt[..used + 8]);
        self.unrung = true;
        if ring {
            self.ring(win);
        }
        Ok(self.seq)
    }

    /// A fence with no dispatch: `fence` gets the returned sequence number once everything
    /// queued before it has finished, an earlier process's launches included. Rung at once.
    pub fn fence(&mut self, win: &mut Window, fence: u64) -> u64 {
        self.seq += 1;
        let mut pkt = [0u32; 10];
        pkt[..2].copy_from_slice(&pm4::cs_partial_flush());
        pkt[2..].copy_from_slice(&pm4::release_mem(GpuAddr::new(fence), self.seq));
        self.sub.put(win, &pkt);
        self.unrung = true;
        self.ring(win);
        self.seq
    }

    /// Publish everything [`launch`](Self::launch) (`ring: false`) has left in the ring: the
    /// write pointer, one read-back and one doorbell for the whole batch. No-op when nothing
    /// is waiting.
    pub fn ring(&mut self, win: &mut Window) {
        if !self.unrung {
            return;
        }
        self.sub.ring(win);
        self.unrung = false;
    }
}
