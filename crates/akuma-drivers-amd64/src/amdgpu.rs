//! The integrated GPU's power-management firmware (SMU, "MP1"), reached through its driver
//! mailbox in the GPU's register BAR, with no graphics driver (`crates/akuma-amdgpu`).
//!
//! Deliberately narrow, like `backlight.rs`: one PCI id (the yoga7's Radeon 840M, `1002:1902`,
//! Krackan Point, SMU 14.0.x) and an MP1 register base measured on that machine. Without a
//! measured base ([`MP1_BASE`] `None`) the driver maps nothing and sends nothing: a wrong base
//! would write the mailbox's three registers into some other IP block. At probe it sends
//! only the firmware-version query; GFXOFF is `/dev/power`'s `gfxoff=`. `amdgpu=off` on the
//! command line skips it.
use akuma_amdgpu::{smu14, Mailbox, Regs, SmuError};
use akuma_kernel_amd64::drivers::services::{net, pci, polltime::spin_us, serial};
use akuma_primitives::mmio::MmioWindow;
use spinning_top::Spinlock;

const VENDOR: u16 = 0x1002;
const DEVICE: u16 = 0x1902;
/// The 512 KiB register BAR (`MMIO` in `lspci -v`), as `backlight.rs` maps it.
const REG_BAR: usize = 5;
const REG_BYTES: u64 = 512 * 1024;
/// MP1's first register segment in dwords, from amdgpu's IP discovery on this chip, read under
/// Pop 2026-12-19: `ip_discovery/die/0/MP1/0` is MP1 14.0.5, `base_addr` `0x00016000 ...`
/// (amdgpu drives 14.0.5 with the 14.0.0 tables). Cross-checked through amdgpu's register
/// debugfs: `C2PMSG_66` (byte `0x58a08`) held the last message `0x06` and `C2PMSG_90` (byte
/// `0x58a68`) its answer `1`.
const MP1_BASE: Option<u32> = Some(0x16000);
/// Where VRAM (on this APU: the firmware's carve-out of system RAM) starts in the GPU's own
/// address space, read under Pop 2026-12-19 from amdgpu's boot line `VRAM: 512M
/// 0x0000008000000000 - 0x000000801FFFFFFF`; BAR0 (`0x4800000000`, 512 MiB) is the CPU's
/// window onto all of it, so a byte at BAR0 + x is at GPU address `VRAM_MC_BASE + x`.
const VRAM_MC_BASE: Option<u64> = Some(0x80_0000_0000);
/// BAR0, the VRAM window.
const VRAM_BAR: usize = 0;

/// The metrics buffer: one page mapped for the CPU, and the firmware already told its GPU
/// address. Under the mailbox lock (taken inside it).
static METRICS_PAGE: Spinlock<Option<(MmioWindow, u64)>> = Spinlock::new(None);
/// The GPU's BAR0 base, recorded at probe.
static VRAM_BAR_BASE: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// The mailbox, once [`init`] reached the firmware. The lock serialises `/dev/power` writers.
static MAILBOX: Spinlock<Option<Mailbox<Window>>> = Spinlock::new(None);

struct Window(MmioWindow);

impl Regs for Window {
    fn read(&mut self, index: u32) -> u32 {
        self.0.try_read::<u32>(index as usize * 4).unwrap_or(0)
    }
    fn write(&mut self, index: u32, value: u32) {
        let _ = self.0.try_write::<u32>(index as usize * 4, value);
    }
    fn delay_us(&mut self, us: u32) {
        spin_us(u64::from(us));
    }
}

fn say(s: &str) {
    serial::puts("  [amdgpu] ");
    serial::puts(s);
    serial::puts("\n");
}

