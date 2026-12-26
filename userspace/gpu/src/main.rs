//! `gpu`: the userspace AMD GPU driver's command line (yoga7 Radeon 840M, GC 11.5.3).
//!
//! ```text
//! gpu health              read-only: PSP mailbox, GC status, the SMU's clocks/power/temperatures
//! gpu discovery           read-only: the IP blocks and their register bases
//! gpu psp ring            WRITES: create the PSP's kernel-mode ring (or adopt ours)
//! gpu psp load [step]     WRITES: keep GFX powered, LOAD_TOC, SETUP_TMR, LOAD_IP_FW x13,
//!                         AUTOLOAD_RLC, SMU EnableGfxImu, wait for the RLC;
//!                         `step` = toc | tmr | fw stops after that step
//! gpu queue               WRITES: GFX hub VMID 0, doorbell aperture, MEC unhalt, one compute
//!                         queue (ME1 pipe 0 queue 0) loaded into its HQD
//! gpu ping                WRITES: through the queue, SET_UCONFIG_REG to SCRATCH_REG0 (AMD's
//!                         ring test), then WRITE_DATA to VRAM; reads both back
//! gpu run iota [wgs]      WRITES: load /lib/gpu/kernels.elf, launch `iota` on `wgs` (default
//!                         4) workgroups of 64 threads, fence, check out[i] == i
//! gpu gfxoff allow|forbid WRITES: let the SMU power GFX down, or keep it up (/dev/power)
//! ```
//!
//! The protocol is `akuma-amdgpu` (`psp`, `ucode`, `discovery`, `gc11`); this file maps the
//! BARs through `/dev/gpu0` and turns them into its `Regs` and `Vram`. Process and log:
//! docs/archive/AMDGPU_DRIVER_LOG.md.
#![no_std]
#![no_main]

extern crate alloc;

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use akuma_amdgpu::codeobj::{self, Launch};
use akuma_amdgpu::compute::{self, Block, Hub, Queue, pm4, regs as cr};
use akuma_amdgpu::{Regs, discovery, gc11, psp, smu14, ucode};
use akuma_gpudev::{GPU_IOC_INFO, Info, bar_offset};
use libakuma::{close, eprint, exit, mmap_file, open, open_flags, print, read_fd, uptime, write_fd};

const USAGE: &str = "usage: gpu health | gpu discovery | gpu psp ring | gpu psp load [toc|tmr|fw] | gpu queue | gpu ping | gpu run iota [workgroups] | gpu gfxoff allow|forbid\n";

const PROT_READ: u32 = 0x1;
const PROT_WRITE: u32 = 0x2;
const MAP_SHARED: u32 = 0x1;

/// The driver's work area in VRAM: ring, command buffer, fence, firmware staging. Clear of the
/// fbcon framebuffer and the SMU pages (`/dev/gpu0` refuses those anyway).
const WORK: u64 = 0x1000_0000;
const WORK_BYTES: u64 = 0x20_0000;
const LAYOUT: psp::Layout =
    psp::Layout { ring: WORK, cmd: WORK + 0x1_0000, fence: WORK + 0x1_1000, fw: WORK + 0x10_0000 };
/// Where Linux put the PSP TMR on this machine ("reserve 0x1100000 from 0x801c000000").
const TMR: u64 = 0x1c00_0000;
/// The MMHUB registers that say where VRAM is: `MMMC_VM_FB_OFFSET`, `_FB_LOCATION_BASE`
/// (`mmhub_3_3_0`, segment 1; both in 16 MiB units).
const MMHUB_FB_OFFSET: u32 = 0x9d7;
const MMHUB_FB_LOCATION_BASE: u32 = 0x9ec;

const FW_DIR: &str = "/lib/firmware/amdgpu/";

