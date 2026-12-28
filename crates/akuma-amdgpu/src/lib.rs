//! AMD integrated GPU power control, with no graphics driver.
//!
//! Akuma drives the panel through the boot firmware's framebuffer and never
//! initialises the GPU, so nothing asks the GPU's power-management firmware
//! (PMFW, running on the SMU, "MP1") to power the graphics engine down
//! (GFXOFF). This crate is the part of that conversation that is pure: the
//! driver mailbox protocol over a register bus the caller supplies, and the
//! messages Akuma sends. Mapping the register BAR and finding the device is the
//! kernel's (`crates/akuma-drivers-amd64/src/amdgpu.rs`).
//!
//! The compute driver's pure half lives here too (`proposals/AMDGPU_COMPUTE.md`): [`discovery`]
//! (where each IP block's registers are), [`ucode`] (firmware files cut into PSP pieces), [`psp`]
//! (the PSP 14 ring and its commands, over [`Regs`] and [`psp::Vram`]) and [`gc11`] (GC 11.5
//! status registers). `userspace/gpu` drives them through `/dev/gpu0`; their sources are listed
//! in each module and in `THIRD_PARTY_NOTICES.md`.
//!
//! # Sources
//!
//! The SMU 14.0.0 message numbers, the mailbox register offsets and the
//! protocol are AMD's, as carried in OpenBSD's import of the amdgpu driver
//! (`sys/dev/pci/drm/amd/pm/swsmu/inc/pmfw_if/smu_v14_0_0_ppsmc.h`,
//! `pm/swsmu/smu14/smu_v14_0_0_ppt.c`, `pm/swsmu/smu_cmn.c`), each file
//! AMD-copyright under the MIT licence (`THIRD_PARTY_NOTICES.md`). FreeBSD's
//! `sys/dev/amdsmu/amdsmu_reg.h` (BSD-2-Clause) names the yoga7's host bridge
//! `1022:1122` Krackan Point.
//!
//! The display side (`dcn36`, `metrics`, the display mailbox) takes register names, offsets
//! and field layouts from AMD's MIT-licensed headers and sources in the same OpenBSD import:
//! `dcn_3_6_0_offset.h`, `dcn_3_6_0_sh_mask.h`, `smu14_driver_if_v14_0_0.h`
//! (`SmuMetrics_t`, `Watermarks_t`), `dcn35_smu.c`, `dcn35_clk_mgr.c`, `dcn35_pg_cntl.c`,
//! `dcn35_hubbub.c` and `dcn20_hubp.c`.
//!
//! **No Linux code was used.** The register *values* Akuma writes to mimic Linux's display
//! state (watermarks, saturation level, the outstanding-request limit, pipe 0's urgency) were
//! not taken from any source. They were read off the hardware while Pop!_OS's amdgpu was
//! driving the same panel, through its `amdgpu_regs` debugfs file
//! (`overlays/yoga7/dcn-survey.py`), and diffed against Akuma's own dump
//! (`overlays/yoga7/dcn-peek.py`): observing a running program, the method the project's
//! licence rule allows.

#![no_std]
#![forbid(unsafe_code)]

/// The GPU's register BAR as dword-indexed 32-bit registers (index × 4 = byte
/// offset), plus a delay. The same shape as `akuma_dcn_aux::Bus`.
pub trait Regs {
    fn read(&mut self, index: u32) -> u32;
    fn write(&mut self, index: u32, value: u32);
    fn delay_us(&mut self, us: u32);
}

/// SMU 14.0.0 (`smu_v14_0_0_ppsmc.h`): the messages Akuma sends.
pub mod smu14 {
    /// `PPSMC_Message_Count`: the graphics mailbox's messages are `1..MSG_COUNT`
    /// (`smu_v14_0_0_ppsmc.h`; none of them touches flash).
    pub const MSG_COUNT: u16 = 0x3A;
    /// `VBIOSSMC_Message_Count`: the display mailbox's are `1..DISPLAY_MSG_COUNT` (`dcn35_smu.c`).
    pub const DISPLAY_MSG_COUNT: u16 = 0x1E;

    /// The code a refused message reports in place of a firmware response: no SMU answer is
    /// this large (theirs are a byte), so a refusal is never mistaken for `0xfe`, the
    /// firmware's own "unknown command".
    pub const REFUSED: u32 = 0x8000_0000;

    /// Is `msg` one the firmware's interface defines?
    ///
    /// Anything else (an id past the documented set, or 0) is never sent: an undocumented message is a firmware path nobody has
    /// described, so the raw `smu=` knob refuses it and logs the attempt.
    #[must_use]
    pub const fn message_defined(display: bool, msg: u16) -> bool {
        msg != 0 && msg < if display { DISPLAY_MSG_COUNT } else { MSG_COUNT }
    }