fn say_err(what: &str, e: SmuError) {
    serial::puts("  [amdgpu] ");
    serial::puts(what);
    serial::puts(": ");
    match e {
        SmuError::Timeout => serial::puts("no answer"),
        SmuError::Failed => serial::puts("failed"),
        SmuError::UnknownCmd => serial::puts("unknown command"),
        SmuError::BadPrereq => serial::puts("prerequisites not met"),
        SmuError::Busy => serial::puts("busy"),
        SmuError::Other(v) => {
            serial::puts("response 0x");
            serial::put_hex(u64::from(v));
        }
    }
    serial::puts("\n");
}

/// Log the display engine's power registers as the boot firmware left them, once, for the
/// diff against amdgpu's (`akuma_amdgpu::dcn36`). Reads only.
fn survey(w: &mut Window) {
    use akuma_amdgpu::dcn36::{SEG2, SURVEY};
    for &(name, off) in SURVEY {
        serial::puts("  [amdgpu] dcn ");
        serial::puts(name);
        serial::puts("=0x");
        serial::put_hexn(u64::from(w.read(SEG2 + off)), 8);
        serial::puts("\n");
    }
}

/// `drivers::GpuPower::init`: find the GPU, map its registers, ask the firmware its version.
pub fn init(cmdline: &str) -> Option<u32> {
    if cmdline.split_ascii_whitespace().any(|t| t == "amdgpu=off") {
        say("off (amdgpu=off)");
        return None;
    }
    let mut found = None;
    pci::for_each(|d| {
        if d.header.vendor_id == VENDOR && d.header.device_id == DEVICE {
            found = Some(*d);
        }
    });
    let dev = found?;
    let Some(base) = MP1_BASE else {
        say("Radeon 840M found; MP1 base not measured yet, SMU mailbox left alone");
        return None;
    };
    if let Some(akuma_pci::Bar::Memory { address, .. }) = dev.bars[VRAM_BAR] {
        VRAM_BAR_BASE.store(address, core::sync::atomic::Ordering::Release);
    }
    offer_to_userspace(&dev);
    let bar = dev.bars[REG_BAR]?;
    let (size, _) = pci::probe_bar_size(dev.addr, REG_BAR as u8);
    if size < REG_BYTES {
        say("BAR5 smaller than expected; SMU mailbox left alone");
        return None;
    }
    let Some(win) = pci::map_bar_window(bar, REG_BYTES) else {
        say("could not map BAR5");
        return None;
    };
    let mut w = Window(win);
    survey(&mut w);
    serial::puts("  [amdgpu] display smu resp at boot=0x");
    serial::put_hex(u64::from(w.read(base + smu14::DISPLAY.resp)));
    serial::puts("\n");
    let resp = w.read(base + smu14::C2PMSG_90_RESP);
    serial::puts("  [amdgpu] smu resp at boot=0x");
    serial::put_hex(u64::from(resp));
    serial::puts("\n");
    if resp == 0xFFFF_FFFF {
        say("register BAR reads all-ones; not touching it");
        return None;
    }
    let mut mb = Mailbox::new(w, base);
    match mb.send(smu14::MSG_GET_PMFW_VERSION, 0) {
        Ok(v) => {
            serial::puts("  [amdgpu] smu pmfw version 0x");
            serial::put_hex(u64::from(v));
            serial::puts("\n");
            *MAILBOX.lock() = Some(mb);
            Some(v)
        }
        Err(e) => {
            say_err("pmfw version query", e);
            None
        }
    }
}