/// The compute queue's area in VRAM, apart from the PSP's (whose ring stays live).
const COMPUTE: u64 = 0x1100_0000;
const COMPUTE_BYTES: u64 = 0x10_0000;
const Q_RING: u64 = 0x0000;
const Q_RING_BYTES: u32 = 4096;
const Q_EOP: u64 = 0x1000;
const Q_MQD: u64 = 0x2000;
const Q_RPTR: u64 = 0x3000;
/// Where this driver keeps the queue's write pointer (in dwords) between runs; also the
/// HQD's poll address, with polling off.
const Q_WPTR: u64 = 0x3008;
/// `WRITE_DATA`'s target.
const Q_TEST: u64 = 0x3100;
/// `RELEASE_MEM`'s 64-bit fence.
const Q_FENCE: u64 = 0x3200;
/// A kernel's arguments.
const Q_KERNARGS: u64 = 0x3300;
/// The code object's image (at most 64 KiB) and the kernels' output buffer.
const Q_CODE: u64 = 0x1_0000;
const Q_CODE_BYTES: usize = 0x1_0000;
const Q_OUT: u64 = 0x2_0000;
const Q_OUT_BYTES: u64 = 0x1_0000;
const KERNELS: &str = "/lib/gpu/kernels.elf";
const HUB_DEFAULT_PAGE: u64 = 0x4000;
const HUB_FAULT_PAGE: u64 = 0x5000;
const HUB_PAGE_TABLE: u64 = 0x6000;
/// `AMDGPU_NAVI10_DOORBELL_MEC_RING0` (64-bit doorbell 3), in dwords.
const Q_DOORBELL_DW: u32 = 3 * 2;

fn fail(msg: &str) -> ! {
    eprint("gpu: ");
    eprint(msg);
    eprint("\n");
    exit(1);
}

/// The register BAR, mapped.
struct Mmio {
    base: *mut u32,
    dwords: u32,
}

impl Regs for Mmio {
    fn read(&mut self, index: u32) -> u32 {
        assert!(index < self.dwords, "register outside BAR5");
        // SAFETY: `base` maps `dwords` registers of BAR5 (MAP_SHARED, uncached); `index` is in it.
        unsafe { self.base.add(index as usize).read_volatile() }
    }
    fn write(&mut self, index: u32, value: u32) {
        assert!(index < self.dwords, "register outside BAR5");
        // SAFETY: as `read`; the mapping is writable.
        unsafe { self.base.add(index as usize).write_volatile(value) }
    }
    fn delay_us(&mut self, us: u32) {
        let until = uptime() + u64::from(us);
        while uptime() < until {
            core::hint::spin_loop();
        }
    }
}

/// A window `[start, start + len)` of VRAM, mapped write-combining.
struct Window {
    base: *mut u8,
    start: u64,
    len: u64,
}

impl Window {
    fn at(&self, offset: u64, n: usize) -> *mut u8 {
        assert!(offset >= self.start && offset + n as u64 <= self.start + self.len, "VRAM access outside the window");
        // SAFETY: in bounds of the mapping, checked above.
        unsafe { self.base.add((offset - self.start) as usize) }
    }
}

impl psp::Vram for Window {
    fn write(&mut self, offset: u64, bytes: &[u8]) {
        let p = self.at(offset, bytes.len());
        for (i, b) in bytes.iter().enumerate() {
            // SAFETY: `at` checked the whole range.
            unsafe { p.add(i).write_volatile(*b) }
        }
    }
    fn read(&mut self, offset: u64, out: &mut [u8]) {
        let p = self.at(offset, out.len());
        for (i, b) in out.iter_mut().enumerate() {
            // SAFETY: `at` checked the whole range.
            *b = unsafe { p.add(i).read_volatile() };
        }
    }
    fn fence(&mut self) {
        // Drain the write-combining buffers before the doorbell-like register write.
        // SAFETY: `sfence` has no preconditions.
        unsafe { core::arch::x86_64::_mm_sfence() }
    }
}

struct Gpu {
    fd: i32,
    info: Info,
    regs: Mmio,
    vram_bytes: u64,
    mp0: u32,
    gc: discovery::Ip,
    mmhub: discovery::Ip,
    nbif: discovery::Ip,
}

fn map(fd: i32, bar: usize, at: u64, len: u64, prot: u32) -> *mut u8 {
    let off = bar_offset(bar, at);
    let p = mmap_file(0, len as usize, prot, MAP_SHARED, fd, off as usize);
    if p == usize::MAX || p > usize::MAX - 4096 {
        fail(&format!("mmap of bar{bar} at {at:#x} (+{len:#x}) refused: {}", -p.cast_signed()));
    }
    p as *mut u8
}