    /// Answers 1 if the firmware is alive.
    pub const MSG_TEST: u16 = 0x01;
    /// The PMFW version in the argument register.
    pub const MSG_GET_PMFW_VERSION: u16 = 0x02;
    /// `PPSMC_MSG_EnableGfxImu`: power GFX up through its IMU.
    ///
    /// With PSP firmware loading the argument is [`ENABLE_IMU_ARG_GFXOFF_ENABLE`]; it is sent
    /// after `AUTOLOAD_RLC`, before waiting for the RLC (`smu_v14_0_set_gfx_power_up_by_imu`,
    /// `smu_hw_init`). Until it is sent GFX stays unpowered and every GC register reads 0.
    pub const MSG_ENABLE_GFX_IMU: u16 = 0x16;
    pub const ENABLE_IMU_ARG_GFXOFF_ENABLE: u32 = 1;
    /// Allow the firmware to power the graphics engine off when it is idle.
    pub const MSG_ALLOW_GFXOFF: u16 = 0x19;
    /// Keep the graphics engine powered.
    pub const MSG_DISALLOW_GFXOFF: u16 = 0x1A;
    /// `SetSoftMaxFclkByFreq`: the fabric clock's soft ceiling in MHz.
    ///
    /// With no graphics driver
    /// the firmware runs FCLK at its top level (2000 MHz on the yoga7) even at idle; a 400 MHz
    /// ceiling, with display stutter on, lets FCLK and MEMCLK idle at 400 (socket 5.7 -> 2.7 W).
    pub const MSG_SET_SOFT_MAX_FCLK: u16 = 0x1E;

    /// Mailbox registers, dword offsets inside MP1's first register segment
    /// (`smu_v14_0_0_ppt.c`): message, argument, response.
    pub const C2PMSG_66_MSG: u32 = 0x282;
    pub const C2PMSG_82_ARG: u32 = 0x292;
    pub const C2PMSG_90_RESP: u32 = 0x29a;

    /// One mailbox: message, argument and response registers, dword offsets in MP1's
    /// first segment.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub struct Port {
        pub msg: u32,
        pub arg: u32,
        pub resp: u32,
    }
    /// The graphics driver's mailbox (`PPSMC_MSG_*`, C2PMSG 66/82/90).
    pub const PPSMC: Port = Port { msg: C2PMSG_66_MSG, arg: C2PMSG_82_ARG, resp: C2PMSG_90_RESP };
    /// The display driver's mailbox (C2PMSG 67/83/91, `dcn35_smu.c`: `VBIOSSMC_MSG_*`, a
    /// different message namespace; 0x19 here is `DispIPS2Exit`, not `AllowGfxOff`).
    pub const DISPLAY: Port = Port { msg: 0x283, arg: 0x293, resp: 0x29b };

    /// Display mailbox `SetHardMinDcfclkByFreq` (`dcn35_smu.c`): the display's clock floor.
    ///
    /// In MHz; the firmware answers with the floor it set. The boot firmware leaves a floor that
    /// holds the fabric and memory clocks at their top levels on the yoga7 (FCLK 2000 /
    /// MEMCLK 1000 MHz, socket 5.7 W); 200 MHz lets them fall to 400/400 (2.7 W), Linux's idle.
    pub const DISPLAY_MSG_SET_HARD_MIN_DCFCLK: u16 = 0x07;
    /// Display mailbox: the table buffer's GPU address, and the upload (`dcn35_smu.c`).
    pub const DISPLAY_MSG_SET_DRAM_ADDR_HIGH: u16 = 0x0e;
    pub const DISPLAY_MSG_SET_DRAM_ADDR_LOW: u16 = 0x0f;
    pub const DISPLAY_MSG_TRANSFER_TABLE_DRAM2SMU: u16 = 0x11;
    /// `TABLE_WATERMARKS` (`smu14_driver_if_v14_0_0.h`).
    pub const TABLE_WATERMARKS: u32 = 1;

    /// `Watermarks_t`: `WatermarkRowGeneric_t WatermarkRow[WM_COUNT = 2][NUM_WM_RANGES = 4]`
    /// (12 bytes each) and `uint32_t MmHubPadding[7]`.
    pub const WM_TABLE_SIZE: usize = 2 * 4 * 12 + 7 * 4;

    /// The watermark-ranges table: which display watermark set is safe at which clocks.
    ///
    /// One row, set A (`WmSetting` 0) for a P-state change (`WmType` 0) over every
    /// DCFCLK and memory clock, and the SOCCLK row likewise, which is what amdgpu's
    /// `dcn35_build_watermark_ranges` reduces to with one valid set. Fits Akuma's use, where
    /// `dcn_wm=linux` put the same values in all four sets.
    #[must_use]
    pub fn wm_ranges_one_set() -> [u8; WM_TABLE_SIZE] {
        let mut t = [0u8; WM_TABLE_SIZE];
        // Row [WM_SOCCLK = 0][0] at 0, row [WM_DCFCLK = 1][0] at 4 * 12.
        for row in [0, 4 * 12] {
            // MinClock 0, MaxClock 0xffff, MinMclk 0, MaxMclk 0xffff, WmSetting 0, WmType 0.
            t[row + 2..row + 4].copy_from_slice(&0xffffu16.to_le_bytes());
            t[row + 6..row + 8].copy_from_slice(&0xffffu16.to_le_bytes());
        }
        t
    }
}