/// Offer the BARs to a userspace driver through `/dev/gpu0` (`akuma-gpudev`), with the two
/// ranges of VRAM the kernel uses refused to its mappings: the console's framebuffer and the
/// SMU buffer pages after it ([`metrics_page`]). Sizes are the probed ones.
fn offer_to_userspace(dev: &pci::Device) {
    let mut bars = [None; akuma_gpudev::BARS];
    for (i, slot) in bars.iter_mut().enumerate() {
        if let Some(akuma_pci::Bar::Memory { address, size, .. }) = dev.bars[i] {
            let size = if size != 0 { size } else { pci::probe_bar_size(dev.addr, i as u8).0 };
            if size != 0 {
                *slot = Some(akuma_gpudev::Bar { phys: address, size });
            }
        }
    }
    let mut reserved = [(0, 0); akuma_gpudev::RESERVED];
    if let Some(g) = akuma_kernel_amd64::drivers::services::display::geometry() {
        reserved[0] = (g.phys, g.phys + u64::from(g.pitch) * u64::from(g.height));
    }
    if let Some((page, _)) = metrics_page() {
        reserved[1] = (page, page + 8192);
    }
    akuma_kernel_amd64::drivers::services::gpudev::register(akuma_gpudev::Device {
        vendor: dev.header.vendor_id,
        device: dev.header.device_id,
        revision: dev.header.revision,
        bars,
        wc_bar: VRAM_BAR,
        reserved,
        vram_mc_base: VRAM_MC_BASE.unwrap_or(0),
        // The kernel's `gpudev::register` fills this from `gpumem=`.
        sysmem: None,
    });
    say("/dev/gpu0 offered");
}

/// The boot firmware's watermarks, saved by the first `dcn_wm=linux` so `dcn_wm=boot` can put
/// them back; `Some` while amdgpu's are in. Under the mailbox's lock order (taken inside it).
static BOOT_WM: Spinlock<Option<[u32; akuma_amdgpu::dcn36::WM_WRITES]>> = Spinlock::new(None);

/// Clear pipe 0's sticky underflow flag, so `dcn_underflow=` reports only what follows.
fn clear_underflow(r: &mut Window) {
    use akuma_amdgpu::dcn36::{HUBP0_DCHUBP_CNTL, HUBP_UNDERFLOW_CLEAR, SEG2};
    let v = r.read(SEG2 + HUBP0_DCHUBP_CNTL);
    r.write(SEG2 + HUBP0_DCHUBP_CNTL, v | HUBP_UNDERFLOW_CLEAR);
    // A pulse: left at 1 the clear holds the status at 0 and every later underflow is hidden.
    r.write(SEG2 + HUBP0_DCHUBP_CNTL, v & !HUBP_UNDERFLOW_CLEAR);
}

/// `drivers::GpuPower::set_watermarks`: amdgpu's watermarks for this panel mode into all four
/// sets and the saturation level (`akuma_amdgpu::dcn36::linux_watermarks`), or the boot
/// firmware's back. Clears the underflow flag after.
pub fn set_watermarks(linux: bool) -> bool {
    use akuma_amdgpu::dcn36::{linux_watermarks, with_ttu, HUBP0_DCHUBP_CNTL, SEG2};
    let mut g = MAILBOX.lock();
    let Some(mb) = g.as_mut() else { return false };
    let r = mb.regs();
    let writes = linux_watermarks();
    let mut saved = BOOT_WM.lock();
    match (linux, saved.as_ref()) {
        (true, None) => {
            let mut boot = [0u32; akuma_amdgpu::dcn36::WM_WRITES];
            for (b, &(off, _)) in boot.iter_mut().zip(&writes) {
                *b = r.read(SEG2 + off);
            }
            for &(off, v) in &writes {
                r.write(SEG2 + off, v);
            }
            let cntl = r.read(SEG2 + HUBP0_DCHUBP_CNTL);
            r.write(SEG2 + HUBP0_DCHUBP_CNTL, with_ttu(cntl, true));
            *saved = Some(boot);
            say("watermarks: amdgpu's, pipe 0 urgency on");
        }
        (false, Some(boot)) => {
            let cntl = r.read(SEG2 + HUBP0_DCHUBP_CNTL);
            r.write(SEG2 + HUBP0_DCHUBP_CNTL, with_ttu(cntl, false));
            for (&b, &(off, _)) in boot.iter().zip(&writes) {
                r.write(SEG2 + off, b);
            }
            *saved = None;
            say("watermarks: boot firmware's");
        }
        _ => {}
    }
    clear_underflow(r);
    true
}

