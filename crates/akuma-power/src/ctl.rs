//! The `/dev/power` command lines: what the power daemon is allowed to ask
//! the kernel to do, decoded.
//!
//! The same split as every other control surface in the tree (`akuma-wifi`'s
//! command verbs, `akuma-kacho`'s policy decode): the *decision* — which lines
//! are well-formed, what each clamps to, what is refused — is pure and
//! host-tested here; the kernel side (`crates/akuma-kernel-amd64/src/power.rs`) only applies what
//! this module accepted. One line is `key=value`, newline-terminated, in the
//! shape `wifi` and the heredoc-ish `/proc` knobs established.
//!
//! Refusals are values, not panics: the daemon is userspace, and a bad write
//! costs it an `EINVAL`, not the box.

/// One accepted command.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Ctl {
    /// `dim=<percent>` — the global console dim factor, clamped to `1..=100`.
    /// `0` is refused on purpose: this lever is the framebuffer console's
    /// colour scaling, which cannot truly blank a panel, and answering a
    /// `dim=0` with "success" would promise a watt the pixel maths does not
    /// deliver. On a machine with a backlight driver the same factor scales the
    /// panel's luminance instead (`backlight::effective`).
    Dim(u8),
    /// `backlight=<percent>` — the user's brightness level, clamped to `1..=100`: what
    /// the brightness keys move and what an idle dim is a fraction of. `EINVAL` from
    /// the kernel on a machine with no backlight driver.
    Backlight(u8),
    /// `idlesleep=<ticks>` — the idle wake budget's ceiling in 10 ms ticks,
    /// `0..=100`; `0` turns the long idle sleep off (the boot default without
    /// `idlesleep` on the command line).
    IdleSleep(u8),
    /// `placement=0|1` — the core-aware wake placement on a hybrid amd64 part
    /// (`akuma-sched-amd64`): `0` falls back to the first-halted-core wake.
    Placement(bool),
    /// Allow a private anonymous demand fault to skip the BKL on amd64.
    AnonFault(bool),
    /// `futexbkl=0|1` — run `futex`'s body outside the BKL on amd64 (`1`, the opt-out
    /// seed's default) or under it (`0`); `akuma_bkl::policy::set_syscall_bkl_optout`.
    FutexBklFree(bool),
    /// Allow a complete read-only cached file window to be mapped without the BKL on amd64.
    FileFault(bool),
    /// Look up a whole window of read-only cached pages on amd64.
    FileBatch(bool),
    /// `idlemwait=0|1` — wait in `mwait` instead of `hlt` in the idle bracket.
    /// The kernel refuses `1` (`EINVAL`) when CPUID has no MONITOR/MWAIT.
    IdleMwait(bool),
    /// `netpark_ms=<ms>`, `10..=1000` — the longest an idle netpoll lap parks.
    /// The park never runs past the stack's own next timer, so this only bounds
    /// how often an idle stack is looked at.
    NetParkMs(u16),
    /// `pumppark_ms=<ms>`, `10..=1000` — the longest an idle console pump lap
    /// parks once the console has seen no input for a while; any input brings
    /// it back to one tick. Bounds the latency of the first key (or touch)
    /// after a quiet spell, since the keyboard and touchpad are polled.
    PumpParkMs(u16),
    /// `ext2_flush_ms=<ms>`, `0..=60000` — `0`: every ext2 file write reaches the device
    /// before it returns (the default). Otherwise writes stay in the write-back cache and a
    /// kernel flusher syncs every `ms`; `fsync`/`sync` still flush at once.
    Ext2FlushMs(u16),
    /// `deadline_bsp=0|1` — `1`: only the boot core wakes for parked threads'
    /// deadlines; the other idle cores no longer all wake at the machine-wide
    /// earliest one.
    DeadlineBsp(bool),
    /// `idleio=<n>`, `0..=3` — `0`: the idle bracket halts with `hlt`. `n` of
    /// 1–3: it first reads C-state entry port `n - 1` (AMD `CStateBaseAddr +
    /// n - 1`, the action `CStateConfig` maps to a C-state), then `hlt`s. The
    /// kernel refuses `1..=3` (`EINVAL`) where the CPU reports no entry ports or
    /// its local APIC timer stops in deep C-states (no `ARAT`).
    IdleIo(u8),
    /// `nvme_apst_ms=<ms>`, `0..=60000` — `0`: the SSD's autonomous power
    /// state transitions off. Otherwise the drive drops to its deepest
    /// non-operational state after `ms` of no commands (NVMe APST). `EINVAL`
    /// where the drive does not support APST or has no such state.
    NvmeApstMs(u16),
    /// `aspm=boot|off|l1` — PCIe link power management on every link the
    /// kernel can see: `boot` puts back what the firmware left, `off` clears
    /// ASPM, `l1` turns L1 on where both ends of a link support it.
    Aspm(AspmCtl),
    /// `epp=<0..=255>` — turn AMD CPPC on (once: the hardware cannot turn it
    /// back off before a reset) and ask every core for its whole performance
    /// window, autonomous, with this energy-performance preference: `0` all
    /// performance, `255` all efficiency (`crate::cppc::Request::autonomous`).
    /// `EINVAL` where the CPU has no CPPC.
    Epp(u8),
    /// `cppc_max=<0..=255>` — cap every core's CPPC request at this performance
    /// level (`akuma_cppc_amd64::Request::capped`; `0`: no cap). Lowers clocks and so
    /// package power under full load, where `epp=` has no idle to trade.
    CppcMax(u8),
    /// `gfxoff=0|1` — allow (`1`) or forbid the GPU's power-management firmware to
    /// power the idle graphics engine off. `EINVAL` where no GPU power driver is up.
    Gfxoff(bool),
    /// `stutter=0|1` — allow (`1`) or forbid the display hub to let memory self-refresh
    /// between bursts (`akuma_amdgpu::dcn36::SR_FORCE_ENABLE`). `EINVAL` where no GPU
    /// power driver is up.
    Stutter(bool),
    /// `dcn_wm=boot|linux` — the display hub's watermarks: the boot firmware's, or amdgpu's
    /// for this panel mode (`akuma_amdgpu::dcn36::linux_watermarks`). `true` is `linux`.
    DcnWm(bool),
    /// `dcn_pipes=gate|on` — power-gate the display pipes the boot firmware left powered and
    /// blank (`akuma_amdgpu::dcn36::SPARE_PIPES`), or power them back up. `true` is `gate`.
    DcnPipes(bool),
    /// `smu=<p|d>:<msg>:<arg>` — send one raw SMU message, hex without `0x`, on the graphics
    /// driver's mailbox (`p`) or the display's (`d`); the answer is `/proc/power`'s `smu_last=`.
    /// An experiment knob: the firmware checks the message, nothing here does.
    Smu { display: bool, msg: u16, arg: u32 },
    /// `smu_metrics=1` — ask the power firmware for its metrics table; `/proc/power`'s
    /// `smu_*` lines show the copy.
    SmuMetrics,
    /// `fans=1` — ask the EC for both fan speeds through its command mailbox
    /// (`crate::ecmm::mailbox`); `/proc/power`'s `fans_rpm=` shows the answer.
    /// `EINVAL` where the EC is not the `ecmm` layout.
    Fans,
    /// `fan_rpm=<0..=25500>` — hold both fans at this speed through the same mailbox; `0`
    /// hands them back to the EC's own curve.
    FanRpm(u16),
    /// `dcfclk_min=<MHz>` — the display clock's hard floor, through the power firmware's
    /// display mailbox (`akuma_amdgpu::smu14::DISPLAY_MSG_SET_HARD_MIN_DCFCLK`); the boot
    /// firmware's floor keeps the fabric and memory clocks at their maximum.
    DcfclkMin(u16),
    /// `dcn_wm_ranges=1` — upload the display watermark-ranges table
    /// (`akuma_amdgpu::smu14::wm_ranges_one_set`) through the display mailbox.
    DcnWmRanges,
    /// `fclk_max=<MHz>` — the fabric clock's soft ceiling (`akuma_amdgpu::smu14::
    /// MSG_SET_SOFT_MAX_FCLK`); `powersaved` lowers it while the CPUs are idle.
    FclkMax(u16),
    /// `dcn_peek=<hex off>:<hex count>` — log display registers (segment 2 dword offsets, the
    /// range `akuma_amdgpu::dcn36::PEEK_RANGE`) to the kernel console.
    DcnPeek { off: u32, n: u32 },
    /// `dcn_poke=<hex off>:<hex value>` — write one display register in that range.
    DcnPoke { off: u32, val: u32 },
}