/// The power firmware's metrics table (`SmuMetrics_t` of `smu14_driver_if_v14_0_0.h`, OpenBSD's
/// MIT import): live clocks, power and per-core residency, filtered by the firmware.
///
/// The driver hands the firmware a buffer's GPU address (`PPSMC` `SetDriverDramAddrHigh`/`Low`)
/// once, then asks for a copy (`TransferTableSmu2Dram` with [`TABLE_SMU_METRICS`]).
pub mod metrics {
    pub const MSG_SET_DRIVER_DRAM_ADDR_HIGH: u16 = 0x0d;
    pub const MSG_SET_DRIVER_DRAM_ADDR_LOW: u16 = 0x0e;
    pub const MSG_TRANSFER_TABLE_SMU2DRAM: u16 = 0x0f;
    pub const TABLE_SMU_METRICS: u32 = 7;
    /// `sizeof(SmuMetrics_t)`.
    pub const SIZE: usize = 272;

    // Byte offsets in `SmuMetrics_t` (16 cores of u16 first; the u32 block is 4-aligned at 180).
    pub const CORE_FREQUENCY: usize = 0;
    pub const CORE_POWER: usize = 32;
    /// `CoreTemperature[16]`, then `GfxTemperature`, `SocTemperature`: centi-degrees C.
    pub const CORE_TEMPERATURE: usize = 64;
    pub const GFX_TEMPERATURE: usize = 96;
    pub const SOC_TEMPERATURE: usize = 98;
    /// `StapmCurrentLimit`: the time-filtered STAPM power limit. The header says mW; the yoga7's
    /// firmware reports 51 at boot, which can only be watts, so it is rendered without a unit.
    pub const STAPM_CURRENT_LIMIT: usize = 102;
    /// `SkinTemp`: the hottest of the APU's and the chassis' skin sensors, centi-degrees C.
    pub const SKIN_TEMP: usize = 108;
    pub const GFXCLK: usize = 110;
    pub const FCLK: usize = 112;
    pub const SOCCLK: usize = 116;
    pub const DRAM_READS: usize = 142;
    pub const DRAM_WRITES: usize = 144;
    pub const CORE_C0: usize = 146;
    pub const APU_POWER: usize = 180;
    pub const GFX_POWER: usize = 184;
    pub const SOCKET_POWER: usize = 192;
    pub const ALL_CORE_POWER: usize = 196;
    pub const METRICS_COUNTER: usize = 204;
    pub const MEMCLK: usize = 208;
    /// `ThrottleResidency_PROCHOT`, `_SPL`, `_FPPT`, `_SPPT`, `_THM_CORE`, `_THM_GFX`, `_THM_SOC`:
    /// seven u32 counters, each bumped on every table update while that limit was engaged.
    pub const THROTTLE_RESIDENCY: usize = 216;
    /// The names `/proc/power` gives the seven counters, in the struct's order.
    pub const THROTTLE_NAMES: [&str; 7] = ["prochot", "spl", "fppt", "sppt", "thm_core", "thm_gfx", "thm_soc"];
    pub const PSYS: usize = 244;

    /// The fields `/proc/power` reports.
    #[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
    pub struct Metrics {
        pub fclk: u16,
        pub socclk: u16,
        pub memclk: u16,
        pub gfxclk: u16,
        pub socket_mw: u32,
        pub apu_mw: u32,
        pub gfx_mw: u32,
        pub all_core_mw: u32,
        pub psys_mw: u16,
        pub dram_read_mbs: u16,
        pub dram_write_mbs: u16,
        pub counter: u32,
        pub core_mhz: [u16; 8],
        pub core_mw: [u16; 8],
        pub core_c0: [u16; 8],
        /// Centi-degrees C, as the firmware reports them.
        pub core_temp_cc: [u16; 8],
        pub gfx_temp_cc: u16,
        pub soc_temp_cc: u16,
        pub skin_temp_cc: u16,
        pub stapm_limit: u16,
        /// Cumulative throttle residencies, [`THROTTLE_NAMES`] order.
        pub throttle: [u32; 7],
    }

    fn u16_at(b: &[u8; SIZE], o: usize) -> u16 {
        u16::from_le_bytes([b[o], b[o + 1]])
    }

    fn u32_at(b: &[u8; SIZE], o: usize) -> u32 {
        u32::from_le_bytes([b[o], b[o + 1], b[o + 2], b[o + 3]])
    }

    impl Metrics {
        /// Decode the first eight cores' worth (the yoga7 has eight).
        #[must_use]
        pub fn from_bytes(b: &[u8; SIZE]) -> Self {
            let per_core = |base: usize| core::array::from_fn(|i| u16_at(b, base + 2 * i));
            Self {
                fclk: u16_at(b, FCLK),
                socclk: u16_at(b, SOCCLK),
                memclk: u16_at(b, MEMCLK),
                gfxclk: u16_at(b, GFXCLK),
                socket_mw: u32_at(b, SOCKET_POWER),
                apu_mw: u32_at(b, APU_POWER),
                gfx_mw: u32_at(b, GFX_POWER),
                all_core_mw: u32_at(b, ALL_CORE_POWER),
                psys_mw: u16_at(b, PSYS),
                dram_read_mbs: u16_at(b, DRAM_READS),
                dram_write_mbs: u16_at(b, DRAM_WRITES),
                counter: u32_at(b, METRICS_COUNTER),
                core_mhz: per_core(CORE_FREQUENCY),
                core_mw: per_core(CORE_POWER),
                core_c0: per_core(CORE_C0),
                core_temp_cc: per_core(CORE_TEMPERATURE),
                gfx_temp_cc: u16_at(b, GFX_TEMPERATURE),
                soc_temp_cc: u16_at(b, SOC_TEMPERATURE),
                skin_temp_cc: u16_at(b, SKIN_TEMP),
                stapm_limit: u16_at(b, STAPM_CURRENT_LIMIT),
                throttle: core::array::from_fn(|i| u32_at(b, THROTTLE_RESIDENCY + 4 * i)),
            }
        }
    }

