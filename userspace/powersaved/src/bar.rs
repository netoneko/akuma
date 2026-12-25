//! `powerbar`: one line for a status bar (herdr's top bar) from `/proc/power`.
//!
//! `97% hold+ac · 38.4W · 96°C · 4300/4000rpm` — battery percent and state, the package's draw
//! (`smu_metrics=`'s `socket_mw`), the hottest core (`smu_thermal=`'s `core_max_c`) and the fans
//! (`fans_rpm=`). The battery's own rate (`power_mw`, ~1 W on a charger at full) and time left
//! show only while discharging. The SMU and fan lines are refreshed by powersaved's laps; any
//! field that is absent (no GPU power driver, no EC fan mailbox, a desktop) is left out. Empty
//! when nothing is known, which herdr takes as "clear the entry".

use core::fmt::Write;

use crate::fact;
use crate::policy::core_max_c;

/// `key:value` inside a `smu_*=` line.
fn sub<'a>(line: &'a str, key: &str) -> Option<&'a str> {
    line.split(' ').find_map(|f| f.strip_prefix(key)?.strip_prefix(':'))
}

/// Milliwatts as `W` with one decimal.
fn watts(w: &mut impl Write, mw: u64) -> core::fmt::Result {
    write!(w, "{}.{}W", mw / 1000, mw % 1000 / 100)
}

/// Write the bar line for `/proc/power`'s `text` (no newline).
pub fn line(text: &str, w: &mut impl Write) -> core::fmt::Result {
    let num = |key| fact(text, key).and_then(|v| v.parse::<u64>().ok());
    let mut first = true;
    let mut sep = |w: &mut dyn Write| -> core::fmt::Result {
        if !core::mem::take(&mut first) {
            w.write_str(" · ")?;
        }
        Ok(())
    };
    if let Some(pct) = num("percent") {
        let st = fact(text, "status").unwrap_or("");
        let s = match st {
            "Charging" => "chg",
            "Discharging" => "bat",
            "Full" => "full",
            "Not charging" => "hold",
            "" => "?",
            other => other,
        };
        sep(w)?;
        write!(w, "{pct}% {s}")?;
        if fact(text, "ac") == Some("1") {
            w.write_str("+ac")?;
        }
        if st == "Discharging" {
            if let Some(mw) = num("power_mw").filter(|v| *v > 0) {
                w.write_char(' ')?;
                watts(w, mw)?;
            }
            if let Some(min) = num("minutes").filter(|v| *v > 0) {
                write!(w, " {}h{:02}", min / 60, min % 60)?;
            }
        }
    }
    let socket = fact(text, "smu_metrics").and_then(|l| sub(l, "socket_mw")).and_then(|v| v.parse::<u64>().ok());
    if let Some(mw) = socket.filter(|v| *v > 0) {
        sep(w)?;
        watts(w, mw)?;
    }
    if let Some(c) = fact(text, "smu_thermal").and_then(core_max_c) {
        sep(w)?;
        write!(w, "{}°C", c as u32)?;
    }
    if let Some(f) = fact(text, "fans_rpm") {
        sep(w)?;
        write!(w, "{f}rpm")?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    fn bar(text: &str) -> String {
        let mut s = String::new();
        super::line(text, &mut s).unwrap();
        s
    }

    #[test]
    fn yoga_on_the_charger_under_load() {
        let text = "source=ec\nac=1\nstatus=Not charging\npercent=97\npower_mw=1071\n\
            smu_metrics=fclk:2000 socclk:1200 memclk:1000 gfxclk:600 socket_mw:38421 gfx_mw:900 cores_mw:30000 dram_mbs:1/2\n\
            smu_thermal=soc_c:89.12 gfx_c:80.00 skin_c:0.00 core_max_c:96.62 stapm:51 throttle:prochot:0\n\
            fans_rpm=4300/4000\n";
        assert_eq!(bar(text), "97% hold+ac · 38.4W · 96°C · 4300/4000rpm");
    }

    #[test]
    fn battery_rate_only_discharging_and_absent_fields_left_out() {
        let text = "ac=0\nstatus=Discharging\npercent=54\npower_mw=6250\nminutes=245\n";
        assert_eq!(bar(text), "54% bat 6.2W 4h05");
        // A desktop: no battery, no SMU, no EC.
        assert_eq!(bar("source=none\n"), "");
        // No battery but SMU lines (the ryzen with the GPU power driver).
        assert_eq!(bar("smu_metrics=socket_mw:12000\nsmu_thermal=core_max_c:41.5\n"), "12.0W · 41°C");
    }
}