fn open_gpu() -> Gpu {
    let fd = open("/dev/gpu0", open_flags::O_RDWR | open_flags::O_CLOEXEC);
    if fd < 0 {
        fail("cannot open /dev/gpu0 (host root only; amdgpu must have offered it)");
    }
    let mut info = Info::default();
    let r = libakuma::syscall(
        libakuma::syscall::IOCTL,
        fd as u64,
        u64::from(GPU_IOC_INFO),
        akuma_pod::bytes_of_mut(&mut info).as_mut_ptr() as u64,
        0,
        0,
        0,
    );
    if r.cast_signed() < 0 {
        fail("GPU_IOC_INFO failed");
    }
    let regs_bar = info.bars[5];
    let vram = info.bars[usize::from(info.wc_bar)];
    let regs = Mmio { base: map(fd, 5, 0, regs_bar.size, PROT_READ | PROT_WRITE).cast(), dwords: (regs_bar.size / 4) as u32 };
    let vram_bytes = vram.size;
    // The discovery table: the top 64 KiB of VRAM, read only.
    let top = map(fd, usize::from(info.wc_bar), vram_bytes - discovery::OFFSET_FROM_TOP, discovery::OFFSET_FROM_TOP, PROT_READ);
    let mut table = alloc::vec![0u8; discovery::TABLE_BYTES];
    for (i, b) in table.iter_mut().enumerate() {
        // SAFETY: `top` maps 64 KiB; the table is the first 10 KiB.
        *b = unsafe { top.add(i).read_volatile() };
    }
    let find = |id, name| match discovery::find(&table, id, 0) {
        Ok(Some(ip)) => ip,
        Ok(None) => fail(&format!("IP discovery has no {name}")),
        Err(e) => fail(&format!("IP discovery: {e:?}")),
    };
    let mp0 = find(discovery::hw_id::MP0, "MP0");
    let gc = find(discovery::hw_id::GC, "GC");
    let mmhub = find(discovery::hw_id::MMHUB, "MMHUB");
    let nbif = find(discovery::hw_id::NBIF, "NBIF");
    Gpu { fd, info, regs, vram_bytes, mp0: mp0.bases[0], gc, mmhub, nbif }
}

impl Gpu {
    fn work_window(&self) -> Window {
        let p = map(self.fd, usize::from(self.info.wc_bar), WORK, WORK_BYTES, PROT_READ | PROT_WRITE);
        Window { base: p, start: WORK, len: WORK_BYTES }
    }

    fn addressing(&mut self) -> psp::Addressing {
        let reg = |seg, off| self.mmhub.reg(seg, off).unwrap_or_else(|| fail("MMHUB segment missing"));
        let (off_reg, base_reg) = (reg(1, MMHUB_FB_OFFSET), reg(1, MMHUB_FB_LOCATION_BASE));
        let sys = u64::from(self.regs.read(off_reg)) << 24;
        let mc = u64::from(self.regs.read(base_reg) & 0x00ff_ffff) << 24;
        if mc != self.info.vram_mc_base {
            fail(&format!("MMHUB says VRAM is at {mc:#x}, the kernel said {:#x}", self.info.vram_mc_base));
        }
        psp::Addressing { mc_base: mc, sys_base: sys }
    }

    fn gc_read(&mut self, (seg, off): (usize, u32)) -> u32 {
        let i = self.gc.reg(seg, off).unwrap_or_else(|| fail("GC segment missing"));
        self.regs.read(i)
    }
}

fn print_psp(s: &psp::State) {
    print(&format!(
        "psp: sos_alive={:#010x} ring_cmd={:#010x} ({}) wptr={} ring={:#x} size={:#x}\n",
        s.sos_version,
        s.ring_cmd,
        if s.ready() { "ready" } else { "busy/error" },
        s.wptr,
        s.ring_addr,
        s.ring_size
    ));
}

fn read_file(path: &str) -> Option<Vec<u8>> {
    let fd = open(path, open_flags::O_RDONLY | open_flags::O_CLOEXEC);
    if fd < 0 {
        return None;
    }
    let mut out = Vec::new();
    let mut buf = [0u8; 16384];
    loop {
        let n = read_fd(fd, &mut buf);
        if n < 0 {
            close(fd);
            return None;
        }
        if n == 0 {
            break;
        }
        out.extend_from_slice(&buf[..n as usize]);
    }
    close(fd);
    Some(out)
}

fn firmware(name: &str) -> Vec<u8> {
    let path = format!("{FW_DIR}{name}");
    read_file(&path).unwrap_or_else(|| fail(&format!("cannot read {path}")))
}