    /// A centi-degree reading as `47.12`.
    struct Centi(u16);

    impl core::fmt::Display for Centi {
        fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
            write!(f, "{}.{:02}", self.0 / 100, self.0 % 100)
        }
    }

    /// `/proc/power`'s `smu_metrics=`, `smu_core_c0=` and `smu_thermal=` lines, from the last
    /// `smu_metrics=1`.
    ///
    /// `smu_thermal=` gives degrees C (`core_max_c` is the hottest of the eight
    /// cores), the STAPM limit in force and the throttle counters, which only grow: a sample's
    /// throttling is its difference from the previous one.
    pub fn render(out: &mut [u8], m: Option<Metrics>) -> usize {
        use akuma_primitives::console::FmtBuf;
        use core::fmt::Write;
        let Some(m) = m else { return 0 };
        let mut pos = 0;
        let mut w = FmtBuf { buf: out, pos: &mut pos };
        // Compact lines: /proc/power renders into a 2 KiB buffer (akuma-vfs-glue POWER_BUF).
        let _ = writeln!(
            w,
            "smu_metrics=fclk:{} socclk:{} memclk:{} gfxclk:{} socket_mw:{} gfx_mw:{} cores_mw:{} dram_mbs:{}/{}",
            m.fclk, m.socclk, m.memclk, m.gfxclk, m.socket_mw, m.gfx_mw, m.all_core_mw, m.dram_read_mbs,
            m.dram_write_mbs
        );
        let _ = write!(w, "smu_core_c0=");
        for (i, x) in m.core_c0.iter().enumerate() {
            let _ = write!(w, "{}{x}", if i == 0 { "" } else { "," });
        }
        let _ = writeln!(w);
        let core_max = m.core_temp_cc.iter().copied().max().unwrap_or(0);
        let _ = write!(
            w,
            "smu_thermal=soc_c:{} gfx_c:{} skin_c:{} core_max_c:{} stapm:{} throttle:",
            Centi(m.soc_temp_cc), Centi(m.gfx_temp_cc), Centi(m.skin_temp_cc), Centi(core_max), m.stapm_limit
        );
        for (i, (name, n)) in THROTTLE_NAMES.iter().zip(m.throttle).enumerate() {
            let _ = write!(w, "{}{name}:{n}", if i == 0 { "" } else { "," });
        }
        let _ = writeln!(w);
        pos
    }
}

/// DCN 3.6 (the yoga7's display engine): the read-only power survey.
///
/// The display engine's power features that need no display firmware (memory
/// stutter: self-refresh watermarks and the allow bit; hub clock gating; pipe power
/// gating) are set up by a graphics driver, and the boot firmware's framebuffer may
/// leave them off. This list is read once at boot under Akuma and, by
/// `overlays/yoga7/dcn-survey.py` (which parses this table), under Pop with amdgpu
/// loaded, so the two states can be diffed. Offsets from OpenBSD's import of AMD's
/// `dcn_3_6_0_offset.h` (MIT), all in DCN register segment 2; reads only, of control
/// and status registers (no FIFO ports).
pub mod dcn36 {
    /// Segment-relative dword offsets `dcn_peek=`/`dcn_poke=` may touch: the display hub
    /// (DCHUBBUB, from 0x4e0) through pipe 0's HUBP, HUBPREQ and HUBPRET blocks (to 0x6d0).
    pub const PEEK_RANGE: core::ops::Range<u32> = 0x4e0..0x6d0;

    /// Whether `n` dwords from `off` lie inside [`PEEK_RANGE`].
    #[must_use]
    pub fn peekable(off: u32, n: u32) -> bool {
        n > 0 && off >= PEEK_RANGE.start && off.checked_add(n).is_some_and(|e| e <= PEEK_RANGE.end)
    }

