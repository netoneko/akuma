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
//! gpu gart               WRITES: context 0's page table over the gpumem= RAM block (the GART),
//!                         at GPU address GART_VA; needs a kernel booted with gpumem=<MiB>
//! gpu run vadd [n]        WRITES: load /lib/gpu/vadd.co (a HIP-built offload bundle), add two
//!                         n-float arrays (default 4096) that live in gpumem RAM, check c = a + b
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
use akuma_amdgpu::{Regs, discovery, gart, gc11, hsameta, psp, smu14, ucode};
use akuma_gpudev::{GPU_IOC_INFO, Info, bar_offset};
use akuma_gpu_map::{Kind, Mapping, store_fence};
use libakuma::{close, eprint, exit, open, open_flags, print, read_fd, uptime, write_fd};

const USAGE: &str = "usage: gpu health | gpu discovery | gpu psp ring | gpu psp load [toc|tmr|fw] | gpu queue | gpu ping | gpu run iota [workgroups] | gpu gart | gpu forkcheck | gpu run vadd [n [ram|vram|cvram]] | gpu gfxoff allow|forbid\n";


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
/// The HIP-built `vadd` (`crates/akuma-amdgpu/src/testdata/vadd.hip`), as clang's offload bundle.
const VADD: &str = "/lib/gpu/vadd.co";
const VADD_KERNEL: &str = "_Z4vaddPKfS0_Pfi";
/// Where the GART's PTE array lives in VRAM: after the compute area, clear of the TMR (0x1c00_0000);
/// room for 128 MiB of PTEs, enough for 64 GiB of RAM.
const GART_TABLE: u64 = 0x1200_0000;
const GART_TABLE_MAX: u64 = 0x0800_0000;
/// Where the gpumem= block appears in the GPU's address space: 1 TiB, far from VRAM's 512 GiB.
const GART_VA: u64 = 0x100_0000_0000;
const HUB_DEFAULT_PAGE: u64 = 0x4000;
const HUB_FAULT_PAGE: u64 = 0x5000;
const HUB_PAGE_TABLE: u64 = 0x6000;
/// `AMDGPU_NAVI10_DOORBELL_MEC_RING0` (64-bit doorbell 3), in dwords.
const Q_DOORBELL_DW: u32 = 3 * 2;

/// Where every guard refusal is kept, so a surprising input is found after the fact even when
/// nobody watched the terminal (p5 is the root; Pop can read it after any reset).
const REFUSALS_LOG: &str = "/var/log/gpu-refusals.log";

/// A guard refused something: say it on stderr and append it, timestamped, to [`REFUSALS_LOG`].
fn refusal(msg: &str) {
    let line = format!("[{} us] gpu: REFUSED {msg}\n", uptime());
    eprint(&line);
    let fd = open(REFUSALS_LOG, open_flags::O_WRONLY | open_flags::O_CREAT | open_flags::O_APPEND | open_flags::O_CLOEXEC);
    if fd >= 0 {
        let _ = write_fd(fd, line.as_bytes());
        close(fd);
    }
}

fn fail(msg: &str) -> ! {
    eprint("gpu: ");
    eprint(msg);
    eprint("\n");
    exit(1);
}

/// The register BAR, mapped.
/// BAR5, the registers, as dword-indexed `Regs`, with the PSP's mailbox fenced.
struct Mmio {
    map: Mapping,
    /// MP0's register base, once IP discovery has found it; until then no write is allowed.
    mp0: Option<u32>,
}