fn health(g: &mut Gpu) {
    print_psp(&psp::state(&mut g.regs, g.mp0));
    let grbm = g.gc_read(gc11::GRBM_STATUS);
    let cp = g.gc_read(gc11::CP_STAT);
    let boot = g.gc_read(gc11::RLC_RLCS_BOOTLOAD_STATUS);
    let fault = g.gc_read(gc11::GCVM_L2_PROTECTION_FAULT_STATUS);
    print(&format!(
        "gc: grbm_status={grbm:#010x}{} cp_stat={cp:#010x} rlc_bootload={boot:#010x} (complete={} iram_loaded={} iram_done={} gfx_init={}) vm_fault={fault:#010x}\n",
        if grbm & gc11::GRBM_GUI_ACTIVE != 0 { " busy" } else { "" },
        u8::from(boot & gc11::BOOTLOAD_COMPLETE != 0),
        u8::from(boot & gc11::BOOTLOAD_RLC_GPM_IRAM_LOADED != 0),
        u8::from(boot & gc11::BOOTLOAD_RLC_GPM_IRAM_DONE != 0),
        u8::from(boot & gc11::BOOTLOAD_GFX_INIT_DONE != 0),
    ));
    // `/proc/power` shows the SMU table as of the last `smu_metrics=1`; ask for a fresh one.
    if !power_ctl(b"smu_metrics=1\n") {
        print("smu: metrics refresh refused; the lines below may be old\n");
    }
    match read_file("/proc/power") {
        Some(p) => {
            for line in String::from_utf8_lossy(&p).lines() {
                if line.starts_with("smu_metrics=") || line.starts_with("smu_thermal=") || line.starts_with("gfxoff=") {
                    print(line);
                    print("\n");
                }
            }
        }
        None => print("smu: /proc/power unreadable\n"),
    }
}

fn discovery_list(g: &Gpu) {
    let top = map(g.fd, usize::from(g.info.wc_bar), g.vram_bytes - discovery::OFFSET_FROM_TOP, discovery::OFFSET_FROM_TOP, PROT_READ);
    let mut table = alloc::vec![0u8; discovery::TABLE_BYTES];
    for (i, b) in table.iter_mut().enumerate() {
        // SAFETY: `top` maps 64 KiB.
        *b = unsafe { top.add(i).read_volatile() };
    }
    let r = discovery::for_each_ip(&table, |ip| {
        print(&format!(
            "hw_id {:3} inst {} v{}.{}.{} bases {:x?}\n",
            ip.hw_id,
            ip.instance,
            ip.major,
            ip.minor,
            ip.revision,
            &ip.bases[..usize::from(ip.count)]
        ));
    });
    if let Err(e) = r {
        fail(&format!("IP discovery: {e:?}"));
    }
}

/// One `key=value` line to `/dev/power`; false when it cannot be opened or is refused.
fn power_ctl(line: &[u8]) -> bool {
    let fd = open("/dev/power", open_flags::O_WRONLY | open_flags::O_CLOEXEC);
    if fd < 0 {
        return false;
    }
    let n = write_fd(fd, line);
    close(fd);
    n >= 0
}

fn gfxoff(allow: bool) {
    if !power_ctl(if allow { b"gfxoff=1\n" } else { b"gfxoff=0\n" }) {
        fail("the SMU refused the gfxoff request");
    }
}

fn psp_err(what: &str, e: psp::Error) -> ! {
    fail(&format!("{what}: {e:?}"))
}

fn psp_ring(g: &mut Gpu) {
    let addr = g.addressing();
    let mut vram = g.work_window();
    print_psp(&psp::state(&mut g.regs, g.mp0));
    let mut p = psp::Psp { regs: &mut g.regs, vram: &mut vram, mp0_base: g.mp0, layout: LAYOUT, addr, fence_value: 0, timeout_us: 2_000_000 };
    match p.adopt() {
        Ok(true) => print(&format!("ring: ours already, fence {}\n", p.fence_value)),
        Ok(false) => {
            print(&format!("ring: creating at {:#x} (VRAM {WORK:#x})\n", addr.mc_base + WORK));
            if let Err(e) = p.create_ring() {
                psp_err("ring create", e);
            }
            print("ring: created\n");
        }
        Err(e) => psp_err("ring", e),
    }
    print_psp(&psp::state(&mut g.regs, g.mp0));
}