    /// DCN segment 2 in dwords: `regDP_AUX0_AUX_CONTROL` is `0x1f50` in segment 2,
    /// and `akuma-dcn-aux` measured it at absolute `0x5410`.
    pub const SEG2: u32 = 0x34C0;
    /// `(name, offset in segment 2)`.
    pub const SURVEY: &[(&str, u32)] = &[
        ("DMCUB_CNTL", 0x01f6),
        ("DMCUB_CNTL2", 0x0200),
        ("DMCUB_SCRATCH0", 0x01e3),
        ("DMU_CLK_CNTL", 0x00cb),
        ("DOMAIN0_PG_STATUS", 0x0081),
        ("DOMAIN1_PG_STATUS", 0x0083),
        ("DOMAIN2_PG_STATUS", 0x0085),
        ("DOMAIN3_PG_STATUS", 0x0087),
        ("DOMAIN16_PG_STATUS", 0x008a),
        ("DCCG_GATE_DISABLE_CNTL3", 0x005a),
        ("DCHUBBUB_SDPIF_CFG0", 0x046f),
        ("DCHUBBUB_SDPIF_CFG1", 0x0470),
        ("DCHUBBUB_ARB_DF_REQ_OUTSTAND", 0x04f9),
        ("DCHUBBUB_ARB_SAT_LEVEL", 0x04fa),
        ("DCHUBBUB_ARB_DRAM_STATE_CNTL", 0x04fc),
        ("DCHUBBUB_ARB_DATA_URGENCY_WATERMARK_A", 0x04fe),
        ("DCHUBBUB_ARB_REFCYC_PER_TRIP_TO_MEMORY_A", 0x0500),
        ("DCHUBBUB_ARB_ALLOW_SR_ENTER_WATERMARK_A", 0x0501),
        ("DCHUBBUB_ARB_ALLOW_SR_ENTER_WATERMARK_Z8_A", 0x0502),
        ("DCHUBBUB_ARB_ALLOW_SR_EXIT_WATERMARK_A", 0x0503),
        ("DCHUBBUB_ARB_ALLOW_SR_EXIT_WATERMARK_Z8_A", 0x0504),
        ("DCHUBBUB_ARB_FCLK_PSTATE_CHANGE_WATERMARK_A", 0x0506),
        ("DCHUBBUB_ARB_HOSTVM_CNTL", 0x052a),
        ("DCHUBBUB_ARB_WATERMARK_CHANGE_CNTL", 0x052b),
        ("DCHUBBUB_CLOCK_CNTL", 0x053c),
        ("DCFCLK_CNTL", 0x053d),
        ("DCHUBBUB_CTRL_STATUS", 0x0541),
        ("HUBP0_DCHUBP_CNTL", 0x05f3),
        ("HUBP1_DCHUBP_CNTL", 0x06cf),
        ("HUBP2_DCHUBP_CNTL", 0x07ab),
        ("HUBP3_DCHUBP_CNTL", 0x0887),
        ("OTG0_OTG_H_TOTAL", 0x1b2a),
        ("OTG0_OTG_V_TOTAL", 0x1b2f),
        ("OTG0_OTG_CONTROL", 0x1b43),
        ("OTG1_OTG_CONTROL", 0x1bc3),
    ];
    /// The highest absolute dword the survey reads.
    pub const SURVEY_MAX_INDEX: u32 = SEG2 + 0x1bc3;

    /// The display hub arbiter's memory power states, in segment 2.
    pub const DRAM_STATE_CNTL: u32 = 0x04fc;
    /// Pipe 0's request unit control and status, in segment 2.
    pub const HUBP0_DCHUBP_CNTL: u32 = 0x05f3;
    /// `DCHUBBUB_ARB_DRAM_STATE_CNTL`: `ALLOW_SELF_REFRESH_FORCE_VALUE` (bit 0) and
    /// `_FORCE_ENABLE` (bit 1).
    ///
    /// Enable set with value clear forbids memory self-refresh
    /// (the display reads memory continuously, "no stutter"): what the boot firmware
    /// leaves on the yoga7 (`0x20001002`), where amdgpu leaves both clear (`0x20001000`)
    /// so the hub stutters on its watermarks. amdgpu's `hubbub1_allow_self_refresh_control`
    /// writes value 0 and enable = !allow.
    pub const SR_FORCE_VALUE: u32 = 1 << 0;
    pub const SR_FORCE_ENABLE: u32 = 1 << 1;
    /// `DCHUBP_CNTL`: `HUBP_UNDERFLOW_STATUS` (bits 28-30, `dcn_3_6_0_sh_mask.h`).
    ///
    /// Sticky until `_CLEAR` (bit 31) is written 1 **and then 0**: a clear bit left at 1 holds the
    /// status at 0, which is how `dcn_underflow=0` read while the yoga7's panel blinked
    /// (`docs/archive/YOGA7_STUTTER_DCFCLK_FLICKER.md`).
    pub const HUBP_UNDERFLOW_STATUS: u32 = 0x7 << 28;

    /// `DRAM_STATE_CNTL` with memory self-refresh allowed (`true`: the forcing off)
    /// or forbidden, every other field kept.
    #[must_use]
    pub const fn with_self_refresh(reg: u32, allow: bool) -> u32 {
        let r = reg & !(SR_FORCE_ENABLE | SR_FORCE_VALUE);
        if allow { r } else { r | SR_FORCE_ENABLE }
    }

    /// Whether this `DRAM_STATE_CNTL` lets the hub enter self-refresh: not forced, or
    /// forced to allow.
    #[must_use]
    pub const fn self_refresh_allowed(reg: u32) -> bool {
        reg & SR_FORCE_ENABLE == 0 || reg & SR_FORCE_VALUE != 0
    }

    /// `DCHUBP_CNTL`: `HUBP_UNDERFLOW_CLEAR` (bit 31), write 1 to clear the status.
    pub const HUBP_UNDERFLOW_CLEAR: u32 = 1 << 31;