/// `drivers::GpuPower::set_stutter`: flip the hub arbiter's forced no-self-refresh bit, a
/// read-modify-write of `DCHUBBUB_ARB_DRAM_STATE_CNTL` under the mailbox lock. Reversible;
/// a pipe-0 underflow (bad watermarks) shows as `dcn_underflow=1` in `/proc/power`, cleared
/// here so it reports only what follows the change.
pub fn set_stutter(allow: bool) -> bool {
    use akuma_amdgpu::dcn36::{with_self_refresh, DRAM_STATE_CNTL, SEG2};
    let mut g = MAILBOX.lock();
    let Some(mb) = g.as_mut() else { return false };
    let r = mb.regs();
    let old = r.read(SEG2 + DRAM_STATE_CNTL);
    let new = with_self_refresh(old, allow);
    r.write(SEG2 + DRAM_STATE_CNTL, new);
    serial::puts("  [amdgpu] dram_state_cntl 0x");
    serial::put_hexn(u64::from(old), 8);
    serial::puts(" -> 0x");
    serial::put_hexn(u64::from(r.read(SEG2 + DRAM_STATE_CNTL)), 8);
    serial::puts("\n");
    clear_underflow(r);
    true
}

/// Wait up to 10 ms for a pipe's power state machine to report `want`.
fn wait_pgfsm(r: &mut Window, status: u32, want: u32) -> bool {
    use akuma_amdgpu::dcn36::{pgfsm, SEG2};
    for _ in 0..10_000 {
        if pgfsm(r.read(SEG2 + status)) == want {
            return true;
        }
        r.delay_us(1);
    }
    false
}

/// `drivers::GpuPower::set_spare_pipes`: amdgpu's per-pipe sequence
/// (`pg_cntl35_hubp_dpp_pg_control`, OpenBSD's MIT import) on pipes 3, 2, 1. Gate: refuse a
/// pipe that is forced on or not blank, stop its HUBP and DPP clocks (as amdgpu's plane
/// disable does first), set `IP_REQUEST_EN`, set `DOMAIN_POWER_GATE`, wait for status 2. On:
/// clear the gate, wait for status 0; the clocks stay off (the pipes carry nothing).
pub fn set_spare_pipes(gate: bool) -> bool {
    use akuma_amdgpu::dcn36::{
        may_gate, pgfsm, Keep, DC_IP_REQUEST_CNTL, DPP_CLOCK_ENABLE, HUBP_CLOCK_ENABLE, IP_REQUEST_EN,
        PGFSM_GATED, PGFSM_ON, PG_GATE, SEG2, SPARE_PIPES,
    };
    let mut g = MAILBOX.lock();
    let Some(mb) = g.as_mut() else { return false };
    let r = mb.regs();
    let mut ok = true;
    for (i, p) in SPARE_PIPES.iter().enumerate() {
        let n = 3 - i as u64;
        let want = if gate { PGFSM_GATED } else { PGFSM_ON };
        if pgfsm(r.read(SEG2 + p.pg_status)) == want {
            continue;
        }
        let cfg = r.read(SEG2 + p.pg_config);
        if gate {
            if let Err(k) = may_gate(r.read(SEG2 + p.hubp_cntl), cfg) {
                serial::puts("  [amdgpu] pipe ");
                serial::put_dec(n);
                serial::puts(match k {
                    Keep::ForcedOn => " forced on, left powered\n",
                    Keep::NotBlank => " not blank, left powered\n",
                });
                ok = false;
                continue;
            }
            let c = r.read(SEG2 + p.hubp_clk_cntl);
            r.write(SEG2 + p.hubp_clk_cntl, c & !HUBP_CLOCK_ENABLE);
            let c = r.read(SEG2 + p.dpp_control);
            r.write(SEG2 + p.dpp_control, c & !DPP_CLOCK_ENABLE);
        }
        if r.read(SEG2 + DC_IP_REQUEST_CNTL) & IP_REQUEST_EN == 0 {
            r.write(SEG2 + DC_IP_REQUEST_CNTL, IP_REQUEST_EN);
        }
        r.write(SEG2 + p.pg_config, if gate { cfg | PG_GATE } else { cfg & !PG_GATE });
        let reached = wait_pgfsm(r, p.pg_status, want);
        serial::puts("  [amdgpu] pipe ");
        serial::put_dec(n);
        serial::puts(if gate { " gate" } else { " power on" });
        serial::puts(if reached { ": done, status 0x" } else { ": TIMED OUT, status 0x" });
        serial::put_hexn(u64::from(r.read(SEG2 + p.pg_status)), 8);
        serial::puts("\n");
        ok &= reached;
    }
    clear_underflow(r);
    ok
}