fn psp_load(gpu: &mut Gpu, stop: Option<&str>) {
    let g = gpu;
    let addr = g.addressing();
    print(&format!("vram: gpu {:#x}, system {:#x}\n", addr.mc_base, addr.sys_base));
    let files = [
        firmware("sdma_6_1_3.bin"),
        firmware("gc_11_5_3_pfp.bin"),
        firmware("gc_11_5_3_me.bin"),
        firmware("gc_11_5_3_mec.bin"),
        firmware("gc_11_5_3_imu.bin"),
        firmware("gc_11_5_3_rlc.bin"),
    ];
    let toc = firmware("psp_14_0_5_toc.bin");
    let set = ucode::Gc11Files { sdma: &files[0], pfp: &files[1], me: &files[2], mec: &files[3], imu: &files[4], rlc: &files[5] };
    let (list, n) = ucode::gc11_load_list(&set).unwrap_or_else(|e| fail(&format!("firmware: {e:?}")));
    let toc_hdr = ucode::common(&toc, "toc").unwrap_or_else(|e| fail(&format!("toc: {e:?}")));
    let toc_body = toc
        .get(toc_hdr.ucode_array_offset_bytes as usize..(toc_hdr.ucode_array_offset_bytes + toc_hdr.ucode_size_bytes) as usize)
        .unwrap_or_else(|| fail("toc: short"));

    gfxoff(false);
    print("gfxoff: forbidden (GFX stays powered for the load)\n");

    let mut vram = g.work_window();
    let mut p = psp::Psp { regs: &mut g.regs, vram: &mut vram, mp0_base: g.mp0, layout: LAYOUT, addr, fence_value: 0, timeout_us: 2_000_000 };
    match p.adopt() {
        Ok(true) => {}
        Ok(false) => fail("no ring: run `gpu psp ring` first"),
        Err(e) => psp_err("ring", e),
    }
    let tmr = p.load_toc(toc_body).unwrap_or_else(|e| psp_err("LOAD_TOC", e));
    print(&format!("LOAD_TOC: ok, TMR size {tmr:#x}\n"));
    if stop == Some("toc") {
        return;
    }
    if u64::from(tmr) == 0 || TMR + u64::from(tmr) > g.vram_bytes - discovery::OFFSET_FROM_TOP {
        fail(&format!("TMR {tmr:#x} at {TMR:#x} does not fit below the discovery table"));
    }
    let r = p.setup_tmr(TMR, tmr).unwrap_or_else(|e| psp_err("SETUP_TMR", e));
    print(&format!("SETUP_TMR: ok at {:#x} (+{tmr:#x}), resp {r:?}\n", addr.mc_base + TMR));
    if stop == Some("tmr") {
        return;
    }
    for piece in list[..n].iter().flatten() {
        let r = p.load_ip_fw(piece.fw_type, piece.bytes).unwrap_or_else(|e| psp_err(piece.name, e));
        print(&format!("LOAD_IP_FW {:22} type {:3} {:7} bytes: ok, tmr +{:#x}\n", piece.name, piece.fw_type, piece.bytes.len(), r.fw_addr));
    }
    if stop == Some("fw") {
        return;
    }
    p.autoload_rlc().unwrap_or_else(|e| psp_err("AUTOLOAD_RLC", e));
    print("AUTOLOAD_RLC: ok\n");
    // GFX has no power until the SMU brings it up through the IMU (`smu_hw_init` on APUs).
    let line = format!("smu=p:{:x}:{:x}\n", smu14::MSG_ENABLE_GFX_IMU, smu14::ENABLE_IMU_ARG_GFXOFF_ENABLE);
    if !power_ctl(line.as_bytes()) {
        fail("the SMU refused EnableGfxImu");
    }
    print("EnableGfxImu: sent\n");
    let start = uptime();
    loop {
        let boot = g.gc_read(gc11::RLC_RLCS_BOOTLOAD_STATUS);
        let cp = g.gc_read(gc11::CP_STAT);
        if gc11::autoload_complete(boot, cp) {
            print(&format!("rlc autoload: complete after {} us (bootload {boot:#010x})\n", uptime() - start));
            break;
        }
        if uptime() - start > 2_000_000 {
            print(&format!("rlc autoload: NOT complete after 2 s (bootload {boot:#010x}, cp_stat {cp:#010x})\n"));
            break;
        }
    }
}

impl Gpu {
    fn compute_window(&self) -> Window {
        let p = map(self.fd, usize::from(self.info.wc_bar), COMPUTE, COMPUTE_BYTES, PROT_READ | PROT_WRITE);
        Window { base: p, start: COMPUTE, len: COMPUTE_BYTES }
    }

    fn queue_desc(&mut self) -> Queue {
        let mc = self.addressing().mc_base + COMPUTE;
        Queue {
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
        }
    }

    fn hqd_state(&mut self) -> (u32, u32, u32) {
        let gc = self.gc;
        let mut b = Block { regs: &mut self.regs, ip: &gc };
        compute::grbm_select(&mut b, 1, 0, 0);
        let s = (b.read(cr::CP_HQD_ACTIVE), b.read(cr::CP_HQD_PQ_RPTR), b.read(cr::CP_HQD_PQ_WPTR_LO));
        compute::grbm_select(&mut b, 0, 0, 0);
        s
    }
}

