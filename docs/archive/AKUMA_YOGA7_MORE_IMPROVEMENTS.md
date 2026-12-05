# yoga7: power in herdr's tab row, the backlight cap, console copy/paste (2026-12-05)

Three questions asked on the yoga7 itself (kernel `c870e9e1`, everyday entry 0, herdr on the
console).

## 1. herdr shows no power/AC status — fixed

**Symptom.** `/root/.config/herdr/config.toml` has the ryzen `tab_bar_right` (a `datetime` entry
and a `command` entry running `/usr/local/bin/herdr-status` every 10 s). The date shows; the
power entry never does.

**Cause.** Not the config: the script is installed (`-rwxr-xr-x`, 713 B) and runs. The data is
missing. On yoga7 `/proc/power` reads:

```
source=none
ac=unknown
battery=0
idle_ms=15162
dim=100
backlight=60
```

The kernel found no EC window: no `ERAM` region in the DSDT scan and no `ecram=` on the command
line (`docs/reference/subsystems/power.md` § `/proc/power`). `herdr-status` exits 0 with no
output when there is no `percent=` line, and herdr hides an entry whose command prints
nothing. That is by design: the script was written for ryzen, whose EC decode is the only one
`akuma-power` has, metal-verified against Linux there (`AKUMA_ACPI_POWER.md`).

**Fix (2026-12-05).** The yoga7's DSDT does declare `ERAM`, but in **EmbeddedControl**
space (`OperationRegion (ERAM, EmbeddedControl, Zero, 0xFF)`, reached through ports
0x62/0x66), so the `SystemMemory` scan rightly skipped it. The battery fields are elsewhere:
`EC0` lists a `Memory32Fixed` page at `0xFC7E0000` and declares it as
`OperationRegion (EMMT, SystemMemory, 0xFC7E0000, 0x1000)`. The page starts with a header of
`u16` section offsets (`ENVS` at +0x10, `ETBY` at +0x12), and `BAT1._BST`/`BIFX` and
`ACAD._PSR` read their fields at `ETBY + 0x40..0x60` and `ENVS + 0xA3` bit 7. Field map:
`crates/akuma-power/src/ecmm.rs`. Only the ACPI tables were used (dumped from Pop to
`~/.akuma/yoga7-acpi/`, decompiled with `iasl`).

Checked against Linux before any code: the page read through `/dev/mem` on Pop, beside
`BAT1`'s uevent, on AC and charging. Header `ENVS=0x100 ETBY=0x200`. Remaining 6449 (×10 =
64 490 mWh = `ENERGY_NOW`), 17 756 mV, 1337 mA × 17.756 V = 23 739 mW (= `POWER_NOW`),
design and full 7000, gauge 92 %, `BST0`=2 (charging), `ADPT`=1, 4 cycles: every field
matched.

- `akuma_power::ecmm`: `sections(header)` (refuses an unfilled header of all `0x00` or all
  `0xFF`) and `decode(sample)` into the same `Reading` the IdeaPad block gives: `_BST`
  state bits, current in two's complement, `BFCB` when `ORRF`. A `BAM0=1` (mAh) pack
  decodes with zero capacities, so `validate` refuses it rather than guessing a conversion.
  Host tests use the measured page bytes. `regions_real_table` (ignored, `AKUMA_DSDT=`)
  finds `EMMT` at 0xFC7E0000 and no `ERAM` window in the real DSDT.
- `akuma_power::render::render_reading` renders a decoded `Reading` with a raw sample of any
  length. `render` is now a wrapper over it.
- `crates/akuma-kernel-amd64/src/power.rs`: when no `ERAM` window is found, the kernel scans
  for `EMMT`, maps the page, and on each read takes the header and then the 33 bytes it
  points at (`ec_raw=` is the battery block followed by the `ADPT` byte). The boot line
  reads `[power] source=ec layout=ecmm window=0xfc7e0000`.

Still open: a **discharging** sample (the `_BST` convention says `BST0` bit 0 with a negative
`BAC0`, which the decode handles but has not observed), and `ac=` flipping when the charger
is pulled.

