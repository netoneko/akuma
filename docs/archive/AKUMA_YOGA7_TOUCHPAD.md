# yoga7's touchpad never came up

**Status, 2026-11-29: fix written, host-tested and built; awaiting the metal boot.**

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
- The report-descriptor buffer went 1 KiB → 2 KiB (Synaptics PTP descriptors are larger
  than Goodix's 665 bytes; a longer one used to fail with "descriptor larger than the
  static buffers").

## What a good yoga7 boot should log

```
[touchpad] SYNA2BA6 declares 0x2c on \_SB.I2CA
[touchpad] SYNA2BA6 @0x2c … on dw_i2c 0xfedc2000
[touchpad] dw_i2c v=… fs=… fifo=…
[touchpad] hid 06cb:cfd8 @0x2c reg 0x0020 rdesc=… maxin=…
[touchpad] ptp report … contacts=… range=…x… -> …
[touchpad] up: /dev/input/mouse0
```

## Still open

- Not run on the metal yet. The address and register are the Synaptics convention and
  the AML scan; both are probed, so a wrong guess shows as `no HID descriptor: nack=…`.
- If the AML says a controller other than `I2CA`, the driver still uses `0xfedc2000`;
  the `declares … on` line shows it, and `touchpad=0xMMIO:0xADDR` overrides.
- The PTP decode, clickpad policy and tap limits were tuned on the Goodix; a Synaptics
  report layout is parsed from its descriptor, but the gesture feel is unverified.

## Background

- `docs/reference/subsystems/touchpad.md` — the driver as it is now.
- [`AKUMA_AMD64_TOUCHPAD_I2C_HID.md`](AKUMA_AMD64_TOUCHPAD_I2C_HID.md) — the ryzen bring-up.
- [`AKUMA_YOGA7.md`](AKUMA_YOGA7.md) — the machine.