fn u32_at(w: &mut Window, off: u64) -> u32 {
    let mut b = [0u8; 4];
    psp::Vram::read(w, off, &mut b);
    u32::from_le_bytes(b)
}

fn queue(g: &mut Gpu) {
    let addr = g.addressing();
    let q = g.queue_desc();
    let mut w = g.compute_window();
    // Zero the whole area: ring, EOP, MQD, pointers, the hub's pages.
    psp::Vram::write(&mut w, COMPUTE, &alloc::vec![0u8; COMPUTE_BYTES as usize]);
    psp::Vram::fence(&mut w);
    let sys = |off: u64| addr.sys_base + COMPUTE + off;
    let hub = Hub { default_page: sys(HUB_DEFAULT_PAGE), fault_page: sys(HUB_FAULT_PAGE), page_table: sys(HUB_PAGE_TABLE) };
    let gc = g.gc;
    let nbif = g.nbif;
    {
        let mut b = Block { regs: &mut g.regs, ip: &gc };
        compute::hub_enable(&mut b, &hub);
        print("hub: VMID 0 on (system aperture, L1 TLB mode 3, L2 cache, context 0)\n");
    }
    {
        let mut n = Block { regs: &mut g.regs, ip: &nbif };
        n.modify(compute::NBIO_DOORBELL_APER_EN, |v| v | compute::BIF_DOORBELL_APER_EN);
        print(&format!("nbio: doorbell aperture {:#x}\n", n.read(compute::NBIO_DOORBELL_APER_EN)));
    }
    let mut b = Block { regs: &mut g.regs, ip: &gc };
    compute::mec_unhalt(&mut b);
    print(&format!("mec: CP_MEC_CNTL {:#010x}\n", b.read(cr::CP_MEC_CNTL)));
    if let Err(e) = compute::hqd_load(&mut b, &q) {
        fail(&format!("hqd load: {e:?}"));
    }
    let (active, rptr, wptr) = g.hqd_state();
    print(&format!("queue: ME1 pipe 0 queue 0, ring {:#x} ({Q_RING_BYTES} bytes), doorbell dword {Q_DOORBELL_DW}; HQD active={active} rptr={rptr} wptr={wptr}\n", q.ring));
}

fn ping(g: &mut Gpu) {
    let desc = g.queue_desc();
    let gc = g.gc;
    let (active, _, _) = g.hqd_state();
    if active & 1 == 0 {
        fail("the HQD is not active: run `gpu queue` first");
    }
    let mut w = g.compute_window();
    // `mmap` returns a page-aligned address, so the u64 view is aligned.
    #[allow(clippy::cast_ptr_alignment)]
    let doorbell = map(g.fd, 2, 0, 4096, PROT_READ | PROT_WRITE).cast::<u64>();
    let mut wptr = u64::from(u32_at(&mut w, COMPUTE + Q_WPTR)) | (u64::from(u32_at(&mut w, COMPUTE + Q_WPTR + 4)) << 32);
    let ring_dw = u64::from(Q_RING_BYTES / 4);
    let mut submit = |w: &mut Window, words: &[u32], what: &str| {
        for x in words {
            psp::Vram::write(w, COMPUTE + Q_RING + (wptr % ring_dw) * 4, &x.to_le_bytes());
            wptr += 1;
        }
        psp::Vram::write(w, COMPUTE + Q_WPTR, &wptr.to_le_bytes());
        psp::Vram::fence(w);
        // SAFETY: `doorbell` maps the first page of the doorbell BAR; dword 6 is in it.
        unsafe { doorbell.add((Q_DOORBELL_DW / 2) as usize).write_volatile(wptr) };
        print(&format!("{what}: submitted, wptr {wptr}\n"));
    };

    // 1. AMD's ring test: the CPU writes 0xCAFEDEAD, the queue writes 0xDEADBEEF.
    let scratch = {
        let mut b = Block { regs: &mut g.regs, ip: &gc };
        let i = b.index(cr::SCRATCH_REG0);
        b.write(cr::SCRATCH_REG0, 0xcafe_dead);
        i
    };
    submit(&mut w, &pm4::set_uconfig_reg(scratch, 0xdead_beef), "SET_UCONFIG_REG");
    let start = uptime();
    let ok = loop {
        let v = g.regs.read(scratch);
        if v == 0xdead_beef {
            break Some(uptime() - start);
        }
        if uptime() - start > 1_000_000 {
            print(&format!("scratch: still {v:#010x} after 1 s\n"));
            break None;
        }
    };
    if let Some(us) = ok {
        print(&format!("scratch: 0xdeadbeef after {us} us -- the queue ran a packet\n"));
    }
    let (active, rptr, hw_wptr) = g.hqd_state();
    print(&format!("hqd: active={active} rptr={rptr} wptr={hw_wptr}; rptr report {}\n", u32_at(&mut w, COMPUTE + Q_RPTR)));
    if ok.is_none() {
        exit(1);
    }

    // 2. WRITE_DATA to VRAM.
    psp::Vram::write(&mut w, COMPUTE + Q_TEST, &0u32.to_le_bytes());
    psp::Vram::fence(&mut w);
    submit(&mut w, &pm4::write_data(desc.ring - Q_RING + Q_TEST, 0xcafe_f00d), "WRITE_DATA");
    let start = uptime();
    loop {
        let v = u32_at(&mut w, COMPUTE + Q_TEST);
        if v == 0xcafe_f00d {
            print(&format!("vram: 0xcafef00d after {} us -- the GPU wrote memory\n", uptime() - start));
            break;
        }
        if uptime() - start > 1_000_000 {
            print(&format!("vram: still {v:#010x} after 1 s\n"));
            exit(1);
        }
    }

    // 3. A fence: RELEASE_MEM writes a 64-bit sequence number once everything before it is done.
    let seq = 0x1_0000_0000 | (uptime() & 0xffff_ffff); // fresh each run
    psp::Vram::write(&mut w, COMPUTE + Q_FENCE, &0u64.to_le_bytes());
    psp::Vram::fence(&mut w);
    submit(&mut w, &pm4::release_mem(desc.ring - Q_RING + Q_FENCE, seq), "RELEASE_MEM");
    let start = uptime();
    loop {
        let v = u64::from(u32_at(&mut w, COMPUTE + Q_FENCE)) | (u64::from(u32_at(&mut w, COMPUTE + Q_FENCE + 4)) << 32);
        if v == seq {
            print(&format!("fence: {seq:#x} after {} us -- the GPU signalled completion\n", uptime() - start));
            break;
        }
        if uptime() - start > 1_000_000 {
            print(&format!("fence: still {v:#x} after 1 s (want {seq:#x})\n"));
            exit(1);
        }
    }
}

