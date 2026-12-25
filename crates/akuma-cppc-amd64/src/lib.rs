//! AMD CPPC (Collaborative Processor Performance Control) register layouts and
//! the request this kernel asks for.
//!
//! With CPPC enabled the core picks its own clock and voltage from a request
//! the OS writes per logical CPU: a performance window (`min..=max`), a
//! desired level (`0` = autonomous: the hardware chooses inside the window)
//! and an energy-performance preference (`EPP`, `0` = all performance, `255` =
//! all efficiency). Without it the cores sit at whatever P-state the firmware
//! left. The layouts are AMD's (`MSRC001_02B0` `CPPC_CAPABILITY_1`,
//! `MSRC001_02B3` `CPPC_REQUEST`, all fields 8 bits); FreeBSD's
//! `sys/x86/cpufreq/hwpstate_amd.c` (BSD-2-Clause) names the same fields and is
//! where the fallback for unsorted capabilities comes from.
//!
//! Pure: the MSR access is `akuma_cpu::msr`'s, the per-core application the
//! kernel's (`crates/akuma-kernel-amd64/src/power.rs`), the `epp=` key
//! `akuma_power::ctl`'s.

#![no_std]
#![forbid(unsafe_code)]

use akuma_primitives::console::FmtBuf;
use core::fmt::Write;

/// `CPPC_CAPABILITY_1`: the performance levels this core offers, in CPPC's
/// abstract units (not MHz).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct Caps {
    pub highest: u8,
    pub nominal: u8,
    /// The lowest level at which the core still saves energy per unit of work
    /// ("lowest nonlinear"); below it only power drops, not energy.
    pub efficient: u8,
    pub lowest: u8,
}

impl Caps {
    /// Decode the register's low 32 bits.
    #[must_use]
    pub const fn from_msr(v: u64) -> Self {
        Self {
            highest: (v >> 24) as u8,
            nominal: (v >> 16) as u8,
            efficient: (v >> 8) as u8,
            lowest: v as u8,
        }
    }

    /// The window a request may span. A register still at its reset value
    /// (all zero), or one whose bounds are not sorted, yields the full range
    /// `0..=255`, the ACPI defaults FreeBSD falls back to as well.
    #[must_use]
    pub const fn window(self) -> (u8, u8) {
        if self.lowest < self.highest {
            (self.lowest, self.highest)
        } else {
            (0, u8::MAX)
        }
    }
}

/// `CPPC_REQUEST`: bits 31:24 EPP, 23:16 desired, 15:8 min, 7:0 max. Bits
/// 63:32 are reserved and written as zero.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct Request {
    pub epp: u8,
    /// `0`: autonomous (the core chooses inside `min..=max`, steered by `epp`).
    pub desired: u8,
    pub min: u8,
    pub max: u8,
}

impl Request {
    #[must_use]
    pub const fn from_msr(v: u64) -> Self {
        Self { epp: (v >> 24) as u8, desired: (v >> 16) as u8, min: (v >> 8) as u8, max: v as u8 }
    }

    #[must_use]
    pub const fn to_msr(self) -> u64 {
        ((self.epp as u64) << 24) | ((self.desired as u64) << 16) | ((self.min as u64) << 8) | self.max as u64
    }

    /// What `/dev/power`'s `epp=<n>` asks for: the whole window the core
    /// offers, autonomous, with the given preference. The same shape Linux's
    /// `amd-pstate-epp` was seen writing on the yoga7 (read from the MSR under
    /// Pop: `epp=128 des=0`, window lowest..highest).
    #[must_use]
    pub const fn autonomous(caps: Caps, epp: u8) -> Self {
        let (min, max) = caps.window();
        Self { epp, desired: 0, min, max }
    }

    /// `/dev/power`'s `cppc_max=<n>`: lower the request's ceiling to `cap`, in the
    /// same abstract units as [`Caps`] (comparable across a part's core types), and
    /// never below the request's floor. `0` leaves the request as it is. A cap at or
    /// above a core's own highest level changes nothing on that core.
    #[must_use]
    pub const fn capped(self, cap: u8) -> Self {
        if cap == 0 || cap >= self.max {
            return self;
        }
        let max = if cap < self.min { self.min } else { cap };
        Self { max, ..self }
    }
}

/// AMD CPPC as `/proc/power` reports it: the capability register, whether
/// CPPC is on, the reading core's live request, how many cores have applied
/// the last `epp=`, and that `epp=` (`None` before the first one).
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct Report {
    pub caps: Caps,
    pub enabled: bool,
    pub request: Request,
    pub cores_applied: usize,
    pub epp: Option<u8>,
    /// The last `cppc_max=` (`0`: no cap).
    pub cap: u8,
}