    /// The arbiter's watermark set A, as `(offset in segment 2, amdgpu's value)`.
    ///
    /// Urgency, trip to memory, self-refresh enter, enter Z8, exit, exit Z8, FCLK P-state
    /// change, in reference-clock cycles. amdgpu's values were read under Pop for the yoga7's panel
    /// mode (1920x1200, the same OTG timing the boot firmware sets), 2026-12-19; the boot
    /// firmware's are tighter (enter `0x19b`, exit `0x153`) and underflow pipe 0 once
    /// self-refresh is allowed.
    ///
    /// The last four (user retraining, memory clock change, and the two fractional urgent
    /// bandwidths) are 0 under the boot firmware, read from Pop 2026-12-20.
    pub const WM_SET_A: [(u32, u32); 11] = [
        (0x04fe, 0x0157),
        (0x0500, 0x00fc),
        (0x0501, 0x0388),
        (0x0502, 0x2140),
        (0x0503, 0x0358),
        (0x0504, 0x17e0),
        (0x0506, 0x0337),
        (0x04ff, 0x01b7),
        (0x0505, 0x0487),
        (0x0507, 0x00b2),
        (0x0508, 0x0108),
    ];
    /// Sets B, C and D follow A at this stride (amdgpu's `hubbub35_init_watermarks`
    /// copies A into them).
    pub const WM_SET_STRIDE: u32 = 0xb;
    /// `DCHUBBUB_ARB_SAT_LEVEL`, and amdgpu's value (`60 * refclk_mhz`, refclk 24 MHz); the
    /// boot firmware leaves `0xffffffff`.
    pub const SAT_LEVEL: u32 = 0x04fa;
    pub const LINUX_SAT_LEVEL: u32 = 0x05a0;
    /// The rest of the scanout setup that stutter needs, as Linux leaves it.
    ///
    /// Read off the hardware under Pop (a register dump, not source; see the crate's Sources;
    /// same panel and mode, 1920x1200 at 60 Hz): `DCHUBBUB_ARB_DF_REQ_OUTSTAND`, and pipe 0's urgency
    /// (`DCN_TTU_QOS_WM`, `DCN_GLOBAL_TTU_CNTL`, `DCN_SURF0_TTU_CNTL0/1`).
    ///
    /// With the boot firmware's `TTU_DISABLE` and stutter on, the hub lets memory into
    /// self-refresh and never wakes it for scanout: pipe 0 freezes on one line and the panel
    /// goes dark within seconds (`docs/archive/YOGA7_STUTTER_BLACKOUT.md`).
    pub const SCANOUT: [(u32, u32); 5] = [
        (0x04f9, 0x0283_fd00),
        (0x0629, 0x050e_0000),
        (0x062a, 0xe000_1e03),
        (0x062b, 0x0800_04fa),
        (0x062c, 0x0000_0279),
    ];
    /// `DCHUBP_CNTL`: `HUBP_TTU_DISABLE` (bit 12).
    pub const HUBP_TTU_DISABLE: u32 = 1 << 12;

    /// `DCHUBP_CNTL` with urgency on or off, never re-pulsing the underflow clear bit.
    #[must_use]
    pub const fn with_ttu(cntl: u32, on: bool) -> u32 {
        let c = cntl & !HUBP_UNDERFLOW_CLEAR;
        if on { c & !HUBP_TTU_DISABLE } else { c | HUBP_TTU_DISABLE }
    }

    /// `HUBPRET0_HUBPRET_READ_LINE_VALUE`: the line pipe 0's return path is on. It advances
    /// every ~13 us while the pipe scans out and stands still when it has stalled.
    pub const HUBPRET0_READ_LINE: u32 = 0x0674;

    /// How many registers [`linux_watermarks`] writes.
    pub const WM_WRITES: usize = WM_SET_A.len() * 4 + 1 + SCANOUT.len();

    /// amdgpu's watermarks as `(offset in segment 2, value)`.
    ///
    /// Set A copied into all four sets, the saturation level, then [`SCANOUT`]. Writing them is half of `dcn_wm=linux`;
    /// the other half is clearing `TTU_DISABLE` ([`with_ttu`]) after them.
    #[must_use]
    pub fn linux_watermarks() -> [(u32, u32); WM_WRITES] {
        let mut out = [(SAT_LEVEL, LINUX_SAT_LEVEL); WM_WRITES];
        let mut i = 0;
        for set in 0..4 {
            for &(off, v) in &WM_SET_A {
                out[i] = (off + set * WM_SET_STRIDE, v);
                i += 1;
            }
        }
        i += 1; // the saturation level, already in place
        for &w in &SCANOUT {
            out[i] = w;
            i += 1;
        }
        out
    }

    /// One display pipe's request unit (HUBP) and pixel processor (DPP), which share a power
    /// domain, as offsets in segment 2 (`dcn_3_6_0_offset.h`).
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub struct Pipe {
        pub hubp_cntl: u32,
        pub hubp_clk_cntl: u32,
        pub dpp_control: u32,
        pub pg_config: u32,
        pub pg_status: u32,
    }

