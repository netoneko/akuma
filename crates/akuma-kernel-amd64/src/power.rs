//! `/proc/power`: battery and AC state (`docs/archive/AKUMA_ACPI_POWER.md`),
//! plus the machine facts and the dim factor the power daemon drives through
//! `/dev/power` (the `powersaved` control device).
//!
//! The pure parts — finding the EC's memory window in AML, decoding it,
//! rendering the text, decoding `/dev/power`'s command lines — are
//! `akuma-power`, host-tested. This file is only what cannot move: reading the
//! ACPI tables through the physmap, mapping the window uncached, the volatile
//! byte reads, and the dim state itself.
//!
//! # Sources
//!
//! | | selected by | |
//! |---|---|---|
//! | none | default, nothing found | `/proc/power` says `source=none`; the machine is a desktop or a VM |
//! | ec | the DSDT/SSDTs declare an `ERAM` `SystemMemory` region, or `ecram=0x<pa>` | the laptop's embedded controller, `akuma_power::ec`'s block (IdeaPad) |
//! | ec | failing that, an `EMMT` `SystemMemory` region | the EC's header-indexed mirror page, `akuma_power::ecmm` (Yoga Slim 7) |
//! | sim | `powersim` | `akuma_power::sim`: a battery that cycles, for QEMU and the trashcan |
//!
//! # No allocation
//!
//! Init scans table bytes through a 512-byte stack chunk; a read copies 20
//! (`ec`) or 20 + 33 (`ecmm`: header, then the sample) bytes out of the window
//! into stack arrays and renders into the caller's buffer. Nothing here can fail under memory pressure.

use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};

use akuma_power::aml::{self, MAX_DECL_LEN};
use akuma_power::ctl::{parse, Ctl, Parsed};
use akuma_power::ec::{BLOCK_LEN, Reading};
use akuma_power::ecmm;
use akuma_power::ledger::Ledger;
use akuma_power::render::{self, Source};
use akuma_power::sim;
use akuma_primitives::addr::PhysAddr;
use akuma_ryzen_amd64::{MachineDescription, PhysMem};
use spinning_top::Spinlock;

use crate::machine::Physmap;
use crate::paging;
use crate::serial;

/// The region name the Ryzen laptop's DSDT gives the EC's memory mirror. The
/// yoga7's `ERAM` is in EmbeddedControl space, which the scan skips; its mirror
/// is [`ecmm::REGION`].
const REGION: &[u8; 4] = b"ERAM";
/// Bytes of table read per call while scanning.
const CHUNK: usize = 512;

const MODE_NONE: u8 = 0;
const MODE_EC: u8 = 1;
const MODE_SIM: u8 = 2;
/// The `ecmm` mirror: the window is the whole page, read through its header.
const MODE_ECMM: u8 = 3;
static MODE: AtomicU8 = AtomicU8::new(MODE_NONE);
/// The EC mirror as a device window, set once by [`map_window`] before `MODE_EC`
/// is published. Read under the lock with interrupts off: the lock is held only
/// to copy the two-word window out.
static EC_WIN: akuma_irq_lock::IrqSpinlock<Option<akuma_primitives::mmio::MmioWindow>> = akuma_irq_lock::IrqSpinlock::new(None);

/// The running energy total, integrated between `/proc/power` reads. The
/// renderer is the sampler: nothing reads the EC or ticks a timer when nobody
/// is looking, which is the same property the file itself has. A reader that
/// wants fine energy resolution reads more often — the rio panel's once a
/// second keeps the integration error near the truncation floor.
static LEDGER: Spinlock<Ledger> = Spinlock::new(Ledger::new());

/// Find the window, map it, and register `/proc/power`.
///
/// Always registers: a machine with no battery still answers `source=none`, so a
/// status bar can tell "no battery here" from "kernel too old to say".
pub fn init(machine: &MachineDescription, cmdline: &str) {
    let mode = if cmdline.split_ascii_whitespace().any(|t| t == "powersim") {
        serial::puts("  [power] source=sim\n");
        MODE_SIM
    } else if let Some(pa) = ecram_override(cmdline).or_else(|| find_window(machine, REGION).map(|base| base + akuma_power::ec::BATTERY_BLOCK_AT)) {
        adopt(PhysAddr::new(pa), BLOCK_LEN, MODE_EC, "ec")
    } else if let Some(pa) = find_window(machine, ecmm::REGION) {
        adopt(PhysAddr::new(pa), ecmm::WINDOW_LEN, MODE_ECMM, "ecmm")
    } else {
        serial::puts("  [power] source=none (no ERAM or EMMT region in the DSDT/SSDTs)\n");
        MODE_NONE
    };
    MODE.store(mode, Ordering::Release);
    rapl_init();
    akuma_vfs_glue::set_power_renderer(render_proc);
    akuma_vfs_glue::set_core_counters(core_counters);
    akuma_vfs_glue::set_thread_switch_ins(crate::sched::switch_ins);
    #[cfg(feature = "power-stats")]
    akuma_vfs_glue::set_diskstat_renderer(crate::diskstat::render);
    if crate::wakepath::ON {
        akuma_vfs_glue::set_bkl_renderer(crate::wakepath::render);
    }
}

/// `/proc/stat`'s per-core numbers (`akuma_vfs_glue::CoreCounters`): halted
/// time from the TSC the halt brackets accumulate, and the interrupts the
/// core took (timer ticks and wake IPIs, the two that end an idle halt).
/// The largest halted time [`core_counters`] has reported per core.
static HALTED_US_SEEN: [core::sync::atomic::AtomicU64; crate::smp::MAX_CPUS] =
    [const { core::sync::atomic::AtomicU64::new(0) }; crate::smp::MAX_CPUS];

fn core_counters(core: usize) -> Option<(u64, u64)> {
    if core >= crate::smp::online_cpus() {
        return None;
    }
    let hz = crate::lapic::tsc_hz().max(1);
    let halted_us = (u128::from(crate::sched::halted_tsc_now(core)) * 1_000_000 / u128::from(hz)) as u64;
    // Never report less than before: a reader racing the end of a halt can
    // miss it for a moment, and `/proc/stat` readers take differences.
    let halted_us = HALTED_US_SEEN
        .get(core)
        .map_or(halted_us, |seen| seen.fetch_max(halted_us, Ordering::Relaxed).max(halted_us));
    Some((halted_us, crate::smp::ticks_on(core) + crate::smp::wake_ipis_on(core)))
}

/// The CPU package energy total (`akuma_power::rapl`), fed by every
/// `/proc/power` render and by [`rapl_sample`] from the 30 s stats sweep.
static PKG_ENERGY: akuma_power::rapl::EnergyTotal = akuma_power::rapl::EnergyTotal::new();
/// [`akuma_power::rapl::uj_per_count_scaled`] for this CPU; 0 = no RAPL.
static RAPL_SCALED: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);

