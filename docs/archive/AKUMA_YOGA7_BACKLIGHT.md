# yoga7: a real backlight lever and the brightness keys

2026-11-29. Status: **written and host-tested, not yet run on the metal.**

## Background

`powersaved` (`docs/reference/subsystems/power.md`) dimmed yoga7's screen by scaling the
framebuffer console's colours (`dim=`). The panel's backlight stayed at whatever the firmware
left it, so no power was saved, and the brightness keys did nothing. This change gives the
kernel the panel's own luminance as the lever, and the keys.

## What was measured (under Pop, Linux `amdgpu`)

Machine: Lenovo Yoga Slim 7 14AGP11, Radeon 840M `1002:1902` (DCN 3.6), eDP panel.

- `/sys/class/backlight/amdgpu_bl1`: `max_brightness` 400000. `actual_brightness` matches
  DPCD `0x734..0x736` read over `/dev/drm_dp_aux0` (`300000` requested gives `273576`, read
  back as `a8 2c 04`; the max reads `04 fc 05` = 392196). The units are millinits: eDP 1.5
  luminance control.
- DPCD: `0x000`=`14`, `0x700`=`05`, `0x701`=`9b`, `0x702`=`86` (bit 1: brightness over AUX),
  `0x720`=`00`, `0x721`=`01`.
- The driver's own `amdgpu_dm:amdgpu_dc_{rreg,wreg}` tracepoints, recorded while setting the
  brightness and while reading one DPCD byte, give the AUX engine's register sequence. AUX
  instance 0 sits at BAR5 dwords `0x5410..0x5416`. The level is **one native AUX write of six
  bytes at DPCD `0x320`**: the luminance in mnits as 24-bit little-endian, then `00 32 00`. The
  field-by-field decode is in `crates/akuma-dcn-aux/src/lib.rs`. Its tests replay both captured
  transactions and match every write.
- The DSDT gives the keys. `EC0` is `PNP0C09` at IO `0x62`/`0x66`. `_Q11` does
  `Notify(^^^GPPA.VGA.LCD, 0x87)` (brightness down), `_Q12` does `0x86` (up), and `_Q15`
  notifies `LID0`. FADT: `SMI_CMD` `0xB0`, `ACPI_ENABLE` `0xA0`, `PM1a_CNT` `0x404`.

No driver source was read. The facts are register traces, the DPCD bytes, the ACPI tables,
and the ACPI 6.x specification for the EC protocol and the `0x86`/`0x87` notification values.

## What was built

| Piece | Where |
|---|---|
| AUX engine over a register bus, DPCD constants, luminance encoding | `crates/akuma-dcn-aux` (new, `forbid(unsafe)`, host-tested against the capture) |
| User level × dim, square-law percent ↔ millinits, key ladder | `akuma_power::backlight` |
| EC status bits, `QR_EC`, DSDT `_Qxx` → event scan, `PNP0C09` port check | `akuma_power::ecq` |
| `backlight=<pct>` on `/dev/power` | `akuma_power::ctl::Ctl::Backlight`, `render::render_backlight` |
| EC ports `0x62`/`0x66`, FADT mode switch `0xB0`/`0x404` | `akuma_port::{ACPI_EC, ACPI_MODE}` |
| FADT `SMI_CMD`/`ACPI_ENABLE`/`PM1a_CNT` | `akuma_ryzen_amd64::acpi::acpi_mode` |
| `Backlight` and `PlatformEvents` class slots | `crates/akuma-kernel-amd64/src/drivers.rs` |
| Level policy: `dim=` scales the backlight when one is up | `crates/akuma-kernel-amd64/src/power.rs` |
| Drivers (`backlight`, `ec` features, in `all`) | `crates/akuma-drivers-amd64/src/{backlight,ec}.rs` |
| `powersaved` enabled on yoga7 | `overlays/yoga7/rootfs/etc/herd/enabled/powersave.conf` |

The probe writes nothing. It reads the luminance the firmware left and adopts it as the user's
level. The first write comes from a key, `backlight=` or `dim=`.

## Unknowns the first boot answers

The log lines are `[backlight] regs …`, `[backlight] dpcd …`, `[ec] queries: …` and
`[ec] firmware is in … mode`.

1. **Is AUX engine 0 left enabled, and free, under Akuma?** Linux's display firmware (DMUB)
   was loaded during the capture; Akuma never loads it. The driver refuses a disabled engine,
   and arbitration times out if firmware holds it. `ips_req`/`ips_ack` are logged for
   comparison with Linux's `0x36b6` = `0x000900c6`, `0x36a3` = `0x18b`.
2. **Does the panel accept `0x320` with the backlight mode GOP left?** `0x721` is logged
   (Linux had `01`).
3. **Does the EC raise `SCI_EVT` while the firmware is in legacy mode?** If the log says legacy
   and the keys do nothing, boot with `ec=acpi`.
4. **Does the square-law curve match the eye?** `Range::YOGA7` floors at 2 nits.

## Verify (the user's step)

1. `arm.sh 7` on yoga7 (the kernel and rootfs are already on the ESP and p5).
2. `dmesg | grep -E '\[backlight\]|\[ec\]'`: the panel's DPCD line, `eDP AUX luminance … = N%`,
   and the query map `up=_Q12 down=_Q11 lid=_Q15`.
3. `cat /proc/power`: a `backlight=N` line.
4. Press brightness up/down: the panel changes, and `backlight=` steps through
   `1 3 5 10 20 … 100`.
5. `echo backlight=20 > /dev/power`: the panel dims. Then `echo backlight=100 > /dev/power`.
6. Leave it idle for 60 s: `powersaved` writes `dim=60` and the panel itself dims
   (`/var/log/herd/powersaved.log`). Touch a key and it returns.
7. If a step fails: `backlight=off` / `ec=off` on the GRUB line disables each driver.
