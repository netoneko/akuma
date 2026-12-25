//! The text `/proc/power` serves: `key=value` lines, one per fact.
//!
//! Plain `key=value` rather than a table because the readers are a status bar
//! and a person with `cat`, and both want to ask for one field by name. Units
//! are in the key (`_mv`, `_ma`, `_mw`, `_mwh`) so no reader needs a manual.
//! The shape follows Linux's `power_supply` uevent on purpose.

use core::fmt::Write;

use crate::ec::{BLOCK_LEN, Reading};

/// Where the numbers came from.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Source {
    /// No window found: a desktop, or a VM. `ac` and the battery are unknown.
    None,
    /// The EC memory window.
    Ec,
    /// The built-in simulator (`powersim`).
    Sim,
}

impl Source {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::None => "none",
            Self::Ec => "ec",
            Self::Sim => "sim",
        }
    }
}

struct Buf<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl Write for Buf<'_> {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        let n = s.len().min(self.buf.len() - self.pos);
        self.buf[self.pos..self.pos + n].copy_from_slice(&s.as_bytes()[..n]);
        self.pos += n;
        Ok(())
    }
}

/// Render into `out`, returning bytes written. `raw` is the undecoded window in
/// [`crate::ec`]'s layout, printed as `ec_raw=` so a reader can check the decode
/// against another OS without a rebuild.
///
/// `energy_mwh` is the running integrated total from
/// [`crate::ledger::Ledger`] when a battery is being sampled — absent with the
/// source, so a reader can tell "no energy counted" from "no meter here".
pub fn render(
    out: &mut [u8],
    source: Source,
    raw: Option<&[u8; BLOCK_LEN]>,
    energy_mwh: Option<u64>,
) -> usize {
    if let Some(raw) = raw {
        return render_reading(out, source, &Reading::decode(raw), raw, energy_mwh);
    }
    let mut w = Buf { buf: out, pos: 0 };
    let _ = writeln!(w, "source={}\nac=unknown\nbattery=0", source.as_str());
    w.pos
}

/// [`render`] for a reading already decoded, from any layout (`ec`, `ecmm`).
/// `raw` is the sample it was decoded from, whatever its length, printed as
/// `ec_raw=`.
pub fn render_reading(
    out: &mut [u8],
    source: Source,
    r: &Reading,
    raw: &[u8],
    energy_mwh: Option<u64>,
) -> usize {
    let mut w = Buf { buf: out, pos: 0 };
    let _ = writeln!(w, "source={}", source.as_str());
    let _ = writeln!(w, "ac={}", u8::from(r.ac));
    let _ = writeln!(w, "battery={}", u8::from(r.battery_present));
    let valid = r.validate();
    let _ = writeln!(w, "valid={}", u8::from(valid));
    if valid {
        let _ = writeln!(w, "status={}", r.state.as_str());
        let _ = writeln!(w, "percent={}", r.percent());
        let _ = writeln!(w, "voltage_mv={}", r.voltage_mv);
        let _ = writeln!(w, "current_ma={}", r.current_ma);
        let _ = writeln!(w, "power_mw={}", r.power_mw());
        let _ = writeln!(w, "energy_now_mwh={}", r.remaining_mwh);
        let _ = writeln!(w, "energy_full_mwh={}", r.full_mwh);
        let _ = writeln!(w, "energy_design_mwh={}", r.design_mwh);
        if let Some(m) = r.minutes() {
            let _ = writeln!(w, "minutes={m}");
        }
    }
    // Energy from the pack, integrated between reads (`ledger`). Shown whenever
    // a meter exists — on AC at BTST 0 the pack's own power is near zero, and
    // the number honestly says so — because "how much came *out of the pack*"
    // is exactly the question a battery-life comparison asks.
    if let Some(mwh) = energy_mwh {
        let _ = writeln!(w, "energy_mwh={mwh}");
    }
    let _ = writeln!(w, "btst={}", r.btst);
    let _ = write!(w, "ec_raw=");
    for b in raw {
        let _ = write!(w, "{b:02x}");
    }
    let _ = writeln!(w);
    w.pos
}