    /// Pipes 1-3, highest first.
    ///
    /// The boot firmware leaves them powered and blank while it scans out on
    /// pipe 0 (yoga7: `DOMAIN1-3_PG_STATUS` `0x10000000`; amdgpu gates them, `0x80000000`).
    /// That is the order amdgpu's sequential power-down walks them.
    pub const SPARE_PIPES: [Pipe; 3] = [
        Pipe { hubp_cntl: 0x0887, hubp_clk_cntl: 0x0888, dpp_control: 0x1106, pg_config: 0x0086, pg_status: 0x0087 },
        Pipe { hubp_cntl: 0x07ab, hubp_clk_cntl: 0x07ac, dpp_control: 0x0f9b, pg_config: 0x0084, pg_status: 0x0085 },
        Pipe { hubp_cntl: 0x06cf, hubp_clk_cntl: 0x06d0, dpp_control: 0x0e30, pg_config: 0x0082, pg_status: 0x0083 },
    ];
    /// `DC_IP_REQUEST_CNTL`: `IP_REQUEST_EN` (bit 0) must be set before a power-gate request.
    pub const DC_IP_REQUEST_CNTL: u32 = 0x00a0;
    pub const IP_REQUEST_EN: u32 = 1;
    /// `DOMAINn_PG_CONFIG`: `DOMAIN_POWER_FORCEON` (bit 0), `DOMAIN_POWER_GATE` (bit 8).
    pub const PG_FORCEON: u32 = 1 << 0;
    pub const PG_GATE: u32 = 1 << 8;
    /// `DOMAINn_PG_STATUS.DOMAIN_PGFSM_PWR_STATUS` (bits 30-31): 0 powered, 2 gated.
    pub const PGFSM_SHIFT: u32 = 30;
    pub const PGFSM_ON: u32 = 0;
    pub const PGFSM_GATED: u32 = 2;
    /// `HUBP_CLK_CNTL.HUBP_CLOCK_ENABLE` (bit 0); `DPP_CONTROL.DPP_CLOCK_ENABLE` (bit 4).
    pub const HUBP_CLOCK_ENABLE: u32 = 1 << 0;
    pub const DPP_CLOCK_ENABLE: u32 = 1 << 4;
    /// `DCHUBP_CNTL`: `HUBP_BLANK_EN` (bit 0) and `HUBP_IN_BLANK` (bit 3).
    pub const HUBP_BLANK_EN: u32 = 1 << 0;
    pub const HUBP_IN_BLANK: u32 = 1 << 3;

    /// The power state machine's status field of a `DOMAINn_PG_STATUS` value.
    #[must_use]
    pub const fn pgfsm(status: u32) -> u32 {
        status >> PGFSM_SHIFT
    }

    /// Why a spare pipe is left powered.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub enum Keep {
        /// Its domain is forced on (`DOMAIN_POWER_FORCEON`); amdgpu has no sequence that
        /// clears it either.
        ForcedOn,
        /// The pipe is not blank: something may be scanning out through it.
        NotBlank,
    }

    /// Whether a pipe may be power-gated: blank (requested and reached) and not forced on.
    ///
    /// # Errors
    /// The reason it stays powered.
    pub const fn may_gate(hubp_cntl: u32, pg_config: u32) -> Result<(), Keep> {
        if pg_config & PG_FORCEON != 0 {
            return Err(Keep::ForcedOn);
        }
        let blank = HUBP_BLANK_EN | HUBP_IN_BLANK;
        if hubp_cntl & blank != blank {
            return Err(Keep::NotBlank);
        }
        Ok(())
    }

    /// The display state `/proc/power` reports.
    #[derive(Clone, Copy, PartialEq, Eq, Debug)]
    pub struct Dcn {
        pub dram_state: u32,
        pub hubp0: u32,
        /// amdgpu's watermarks are in (`dcn_wm=linux`).
        pub linux_wm: bool,
        /// `DOMAINn_PG_STATUS` of [`SPARE_PIPES`], in that order.
        pub spare_pg: [u32; 3],
        /// Pipe 0's return line moved across repeated reads ([`HUBPRET0_READ_LINE`]); false is
        /// a frozen scanout, which the panel shows as black.
        pub scanout_moving: bool,
    }

    /// `/proc/power`'s display lines: `stutter=0|1`, `dcn_dram_state=0x…`,
    /// `dcn_underflow=0|1` (pipe 0's sticky underflow flag).
    pub fn render(out: &mut [u8], dcn: Option<Dcn>) -> usize {
        use akuma_primitives::console::FmtBuf;
        use core::fmt::Write;
        let Some(d) = dcn else { return 0 };
        let mut pos = 0;
        let mut w = FmtBuf { buf: out, pos: &mut pos };
        let _ = writeln!(w, "stutter={}", u8::from(self_refresh_allowed(d.dram_state)));
        let _ = writeln!(w, "dcn_dram_state=0x{:08x}", d.dram_state);
        let _ = writeln!(w, "dcn_underflow={}", u8::from(d.hubp0 & HUBP_UNDERFLOW_STATUS != 0));
        let _ = writeln!(w, "dcn_scanout={}", if d.scanout_moving { "moving" } else { "stuck" });
        let _ = writeln!(w, "dcn_wm={}", if d.linux_wm { "linux" } else { "boot" });
        let gated = d.spare_pg.iter().filter(|&&s| pgfsm(s) == PGFSM_GATED).count();
        let _ = writeln!(w, "dcn_pipes_gated={gated}");
        pos
    }
}

/// What the response register said, when it was not "OK".
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum SmuError {
    /// No answer within the poll budget (the register stayed 0).
    Timeout,
    /// `0xFF`: the command ran and failed.
    Failed,
    /// `0xFE`: not a command this firmware knows.
    UnknownCmd,
    /// `0xFD`: a valid command whose prerequisites are not met.
    BadPrereq,
    /// `0xFC`: busy with other work; retry.
    Busy,
    /// Anything else (a debug code, or not a mailbox at all).
    Other(u32),
}

