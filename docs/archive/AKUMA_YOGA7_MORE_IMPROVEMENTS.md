# yoga7: power in herdr's tab row, the backlight cap, console copy/paste (2026-12-05)

Three questions asked on the yoga7 itself (kernel `c870e9e1`, everyday entry 0, herdr on the
console). One answered, two open, both kernel work.

## 1. herdr shows no power/AC status — open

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

**Open.** A yoga7 power source. Lenovo's EC layout is not the HP field map, so `ecram=` alone
would decode garbage. Steps:

1. In Pop: dump the ACPI tables (`overlays/ryzen/acpi-dump.sh` is the model) and find the EC
   `OperationRegion` and the `_BST`/`_BIF`/`_PSR` fields it backs; record Linux's
   `/sys/class/power_supply/*/uevent` alongside as ground truth.
2. Add a yoga7 field map to `akuma-power` (host-tested against the dumped bytes) and a
   selection rule in `crates/akuma-kernel-amd64/src/power.rs`.
3. Verify: `/proc/power` on yoga7 shows `source=ec`, `percent=` matching Linux, `ac=` flipping
   with the charger; herdr's tab row shows `NN% bat …`.

Optional interim: have `herdr-status` print `no batt` on `source=none`, so the entry reads as
"unsupported" rather than silently absent.

## 2. Is the backlight cap applied? — yes, probably

`/dev/power` reports `backlight=60`. `/etc/yoga7/backlight.cap` does not exist, so the cap is
`backlight-cap.sh`'s default of 60, and `backlight-cap.conf` is in `/etc/herd/enabled`. The
script's `[yoga7] backlight-cap: …` line could not be found to confirm it ran: the live
`dmesg` ring was full of herdr's screen output (the same problem
`YOGA7_SLOW_BOOT_AND_CONSOLE_RESET.md` notes). A manual set to 60 would read the same; the
klog copy in `/var/log` is where to confirm.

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