/// `drivers::GpuPower::dcn`.
pub fn dcn() -> Option<akuma_amdgpu::dcn36::Dcn> {
    use akuma_amdgpu::dcn36::{Dcn, DRAM_STATE_CNTL, HUBP0_DCHUBP_CNTL, HUBPRET0_READ_LINE, SEG2, SPARE_PIPES};
    let mut g = MAILBOX.lock();
    let r = g.as_mut()?.regs();
    let mut spare_pg = [0; 3];
    for (s, p) in spare_pg.iter_mut().zip(&SPARE_PIPES) {
        *s = r.read(SEG2 + p.pg_status);
    }
    // A line lasts ~13 us; 4096 register reads take longer than several, so a pipe that is
    // scanning out shows more than one value and a frozen one shows exactly one.
    let first = r.read(SEG2 + HUBPRET0_READ_LINE);
    let scanout_moving = (0..4096).any(|_| r.read(SEG2 + HUBPRET0_READ_LINE) != first);
    Some(Dcn {
        scanout_moving,
        dram_state: r.read(SEG2 + DRAM_STATE_CNTL),
        hubp0: r.read(SEG2 + HUBP0_DCHUBP_CNTL),
        linux_wm: BOOT_WM.lock().is_some(),
        spare_pg,
    })
}

/// Until when (uptime, microseconds) the firmware is taken for silent: set by a message that got no answer.
static SILENT_UNTIL_US: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// How long nobody asks again. Each try is seconds of polling, and the power daemon tries every few seconds.
const SILENT_US: u64 = 60_000_000;

fn silent() -> bool {
    net::uptime_us() < SILENT_UNTIL_US.load(core::sync::atomic::Ordering::Relaxed)
}

fn note_silence(e: SmuError) {
    if e == SmuError::Timeout {
        SILENT_UNTIL_US.store(net::uptime_us() + SILENT_US, core::sync::atomic::Ordering::Relaxed);
    }
}

/// `drivers::GpuPower::smu_raw`: one message, logged with its answer.
///
/// A message outside the firmware's documented set (`smu14::message_defined`) is refused and
/// logged, never sent: the answer is the firmware's own "unknown command" code.
pub fn smu_raw(display: bool, msg: u16, arg: u32) -> Result<u32, u32> {
    if !smu14::message_defined(display, msg) {
        serial::puts(if display { "  [amdgpu] REFUSED smu d:0x" } else { "  [amdgpu] REFUSED smu p:0x" });
        serial::put_hex(u64::from(msg));
        serial::puts(" arg 0x");
        serial::put_hex(u64::from(arg));
        serial::puts(": not a documented message, not sent\n");
        return Err(smu14::REFUSED);
    }
    if silent() {
        return Err(0);
    }
    let mut g = MAILBOX.lock();
    let Some(mb) = g.as_mut() else { return Err(u32::MAX) };
    let r = if display { mb.send_display(msg, arg) } else { mb.send(msg, arg) };
    serial::puts(if display { "  [amdgpu] smu d:0x" } else { "  [amdgpu] smu p:0x" });
    serial::put_hex(u64::from(msg));
    serial::puts(" arg 0x");
    serial::put_hex(u64::from(arg));
    match r {
        Ok(v) => {
            serial::puts(" -> ok 0x");
            serial::put_hex(u64::from(v));
            serial::puts("\n");
            Ok(v)
        }
        Err(e) => {
            serial::puts("\n");
            say_err("smu raw", e);
            note_silence(e);
            Err(match e {
                SmuError::Timeout => 0,
                SmuError::Failed => 0xff,
                SmuError::UnknownCmd => 0xfe,
                SmuError::BadPrereq => 0xfd,
                SmuError::Busy => 0xfc,
                SmuError::Other(v) => v,
            })
        }
    }
}

