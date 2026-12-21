# yoga7: herdr's bars blink with display stutter on (2026-12-21)

**Status: candidate fix staged, not yet verified on metal.** Machine: Lenovo Yoga 7 (Krackan
Point, DCN 3.6), everyday entry 0 (all 12 threads, `bt`), herd's `display-power` and `powersaved
policy=trial` enabled, kernel `01b5078c`. Follows `YOGA7_STUTTER_BLACKOUT.md`, whose fix (pipe 0
urgency) is in this kernel.

## Symptom

With `stutter=1`, herdr's top bar blinks, and the vertical pane borders blink too, row by row, so
they look striped; the screen flickers generally. Seen by the user at the panel. `stutter=0`
(written by hand to `/dev/power`) stops it. The panel does not go dark and the scanout keeps
moving (`dcn_scanout=moving`), unlike the blackout.

## What differs from the clean runs

Every run where the screen stayed clean with stutter on (`POWER_EXPERIMENT_YOGA7.md` § The fabric
clock, `YOGA7_STUTTER_BLACKOUT.md` § Verified, entry 14) recorded the display-clock floor
reading back as **960 MHz**: the firmware rounds `SetHardMinDcfclkByFreq(200)` to a level of its
own, and the docs called that "the firmware's clamp".

On this boot the same message got back **400** (`smu d:0x7 arg 0xc8 -> ok 0x190`). It went
out after powersaved's first lap had already sent a fabric ceiling (`smu p:0x1e arg 0x4b0`, 1200
MHz), so the level the firmware rounds to depends on the fabric state when the message lands, and
herd starts `display-power` and `powersave` together.

The candidate cause, then, is a display hub clock (DCFCLK) of 400 MHz, under half of what the
copied watermarks were validated at. The arbiter's self-refresh and urgency watermarks are
amdgpu's values for this panel mode, read off the hardware under Pop. The per-pipe deadline
registers (prefetch, vblank, nominal delivery) are still the boot firmware's. With the hub at
400 MHz, pipe 0 may not refill fast enough after DRAM leaves self-refresh, and a line that misses
its data shows as a dropout. Bright, wide content (the bar, the borders) shows that most.

**Not measured:** `dcn_underflow` while it blinked. The flag is sticky but cleared by every
`stutter=` write, and the user's `stutter=0` cleared it before anyone read it. The user declined a
live A/B on 2026-12-21 (the box was in use).

## Candidate fix

- `/etc/yoga7/display-power` asks for `dcfclk_min=960` instead of 200: the floor every clean run
  and every recorded number had (FCLK 400 / socket 2.70 W were measured with the floor at 960), so
  it costs nothing against the documented power.
- `powersaved` prints `[powersaved] display underflow: stutter=… fclk_max=… dcfclk_min=…` once
  each time `dcn_underflow` rises, so the next blink is in the log with its clocks.

## To verify on metal

Live, no reboot, with someone watching herdr:

```sh
echo dcfclk_min=960 > /dev/power      # /proc/power should read dcfclk_min=960
echo stutter=1 > /dev/power           # clears dcn_underflow
# watch herdr for a few minutes, with some typing and the 10 s status refresh
grep -E 'stutter|dcfclk_min|fclk_max|dcn_underflow|dcn_scanout|smu_metrics' /proc/power
```

Then the A side, to confirm the cause: `dcfclk_min=200`. If the firmware answers 400 the blinking
should return, with `dcn_underflow=1`. If 960 still blinks, the floor was not the cause, and the
next suspects are the fabric switches the ladder makes (400 <-> 1000 <-> 1200; pin `fclk_max=400`
with powersaved stopped to separate them) and the per-pipe deadlines.

## Background

`YOGA7_STUTTER_BLACKOUT.md` (the dark panel, pipe 0 urgency), `POWER_EXPERIMENT_YOGA7.md` § The
fabric clock and § The fabric ladder.