**Verify.** On yoga7: `/proc/power` shows `source=ec`, `valid=1`, and a `percent=` and
`energy_now_mwh=` within a step of Pop's `BAT1` uevent. herdr's tab row shows
`NN% chg+ac …` (or `bat` off the charger).

## 2. Is the backlight cap applied? — yes

`/dev/power` reports `backlight=60`. `/etc/yoga7/backlight.cap` does not exist, so the cap is
`backlight-cap.sh`'s default of 60, and `backlight-cap.conf` is in `/etc/herd/enabled`. The
live `dmesg` ring was full of herdr's screen output (the problem
`YOGA7_SLOW_BOOT_AND_CONSOLE_RESET.md` notes), so the confirmation came from p5, read from
Pop: the service's own log `/var/log/herd/backlight-cap.log` holds
`[yoga7] backlight-cap: 100% -> 60%` once per boot, and `herd-N.log` shows the oneshot
exiting 0.

## 3. Copy / paste / cut, and Super+C / Super+V / Super+X — open

**What herdr offers.** No copy, paste or cut keybindings. Copy is mouse selection
(`copy_on_select = true`, the default) or copy mode (`keys.copy_mode`); herdr sends the
selection to the *outer* terminal's clipboard with OSC 52. Paste is the outer terminal's job:
it arrives as a bracketed paste. Cut has no meaning in a terminal. `keys.remote_image_paste`
(`ctrl+v`) exists but only under `herdr --remote`.

**Why none of it works on the Akuma console.**

- `akuma-fbcon` has no clipboard. Its OSC handler (`crates/akuma-fbcon/src/console.rs`,
  `fn osc`) answers only the `OSC 10`/`OSC 11` colour queries; an OSC 52 copy is dropped, and
  nothing can produce a paste.
- The i8042 driver (`crates/akuma-drivers-amd64/src/kbd.rs`) tracks only Shift, Ctrl, Alt and
  Caps. Super (`E0 5B`/`E0 5C`) is not a modifier there: it is an extended code with no table
  entry and is dropped, so Super+C reaches the program as a plain `c`.
  (`akuma-keys` maps it to `KEY_LEFTMETA` for `/dev/input` readers such as the kiosk
  compositor, which is why `Super+q` works there and not on the console.)

So Super+C/V/X cannot be added in herdr's config: the key never arrives, and herdr has no
copy/paste action to bind it to.

**Proposed design (not started).** A console clipboard in the kernel, so it works for herdr,
hx and the shell alike:

1. `akuma-fbcon` stores an OSC 52 `c` selection (base64-decoded, a fixed-size buffer: no
   allocation on the console path, per `console.md` § "Printing rules"); answer OSC 52 `?`
   queries from it.
2. The keyboard drivers (i8042 and the xHCI keymap, which must stay byte-identical) track Super
   as a modifier and hand Super+V to the console, which injects the buffer into the terminal's
   input as a bracketed paste (`ESC [200~ … ESC [201~`) when the program enabled mode 2004,
   raw otherwise.
3. Super+C: copy the current selection. The console owns no selection today (herdr does, and
   copies via OSC 52 on its own), so Super+C either sends a key the foreground program can bind
   (e.g. a CSI-u encoding) or is a no-op under herdr. Super+X can only be another copy.
4. Verify: in herdr, select text in one pane, Super+V in another pastes it; `hx` and the bare
   shell likewise; a host test in `akuma-fbcon` for OSC 52 round trip and the size cap.

## Background

- `docs/reference/subsystems/power.md`, `docs/archive/AKUMA_ACPI_POWER.md` — the EC decode and
  `/proc/power`.
- `docs/archive/AKUMA_YOGA7_BACKLIGHT.md` — the backlight and the boot cap.
- `docs/archive/KIOSK_HERDR_POINTER.md` — herdr on the console, mouse reporting.
- `overlays/ryzen/README.md` — where the herdr config and `herdr-status` come from.