/// Enable the package energy counter when the CPU has one. Only on bare
/// metal (a hypervisor that passes the CPUID bit through need not implement
/// the MSR, and an rdmsr of an absent MSR is a `#GP` in ring 0) and only on
/// AMD family 17h or later, whose PPR defines these MSRs.
fn rapl_init() {
    use core::arch::x86_64::__cpuid;
    let v = __cpuid(0);
    let amd = v.ebx == u32::from_le_bytes(*b"Auth") && v.edx == u32::from_le_bytes(*b"enti")
        && v.ecx == u32::from_le_bytes(*b"cAMD");
    let leaf1 = __cpuid(1);
    let hypervisor = leaf1.ecx & (1 << 31) != 0;
    let base_family = (leaf1.eax >> 8) & 0xf;
    let family = if base_family == 0xf { base_family + ((leaf1.eax >> 20) & 0xff) } else { base_family };
    if !(amd && !hypervisor && family >= 0x17) {
        return;
    }
    cstate_init();
    cppc_init();
    let has = __cpuid(0x8000_0000).eax >= 0x8000_0007
        && __cpuid(0x8000_0007).edx & (1 << 14) != 0;
    if !has {
        return;
    }
    let unit = akuma_cpu::msr::read(akuma_cpu::msr::Msr::RaplPwrUnit);
    RAPL_SCALED.store(akuma_power::rapl::uj_per_count_scaled(unit), Ordering::Release);
    rapl_sample();
    serial::puts("  [power] RAPL package energy counter on\n");
}

/// `CStateBaseAddr`'s port base, 0 = none (not AMD bare metal, or the core
/// traps no ports). Set once at boot.
static CSTATE_IO_BASE: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
/// `CStateConfig`, raw, as read at boot.
static CSTATE_CONFIG: core::sync::atomic::AtomicU64 = core::sync::atomic::AtomicU64::new(0);
/// The local APIC timer keeps counting in deep C-states (CPUID 6 EAX bit 2,
/// `ARAT`). Without it a core in CC6 misses its own timer, and with
/// `deadline_bsp` the boot core's timer is every parked thread's alarm.
static CSTATE_ARAT: AtomicBool = AtomicBool::new(false);

/// Read AMD's C-state entry setup (AMD family 17h+ bare metal; the caller
/// checked). Reported in `/proc/power`, and what `idleio=` needs.
fn cstate_init() {
    let base = akuma_cpu::msr::read(akuma_cpu::msr::Msr::CStateBaseAddr) & 0xFFFF;
    CSTATE_IO_BASE.store(base as u32, Ordering::Release);
    CSTATE_CONFIG.store(akuma_cpu::msr::read(akuma_cpu::msr::Msr::CStateConfig), Ordering::Release);
    CSTATE_ARAT.store(core::arch::x86_64::__cpuid(6).eax & (1 << 2) != 0, Ordering::Release);
}

/// AMD CPPC (`akuma_cppc_amd64`): set at boot where CPUID has it (AMD bare
/// metal only; `rapl_init`'s gate).
static CPPC_OK: AtomicBool = AtomicBool::new(false);
/// Bumped by every `epp=`; 0 = none yet (the firmware's P-state stands).
static CPPC_GEN: AtomicU32 = AtomicU32::new(0);
/// The last `epp=`, for `/proc/power`.
static CPPC_EPP: AtomicU8 = AtomicU8::new(0);
/// The last `cppc_max=` (`0`: no cap), applied with the preference by [`cppc_apply_local`].
static CPPC_MAX: AtomicU8 = AtomicU8::new(0);
/// Per core: the [`CPPC_GEN`] it last applied.
/// Each core's `APERF`/`MPERF` at its last timer tick, written only by that core
/// ([`sample_eff_local`]). Zero until the first tick, or where the MSRs are absent.
static EFF_APERF: [core::sync::atomic::AtomicU64; crate::smp::MAX_CPUS] =
    [const { core::sync::atomic::AtomicU64::new(0) }; crate::smp::MAX_CPUS];
static EFF_MPERF: [core::sync::atomic::AtomicU64; crate::smp::MAX_CPUS] =
    [const { core::sync::atomic::AtomicU64::new(0) }; crate::smp::MAX_CPUS];
/// `APERF`/`MPERF` exist (CPUID 6 ECX bit 0), checked once on the BSP.
static EFF_OK: AtomicU8 = AtomicU8::new(0);

/// Record this core's `APERF`/`MPERF`; called from every timer tick, because a busy
/// core never reaches the idle loop. Two `rdmsr` where supported, one relaxed load
/// where not. `/proc/power`'s `aperf_mperf=` line prints them; two reads a few
/// seconds apart give each core's effective clock (`ΔA / ΔM × tsc_khz`).
pub fn sample_eff_local() {
    use akuma_cpu::msr::{read, Msr};
    let ok = match EFF_OK.load(Ordering::Relaxed) {
        0 => {
            let ok = akuma_cpu::msr::eff_freq_supported();
            EFF_OK.store(if ok { 1 } else { 2 }, Ordering::Relaxed);
            ok
        }
        v => v == 1,
    };
    let cpu = crate::smp::cpu_index();
    if !ok || cpu >= crate::smp::MAX_CPUS {
        return;
    }
    EFF_MPERF[cpu].store(read(Msr::Mperf), Ordering::Relaxed);
    EFF_APERF[cpu].store(read(Msr::Aperf), Ordering::Relaxed);
}

/// `/proc/power`'s `tsc_khz=` and `aperf_mperf=<A>/<M> ...` (one pair per CPU, in
/// thousands of counts), once a tick has sampled.
fn render_eff(out: &mut [u8]) -> usize {
    use core::fmt::Write;
    if EFF_OK.load(Ordering::Relaxed) != 1 {
        return 0;
    }
    let mut pos = 0;
    let mut w = akuma_primitives::console::FmtBuf { buf: out, pos: &mut pos };
    let _ = writeln!(w, "tsc_khz={}", crate::lapic::tsc_hz() / 1000);
    let _ = writeln!(w, "lapic_count={} per {}us", akuma_lapic_amd64::calibrated_count(), akuma_lapic_amd64::US_PER_TICK_TARGET);
    let now = crate::net::uptime_us();
    // Microseconds until the earliest sleeper's deadline; negative when already due.
    let (slot, earliest) = akuma_threading::earliest_waker().map_or((usize::MAX, i128::MAX), |(s, d)| (s, i128::from(d) - i128::from(now)));
    let _ = writeln!(w, "oneshot_arms={} earliest_wake_in_us={earliest} slot={slot} entry={:#x}",
        crate::lapic::ONESHOT_ARMS.load(Ordering::Relaxed), crate::sched::entry_of(slot));
    let _ = write!(w, "ticks=");
    for c in 0..crate::smp::online_cpus().min(crate::smp::MAX_CPUS) {
        let _ = write!(w, "{}{}", if c == 0 { "" } else { " " }, crate::smp::ticks_on(c));
    }
    let _ = writeln!(w);
    let _ = write!(w, "aperf_mperf=");
    for c in 0..crate::smp::online_cpus().min(crate::smp::MAX_CPUS) {
        let a = EFF_APERF[c].load(Ordering::Relaxed) / 1000;
        let m = EFF_MPERF[c].load(Ordering::Relaxed) / 1000;
        let _ = write!(w, "{}{a}/{m}", if c == 0 { "" } else { " " });
    }
    let _ = writeln!(w);
    pos
}