/// The metrics buffer: the first page of the 2 MiB block after the boot framebuffer, inside
/// VRAM (BAR0's window), which nothing uses under Akuma (no graphics driver allocates VRAM;
/// amdgpu itself puts its GART table near there). Not inside the framebuffer: that is mapped
/// with 2 MiB pages and owned by the console. `(cpu physical, gpu address)`; `None` when the
/// framebuffer is not in BAR0's window.
fn metrics_page() -> Option<(u64, u64)> {
    let Some(g) = akuma_kernel_amd64::drivers::services::display::geometry() else {
        say("metrics: no framebuffer geometry");
        return None;
    };
    let bar = VRAM_BAR_BASE.load(core::sync::atomic::Ordering::Acquire);
    let end = g.phys + u64::from(g.pitch) * u64::from(g.height);
    let page = end.next_multiple_of(2 << 20);
    if bar == 0 || g.phys < bar || page + 8192 > bar + 512 * 1024 * 1024 {
        serial::puts("  [amdgpu] metrics: framebuffer 0x");
        serial::put_hex(g.phys);
        serial::puts(" not inside BAR0 0x");
        serial::put_hex(bar);
        serial::puts("\n");
        return None;
    }
    Some((page, VRAM_MC_BASE? + (page - bar)))
}

/// The two buffer pages ([`metrics_page`] and the next), mapped once; `(window, gpu address)`.
fn buffers(page: &mut Option<(MmioWindow, u64)>) -> Option<&(MmioWindow, u64)> {
    if page.is_none() {
        let (cpu, gpu) = metrics_page()?;
        let bar = akuma_pci::Bar::Memory { address: cpu, size: 8192, prefetchable: false, is_64bit: true };
        let Some(win) = pci::map_bar_window(bar, 8192) else {
            say("buffers: could not map the pages");
            return None;
        };
        serial::puts("  [amdgpu] smu buffers cpu 0x");
        serial::put_hex(cpu);
        serial::puts(" gpu 0x");
        serial::put_hex(gpu);
        serial::puts("\n");
        *page = Some((win, gpu));
    }
    page.as_ref()
}

/// The PPSMC driver table address has been sent (metrics).
static METRICS_LOCATED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// `drivers::GpuPower::smu_metrics`: point the firmware at the first buffer page once, then ask
/// for a copy of `SmuMetrics_t` and decode it.
pub fn smu_metrics() -> Option<akuma_amdgpu::metrics::Metrics> {
    use akuma_amdgpu::metrics::{
        Metrics, MSG_SET_DRIVER_DRAM_ADDR_HIGH, MSG_SET_DRIVER_DRAM_ADDR_LOW, MSG_TRANSFER_TABLE_SMU2DRAM, SIZE,
        TABLE_SMU_METRICS,
    };
    use core::sync::atomic::Ordering;
    if silent() {
        return None;
    }
    let mut g = MAILBOX.lock();
    let mb = g.as_mut()?;
    let mut page = METRICS_PAGE.lock();
    let &(_, gpu) = buffers(&mut page)?;
    if !METRICS_LOCATED.load(Ordering::Acquire) {
        if let Err(e) = mb.send(MSG_SET_DRIVER_DRAM_ADDR_HIGH, (gpu >> 32) as u32) {
            say_err("metrics address high", e);
            return None;
        }
        if let Err(e) = mb.send(MSG_SET_DRIVER_DRAM_ADDR_LOW, gpu as u32) {
            say_err("metrics address low", e);
            return None;
        }
        METRICS_LOCATED.store(true, Ordering::Release);
    }
    if let Err(e) = mb.send(MSG_TRANSFER_TABLE_SMU2DRAM, TABLE_SMU_METRICS) {
        say_err("metrics transfer", e);
        note_silence(e);
        return None;
    }
    let (win, _) = page.as_ref()?;
    let mut b = [0u8; SIZE];
    for (i, chunk) in b.chunks_exact_mut(4).enumerate() {
        chunk.copy_from_slice(&win.try_read::<u32>(i * 4).unwrap_or(0).to_le_bytes());
    }
    Some(Metrics::from_bytes(&b))
}