/// The value of `aspm=`.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum AspmCtl {
    Boot,
    Off,
    L1,
}

impl AspmCtl {
    /// The word `aspm=` takes and `/proc/power` prints.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::Boot => "boot",
            Self::Off => "off",
            Self::L1 => "l1",
        }
    }
}

/// The result of decoding one line: accepted, or refused with the errno the
/// `write(2)` returns.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Parsed {
    Ok(Ctl),
    /// `EINVAL` — malformed, out of range, or a key this kernel does not know.
    Invalid,
}

/// Decode one command line (no trailing newline required; surrounding ASCII
/// whitespace tolerated).
#[must_use]
pub fn parse(line: &[u8]) -> Parsed {
    let line = trim(line);
    let Some((key, value)) = split_at_eq(line) else {
        return Parsed::Invalid;
    };
    match key {
        b"dim" => match parse_u8(value) {
            Some(pct) if (1..=100).contains(&pct) => Parsed::Ok(Ctl::Dim(pct)),
            _ => Parsed::Invalid,
        },
        b"backlight" => match parse_u8(value) {
            Some(pct) if (1..=100).contains(&pct) => Parsed::Ok(Ctl::Backlight(pct)),
            _ => Parsed::Invalid,
        },
        b"idlesleep" => match parse_u16(value) {
            Some(t) if t <= 100 => Parsed::Ok(Ctl::IdleSleep(t as u8)),
            _ => Parsed::Invalid,
        },
        b"futexbkl" => match value {
            b"0" => Parsed::Ok(Ctl::FutexBklFree(false)),
            b"1" => Parsed::Ok(Ctl::FutexBklFree(true)),
            _ => Parsed::Invalid,
        },
        b"anonfault" => match value {
            b"0" => Parsed::Ok(Ctl::AnonFault(false)),
            b"1" => Parsed::Ok(Ctl::AnonFault(true)),
            _ => Parsed::Invalid,
        },
        b"filefault" => match value {
            b"0" => Parsed::Ok(Ctl::FileFault(false)),
            b"1" => Parsed::Ok(Ctl::FileFault(true)),
            _ => Parsed::Invalid,
        },
        b"filebatch" => match value {
            b"0" => Parsed::Ok(Ctl::FileBatch(false)),
            b"1" => Parsed::Ok(Ctl::FileBatch(true)),
            _ => Parsed::Invalid,
        },
        b"placement" => match value {
            b"0" => Parsed::Ok(Ctl::Placement(false)),
            b"1" => Parsed::Ok(Ctl::Placement(true)),
            _ => Parsed::Invalid,
        },
        b"idlemwait" => match value {
            b"0" => Parsed::Ok(Ctl::IdleMwait(false)),
            b"1" => Parsed::Ok(Ctl::IdleMwait(true)),
            _ => Parsed::Invalid,
        },
        b"deadline_bsp" => match value {
            b"0" => Parsed::Ok(Ctl::DeadlineBsp(false)),
            b"1" => Parsed::Ok(Ctl::DeadlineBsp(true)),
            _ => Parsed::Invalid,
        },
        b"nvme_apst_ms" => match parse_u16(value) {
            Some(ms) if ms <= 60_000 => Parsed::Ok(Ctl::NvmeApstMs(ms)),
            _ => Parsed::Invalid,
        },
        b"aspm" => match value {
            b"boot" => Parsed::Ok(Ctl::Aspm(AspmCtl::Boot)),
            b"off" => Parsed::Ok(Ctl::Aspm(AspmCtl::Off)),
            b"l1" => Parsed::Ok(Ctl::Aspm(AspmCtl::L1)),
            _ => Parsed::Invalid,
        },
        b"gfxoff" => match value {
            b"0" => Parsed::Ok(Ctl::Gfxoff(false)),
            b"1" => Parsed::Ok(Ctl::Gfxoff(true)),
            _ => Parsed::Invalid,
        },
        b"smu" => parse_smu(value).map_or(Parsed::Invalid, Parsed::Ok),
        b"smu_metrics" if value == b"1" => Parsed::Ok(Ctl::SmuMetrics),
        b"fans" if value == b"1" => Parsed::Ok(Ctl::Fans),
        b"fan_rpm" => match parse_u16(value) {
            Some(rpm) if rpm <= 25_500 => Parsed::Ok(Ctl::FanRpm(rpm)),
            _ => Parsed::Invalid,
        },
        b"dcn_wm_ranges" if value == b"1" => Parsed::Ok(Ctl::DcnWmRanges),
        b"dcn_peek" | b"dcn_poke" => {
            let mut it = value.split(|&c| c == b':');
            let pair = (|| {
                let a = parse_hex32(it.next()?)?;
                let b = parse_hex32(it.next()?)?;
                it.next().is_none().then_some((a, b))
            })();
            match (key, pair) {
                (b"dcn_peek", Some((off, n))) => Parsed::Ok(Ctl::DcnPeek { off, n }),
                (_, Some((off, val))) => Parsed::Ok(Ctl::DcnPoke { off, val }),
                _ => Parsed::Invalid,
            }
        }
        b"fclk_max" => match parse_u16(value) {
            Some(mhz) if mhz > 0 => Parsed::Ok(Ctl::FclkMax(mhz)),
            _ => Parsed::Invalid,
        },
        b"dcfclk_min" => match parse_u16(value) {
            Some(mhz) => Parsed::Ok(Ctl::DcfclkMin(mhz)),
            None => Parsed::Invalid,
        },
        b"dcn_pipes" => match value {
            b"gate" => Parsed::Ok(Ctl::DcnPipes(true)),
            b"on" => Parsed::Ok(Ctl::DcnPipes(false)),
            _ => Parsed::Invalid,
        },
        b"dcn_wm" => match value {
            b"boot" => Parsed::Ok(Ctl::DcnWm(false)),
            b"linux" => Parsed::Ok(Ctl::DcnWm(true)),
            _ => Parsed::Invalid,
        },
        b"stutter" => match value {
            b"0" => Parsed::Ok(Ctl::Stutter(false)),
            b"1" => Parsed::Ok(Ctl::Stutter(true)),
            _ => Parsed::Invalid,
        },
        b"epp" => match parse_u8(value) {
            Some(epp) => Parsed::Ok(Ctl::Epp(epp)),
            None => Parsed::Invalid,
        },
        b"cppc_max" => match parse_u8(value) {
            Some(cap) => Parsed::Ok(Ctl::CppcMax(cap)),
            None => Parsed::Invalid,
        },
        b"idleio" => match parse_u16(value) {
            Some(n) if n <= 3 => Parsed::Ok(Ctl::IdleIo(n as u8)),
            _ => Parsed::Invalid,
        },
        b"netpark_ms" => match parse_u16(value) {
            Some(ms) if (PARK_MIN_MS..=PARK_MAX_MS).contains(&ms) => Parsed::Ok(Ctl::NetParkMs(ms)),
            _ => Parsed::Invalid,
        },
        b"ext2_flush_ms" => match parse_u16(value) {
            Some(ms) if ms <= 60_000 => Parsed::Ok(Ctl::Ext2FlushMs(ms)),
            _ => Parsed::Invalid,
        },
        b"pumppark_ms" => match parse_u16(value) {
            Some(ms) if (PARK_MIN_MS..=PARK_MAX_MS).contains(&ms) => Parsed::Ok(Ctl::PumpParkMs(ms)),
            _ => Parsed::Invalid,
        },
        _ => Parsed::Invalid,
    }
}