/// The queue's write pointer, kept in VRAM between runs, and a submit that rings the doorbell.
struct Submitter {
    doorbell: *mut u64,
    wptr: u64,
}

impl Submitter {
    fn new(g: &Gpu, w: &mut Window) -> Self {
        // `mmap` returns a page-aligned address, so the u64 view is aligned.
        #[allow(clippy::cast_ptr_alignment)]
        let doorbell = map(g.fd, 2, 0, 4096, PROT_READ | PROT_WRITE).cast::<u64>();
        let wptr = u64::from(u32_at(w, COMPUTE + Q_WPTR)) | (u64::from(u32_at(w, COMPUTE + Q_WPTR + 4)) << 32);
        Self { doorbell, wptr }
    }

    fn submit(&mut self, w: &mut Window, words: &[u32]) {
        let ring_dw = u64::from(Q_RING_BYTES / 4);
        for x in words {
            psp::Vram::write(w, COMPUTE + Q_RING + (self.wptr % ring_dw) * 4, &x.to_le_bytes());
            self.wptr += 1;
        }
        psp::Vram::write(w, COMPUTE + Q_WPTR, &self.wptr.to_le_bytes());
        psp::Vram::fence(w);
        // SAFETY: `doorbell` maps the first page of the doorbell BAR; dword 6 is in it.
        unsafe { self.doorbell.add((Q_DOORBELL_DW / 2) as usize).write_volatile(self.wptr) };
    }
}