impl Regs for Mmio {
    fn read(&mut self, index: u32) -> u32 {
        self.map.read32(index as usize * 4)
    }
    fn write(&mut self, index: u32, value: u32) {
        // `psp::mailbox_write_allowed`: outside the PSP ring's own registers no C2PMSG write
        // happens, so nothing this program does can reach the PSP bootloader or its flash
        // paths. A refusal is a bug worth seeing: say exactly what was attempted, then stop.
        let allowed = self.mp0.is_some_and(|mp0| psp::mailbox_write_allowed(mp0, index));
        if !allowed {
            let what = match self.mp0 {
                Some(mp0) => format!("PSP mailbox C2PMSG_{}", index - psp::c2pmsg(mp0, 0)),
                None => String::from("a register write before IP discovery"),
            };
            refusal(&format!("register write {value:#010x} to dword {index:#x} ({what}); stopping"));
            exit(3);
        }
        self.map.write32(index as usize * 4, value);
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
    map: Mapping,
    /// The VRAM offset of the mapping's first byte.
    start: u64,
}

impl Window {
    fn off(&self, offset: u64) -> usize {
        let rel = offset.checked_sub(self.start).unwrap_or_else(|| fail(&format!("VRAM {offset:#x} below the window")));
        usize::try_from(rel).unwrap_or(usize::MAX)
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

/// Map `len` bytes at `at` of BAR `bar` (or `akuma_gpudev::SYSMEM`).
fn map(fd: i32, bar: usize, at: u64, len: u64, writable: bool) -> Mapping {
    let kind = if bar == akuma_gpudev::SYSMEM { Kind::Ram } else { Kind::Device };
    let len = usize::try_from(len).unwrap_or(usize::MAX);
    Mapping::new(fd, bar_offset(bar, at), len, writable, kind)
        .unwrap_or_else(|e| fail(&format!("mmap of bar{bar} at {at:#x} (+{len:#x}) refused: errno {e}")))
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
    let mut regs = Mmio { map: map(fd, 5, 0, regs_bar.size, true), mp0: None };
    let vram_bytes = vram.size;
    // The discovery table: the top 64 KiB of VRAM, read only.
    let top = map(fd, usize::from(info.wc_bar), vram_bytes - discovery::OFFSET_FROM_TOP, discovery::OFFSET_FROM_TOP, false);
    let mut table = alloc::vec![0u8; discovery::TABLE_BYTES];
    top.read(0, &mut table);
    let find = |id, name| match discovery::find(&table, id, 0) {
        Ok(Some(ip)) => ip,
        Ok(None) => fail(&format!("IP discovery has no {name}")),
        Err(e) => fail(&format!("IP discovery: {e:?}")),
    };
    let mp0 = find(discovery::hw_id::MP0, "MP0");
    let gc = find(discovery::hw_id::GC, "GC");
    let mmhub = find(discovery::hw_id::MMHUB, "MMHUB");
    let nbif = find(discovery::hw_id::NBIF, "NBIF");
    regs.mp0 = Some(mp0.bases[0]);
    Gpu { fd, info, regs, vram_bytes, mp0: mp0.bases[0], gc, mmhub, nbif }
}

impl Gpu {
    fn work_window(&self) -> Window {
        Window { map: map(self.fd, usize::from(self.info.wc_bar), WORK, WORK_BYTES, true), start: WORK }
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
    let top = map(g.fd, usize::from(g.info.wc_bar), g.vram_bytes - discovery::OFFSET_FROM_TOP, discovery::OFFSET_FROM_TOP, false);
    let mut table = alloc::vec![0u8; discovery::TABLE_BYTES];
    top.read(0, &mut table);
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
    if let psp::Error::Forbidden(id) = e {
        refusal(&format!("PSP command id {id:#x} ({what}): only {:x?} are ever sent; nothing was written", psp::ALLOWED_COMMANDS));
    }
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
        Window { map: map(self.fd, usize::from(self.info.wc_bar), COMPUTE, COMPUTE_BYTES, true), start: COMPUTE }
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
    let doorbell = map(g.fd, 2, 0, 4096, true);
    let mut wptr = u64::from(u32_at(&mut w, COMPUTE + Q_WPTR)) | (u64::from(u32_at(&mut w, COMPUTE + Q_WPTR + 4)) << 32);
    let ring_dw = u64::from(Q_RING_BYTES / 4);
    let mut submit = |w: &mut Window, words: &[u32], what: &str| {
        for x in words {
            psp::Vram::write(w, COMPUTE + Q_RING + (wptr % ring_dw) * 4, &x.to_le_bytes());
            wptr += 1;
        }
        psp::Vram::write(w, COMPUTE + Q_WPTR, &wptr.to_le_bytes());
        psp::Vram::fence(w);
        doorbell.write64(Q_DOORBELL_DW as usize * 4, wptr);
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
    doorbell: Mapping,
    wptr: u64,
}

impl Submitter {
    fn new(g: &Gpu, w: &mut Window) -> Self {
        let doorbell = map(g.fd, 2, 0, 4096, true);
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
        self.doorbell.write64(Q_DOORBELL_DW as usize * 4, self.wptr);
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

fn gart_desc(g: &mut Gpu) -> gart::Gart {
    let sm = g.info.sysmem;
    if sm.size == 0 {
        fail("no gpumem= RAM: boot the kernel with gpumem=<MiB>");
    }
    let table = g.addressing().sys_base + GART_TABLE;
    let frag = if sm.phys.is_multiple_of(2 << 20) && sm.size.is_multiple_of(2 << 20) { 9 } else { 0 };
    gart::Gart { va: GART_VA, ram: sm.phys, bytes: sm.size, table, mtype: gart::Mtype::Uncached, frag }
}

fn gart_on(g: &mut Gpu) {
    let desc = gart_desc(g);
    let tbytes = gart::table_bytes(desc.bytes);
    if tbytes > GART_TABLE_MAX {
        fail(&format!("gpumem= too large for the table area ({tbytes:#x} bytes of PTEs)"));
    }
    let gc = g.gc;
    let keep_out = {
        let mut b = Block { regs: &mut g.regs, ip: &gc };
        let k = gart::untranslated(&mut b);
        print(&format!(
            "hub: fb {:#x}..{:#x}, system aperture {:#x}..{:#x}, l2_cntl3 {:#010x}, context0_cntl {:#010x}\n",
            k.fb.0,
            k.fb.1,
            k.aperture.0,
            k.aperture.1,
            b.read(gart::regs::GCVM_L2_CNTL3),
            b.read(cr::GCVM_CONTEXT0_CNTL)
        ));
        k
    };
    if let Err(e) = desc.check(&keep_out) {
        fail(&format!("gart: {e:?}"));
    }
    let w = Window { map: map(g.fd, usize::from(g.info.wc_bar), GART_TABLE, tbytes, true), start: GART_TABLE };
    let mut chunk = [0u64; 512];
    let pages = desc.bytes / gart::PAGE;
    let mut first = 0;
    while first < pages {
        let n = (pages - first).min(chunk.len() as u64) as usize;
        gart::fill(&desc, first, &mut chunk[..n]).unwrap_or_else(|e| fail(&format!("gart fill: {e:?}")));
        let mut bytes = [0u8; 512 * 8];
        for (d, e) in bytes.as_chunks_mut::<8>().0.iter_mut().zip(&chunk[..n]) {
            d.copy_from_slice(&e.to_le_bytes());
        }
        w.map.write((first * 8) as usize, &bytes[..n * 8]);
        first += n as u64;
    }
    store_fence();
    print(&format!(
        "gart: {pages} PTEs ({tbytes:#x} bytes) at VRAM {GART_TABLE:#x}: GPU {:#x}..{:#x} -> RAM {:#x}, mtype {:?}, fragment {}\n",
        desc.va,
        desc.va + desc.bytes,
        desc.ram,
        desc.mtype,
        desc.frag
    ));
    let mut b = Block { regs: &mut g.regs, ip: &gc };
    match gart::enable(&mut b, &desc) {
        Ok(()) => print("gart: context 0 on, VMID 0 invalidated\n"),
        Err(e) => fail(&format!("gart: {e:?}")),
    }
}

/// The fault status, cleared-or-not; nonzero means a GPU access missed.
fn vm_fault(g: &mut Gpu) -> u32 {
    let st = g.gc_read(gart::regs::GCVM_L2_PROTECTION_FAULT_STATUS);
    if st != 0 {
        let lo = g.gc_read(gart::regs::GCVM_L2_PROTECTION_FAULT_ADDR_LO32);
        let hi = g.gc_read(gart::regs::GCVM_L2_PROTECTION_FAULT_ADDR_HI32);
        print(&format!("vm fault: status {st:#010x}, page {:#x}\n", (u64::from(hi) << 32 | u64::from(lo)) << 12));
    }
    st
}

fn run_vadd(gpu: &mut Gpu, n: u32, mode: &str) {
    let g = gpu;
    const BLOCK: u32 = 64;
    if n == 0 || n > 1 << 22 {
        fail("n: 1..=4194304");
    }
    // Where a, b and c live: `ram` all three in gpumem (through the GART), `vram` all three in
    // the carveout, `cvram` the inputs in RAM and the output in VRAM.
    let in_vram: [bool; 3] = match mode {
        "" | "ram" => [false; 3],
        "vram" => [true; 3],
        "cvram" => [false, false, true],
        _ => fail("placement: ram | vram | cvram"),
    };
    let (active, _, _) = g.hqd_state();
    if active & 1 == 0 {
        fail("the HQD is not active: run `gpu queue` first");
    }
    let desc = gart_desc(g);
    if g.gc_read(cr::GCVM_CONTEXT0_PAGE_TABLE_START_ADDR_LO32) != (desc.va >> 12) as u32 {
        fail("context 0 does not map gpumem: run `gpu gart` first");
    }
    let bundle = read_file(VADD).unwrap_or_else(|| fail(&format!("cannot read {VADD}")));
    let elf = match hsameta::bundle_code_object(&bundle, "gfx1153") {
        Ok(Some(e)) => e,
        Ok(None) => fail(&format!("{VADD}: no gfx1153 code object")),
        Err(e) => fail(&format!("{VADD}: {e:?}")),
    };
    let kern = codeobj::kernel(elf, VADD_KERNEL).unwrap_or_else(|e| fail(&format!("{VADD}: {e:?}")));
    let meta = match hsameta::kernel(elf, VADD_KERNEL) {
        Ok(Some(m)) => m,
        Ok(None) => fail(&format!("{VADD}: {VADD_KERNEL} not in the metadata")),
        Err(e) => fail(&format!("{VADD}: {e:?}")),
    };
    let mut placed = alloc::vec![0u8; Q_CODE_BYTES];
    let bytes = codeobj::place(elf, &mut placed).unwrap_or_else(|e| fail(&format!("{VADD}: {e:?}")));

    // a, b, c each page aligned: at `k * stride` in gpumem, or at Q_OUT + k * stride in VRAM.
    let len = u64::from(n) * 4;
    let stride = len.next_multiple_of(4096);
    if in_vram.contains(&true) && 3 * stride > Q_OUT_BYTES {
        fail(&format!("in VRAM, n is at most {}", Q_OUT_BYTES / 3 / 4096 * 1024));
    }
    let mc = g.addressing().mc_base + COMPUTE;
    let ram = map(g.fd, akuma_gpudev::SYSMEM, 0, 3 * stride, true);
    let mut win = g.compute_window();
    let gpu_addr = |k: u64| if in_vram[k as usize] { mc + Q_OUT + k * stride } else { desc.gpu_addr(k * stride) };
    let mut buf = alloc::vec![0u8; len as usize];
    for (k, scale) in [(0u64, 1.0f32), (1, 2.0), (2, f32::NAN)] {
        for (i, d) in buf.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            // c is poisoned so a kernel that never stored cannot pass.
            *d = if k == 2 { [0xa5; 4] } else { (i as f32 * scale).to_le_bytes() };
        }
        if in_vram[k as usize] {
            psp::Vram::write(&mut win, COMPUTE + Q_OUT + k * stride, &buf);
        } else {
            ram.write((k * stride) as usize, &buf);
        }
    }
    store_fence();

    let gc = g.gc;
    {
        let mut b = Block { regs: &mut g.regs, ip: &gc };
        compute::shader_setup(&mut b);
    }
    let groups = n.div_ceil(BLOCK);
    let mut ka = alloc::vec![0u8; meta.kernarg_segment_size as usize];
    for (k, at) in [(0u64, 0usize), (1, 8), (2, 16)] {
        ka[at..at + 8].copy_from_slice(&gpu_addr(k).to_le_bytes());
    }
    ka[24..28].copy_from_slice(&n.to_le_bytes());
    let shape = hsameta::Shape { grid: [groups, 1, 1], block: [BLOCK, 1, 1], dynamic_lds: 0 };
    hsameta::fill_hidden(&meta, &shape, &mut ka).unwrap_or_else(|e| fail(&format!("kernargs: {e:?}")));
    psp::Vram::write(&mut win, COMPUTE + Q_CODE, &placed[..bytes as usize]);
    psp::Vram::write(&mut win, COMPUTE + Q_KERNARGS, &ka);
    psp::Vram::write(&mut win, COMPUTE + Q_FENCE, &0u64.to_le_bytes());
    psp::Vram::fence(&mut win);
    print(&format!(
        "vadd: {bytes}-byte image, {} kernarg bytes, a/b/c at GPU {:#x}/{:#x}/{:#x}, {groups} x {BLOCK} threads\n",
        ka.len(),
        gpu_addr(0),
        gpu_addr(1),
        gpu_addr(2)
    ));

    let launch = Launch { code: mc + Q_CODE + kern.code_at, kernargs: mc + Q_KERNARGS, grid: [groups, 1, 1], block: [BLOCK, 1, 1] };
    let mut pkt = [0u32; 64];
    let used = codeobj::dispatch(&kern.desc, &launch, gc.bases[0], &mut pkt).unwrap_or_else(|e| fail(&format!("dispatch: {e:?}")));
    let seq = 0x3_0000_0000 | (uptime() & 0xffff_ffff);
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
            vm_fault(g);
            exit(1);
        }
    }
    let check = |buf: &[u8], say: bool| {
        let mut bad = 0u32;
        for (i, d) in buf.as_chunks::<4>().0.iter().enumerate() {
            let v = f32::from_le_bytes(*d);
            // Small integers are exact in f32: compare the bits.
            if v.to_bits() != (i as f32 * 3.0).to_bits() {
                if say && bad < 4 {
                    print(&format!("c[{i}] = {v} ({:#010x}), want {}\n", v.to_bits(), i as f32 * 3.0));
                }
                bad += 1;
            }
        }
        bad
    };
    let bad = if in_vram[2] {
        psp::Vram::read(&mut win, COMPUTE + Q_OUT + 2 * stride, &mut buf);
        check(&buf, true)
    } else {
        // First as the cache has it, then from memory: a difference means the GPU's stores
        // reached RAM without invalidating the CPU's copies.
        ram.read((2 * stride) as usize, &mut buf);
        let cached = check(&buf, false);
        ram.flush_cpu_cache((2 * stride) as usize, len as usize);
        ram.read((2 * stride) as usize, &mut buf);
        let bad = check(&buf, true);
        print(&format!("c: {cached} wrong as cached, {bad} wrong after clflush\n"));
        bad
    };
    let fault = vm_fault(g);
    if bad == 0 && fault == 0 {
        print(&format!("vadd ({}): all {n} sums correct\n", if mode.is_empty() { "ram" } else { mode }));
    } else {
        print(&format!("vadd: {bad} of {n} wrong\n"));
        exit(1);
    }
}

/// `gpu forkcheck`: does a forked child share the gpumem block with its parent, as the GPU
/// does, or get copy-on-write copies of it? The kernel's `akuma_pmm::claims` says share.
///
/// The parent writes right after the fork (on a kernel that made the block CoW that write
/// would move the parent onto a private copy, cut off from the GPU), the child writes later and
/// exits; then the parent's mapping, and a fresh mapping of the same block, must both see the
/// child's writes.
fn fork_check() {
    let fd = open("/dev/gpu0", open_flags::O_RDWR | open_flags::O_CLOEXEC);
    if fd < 0 {
        fail("cannot open /dev/gpu0");
    }
    let m = map(fd, akuma_gpudev::SYSMEM, 0, 2 * 4096, true);
    m.write32(0, 0x1111_1111);
    m.write32(4096, 0x1111_1111);
    let child = match libakuma::fork() {
        Ok(libakuma::ForkResult::Child) => {
            libakuma::sleep_ms(200);
            m.write32(0, 0x2222_2222);
            m.write32(4096, 0x3333_3333);
            exit(0);
        }
        Ok(libakuma::ForkResult::Parent(pid)) => pid,
        Err(e) => fail(&format!("fork: {e}")),
    };
    m.write32(0, 0xaaaa_aaaa);
    let start = uptime();
    let status = loop {
        if let Some((_, code)) = libakuma::waitpid(child) {
            break code;
        }
        if uptime() - start > 5_000_000 {
            fail("the child did not exit in 5 s");
        }
        libakuma::sleep_ms(10);
    };
    let fresh = map(fd, akuma_gpudev::SYSMEM, 0, 2 * 4096, false);
    let got = [m.read32(0), m.read32(4096), fresh.read32(0), fresh.read32(4096)];
    print(&format!(
        "forkcheck: child exit {status}; parent sees {:#010x} {:#010x}, a fresh mapping sees {:#010x} {:#010x}\n",
        got[0], got[1], got[2], got[3]
    ));
    if got == [0x2222_2222, 0x3333_3333, 0x2222_2222, 0x3333_3333] {
        print("forkcheck: parent and child share the gpumem frames -- no copy-on-write\n");
    } else {
        print("forkcheck: FAILED -- the parent's view and the block have come apart (copy-on-write?)\n");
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
        ("gart", "", "") => gart_on(&mut open_gpu()),
        ("forkcheck", "", "") => fork_check(),
        ("run", "vadd", n) => {
            let n = if n.is_empty() { 4096 } else { n.parse().unwrap_or_else(|_| fail("n: a number")) };
            run_vadd(&mut open_gpu(), n, a(4));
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