/// The park knobs' range: one 10 ms tick (today's behaviour) up to one second.
pub const PARK_MIN_MS: u16 = 10;
pub const PARK_MAX_MS: u16 = 1000;

fn trim(line: &[u8]) -> &[u8] {
    let is_ws = |c: u8| c.is_ascii_whitespace();
    let start = line.iter().position(|c| !is_ws(*c)).unwrap_or(line.len());
    let end = line.iter().rposition(|c| !is_ws(*c)).map_or(start, |p| p + 1);
    &line[start..end]
}

fn split_at_eq(line: &[u8]) -> Option<(&[u8], &[u8])> {
    let eq = line.iter().position(|c| *c == b'=')?;
    if eq == 0 {
        return None;
    }
    Some((&line[..eq], &line[eq + 1..]))
}

/// Hex digits only, 1 to 8 of them, no `0x`.
fn parse_hex32(value: &[u8]) -> Option<u32> {
    if value.is_empty() || value.len() > 8 {
        return None;
    }
    let mut n: u32 = 0;
    for &c in value {
        n = (n << 4) | char::from(c).to_digit(16)?;
    }
    Some(n)
}

/// `smu=`'s value: `p|d`, message, argument.
fn parse_smu(value: &[u8]) -> Option<Ctl> {
    let mut it = value.split(|&c| c == b':');
    let display = match it.next()? {
        b"p" => false,
        b"d" => true,
        _ => return None,
    };
    let msg = u16::try_from(parse_hex32(it.next()?)?).ok()?;
    let arg = parse_hex32(it.next()?)?;
    if it.next().is_some() {
        return None;
    }
    Some(Ctl::Smu { display, msg, arg })
}