fn run_iota(gpu: &mut Gpu, wgs: u32) {
    let g = gpu;
    const BLOCK: u32 = 64;
    let count = u64::from(wgs) * u64::from(BLOCK);
    if wgs == 0 || count * 4 > Q_OUT_BYTES {
        fail(&format!("workgroups: 1..={}", Q_OUT_BYTES / 4 / u64::from(BLOCK)));
    }
    let (active, _, _) = g.hqd_state();
    if active & 1 == 0 {
        fail("the HQD is not active: run `gpu queue` first");
    }
    let image = read_file(KERNELS).unwrap_or_else(|| fail(&format!("cannot read {KERNELS}")));
    let kern = codeobj::kernel(&image, "iota").unwrap_or_else(|e| fail(&format!("{KERNELS}: {e:?}")));
    let mut placed = alloc::vec![0u8; Q_CODE_BYTES];
    let bytes = codeobj::place(&image, &mut placed).unwrap_or_else(|e| fail(&format!("{KERNELS}: {e:?}")));
    let mc = g.addressing().mc_base + COMPUTE;
    let gc = g.gc;
    {
        let mut b = Block { regs: &mut g.regs, ip: &gc };
        compute::shader_setup(&mut b);
    }
    let mut win = g.compute_window();
    psp::Vram::write(&mut win, COMPUTE + Q_CODE, &placed[..bytes as usize]);
    // Poison the output so a kernel that never ran cannot pass.
    psp::Vram::write(&mut win, COMPUTE + Q_OUT, &alloc::vec![0xa5u8; (count * 4) as usize]);
    psp::Vram::write(&mut win, COMPUTE + Q_KERNARGS, &(mc + Q_OUT).to_le_bytes());
    psp::Vram::write(&mut win, COMPUTE + Q_FENCE, &0u64.to_le_bytes());
    psp::Vram::fence(&mut win);
    print(&format!(
        "iota: {bytes}-byte image, code at +{:#x}, rsrc1 {:#010x} rsrc2 {:#010x}, {wgs} x {BLOCK} threads\n",
        kern.code_at, kern.desc.compute_pgm_rsrc1, kern.desc.compute_pgm_rsrc2
    ));

    let launch = Launch { code: mc + Q_CODE + kern.code_at, kernargs: mc + Q_KERNARGS, grid: [wgs, 1, 1], block: [BLOCK, 1, 1] };
    let mut pkt = [0u32; 64];
    let used = codeobj::dispatch(&kern.desc, &launch, gc.bases[0], &mut pkt).unwrap_or_else(|e| fail(&format!("dispatch: {e:?}")));
    let seq = 0x2_0000_0000 | (uptime() & 0xffff_ffff);
    let mut sub = Submitter::new(g, &mut win);
    sub.submit(&mut win, &pkt[..used]);
    sub.submit(&mut win, &pm4::release_mem(mc + Q_FENCE, seq));
    let start = uptime();
    loop {
        let v = u64::from(u32_at(&mut win, COMPUTE + Q_FENCE)) | (u64::from(u32_at(&mut win, COMPUTE + Q_FENCE + 4)) << 32);
        if v == seq {
            print(&format!("fence: done after {} us\n", uptime() - start));
            break;
        }
        if uptime() - start > 2_000_000 {
            let (active, rptr, wptr) = g.hqd_state();
            print(&format!("fence: not signalled after 2 s (hqd active={active} rptr={rptr} wptr={wptr})\n"));
            exit(1);
        }
    }
    let mut bad = 0u64;
    let mut first = [0u32; 8];
    for i in 0..count {
        let v = u32_at(&mut win, COMPUTE + Q_OUT + i * 4);
        if let Some(f) = first.get_mut(i as usize) {
            *f = v;
        }
        if u64::from(v) != i {
            if bad < 4 {
                print(&format!("out[{i}] = {v:#x}, want {i}\n"));
            }
            bad += 1;
        }
    }
    print(&format!("out[0..8] = {first:?} ... out[{}] = {}\n", count - 1, u32_at(&mut win, COMPUTE + Q_OUT + (count - 1) * 4)));
    if bad == 0 {
        print(&format!("iota: all {count} values correct -- a shader ran on the GPU\n"));
    } else {
        print(&format!("iota: {bad} of {count} wrong\n"));
        exit(1);
    }
}

#[unsafe(no_mangle)]
pub extern "C" fn main() {
    let a = |i| libakuma::arg(i).unwrap_or("");
    match (a(1), a(2), a(3)) {
        ("health", "", "") => health(&mut open_gpu()),
        ("discovery", "", "") => discovery_list(&open_gpu()),
        ("psp", "ring", "") => psp_ring(&mut open_gpu()),
        ("psp", "load", step) if matches!(step, "" | "toc" | "tmr" | "fw") => {
            psp_load(&mut open_gpu(), (!step.is_empty()).then_some(step));
        }
        ("queue", "", "") => queue(&mut open_gpu()),
        ("ping", "", "") => ping(&mut open_gpu()),
        ("run", "iota", n) => {
            let wgs = if n.is_empty() { 4 } else { n.parse().unwrap_or_else(|_| fail("workgroups: a number")) };
            run_iota(&mut open_gpu(), wgs);
        }
        ("gfxoff", "allow", "") => gfxoff(true),
        ("gfxoff", "forbid", "") => gfxoff(false),
        _ => {
            print(USAGE);
            exit(2);
        }
    }
    exit(0);
}