/// Append the kernel's own power facts to a `/proc/power` buffer.
///
/// They follow [`render`]'s battery lines: `idle_ms=` (console input
/// inactivity, `crates/akuma-kernel-amd64/src/input.rs`) and `dim=` (the global console dim factor
/// the power daemon drives through `/dev/power`).
///
/// These are facts about the *machine*, not the battery, which is why they are
/// a second function the glue appends rather than parameters threading through
/// [`render`]: a source with no EC still has an idle keyboard and a dim level.
/// Always both lines, never absent — "the daemon has not dimmed" (`dim=100`)
/// must be distinguishable from "a kernel too old to say" (no line), the same
/// reading rule `source=none` established.
/// `backlight=<user percent>`, the line a machine with a backlight driver adds after
/// [`render_kernel_facts`]; nothing on one without.
pub fn render_backlight(out: &mut [u8], user_pct: Option<u8>) -> usize {
    let Some(p) = user_pct else { return 0 };
    let mut w = Buf { buf: out, pos: 0 };
    let _ = writeln!(w, "backlight={p}");
    w.pos
}

pub fn render_kernel_facts(out: &mut [u8], idle_ms: u64, dim_pct: u8) -> usize {
    let mut w = Buf { buf: out, pos: 0 };
    let _ = writeln!(w, "idle_ms={idle_ms}");
    let _ = writeln!(w, "dim={dim_pct}");
    w.pos
}

/// The idle and polling knobs `/dev/power` sets, as `/proc/power` reports them.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct Tuning {
    /// Idle wake budget ceiling in ticks; 0 = off.
    pub idlesleep: u8,
    pub idlemwait: bool,
    pub netpark_ms: u16,
    pub pumppark_ms: u16,
    /// `0` = ext2 writes flush per call; otherwise the flusher's period.
    pub ext2_flush_ms: u16,
    pub deadline_bsp: bool,
    /// `0` = `hlt`; `n` = C-state entry action `n - 1` before the `hlt`.
    pub idleio: u8,
    /// The last `aspm=` applied (`boot`, `off`, `l1`).
    pub aspm: &'static str,
}

/// AMD's C-state entry setup as the CPU reports it: `CStateBaseAddr`'s port
/// base and `CStateConfig` raw.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct CStates {
    pub io_base: u16,
    pub config: u64,
}

/// Machine-wide CPU counters for the energy experiment.
///
/// All cumulative since boot, so a reader takes differences: `pkg_energy_uj=` (the CPU package's own
/// energy counter, RAPL; absent where the CPU has none), `halted_ms=` (time
/// all cores spent halted, summed), `all_idle_ms=`/`all_idle_spells=` (time
/// every online core was halted at once, and how many such spells — where the
/// kernel measures it), `cpu_irqs=` (timer ticks + wake IPIs taken,
/// summed over cores — each one is a wake when the core was halted) and
/// `online_cpus=`, and where the CPU reports them `cstate_io_base=`/`cstate_config=`. Then the knobs, one line each, so a log of `/proc/power`
/// records which configuration each sample was taken under.
pub fn render_cpu_facts(
    out: &mut [u8],
    pkg_energy_uj: Option<u64>,
    halted_ms: u64,
    all_idle: Option<(u64, u64)>,
    cpu_irqs: u64,
    online_cpus: usize,
    cstates: Option<CStates>,
    t: Tuning,
) -> usize {
    let mut w = Buf { buf: out, pos: 0 };
    if let Some(uj) = pkg_energy_uj {
        let _ = writeln!(w, "pkg_energy_uj={uj}");
    }
    let _ = writeln!(w, "halted_ms={halted_ms}");
    if let Some((ms, spells)) = all_idle {
        let _ = writeln!(w, "all_idle_ms={ms}");
        let _ = writeln!(w, "all_idle_spells={spells}");
    }
    let _ = writeln!(w, "cpu_irqs={cpu_irqs}");
    let _ = writeln!(w, "online_cpus={online_cpus}");
    if let Some(c) = cstates {
        let _ = writeln!(w, "cstate_io_base=0x{:x}", c.io_base);
        let _ = writeln!(w, "cstate_config=0x{:x}", c.config);
    }
    let _ = writeln!(w, "idlesleep={}", t.idlesleep);
    let _ = writeln!(w, "idlemwait={}", u8::from(t.idlemwait));
    let _ = writeln!(w, "netpark_ms={}", t.netpark_ms);
    let _ = writeln!(w, "pumppark_ms={}", t.pumppark_ms);
    let _ = writeln!(w, "ext2_flush_ms={}", t.ext2_flush_ms);
    let _ = writeln!(w, "deadline_bsp={}", u8::from(t.deadline_bsp));
    let _ = writeln!(w, "idleio={}", t.idleio);
    let _ = writeln!(w, "aspm={}", t.aspm);
    w.pos
}