static CPPC_APPLIED: [AtomicU32; crate::smp::MAX_CPUS] = [const { AtomicU32::new(0) }; crate::smp::MAX_CPUS];

fn cppc_init() {
    if akuma_cpu::msr::cppc_supported() {
        CPPC_OK.store(true, Ordering::Release);
        serial::puts("  [power] CPPC available (epp= turns it on)\n");
    }
}

/// Local capability only. Reuse the BSP's bare AMD gate and check the MSR
/// feature on this logical CPU too. Discovery must never enable CPPC.
pub fn local_cppc_caps() -> Option<akuma_cppc_amd64::Caps> {
    use akuma_cpu::msr::{self, Msr};
    (CPPC_OK.load(Ordering::Acquire) && msr::cppc_supported())
        .then(|| akuma_cppc_amd64::Caps::from_msr(msr::read(Msr::CppcCaps1)))
}

/// `/dev/power`'s `epp=<n>`: CPPC on and every core asked for its whole window,
/// autonomous, with preference `epp`. This core applies it now; the others are
/// kicked and apply it from their idle loop ([`cppc_apply_local`]), each for
/// itself because the MSRs are per logical CPU. `false` without CPPC.
///
/// Only the preference is shared. The window is each core's own: on a part with
/// two core types (the yoga7's Zen 5 and Zen 5c) the capabilities differ per core,
/// and one request built on a compact core capped the full cores at the compact
/// cores' highest performance.
#[must_use]
pub fn set_epp(epp: u8) -> bool {
    CPPC_EPP.store(epp, Ordering::Relaxed);
    cppc_republish()
}

/// `/dev/power`'s `cppc_max=<n>`: every core's request capped at level `n` (`0`: no cap),
/// published like [`set_epp`]. With no `epp=` yet the preference is CPPC_EPP's 0.
#[must_use]
pub fn set_cppc_max(cap: u8) -> bool {
    CPPC_MAX.store(cap, Ordering::Relaxed);
    cppc_republish()
}

/// Turn CPPC on and have every core rebuild its request from [`CPPC_EPP`] and [`CPPC_MAX`].
fn cppc_republish() -> bool {
    if !CPPC_OK.load(Ordering::Acquire) || akuma_cpu::msr::enable_cppc().is_err() {
        return false;
    }
    CPPC_GEN.fetch_add(1, Ordering::Release);
    cppc_apply_local();
    for cpu in 0..crate::smp::online_cpus().min(crate::smp::MAX_CPUS) {
        crate::smp::kick_core(cpu);
    }
    true
}

/// Bring this core's `CPPC_REQUEST` up to the last `epp=`. Called from the idle
/// loop before every halt: one relaxed load when nothing changed.
pub fn cppc_apply_local() {
    let g = CPPC_GEN.load(Ordering::Acquire);
    let cpu = crate::smp::cpu_index();
    if g == 0 || cpu >= crate::smp::MAX_CPUS || CPPC_APPLIED[cpu].load(Ordering::Relaxed) == g {
        return;
    }
    if akuma_cpu::msr::enable_cppc().is_err() {
        return;
    }
    // This core's capabilities, read after enabling: FreeBSD notes the register
    // can still hold its reset value before (`Caps::window` falls back then).
    let caps = akuma_cppc_amd64::Caps::from_msr(akuma_cpu::msr::read(akuma_cpu::msr::Msr::CppcCaps1));
    let req = akuma_cppc_amd64::Request::autonomous(caps, CPPC_EPP.load(Ordering::Relaxed))
        .capped(CPPC_MAX.load(Ordering::Relaxed))
        .to_msr() as u32;
    if akuma_cpu::msr::set_cppc_request(req).is_ok() {
        CPPC_APPLIED[cpu].store(g, Ordering::Relaxed);
    }
}

/// `/proc/power`'s `cppc_*` lines, read on the core serving the read.
fn cppc_report() -> Option<akuma_cppc_amd64::Report> {
    use akuma_cpu::msr::{read, Msr};
    if !CPPC_OK.load(Ordering::Acquire) {
        return None;
    }
    let g = CPPC_GEN.load(Ordering::Acquire);
    let online = crate::smp::online_cpus().min(crate::smp::MAX_CPUS);
    Some(akuma_cppc_amd64::Report {
        caps: akuma_cppc_amd64::Caps::from_msr(read(Msr::CppcCaps1)),
        enabled: read(Msr::CppcEnable) & 1 != 0,
        request: akuma_cppc_amd64::Request::from_msr(read(Msr::CppcRequest)),
        cores_applied: if g == 0 { 0 } else { (0..online).filter(|&c| CPPC_APPLIED[c].load(Ordering::Relaxed) == g).count() },
        epp: (g != 0).then(|| CPPC_EPP.load(Ordering::Relaxed)),
        cap: CPPC_MAX.load(Ordering::Relaxed),
    })
}

/// The C-state entry ports `idleio=` reads, when the CPU has usable ones:
/// a base that clears every fixed device, and an APIC timer that survives the
/// state.
#[must_use]
pub fn cstate_io() -> Option<akuma_port::CStateIo> {
    if !CSTATE_ARAT.load(Ordering::Acquire) {
        return None;
    }
    akuma_port::CStateIo::new(u16::try_from(CSTATE_IO_BASE.load(Ordering::Acquire)).ok()?)
}

/// Fold the package counter into [`PKG_ENERGY`]. Called often enough that the
/// 32-bit counter never wraps twice between samples (see `akuma_power::rapl`).
pub fn rapl_sample() {
    if RAPL_SCALED.load(Ordering::Acquire) == 0 {
        return;
    }
    PKG_ENERGY.sample(akuma_cpu::msr::read(akuma_cpu::msr::Msr::PkgEnergyStat));
}

