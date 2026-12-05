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

## 3. Copy / paste / cut, and Super+C / Super+V / Super+X — done, untried on metal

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

**Decision (2026-12-05): the clipboard stays in userland; the kernel only reports Super.** A
kernel clipboard (OSC 52 stored in `akuma-fbcon`, Super+V injected by the console pump) was
drafted and dropped as excessive: the console's job is to deliver the key, and what Super+V
means is the program's.

**Done: Super+key reaches the program.** Both keyboards send a key held with Super as
`CSI <key> ; <1 + mods> u` (fixterms, and the base form of the kitty keyboard protocol, which
crossterm decodes as a `SUPER` modifier). The key is the **unshifted** codepoint, and Shift,
Alt and Ctrl go in the modifier bits:

| keys | bytes |
|---|---|
| Super+V | `ESC [118;9u` |
| Super+Shift+C | `ESC [99;10u` |
| Super+Ctrl+C | `ESC [99;13u` |
| Super+Enter | `ESC [13;9u` |

- `akuma_keys::csiu`: the one encoder, used by both keyboards so they stay byte-identical.
- `akuma-usb` `BootKeyboardDecoder::emit_key`: either GUI bit selects it. Super+V used to
  arrive as a plain `v`. Test: `crates/akuma-usb/tests/super_keys.rs`.
- i8042 (`crates/akuma-drivers-amd64/src/kbd.rs`): `E0 5B`/`E0 5C` set `MOD_SUPER`. They used
  to be dropped, so Super+C arrived as a plain `c`.
- Navigation keys (arrows, Home, ...) keep their plain sequences with Super held. Super alone
  sends nothing. `/dev/input/kbd0` is unchanged: the kiosk still sees `KEY_LEFTMETA`.

**Done: the clipboard, in userland** (`userspace/copypaste/`). herdr's source (upstream
`herdrdev/herdr` 0.9.5, read for this) settles what it does:

- Copy runs `wl-copy` when `WAYLAND_DISPLAY` is set (`xclip`/`xsel` with `DISPLAY`),
  and otherwise writes OSC 52. Over ssh it always writes OSC 52.
- There is **no paste action**. Of its 50 `KeybindAction`s none pastes. Its only clipboard
  read is Ctrl+V into its own text fields, through `wl-paste`. A pane gets a paste only from
  the outer terminal.
- It decodes kitty `CSI <key>;<mods> u` reports, and its keys accept `super+`. So Super+V
  from the kernel reaches it as Super+V.

So Akuma ships `wl-copy`/`wl-paste` that keep the text in a file
(`$XDG_RUNTIME_DIR/akuma-clipboard`, mode 600). The console service sets
`WAYLAND_DISPLAY=akuma-console`, a socket that does not exist, so herdr and hx use them.
herdr's config binds `super+v` to `herdr-paste`, which runs
`herdr pane send-text $HERDR_ACTIVE_PANE_ID <clipboard>`. No herdr fork is needed. A
kernel-side OSC 52 store was drafted and dropped: the console only reports the key.

**Open.**

1. The paste is not bracketed: `send-text` cannot see the pane's mode 2004, so a multi-line
   paste into a shell runs line by line. A `paste` action in a herdr fork, using its own
   `Pane::try_send_paste`, would bracket it.
2. Super+C/X: copy is herdr's `copy_on_select`, so they stay unbound.
3. Not tried on metal yet. Verify on yoga7: `cat -v` on the console shows `^[[118;9u` for
   Super+V on the built-in and on a USB keyboard; `echo hi | wl-copy; wl-paste` prints `hi`;
   in herdr, select text with the mouse, then Super+V in another pane types it.

## Background

- `docs/reference/subsystems/power.md`, `docs/archive/AKUMA_ACPI_POWER.md` — the EC decode and
  `/proc/power`.
- `docs/archive/AKUMA_YOGA7_BACKLIGHT.md` — the backlight and the boot cap.
- `docs/archive/KIOSK_HERDR_POINTER.md` — herdr on the console, mouse reporting.
- `overlays/ryzen/README.md` — where the herdr config and `herdr-status` come from.
