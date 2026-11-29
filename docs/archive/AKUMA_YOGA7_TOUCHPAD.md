# yoga7's touchpad never came up

**Status, 2026-11-29: fixed and verified on the metal**: it came up on the first boot (entry 7,
`b0148b0d`), and the user then used the pad by hand on the console ("works fine").

## Symptom

On yoga7 (Lenovo Yoga Slim 7 14AGP11, `docs/archive/AKUMA_YOGA7.md`) the touchpad does
nothing under Akuma: no pointer on the framebuffer console, no `/dev/input/mouse0`.

## Cause

The touchpad driver (`crates/akuma-drivers-amd64/src/touchpad.rs`) was written for ryzen
and gated on one string: it brought the pad up only if the DSDT/SSDT contained
`GXTP5100`, ryzen's Goodix part, and then talked to the hard-coded slave address `0x5d`
with the HID descriptor at register `0x0001`. yoga7's pad is a different part. Linux's
boot log there (the W0 capture, `~/.akuma/yoga7-w0/*/dmesg-before.txt`):

```
input: SYNA2BA6:00 06CB:CFD8 Touchpad as /devices/platform/AMDI0010:00/i2c-0/i2c-SYNA2BA6:00/...
hid-multitouch 0018:06CB:CFD8.0001: input,hidraw0: I2C HID v1.00 Mouse [SYNA2BA6:00 06CB:CFD8] on i2c-SYNA2BA6:00
```

So the scan found nothing and the boot logged `[touchpad] not found (no GXTP5100 in
DSDT/SSDT; …)`. Even with the name, two more ryzen constants would have been wrong:
Synaptics pads conventionally sit at `0x2c`, and keep their HID descriptor at `0x0020`
(the `_DSM` says so; the driver never evaluated it and assumed `0x0001`).

The controller is the same as ryzen's: `AMDI0010:00`, the FCH's first DesignWare
controller (`0xfedc2000`, AOAC device 5).

## Fix

- `akuma_i2c_hid::acpi` (host-tested): `KNOWN_PADS`, one row per pad (`_HID`, default
  address, descriptor register); an AML scan that decodes the `I2cSerialBus` resource
  descriptors inside the `Device ()` holding the name, bounded by that device's
  `PkgLength` so another device's address is never a candidate.
- The driver probes every candidate address × both descriptor registers (`0x0001`,
  `0x0020`) and takes the first that returns a valid 30-byte HID descriptor. A wrong
  address NACKs and a wrong register fails `HidDescriptor::parse`, so nothing is written
  to a device before it identifies itself. `Dw::set_target` retargets the controller.

## Checked against yoga7's own tables (2026-11-29, from Pop)

- **DSDT**: `\_SB.I2CA.TPDD`, `_HID "SYNA2BA6"`, `_CRS` one `I2cSerialBusV2 (0x002C, …,
  400 kHz, "\_SB.I2CA")` plus `GpioInt` pin 8; `_DSM` (HID GUID) func 1 returns **`0x20`**.
  `I2CA` is `AMDI0010` at `0xFEDC2000`; its `_PS0` is `DSAD (I2A0 = 5, 0)`, i.e. the AOAC byte
  `0xFED81E40 + 2*5`, the same wake `i2c::wake` performs on ryzen. The scan run on this
  DSDT (`scan_real_table`, `AKUMA_DSDT=…`) returns exactly `[0x2c]` on `\_SB.I2CA`.
- The same DSDT also declares the other SKUs' pads, each `_STA`-gated on `TPID`:
  `CIRQ1080` (`TPDE`, TPID 2) and `ELAN06FA` (`TPDF`, TPID 6), both at `0x2c` on `I2CA`.
  The scan finds `SYNA2BA6` first; a unit with another pad still answers at `0x2c` and its
  register is probed, so only the logged name would be wrong.
- **Report descriptor** (`/sys/bus/hid/devices/0018:06CB:CFD8.0001/report_descriptor`,
  694 bytes, now `akuma_hid::fixtures::SYNAPTICS_SYNA2BA6`): PTP report 3, 29-byte payload,
  5 contacts, range 1584×924, contact count and button present — the Goodix's shape. Input
  Mode is feature report 4; Surface and Button Switch share report 6, the case
  `enable_ptp_mode`'s one-write-per-report rule exists for. It fits the 1 KiB buffer.

## What a good yoga7 boot should log

```
[touchpad] SYNA2BA6 declares 0x2c on \_SB.I2CA
[touchpad] SYNA2BA6 @0x2c … on dw_i2c 0xfedc2000
[touchpad] dw_i2c v=… fs=… fifo=…
[touchpad] hid 06cb:cfd8 @0x2c reg 0x0020 rdesc=… maxin=…
[touchpad] ptp report … contacts=… range=…x… -> …
[touchpad] up: /dev/input/mouse0
```

## On the metal (2026-11-29, `b0148b0d`, grub entry 7)

```
[touchpad] SYNA2BA6 declares 0x2c on \_SB.I2CA
[touchpad] SYNA2BA6 @0x2c on dw_i2c 0xfedc2000
[touchpad] dw_i2c v=0x000000003230322a fs=135:240 (kept) fifo=128/128
[touchpad] hid 06cb:cfd8 @0x2c reg 0x0020 rdesc=694 maxin=64
[touchpad] ptp report 3 contacts=5 range=1584x924 -> 1920x1200
[touchpad] up: /dev/input/mouse0
[touchpad] polls=4096 nack=0 empty=4096 reports=0 other=0 down=0
```

Up on the first boot, 33 s to sshd. The probe got a valid descriptor at the first candidate
and register, which are the DSDT's values. Idle polling: no NACKs and no failures. A read of
`/dev/input/mouse0` returns `EAGAIN` with no finger down. The controller differs from ryzen's
(FIFO 128, not 256; counts 135:240, kept from firmware) and needed no change.

## Still open

- Hand use was reported as working as a whole. Tap-to-click and two-finger scroll were
  not checked one at a time, and nobody has tuned the gestures for this sensor's coarser
  1584×924 range.
- `/dev/input/mouse0` opens by path but `ls`/`stat` do not show it (on ryzen too; not
  part of this fix).
- If the AML says a controller other than `I2CA`, the driver still uses `0xfedc2000`;
  the `declares … on` line shows it, and `touchpad=0xMMIO:0xADDR` overrides (not the case
  on yoga7).
- The PTP decode, clickpad policy and tap limits were tuned on the Goodix; a Synaptics
  report layout is parsed from its descriptor, but the gesture feel is unverified.

## Background

- `docs/reference/subsystems/touchpad.md` — the driver as it is now.
- [`AKUMA_AMD64_TOUCHPAD_I2C_HID.md`](AKUMA_AMD64_TOUCHPAD_I2C_HID.md) — the ryzen bring-up.
- [`AKUMA_YOGA7.md`](AKUMA_YOGA7.md) — the machine.