/// Package energy since boot in microjoules, `None` without RAPL.
fn pkg_energy_uj() -> Option<u64> {
    let scaled = RAPL_SCALED.load(Ordering::Acquire);
    (scaled != 0).then(|| PKG_ENERGY.microjoules(scaled))
}

/// The machine-wide CPU counters and knobs `/proc/power` appends.
fn render_cpu_facts(out: &mut [u8]) -> usize {
    rapl_sample();
    let online = crate::smp::online_cpus().max(1);
    let hz = crate::lapic::tsc_hz().max(1);
    let mut halted_ms = 0u64;
    let mut irqs = 0u64;
    for c in 0..online.min(crate::smp::MAX_CPUS) {
        halted_ms += (u128::from(crate::sched::halted_tsc(c)) * 1000 / u128::from(hz)) as u64;
        irqs += crate::smp::ticks_on(c) + crate::smp::wake_ipis_on(c);
    }
    let all_idle = crate::sched::all_idle_tsc()
        .map(|(tsc, spells)| ((u128::from(tsc) * 1000 / u128::from(hz)) as u64, spells));
    let t = render::Tuning {
        idlesleep: crate::sched::idle_sleep_ticks(),
        idlemwait: crate::sched::idle_mwait(),
        netpark_ms: crate::net::park_max_ms(),
        pumppark_ms: crate::console::pump_park_max_ms(),
        ext2_flush_ms: crate::fsflush::period_ms(),
        deadline_bsp: crate::lapic::deadline_bsp_only(),
        idleio: crate::sched::idle_io(),
        aspm: crate::pci::aspm_mode(),
    };
    let base = CSTATE_IO_BASE.load(Ordering::Acquire);
    let cstates = (base != 0).then(|| render::CStates {
        io_base: base as u16,
        config: CSTATE_CONFIG.load(Ordering::Acquire),
    });
    render::render_cpu_facts(out, pkg_energy_uj(), halted_ms, all_idle, irqs, online, cstates, t)
}

/// `ecram=0x<physical address>` on the command line: a window the AML scan did
/// not find (or a machine being investigated), read with the same layout.
fn ecram_override(cmdline: &str) -> Option<u64> {
    let v = cmdline.split_ascii_whitespace().find_map(|t| t.strip_prefix("ecram="))?;
    u64::from_str_radix(v.strip_prefix("0x")?, 16).ok()
}

/// Map a found window and say so; `mode` if it mapped, else `MODE_NONE`.
fn adopt(pa: PhysAddr, len: usize, mode: u8, layout: &str) -> u8 {
    if map_window(pa.get(), len) {
        serial::puts("  [power] source=ec layout=");
        serial::puts(layout);
        serial::puts(" window=0x");
        serial::put_hex(pa.get());
        serial::puts("\n");
        mode
    } else {
        serial::puts("  [power] EC window found but unmappable; source=none\n");
        MODE_NONE
    }
}

/// Scan the DSDT and every SSDT for a `SystemMemory` region called `name`.
fn find_window(machine: &MachineDescription, name: &[u8; 4]) -> Option<u64> {
    let rsdp = machine.rsdp.as_ref()?;
    let mut found = akuma_ryzen_amd64::acpi::dsdt(&Physmap, rsdp).and_then(|t| scan_table(t.addr, t.length, name));
    if found.is_none() {
        akuma_ryzen_amd64::acpi::for_each_table(&Physmap, rsdp, |t| {
            if found.is_none() && &t.signature == b"SSDT" {
                found = scan_table(t.addr, t.length, name);
            }
        });
    }
    found
}

/// Scan one table's AML (after its 36-byte header) in overlapping chunks, so a
/// declaration straddling a chunk edge is still seen whole.
fn scan_table(addr: u64, length: u32, name: &[u8; 4]) -> Option<u64> {
    let end = addr + u64::from(length);
    let mut at = addr + 36;
    let mut buf = [0u8; CHUNK];
    while at < end {
        let n = ((end - at) as usize).min(CHUNK);
        if !Physmap.read(at, &mut buf[..n]) {
            return None;
        }
        if let Some(r) = aml::find_region(&buf[..n], name) {
            return Some(r.offset);
        }
        if n < CHUNK {
            break;
        }
        at += (CHUNK - MAX_DECL_LEN) as u64;
    }
    None
}

/// Map the pages covering the window into the device window, uncached.
fn map_window(pa: u64, len: usize) -> bool {
    let Some(w) = paging::map_device_window(pa, len as u64) else {
        return false;
    };
    *EC_WIN.lock() = Some(w);
    true
}

/// Copy the window out a byte at a time. Byte-wide because the mirror is EC
/// memory: a wider access is allowed to tear, a byte is not.
fn read_window() -> [u8; BLOCK_LEN] {
    let mut b = [0u8; BLOCK_LEN];
    read_bytes(0, &mut b);
    b
}

/// `len` bytes of the window from `at`, byte-wide; zeros where it cannot read.
fn read_bytes(at: usize, out: &mut [u8]) {
    let Some(w) = *EC_WIN.lock() else {
        return;
    };
    for (i, slot) in out.iter_mut().enumerate() {
        *slot = w.try_read::<u8>(at + i).unwrap_or(0);
    }
}

/// The last `fans=1` answer per fan, rpm; `u32::MAX` before the first.
static FAN_RPM: [AtomicU32; 2] = [const { AtomicU32::new(u32::MAX) }; 2];
/// One mailbox transaction at a time: the flags byte is read-modify-written.
static FAN_BUSY: AtomicBool = AtomicBool::new(false);

/// One `ecmm` command-mailbox transaction (`akuma_power::ecmm::mailbox`, the DSDT's `ERCD`):
/// the eight answer bytes, or `None` without a mailbox or when the EC does not answer. Polls
/// finer than `ERCD`'s 10 ms within the same total, lock-free and with IRQs on (the window
/// handle is a copy).
fn ec_command(w: akuma_primitives::mmio::MmioWindow, at: usize, cmd: u8, args: [u8; 6]) -> Option<[u8; 8]> {
    use akuma_power::ecmm::mailbox as mb;
    let flags = w.try_read::<u8>(at + mb::FLAGS).unwrap_or(0);
    let _ = w.try_write::<u8>(at + mb::FLAGS, flags | mb::ECTB);
    let _ = w.try_write::<u8>(at + mb::COMMAND, cmd);
    for (k, arg) in args.into_iter().enumerate() {
        let _ = w.try_write::<u8>(at + mb::ARGS + k, arg);
    }
    let _ = w.try_write::<u8>(at + mb::FLAGS, flags | mb::ECTB | mb::ECTE);
    let mut done = false;
    for _ in 0..mb::POLLS * 50 {
        if w.try_read::<u8>(at + mb::FLAGS).unwrap_or(mb::ECTE) & mb::ECTE == 0 {
            done = true;
            break;
        }
        crate::polltime::spin_us(mb::POLL_US / 50);
    }
    let mut answer = [0u8; 8];
    for (k, b) in answer.iter_mut().enumerate() {
        *b = w.try_read::<u8>(at + mb::ANSWER + k).unwrap_or(0);
    }
    let flags = w.try_read::<u8>(at + mb::FLAGS).unwrap_or(0);
    let _ = w.try_write::<u8>(at + mb::FLAGS, flags & !mb::ECTB);
    done.then_some(answer)
}