/// `drivers::GpuPower::dcn_read`: one segment-2 display register.
pub fn dcn_read(off: u32) -> Option<u32> {
    let mut g = MAILBOX.lock();
    let mb = g.as_mut()?;
    Some(mb.regs().read(akuma_amdgpu::dcn36::SEG2 + off))
}

/// `drivers::GpuPower::dcn_write`: one segment-2 display register.
pub fn dcn_write(off: u32, val: u32) -> bool {
    let mut g = MAILBOX.lock();
    let Some(mb) = g.as_mut() else { return false };
    mb.regs().write(akuma_amdgpu::dcn36::SEG2 + off, val);
    true
}

/// `drivers::GpuPower::upload_wm_ranges`: write `akuma_amdgpu::smu14::wm_ranges_one_set` into
/// the second buffer page and have the firmware read it through the display mailbox
/// (`dcn35_notify_wm_ranges`: address high, low, `TransferTableDram2Smu(TABLE_WATERMARKS)`).
pub fn upload_wm_ranges() -> bool {
    use akuma_amdgpu::smu14::{
        wm_ranges_one_set, DISPLAY_MSG_SET_DRAM_ADDR_HIGH, DISPLAY_MSG_SET_DRAM_ADDR_LOW,
        DISPLAY_MSG_TRANSFER_TABLE_DRAM2SMU, TABLE_WATERMARKS,
    };
    let mut g = MAILBOX.lock();
    let Some(mb) = g.as_mut() else { return false };
    let mut page = METRICS_PAGE.lock();
    let Some((win, gpu)) = buffers(&mut page) else { return false };
    let t = wm_ranges_one_set();
    let mut padded = [0u8; 128];
    padded[..t.len()].copy_from_slice(&t);
    for (i, w) in padded.chunks_exact(4).enumerate() {
        let _ = win.try_write::<u32>(4096 + i * 4, u32::from_le_bytes([w[0], w[1], w[2], w[3]]));
    }
    let at = gpu + 4096;
    let steps = [
        (DISPLAY_MSG_SET_DRAM_ADDR_HIGH, (at >> 32) as u32),
        (DISPLAY_MSG_SET_DRAM_ADDR_LOW, at as u32),
        (DISPLAY_MSG_TRANSFER_TABLE_DRAM2SMU, TABLE_WATERMARKS),
    ];
    for (msg, arg) in steps {
        if let Err(e) = mb.send_display(msg, arg) {
            say_err("wm ranges", e);
            return false;
        }
    }
    say("wm ranges uploaded (one set, all clocks)");
    true
}

/// `drivers::GpuPower::set_gfxoff`.
pub fn set_gfxoff(allow: bool) -> bool {
    let mut g = MAILBOX.lock();
    let Some(mb) = g.as_mut() else { return false };
    let msg = if allow { smu14::MSG_ALLOW_GFXOFF } else { smu14::MSG_DISALLOW_GFXOFF };
    match mb.send(msg, 0) {
        Ok(_) => {
            say(if allow { "gfxoff allowed" } else { "gfxoff disallowed" });
            true
        }
        Err(e) => {
            say_err("gfxoff", e);
            false
        }
    }
}