/// Decode a non-zero response register value.
pub const fn decode(resp: u32) -> Result<(), SmuError> {
    match resp {
        0 => Err(SmuError::Timeout),
        1 => Ok(()),
        0xFF => Err(SmuError::Failed),
        0xFE => Err(SmuError::UnknownCmd),
        0xFD => Err(SmuError::BadPrereq),
        0xFC => Err(SmuError::Busy),
        other => Err(SmuError::Other(other)),
    }
}

/// How long one message may take: amdgpu polls for 2 s in 1 µs steps; this
/// polls in 10 µs steps for the same 2 s.
pub const POLL_STEP_US: u32 = 10;
pub const POLL_STEPS: u32 = 200_000;

/// The driver mailbox of one SMU.
pub struct Mailbox<R: Regs> {
    regs: R,
    /// MP1's first register segment, in dwords (from the GPU's IP discovery
    /// table; measured per chip, see the kernel side).
    mp1_base: u32,
    /// The first message ignores the response register: nothing has answered
    /// anything yet, and amdgpu does the same on its first message.
    first: bool,
    /// The same, for the display mailbox.
    display_first: bool,
}

impl<R: Regs> Mailbox<R> {
    pub const fn new(regs: R, mp1_base: u32) -> Self {
        Self { regs, mp1_base, first: true, display_first: true }
    }

    fn poll(&mut self, port: smu14::Port) -> u32 {
        let resp = self.mp1_base + port.resp;
        for _ in 0..POLL_STEPS {
            let v = self.regs.read(resp);
            if v != 0 {
                return v;
            }
            self.regs.delay_us(POLL_STEP_US);
        }
        0
    }

    /// Send `msg` with `arg`; `Ok` carries the argument register afterwards
    /// (the reply value of messages that return one).
    ///
    /// # Errors
    /// The previous message never answered ([`SmuError::Timeout`] before
    /// anything is written), or the firmware's own refusal.
    pub fn send(&mut self, msg: u16, arg: u32) -> Result<u32, SmuError> {
        let first = core::mem::replace(&mut self.first, false);
        self.transact(smu14::PPSMC, first, msg, arg)
    }

    /// [`Self::send`] on the display mailbox ([`smu14::DISPLAY`]).
    ///
    /// # Errors
    /// As [`Self::send`].
    pub fn send_display(&mut self, msg: u16, arg: u32) -> Result<u32, SmuError> {
        let first = core::mem::replace(&mut self.display_first, false);
        self.transact(smu14::DISPLAY, first, msg, arg)
    }

    fn transact(&mut self, port: smu14::Port, first: bool, msg: u16, arg: u32) -> Result<u32, SmuError> {
        let (m, a, r) = (self.mp1_base + port.msg, self.mp1_base + port.arg, self.mp1_base + port.resp);
        if !first && self.poll(port) == 0 {
            // Still executing the last one: writing now would clobber it.
            return Err(SmuError::Timeout);
        }
        self.regs.write(r, 0);
        self.regs.write(a, arg);
        self.regs.write(m, u32::from(msg));
        decode(self.poll(port))?;
        Ok(self.regs.read(a))
    }

    /// The register window, for the display registers that share the BAR.
    pub fn regs(&mut self) -> &mut R {
        &mut self.regs
    }

    /// Give the bus back.
    pub fn into_regs(self) -> R {
        self.regs
    }
}

/// `/proc/power`'s GPU lines: `smu_fw=0x<version>` once the SMU answered, and
/// `gfxoff=0|1|boot` (`boot`: never set, the firmware's own state). Nothing
/// without a GPU power driver.
pub fn render(out: &mut [u8], smu_fw: Option<u32>, gfxoff: Option<bool>) -> usize {
    use akuma_primitives::console::FmtBuf;
    use core::fmt::Write;
    let Some(fw) = smu_fw else { return 0 };
    let mut pos = 0;
    let mut w = FmtBuf { buf: out, pos: &mut pos };
    let _ = writeln!(w, "smu_fw=0x{fw:08x}");
    let _ = match gfxoff {
        Some(on) => writeln!(w, "gfxoff={}", u8::from(on)),
        None => writeln!(w, "gfxoff=boot"),
    };
    pos
}

pub mod discovery;
pub mod codeobj;
pub mod compute;

/// An address in the GPU's address space.
#[repr(transparent)]
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub struct GpuAddr(u64);

impl GpuAddr {
    #[must_use]
    pub const fn new(value: u64) -> Self {
        Self(value)
    }

    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    #[must_use]
    pub const fn checked_add(self, bytes: u64) -> Option<Self> {
        match self.0.checked_add(bytes) {
            Some(value) => Some(Self(value)),
            None => None,
        }
    }
}

impl core::ops::Add<u64> for GpuAddr {
    type Output = Self;

    fn add(self, bytes: u64) -> Self {
        Self(self.0 + bytes)
    }
}

impl core::ops::Sub for GpuAddr {
    type Output = u64;

    fn sub(self, other: Self) -> u64 {
        self.0 - other.0
    }
}

pub mod gart;
pub mod gc11;
pub mod hsameta;
pub mod msgpack;
pub mod psp;
pub mod ucode;

#[cfg(test)]
mod tests;
#[cfg(test)]
mod tests_psp;
#[cfg(test)]
mod tests_compute;
#[cfg(test)]
mod tests_codeobj;
#[cfg(test)]
mod tests_hsameta;
#[cfg(test)]
mod tests_gart;