/// Run `f` against the `ecmm` mailbox, one caller at a time; `false` without an `ecmm`
/// window or mailbox, when another transaction is running, or when `f` fails.
fn with_mailbox(f: impl FnOnce(akuma_primitives::mmio::MmioWindow, usize) -> bool) -> bool {
    if MODE.load(Ordering::Acquire) != MODE_ECMM {
        return false;
    }
    let Some(w) = *EC_WIN.lock() else { return false };
    if FAN_BUSY.swap(true, Ordering::Acquire) {
        return false;
    }
    let mut header = [0u8; ecmm::HEADER_LEN];
    for (i, b) in header.iter_mut().enumerate() {
        *b = w.try_read::<u8>(i).unwrap_or(0);
    }
    let ok = ecmm::mailbox_at(&header).is_some_and(|at| f(w, at));
    FAN_BUSY.store(false, Ordering::Release);
    ok
}

/// `/dev/power`'s `fans=1`: each fan's speed into [`FAN_RPM`].
fn query_fans() -> bool {
    use akuma_power::ecmm::mailbox as mb;
    with_mailbox(|w, at| {
        mb::FAN_IDS.iter().enumerate().all(|(fan, id)| match ec_command(w, at, mb::FAN_QUERY, [*id, 0, 0, 0, 0, 0]) {
            Some(a) => {
                FAN_RPM[fan].store(u32::from(mb::fan_rpm(&a)), Ordering::Relaxed);
                true
            }
            None => false,
        })
    })
}

/// `/dev/power`'s `fan_rpm=<n>`: both fans held at `n` rpm, or (`0`) back on the EC's curve.
fn set_fans(rpm: u16) -> bool {
    use akuma_power::ecmm::mailbox as mb;
    with_mailbox(|w, at| {
        mb::fan_set_args(rpm)
            .into_iter()
            .filter(|a| a[0] != 0)
            .all(|a| ec_command(w, at, mb::FAN_QUERY, a).is_some())
    })
}

/// `/proc/power`'s `fans_rpm=<fan1>/<fan2>`, once a `fans=1` has answered.
fn render_fans(out: &mut [u8]) -> usize {
    use core::fmt::Write;
    let (a, b) = (FAN_RPM[0].load(Ordering::Relaxed), FAN_RPM[1].load(Ordering::Relaxed));
    if a == u32::MAX {
        return 0;
    }
    let mut pos = 0;
    let mut w = akuma_primitives::console::FmtBuf { buf: out, pos: &mut pos };
    let _ = writeln!(w, "fans_rpm={a}/{b}");
    pos
}

/// An `ecmm` sample: the header, then the battery block and the `ADPT` byte it
/// points at. All zeros (decoding to "no battery") while the header is unfilled.
fn read_ecmm() -> [u8; ecmm::SAMPLE_LEN] {
    let mut s = [0u8; ecmm::SAMPLE_LEN];
    let mut header = [0u8; ecmm::HEADER_LEN];
    read_bytes(0, &mut header);
    if let Some((battery, adpt)) = ecmm::sections(&header) {
        read_bytes(battery, &mut s[..ecmm::BLOCK_LEN]);
        read_bytes(adpt, &mut s[ecmm::BLOCK_LEN..]);
    }
    s
}

/// Integrate one decoded sample into the running total and return it.
///
/// Only valid samples integrate: a window of garbage has no power, and
/// carrying the last known power across an invalid read would invent energy
/// the meter never reported. The total survives a glitch — the reader sees it
/// pause, not reset.
fn energy_mwh(r: &Reading) -> u64 {
    if !r.validate() {
        return LEDGER.lock().total_mwh();
    }
    LEDGER.lock().sample(r.power_mw(), crate::net::uptime_us())
}

// ---------------------------------------------------------------------------
// The dim factor, and `/dev/power` — the power daemon's control device.
//
// `powersaved` (userspace) owns the *policy* — how long an idle keyboard
// precedes which dim level, `/proc/power` being its only input. This side owns
// only the *effect*: one recorded percentage, applied to the framebuffer
// console (`drivers::fb_set_dim`) and reported back through both files. A
// machine with no console records the number all the same, so the facts stay
// honest where there is nothing to dim.
// ---------------------------------------------------------------------------

/// The global dim factor, percent 1..=100. 100 is a boot that has not been
/// dimmed — the value every reader must see before the daemon's first step.
static DIM_PCT: AtomicU8 = AtomicU8::new(100);

/// The dim factor in force.
#[must_use]
pub fn dim_pct() -> u8 {
    DIM_PCT.load(Ordering::Acquire)
}

/// Record and apply a dim factor. The clamp already happened in
/// `akuma_power::ctl::parse`; this asserts the same invariant on the kernel
/// side because a second caller will eventually exist and the two must not
/// drift. With a backlight driver the factor scales the panel's luminance and
/// the console's colours stay whole; without one it is the console's colour
/// scaling, as before.
pub fn set_dim_pct(pct: u8) {
    let pct = pct.clamp(1, 100);
    DIM_PCT.store(pct, Ordering::Release);
    if BACKLIGHT_UP.load(Ordering::Acquire) {
        apply_backlight();
    } else {
        crate::drivers::fb_set_dim(pct);
    }
}

// ---------------------------------------------------------------------------
// The backlight: the user's level (keys, `backlight=`) times the dim factor
// (`akuma_power::backlight::effective`), sent to the panel by the backlight
// driver. Absent, everything above behaves as it did.
// ---------------------------------------------------------------------------