/// `0..=255` in decimal, digits only — no sign, no leading-plus, no overflow
/// wrapping a hostile `dim=99999999999` into something plausible.
fn parse_u8(value: &[u8]) -> Option<u8> {
    if value.is_empty() || value.len() > 3 || !value.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut n: u32 = 0;
    for d in value {
        n = n * 10 + u32::from(d - b'0');
    }
    u8::try_from(n).ok()
}

/// `0..=65535` in decimal, digits only, at most five of them.
fn parse_u16(value: &[u8]) -> Option<u16> {
    if value.is_empty() || value.len() > 5 || !value.iter().all(u8::is_ascii_digit) {
        return None;
    }
    let mut n: u32 = 0;
    for d in value {
        n = n * 10 + u32::from(d - b'0');
    }
    u16::try_from(n).ok()
}

#[cfg(test)]
mod tests {
    use super::{parse, AspmCtl, Ctl, Parsed};

    #[test]
    fn fault_switches_accept_only_boolean_values() {
        assert_eq!(parse(b"anonfault=1\n"), Parsed::Ok(Ctl::AnonFault(true)));
        assert_eq!(parse(b"futexbkl=0\n"), Parsed::Ok(Ctl::FutexBklFree(false)));
        assert_eq!(parse(b"futexbkl=1"), Parsed::Ok(Ctl::FutexBklFree(true)));
        assert_eq!(parse(b"futexbkl=2"), Parsed::Invalid);
        assert_eq!(parse(b"anonfault=0"), Parsed::Ok(Ctl::AnonFault(false)));
        assert_eq!(parse(b"filefault=1\n"), Parsed::Ok(Ctl::FileFault(true)));
        assert_eq!(parse(b"filefault=0"), Parsed::Ok(Ctl::FileFault(false)));
        assert_eq!(parse(b"filefault=2"), Parsed::Invalid);
        assert_eq!(parse(b"filebatch=1"), Parsed::Ok(Ctl::FileBatch(true)));
        assert_eq!(parse(b"filebatch=0"), Parsed::Ok(Ctl::FileBatch(false)));
        assert_eq!(parse(b"anonfault=2"), Parsed::Invalid);
        assert_eq!(parse(b"filebatch="), Parsed::Invalid);
    }