/// The `/proc/power` CPPC lines; nothing where the CPU has no CPPC.
///
/// `cppc=0|1`, `cppc_caps=<highest>/<nominal>/<efficient>/<lowest>`,
/// `cppc_req=epp:<e> des:<d> min:<lo> max:<hi>` (the core that served the
/// read), `cppc_cores=<n>`, `epp=<n>|none` and `cppc_max=<n>` (`0`: no cap).
pub fn render(out: &mut [u8], c: Option<Report>) -> usize {
    let mut pos = 0;
    let mut w = FmtBuf { buf: out, pos: &mut pos };
    let Some(c) = c else { return 0 };
    let _ = writeln!(w, "cppc={}", u8::from(c.enabled));
    let _ = writeln!(w, "cppc_caps={}/{}/{}/{}", c.caps.highest, c.caps.nominal, c.caps.efficient, c.caps.lowest);
    let r = c.request;
    let _ = writeln!(w, "cppc_req=epp:{} des:{} min:{} max:{}", r.epp, r.desired, r.min, r.max);
    let _ = writeln!(w, "cppc_cores={}", c.cores_applied);
    match c.epp {
        Some(e) => {
            let _ = writeln!(w, "epp={e}");
        }
        None => {
            let _ = writeln!(w, "epp=none");
        }
    }
    let _ = writeln!(w, "cppc_max={}", c.cap);
    pos
}

#[cfg(test)]
mod tests {
    #[test]
    fn cppc_layouts() {
        use super::{Caps, Request};
        // The yoga7's own CPPC_CAPABILITY_1 (Ryzen AI 7 445, read under Pop).
        let caps = Caps::from_msr(0xc454_1a1a_c454_1a1a);
        assert_eq!(caps, Caps { highest: 196, nominal: 84, efficient: 26, lowest: 26 });
        assert_eq!(caps.window(), (26, 196));
        // And the request Linux's amd-pstate-epp left there: epp 128, autonomous.
        let linux = Request::from_msr(0x8000_1bc4);
        assert_eq!(linux, Request { epp: 128, desired: 0, min: 27, max: 196 });
        assert_eq!(linux.to_msr(), 0x8000_1bc4);
        let r = Request::autonomous(caps, 200);
        assert_eq!(r, Request { epp: 200, desired: 0, min: 26, max: 196 });
        assert_eq!(r.to_msr(), 0xc800_1ac4);
        assert_eq!(r.to_msr() >> 32, 0, "reserved bits stay clear");
        // cppc_max=: 0 and a cap above the core's highest change nothing; a cap inside the
        // window lowers max only; a cap below the floor stops at the floor.
        assert_eq!(r.capped(0), r);
        assert_eq!(r.capped(255), r);
        assert_eq!(r.capped(120), Request { max: 120, ..r });
        assert_eq!(r.capped(10), Request { max: 26, ..r });
        // A compact core (highest 144) under a cap meant for the full cores.
        let compact = Request::autonomous(Caps { highest: 144, nominal: 84, efficient: 26, lowest: 26 }, 128);
        assert_eq!(compact.capped(160), compact);
        assert_eq!(compact.capped(120).max, 120);
        // Reset value and unsorted bounds fall back to the full range.
        assert_eq!(Caps::from_msr(0).window(), (0, 255));
        assert_eq!(Caps::from_msr(0x1000_0020).window(), (0, 255));
        assert_eq!(Caps::from_msr(0x2020_2020).window(), (0, 255));
    }

    #[test]
    fn cppc_lines() {
        use super::{render, Caps, Report, Request};
        let mut out = [0u8; 160];
        assert_eq!(render(&mut out, None), 0);
        let c = Report {
            caps: Caps { highest: 196, nominal: 84, efficient: 26, lowest: 26 },
            enabled: true,
            request: Request { epp: 128, desired: 0, min: 26, max: 196 },
            cores_applied: 8,
            epp: Some(128),
            cap: 160,
        };
        let n = render(&mut out, Some(c));
        assert_eq!(
            core::str::from_utf8(&out[..n]).unwrap(),
            "cppc=1\ncppc_caps=196/84/26/26\ncppc_req=epp:128 des:0 min:26 max:196\ncppc_cores=8\nepp=128\ncppc_max=160\n"
        );
        let n = render(&mut out, Some(Report { enabled: false, epp: None, cores_applied: 0, cap: 0, ..c }));
        assert!(core::str::from_utf8(&out[..n]).unwrap().ends_with("cppc_cores=0\nepp=none\ncppc_max=0\n"));
    }
}