/// The GPU's SMU answered at boot: its PMFW version, 0 = no GPU power driver.
static SMU_FW: AtomicU32 = AtomicU32::new(0);
/// The display clock floor the firmware set for the last `dcfclk_min=`, MHz; 0 = the boot
/// firmware's.
static DCFCLK_MIN: AtomicU32 = AtomicU32::new(0);
/// The fabric clock ceiling the firmware set for the last `fclk_max=`, MHz; 0 = never set.
static FCLK_MAX: AtomicU32 = AtomicU32::new(0);
/// The last `smu_metrics=1` copy.
static SMU_METRICS: spinning_top::Spinlock<Option<akuma_amdgpu::metrics::Metrics>> = spinning_top::Spinlock::new(None);
/// The last `smu=`: display flag in bit 63, message in 32..48, argument in 0..32; 0 none yet.
static SMU_LAST: AtomicU64 = AtomicU64::new(0);
/// Its answer: response code in 32..64 (1 OK, 0 no answer), argument register in 0..32.
static SMU_LAST_ANSWER: AtomicU64 = AtomicU64::new(0);
/// The last `gfxoff=` that the firmware accepted: 0 never set, 1 forbidden, 2 allowed.
static GFXOFF: AtomicU8 = AtomicU8::new(0);

/// Probe the GPU's power firmware (after the PCI scan). Sends only the version query.
pub fn init_gpu_power(cmdline: &str) {
    if let Some(v) = crate::drivers::gpu_power_init(cmdline) {
        SMU_FW.store(v.max(1), Ordering::Release);
    }
}

/// A backlight driver came up.
static BACKLIGHT_UP: AtomicBool = AtomicBool::new(false);
/// The user's brightness level, percent `1..=100`: what the panel showed at boot, then
/// whatever the keys and `backlight=` made it.
static USER_BACKLIGHT: AtomicU8 = AtomicU8::new(100);

/// Probe the backlight (after the PCI scan). Adopts what the panel shows as the user
/// level and writes nothing.
pub fn init_backlight(cmdline: &str) {
    init_gpu_power(cmdline);
    if let Some(pct) = crate::drivers::backlight_init(cmdline) {
        USER_BACKLIGHT.store(pct.clamp(1, 100), Ordering::Release);
        BACKLIGHT_UP.store(true, Ordering::Release);
    }
}

/// The user's level, when a backlight is up.
#[must_use]
pub fn user_backlight() -> Option<u8> {
    BACKLIGHT_UP.load(Ordering::Acquire).then(|| USER_BACKLIGHT.load(Ordering::Acquire))
}

fn set_user_backlight(pct: u8) {
    USER_BACKLIGHT.store(pct.clamp(1, 100), Ordering::Release);
    apply_backlight();
}

fn apply_backlight() {
    let pct = akuma_power::backlight::effective(USER_BACKLIGHT.load(Ordering::Acquire), dim_pct());
    let _ = crate::drivers::backlight_set(pct);
}

/// An embedded-controller event (`drivers::PlatformEvents`).
///
/// The brightness keys move the user level one rung of `akuma_power::backlight::LADDER`. Every event counts as user
/// activity, so `powersaved` lifts an idle dim on its next lap.
pub fn platform_event(e: akuma_power::ecq::Event) {
    use akuma_power::backlight::{step_down, step_up};
    use akuma_power::ecq::Event;
    crate::input::note_input();
    let Some(cur) = user_backlight() else { return };
    match e {
        Event::BrightnessUp => set_user_backlight(step_up(cur)),
        Event::BrightnessDown => set_user_backlight(step_down(cur)),
        Event::Lid => {}
    }
}

/// Longest `/dev/power` snapshot; the facts are three short lines.
const DEV_SNAPSHOT_MAX: usize = 80;

/// `read(fd)` on a `/dev/power` descriptor: the same facts `/proc/power`
/// appends — `idle_ms=` and `dim=` — regenerated fresh per read. There is no
/// cursor state: the snapshot is two lines, a reader wanting all of it passes
/// a buffer of [`DEV_SNAPSHOT_MAX`], and a short read truncates rather than
/// paging the rest out on the next call. A control device a daemon polls once
/// a second does not want the per-descriptor cursor machinery `wifi`'s
/// multi-line status needs.
pub fn dev_read(buf: u64, len: usize) -> u64 {
    if len == 0 {
        return 0;
    }
    let mut snap = [0u8; DEV_SNAPSHOT_MAX];
    let n = render::render_kernel_facts(&mut snap, crate::input::idle_ms(), dim_pct());
    let n = n + render::render_backlight(&mut snap[n..], user_backlight());
    let n = n.min(len);
    if !crate::uaccess::write_bytes(buf, &snap[..n]) {
        return crate::fd::errno::EFAULT;
    }
    n as u64
}