    #[test]
    fn idle_and_park_knobs() {
        assert_eq!(parse(b"idlesleep=0"), Parsed::Ok(Ctl::IdleSleep(0)));
        assert_eq!(parse(b"idlesleep=100"), Parsed::Ok(Ctl::IdleSleep(100)));
        assert_eq!(parse(b"idlesleep=101"), Parsed::Invalid);
        assert_eq!(parse(b"placement=0"), Parsed::Ok(Ctl::Placement(false)));
        assert_eq!(parse(b"placement=1"), Parsed::Ok(Ctl::Placement(true)));
        assert_eq!(parse(b"placement=2"), Parsed::Invalid);
        assert_eq!(parse(b"idlemwait=1"), Parsed::Ok(Ctl::IdleMwait(true)));
        assert_eq!(parse(b"idlemwait=0\n"), Parsed::Ok(Ctl::IdleMwait(false)));
        assert_eq!(parse(b"idlemwait=2"), Parsed::Invalid);
        assert_eq!(parse(b"idleio=0"), Parsed::Ok(Ctl::IdleIo(0)));
        assert_eq!(parse(b"idleio=3\n"), Parsed::Ok(Ctl::IdleIo(3)));
        assert_eq!(parse(b"idleio=4"), Parsed::Invalid);
        assert_eq!(parse(b"nvme_apst_ms=0"), Parsed::Ok(Ctl::NvmeApstMs(0)));
        assert_eq!(parse(b"aspm=l1"), Parsed::Ok(Ctl::Aspm(AspmCtl::L1)));
        assert_eq!(parse(b"aspm=boot"), Parsed::Ok(Ctl::Aspm(AspmCtl::Boot)));
        assert_eq!(parse(b"aspm=off"), Parsed::Ok(Ctl::Aspm(AspmCtl::Off)));
        assert_eq!(parse(b"aspm=L1"), Parsed::Invalid);
        assert_eq!(parse(b"nvme_apst_ms=60000"), Parsed::Ok(Ctl::NvmeApstMs(60000)));
        assert_eq!(parse(b"nvme_apst_ms=60001"), Parsed::Invalid);
        assert_eq!(parse(b"deadline_bsp=1"), Parsed::Ok(Ctl::DeadlineBsp(true)));
        assert_eq!(parse(b"deadline_bsp=yes"), Parsed::Invalid);
        assert_eq!(parse(b"ext2_flush_ms=0"), Parsed::Ok(Ctl::Ext2FlushMs(0)));
        assert_eq!(parse(b"ext2_flush_ms=5000"), Parsed::Ok(Ctl::Ext2FlushMs(5000)));
        assert_eq!(parse(b"ext2_flush_ms=60001"), Parsed::Invalid);
        assert_eq!(parse(b"netpark_ms=10"), Parsed::Ok(Ctl::NetParkMs(10)));
        assert_eq!(parse(b"netpark_ms=1000"), Parsed::Ok(Ctl::NetParkMs(1000)));
        assert_eq!(parse(b"netpark_ms=9"), Parsed::Invalid);
        assert_eq!(parse(b"netpark_ms=1001"), Parsed::Invalid);
        assert_eq!(parse(b"pumppark_ms=100"), Parsed::Ok(Ctl::PumpParkMs(100)));
        assert_eq!(parse(b"pumppark_ms=99999999"), Parsed::Invalid);
        assert_eq!(parse(b"pumppark_ms=-1"), Parsed::Invalid);
        assert_eq!(parse(b"epp=0"), Parsed::Ok(Ctl::Epp(0)));
        assert_eq!(parse(b"cppc_max=120\n"), Parsed::Ok(Ctl::CppcMax(120)));
        assert_eq!(parse(b"cppc_max=0"), Parsed::Ok(Ctl::CppcMax(0)));
        assert_eq!(parse(b"fans=1\n"), Parsed::Ok(Ctl::Fans));
        assert_eq!(parse(b"fans=0"), Parsed::Invalid);
        assert_eq!(parse(b"fan_rpm=5700\n"), Parsed::Ok(Ctl::FanRpm(5700)));
        assert_eq!(parse(b"fan_rpm=0"), Parsed::Ok(Ctl::FanRpm(0)));
        assert_eq!(parse(b"fan_rpm=30000"), Parsed::Invalid);
        assert_eq!(parse(b"cppc_max=256"), Parsed::Invalid);
        assert_eq!(parse(b"epp=255\n"), Parsed::Ok(Ctl::Epp(255)));
        assert_eq!(parse(b"epp=256"), Parsed::Invalid);
        assert_eq!(parse(b"epp="), Parsed::Invalid);
        assert_eq!(parse(b"gfxoff=1"), Parsed::Ok(Ctl::Gfxoff(true)));
        assert_eq!(parse(b"gfxoff=0\n"), Parsed::Ok(Ctl::Gfxoff(false)));
        assert_eq!(parse(b"gfxoff=on"), Parsed::Invalid);
        assert_eq!(parse(b"stutter=1"), Parsed::Ok(Ctl::Stutter(true)));
        assert_eq!(parse(b"stutter=0"), Parsed::Ok(Ctl::Stutter(false)));
        assert_eq!(parse(b"stutter=2"), Parsed::Invalid);
        assert_eq!(parse(b"dcn_wm=linux"), Parsed::Ok(Ctl::DcnWm(true)));
        assert_eq!(parse(b"dcn_wm=boot"), Parsed::Ok(Ctl::DcnWm(false)));
        assert_eq!(parse(b"dcn_wm=1"), Parsed::Invalid);
        assert_eq!(parse(b"dcn_pipes=gate"), Parsed::Ok(Ctl::DcnPipes(true)));
        assert_eq!(parse(b"dcn_pipes=on"), Parsed::Ok(Ctl::DcnPipes(false)));
        assert_eq!(parse(b"dcn_pipes=off"), Parsed::Invalid);
        assert_eq!(parse(b"smu=d:1c:0"), Parsed::Ok(Ctl::Smu { display: true, msg: 0x1c, arg: 0 }));
        assert_eq!(parse(b"smu=p:1E:ffffffff"), Parsed::Ok(Ctl::Smu { display: false, msg: 0x1e, arg: u32::MAX }));
        assert_eq!(parse(b"smu=x:1:0"), Parsed::Invalid);
        assert_eq!(parse(b"smu=p:10000:0"), Parsed::Invalid);
        assert_eq!(parse(b"smu=p:1:0:0"), Parsed::Invalid);
        assert_eq!(parse(b"smu=p:1"), Parsed::Invalid);
        assert_eq!(parse(b"smu=p:0x1:0"), Parsed::Invalid);
        assert_eq!(parse(b"smu=p:1:123456789"), Parsed::Invalid);
        assert_eq!(parse(b"smu_metrics=1"), Parsed::Ok(Ctl::SmuMetrics));
        assert_eq!(parse(b"smu_metrics=0"), Parsed::Invalid);
        assert_eq!(parse(b"dcfclk_min=200"), Parsed::Ok(Ctl::DcfclkMin(200)));
        assert_eq!(parse(b"dcfclk_min=0x10"), Parsed::Invalid);
        assert_eq!(parse(b"dcn_wm_ranges=1"), Parsed::Ok(Ctl::DcnWmRanges));
        assert_eq!(parse(b"dcn_wm_ranges=0"), Parsed::Invalid);
        assert_eq!(parse(b"fclk_max=400"), Parsed::Ok(Ctl::FclkMax(400)));
        assert_eq!(parse(b"fclk_max=0"), Parsed::Invalid);
        assert_eq!(parse(b"dcn_peek=5f3:10"), Parsed::Ok(Ctl::DcnPeek { off: 0x5f3, n: 0x10 }));
        assert_eq!(parse(b"dcn_poke=62a:deadbeef"), Parsed::Ok(Ctl::DcnPoke { off: 0x62a, val: 0xdead_beef }));
        assert_eq!(parse(b"dcn_poke=62a"), Parsed::Invalid);
        assert_eq!(parse(b"dcn_peek=1:2:3"), Parsed::Invalid);
    }