/// `write(fd)` on a `/dev/power` descriptor: `dim=<percent>`,
/// `backlight=<percent>` and the idle/polling knobs (`akuma_power::ctl`). All lines are parsed before any is applied
/// (`wifi`'s rule), so a batch with one bad line changes nothing; `backlight=`
/// without a backlight driver is such a bad line.
pub fn dev_write(buf: u64, len: usize) -> u64 {
    if len == 0 {
        return 0;
    }
    // The daemon writes one short line per decision; 256 bytes is slack for a
    // batched write and bounds what a hostile writer can make us stage.
    if len > 256 {
        return crate::fd::errno::EINVAL;
    }
    let mut text = [0u8; 256];
    if !crate::uaccess::read_bytes(buf, &mut text[..len]) {
        return crate::fd::errno::EFAULT;
    }
    let text = &text[..len];
    let lines = || text.split(|&c| c == b'\n').filter(|l| !l.iter().all(u8::is_ascii_whitespace));
    for line in lines() {
        match parse(line) {
            Parsed::Ok(Ctl::AnonFault(_) | Ctl::FutexBklFree(_) | Ctl::FileFault(_) | Ctl::FileBatch(_) | Ctl::Dim(_) | Ctl::IdleSleep(_) | Ctl::Placement(_) | Ctl::NetParkMs(_) | Ctl::PumpParkMs(_) | Ctl::Ext2FlushMs(_)
                | Ctl::DeadlineBsp(_) | Ctl::IdleMwait(false) | Ctl::IdleIo(0) | Ctl::Aspm(_)) => {}
            Parsed::Ok(Ctl::Epp(_) | Ctl::CppcMax(_)) if CPPC_OK.load(Ordering::Acquire) => {}
            Parsed::Ok(Ctl::Fans | Ctl::FanRpm(_)) if MODE.load(Ordering::Acquire) == MODE_ECMM => {}
            Parsed::Ok(Ctl::Gfxoff(_) | Ctl::Stutter(_) | Ctl::DcnWm(_) | Ctl::DcnPipes(_) | Ctl::Smu { .. } | Ctl::SmuMetrics | Ctl::DcfclkMin(_) | Ctl::DcnWmRanges | Ctl::FclkMax(_) | Ctl::DcnPeek { .. } | Ctl::DcnPoke { .. }) if SMU_FW.load(Ordering::Acquire) != 0 => {}
            Parsed::Ok(Ctl::IdleIo(_)) if cstate_io().is_some() => {}
            Parsed::Ok(Ctl::NvmeApstMs(0)) => {}
            Parsed::Ok(Ctl::NvmeApstMs(_)) if crate::diskstat::apst_possible() => {}
            Parsed::Ok(Ctl::IdleMwait(true)) if core::arch::x86_64::__cpuid(1).ecx & (1 << 3) != 0 => {}
            Parsed::Ok(Ctl::Backlight(_)) if user_backlight().is_some() => {}
            Parsed::Ok(Ctl::Backlight(_) | Ctl::IdleMwait(true) | Ctl::IdleIo(_) | Ctl::NvmeApstMs(_) | Ctl::Epp(_) | Ctl::CppcMax(_) | Ctl::Fans | Ctl::FanRpm(_)
                | Ctl::Gfxoff(_) | Ctl::Stutter(_) | Ctl::DcnWm(_) | Ctl::DcnPipes(_) | Ctl::Smu { .. } | Ctl::SmuMetrics | Ctl::DcfclkMin(_) | Ctl::DcnWmRanges | Ctl::FclkMax(_) | Ctl::DcnPeek { .. } | Ctl::DcnPoke { .. })
            | Parsed::Invalid => {
                return crate::fd::errno::EINVAL;
            }
        }
    }
    for line in lines() {
        match parse(line) {
            Parsed::Ok(Ctl::Dim(pct)) => set_dim_pct(pct),
            Parsed::Ok(Ctl::Backlight(pct)) => set_user_backlight(pct),
            Parsed::Ok(Ctl::AnonFault(on)) => akuma_bkl::policy::set_anon_fault_bkl_drop_enabled(on),
            Parsed::Ok(Ctl::FutexBklFree(on)) => {
                let _ = akuma_bkl::policy::set_syscall_bkl_optout(akuma_syscalls_linux::nr::FUTEX, on);
            }
            Parsed::Ok(Ctl::FileFault(on)) => akuma_bkl::policy::set_file_fault_bkl_drop_enabled(on),
            Parsed::Ok(Ctl::FileBatch(on)) => crate::mm::set_file_batch(on),
            Parsed::Ok(Ctl::IdleSleep(ticks)) => crate::sched::set_idle_sleep_ticks(ticks),
            Parsed::Ok(Ctl::Placement(on)) => crate::smp::set_placement(on),
            Parsed::Ok(Ctl::IdleMwait(on)) => {
                // Checked above; a `false` here only means the CPU lost MWAIT.
                let _ = crate::sched::set_idle_mwait(on);
            }
            Parsed::Ok(Ctl::NetParkMs(ms)) => crate::net::set_park_max_ms(ms),
            Parsed::Ok(Ctl::PumpParkMs(ms)) => crate::console::set_pump_park_max_ms(ms),
            Parsed::Ok(Ctl::Ext2FlushMs(ms)) => crate::fsflush::set_period_ms(ms),
            Parsed::Ok(Ctl::DeadlineBsp(on)) => crate::lapic::set_deadline_bsp_only(on),
            Parsed::Ok(Ctl::IdleIo(n)) => crate::sched::set_idle_io(n),
            Parsed::Ok(Ctl::Gfxoff(allow)) => {
                if !crate::drivers::gpu_power_set_gfxoff(allow) {
                    return crate::fd::errno::EIO;
                }
                GFXOFF.store(if allow { 2 } else { 1 }, Ordering::Release);
            }
            Parsed::Ok(Ctl::Stutter(allow)) => {
                if !crate::drivers::gpu_power_set_stutter(allow) {
                    return crate::fd::errno::EIO;
                }
            }
            Parsed::Ok(Ctl::DcnWm(linux)) => {
                if !crate::drivers::gpu_power_set_watermarks(linux) {
                    return crate::fd::errno::EIO;
                }
            }
            Parsed::Ok(Ctl::Smu { display, msg, arg }) => {
                let (code, ret) = match crate::drivers::gpu_power_smu_raw(display, msg, arg) {
                    Ok(v) => (1, v),
                    Err(c) => (c, 0),
                };
                SMU_LAST.store(u64::from(display) << 63 | u64::from(msg) << 32 | u64::from(arg), Ordering::Release);
                SMU_LAST_ANSWER.store(u64::from(code) << 32 | u64::from(ret), Ordering::Release);
                // Not a documented message: nothing reached the SMU (logged by the driver).
                if code == akuma_amdgpu::smu14::REFUSED {
                    return crate::fd::errno::EPERM;
                }
            }
            Parsed::Ok(Ctl::DcfclkMin(mhz)) => {
                let msg = akuma_amdgpu::smu14::DISPLAY_MSG_SET_HARD_MIN_DCFCLK;
                match crate::drivers::gpu_power_smu_raw(true, msg, u32::from(mhz)) {
                    Ok(set) => DCFCLK_MIN.store(set.max(1), Ordering::Release),
                    Err(_) => return crate::fd::errno::EIO,
                }
            }
            Parsed::Ok(Ctl::DcnPeek { off, n }) => {
                if !akuma_amdgpu::dcn36::peekable(off, n) {
                    return crate::fd::errno::EINVAL;
                }
                for base in (off..off + n).step_by(4) {
                    serial::puts("  [dcn] 0x");
                    serial::put_hex(u64::from(base));
                    serial::puts(":");
                    for r in base..(base + 4).min(off + n) {
                        serial::puts(" ");
                        match crate::drivers::gpu_power_dcn_read(r) {
                            Some(v) => serial::put_hex(u64::from(v)),
                            None => serial::puts("-"),
                        }
                    }
                    serial::puts("\n");
                }
            }
            Parsed::Ok(Ctl::DcnPoke { off, val }) => {
                if !akuma_amdgpu::dcn36::peekable(off, 1) {
                    return crate::fd::errno::EINVAL;
                }
                let before = crate::drivers::gpu_power_dcn_read(off);
                if !crate::drivers::gpu_power_dcn_write(off, val) {
                    return crate::fd::errno::EIO;
                }
                serial::puts("  [dcn] poke 0x");
                serial::put_hex(u64::from(off));
                serial::puts(" was 0x");
                serial::put_hex(u64::from(before.unwrap_or(0)));
                serial::puts(" now 0x");
                serial::put_hex(u64::from(crate::drivers::gpu_power_dcn_read(off).unwrap_or(0)));
                serial::puts("\n");
            }
            Parsed::Ok(Ctl::FclkMax(mhz)) => {
                match crate::drivers::gpu_power_smu_raw(false, akuma_amdgpu::smu14::MSG_SET_SOFT_MAX_FCLK, u32::from(mhz)) {
                    Ok(set) => FCLK_MAX.store(set.max(1), Ordering::Release),
                    Err(_) => return crate::fd::errno::EIO,
                }
            }
            Parsed::Ok(Ctl::DcnWmRanges) => {
                if !crate::drivers::gpu_power_upload_wm_ranges() {
                    return crate::fd::errno::EIO;
                }
            }
            Parsed::Ok(Ctl::SmuMetrics) => {
                let Some(m) = crate::drivers::gpu_power_smu_metrics() else {
                    return crate::fd::errno::EIO;
                };
                *SMU_METRICS.lock() = Some(m);
            }
            Parsed::Ok(Ctl::DcnPipes(gate)) => {
                if !crate::drivers::gpu_power_set_spare_pipes(gate) {
                    return crate::fd::errno::EIO;
                }
            }
            Parsed::Ok(Ctl::FanRpm(rpm)) => {
                if !set_fans(rpm) {
                    return crate::fd::errno::EIO;
                }
            }
            Parsed::Ok(Ctl::Fans) => {
                if !query_fans() {
                    return crate::fd::errno::EIO;
                }
            }
            Parsed::Ok(Ctl::CppcMax(cap)) => {
                if !set_cppc_max(cap) {
                    return crate::fd::errno::EIO;
                }
            }
            Parsed::Ok(Ctl::Epp(epp)) => {
                // Checked above; `false` only if the enable write was refused.
                if !set_epp(epp) {
                    return crate::fd::errno::EIO;
                }
                serial::puts("  [power] cppc on, epp=");
                serial::put_dec(u64::from(epp));
                serial::puts("\n");
            }
            Parsed::Ok(Ctl::Aspm(mode)) => {
                let n = crate::pci::set_aspm(mode);
                serial::puts("  [power] aspm=");
                serial::puts(mode.name());
                serial::puts(": ");
                serial::put_dec(u64::from(n));
                serial::puts(" link(s)\n");
            }
            Parsed::Ok(Ctl::NvmeApstMs(ms)) => {
                // Validated above; the controller can still refuse the command.
                if crate::diskstat::set_apst_ms(ms).is_err() {
                    return crate::fd::errno::EIO;
                }
            }
            Parsed::Invalid => {}
        }
    }
    // Every byte is consumed, even when the write held only whitespace: busybox
    // `printf 'a=1\nb=2\n' > /dev/power` sends a trailing newline as a write
    // of its own, and answering that with 0 made the writer retry it forever.
    len as u64
}

/// The `/proc/power` renderer: the battery render (or its `source=none`
/// placeholder), then the kernel's own facts — `idle_ms=` and `dim=` — which
/// every machine answers, EC or not. The daemon's once-a-second read is also
/// what keeps the ledger integrating; an unread file costs nothing, and the
/// daemon is the reader that wants the resolution.
pub fn render_proc(out: &mut [u8]) -> usize {
    let n = match MODE.load(Ordering::Acquire) {
        MODE_EC => {
            let raw = read_window();
            let r = Reading::decode(&raw);
            render::render_reading(out, Source::Ec, &r, &raw, Some(energy_mwh(&r)))
        }
        MODE_ECMM => {
            let raw = read_ecmm();
            let r = ecmm::decode(&raw);
            render::render_reading(out, Source::Ec, &r, &raw, Some(energy_mwh(&r)))
        }
        MODE_SIM => {
            let secs = crate::net::uptime_us() / 1_000_000;
            let raw = sim::block(secs);
            let r = Reading::decode(&raw);
            render::render_reading(out, Source::Sim, &r, &raw, Some(energy_mwh(&r)))
        }
        _ => render::render(out, Source::None, None, None),
    };
    let n = n + render::render_kernel_facts(&mut out[n..], crate::input::idle_ms(), dim_pct());
    let n = n + render::render_backlight(&mut out[n..], user_backlight());
    let n = n + render_cpu_facts(&mut out[n..]);
    let n = n + akuma_cppc_amd64::render(&mut out[n..], cppc_report());
    let fw = SMU_FW.load(Ordering::Acquire);
    let gfxoff = match GFXOFF.load(Ordering::Acquire) {
        1 => Some(false),
        2 => Some(true),
        _ => None,
    };
    let n = n + akuma_amdgpu::render(&mut out[n..], (fw != 0).then_some(fw), gfxoff);
    let n = n + render_dcfclk_min(&mut out[n..], fw != 0);
    let n = n + akuma_amdgpu::dcn36::render(&mut out[n..], crate::drivers::gpu_power_dcn());
    let m = *SMU_METRICS.lock();
    let n = n + akuma_amdgpu::metrics::render(&mut out[n..], m);
    let n = n + render_fans(&mut out[n..]);
    let n = n + render_eff(&mut out[n..]);
    let n = n + crate::smp::render_kicks(&mut out[n..]);
    n + render_smu_last(&mut out[n..])
}

/// `/proc/power`'s `smu_last=<p|d> <msg> <arg> resp=<code> ret=<arg after>`, once `smu=` ran.
fn render_smu_last(out: &mut [u8]) -> usize {
    use core::fmt::Write;
    let last = SMU_LAST.load(Ordering::Acquire);
    let ans = SMU_LAST_ANSWER.load(Ordering::Acquire);
    if last == 0 && ans == 0 {
        return 0;
    }
    let mut pos = 0;
    let mut w = akuma_primitives::console::FmtBuf { buf: out, pos: &mut pos };
    let _ = writeln!(
        w,
        "smu_last={} 0x{:x} 0x{:x} resp=0x{:x} ret=0x{:08x}",
        if last >> 63 != 0 { 'd' } else { 'p' },
        (last >> 32) & 0xffff,
        last & 0xffff_ffff,
        ans >> 32,
        ans & 0xffff_ffff,
    );
    pos
}

/// `/proc/power`'s `fclk_max=<MHz>|boot` and `dcfclk_min=<MHz>|boot`, while the GPU power
/// driver is up. Early in the file: `powersaved` reads `fclk_max=` every lap, and the render
/// buffer is 1 KiB, so the long diagnostic lines after it are what a full buffer cuts.
fn render_dcfclk_min(out: &mut [u8], up: bool) -> usize {
    use core::fmt::Write;
    if !up {
        return 0;
    }
    let mut pos = 0;
    let mut w = akuma_primitives::console::FmtBuf { buf: out, pos: &mut pos };
    let _ = match FCLK_MAX.load(Ordering::Acquire) {
        0 => writeln!(w, "fclk_max=boot"),
        v => writeln!(w, "fclk_max={v}"),
    };
    let _ = match DCFCLK_MIN.load(Ordering::Acquire) {
        0 => writeln!(w, "dcfclk_min=boot"),
        v => writeln!(w, "dcfclk_min={v}"),
    };
    pos
}