    fn dim(line: &str) -> Option<u8> {
        match parse(line.as_bytes()) {
            Parsed::Ok(Ctl::Dim(p)) => Some(p),
            _ => None,
        }
    }

    #[test]
    fn the_one_verb() {
        assert_eq!(dim("dim=40"), Some(40));
        assert_eq!(dim("dim=100\n"), Some(100));
        assert_eq!(dim(" dim=15 "), Some(15));
        assert_eq!(dim("dim=1"), Some(1));
    }

    #[test]
    fn out_of_range_and_zero_are_refused_not_clamped_into_existence() {
        assert_eq!(parse(b"dim=0"), Parsed::Invalid);
        assert_eq!(parse(b"backlight=40"), Parsed::Ok(Ctl::Backlight(40)));
        assert_eq!(parse(b"backlight=0"), Parsed::Invalid);
        assert_eq!(parse(b"backlight=101"), Parsed::Invalid);
        assert_eq!(parse(b"dim=101"), Parsed::Invalid);
        assert_eq!(parse(b"dim=255"), Parsed::Invalid);
    }

    #[test]
    fn malformed_lines_are_einval() {
        for line in ["", "dim", "dim=", "=40", "dim =40", "dim=x", "dim=-40",
                     "dim=99999999999", "blank=1", "dim:40", "dim=+40"] {
            assert_eq!(parse(line.as_bytes()), Parsed::Invalid, "{line:?}");
        }
    }
}
