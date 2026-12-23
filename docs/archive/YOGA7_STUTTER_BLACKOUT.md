# yoga7: the panel goes dark with display stutter on (2026-12-19/20)

**Status: fixed** (kernel commit below). Machine: Lenovo Yoga 7 (Krackan Point, DCN 3.6), Akuma
entry 14, the panel on the boot firmware's framebuffer.

## Symptom

With memory self-refresh for the display allowed (`stutter=1`, which the fabric-clock work in
`POWER_EXPERIMENT_YOGA7.md` needs), the panel went black, sometimes at once, sometimes after a
while; key presses did not bring it back, the keyboard kept working (typed commands ran), and the
kernel's underflow flag stayed 0. `stutter=0` brought the picture back at once. Seen 2026-12-19
during the stutter A/B and 2026-12-20 after the fabric sweep.

## Cause

The boot firmware scans out pipe 0 with `HUBP_TTU_DISABLE` set (no urgency) and its memory never
sleeps, so it needs none. With stutter on, the display hub lets DRAM into self-refresh and, with
urgency off, never wakes it for scanout: pipe 0 stalls on one line
(`HUBPRET0_HUBPRET_READ_LINE_VALUE` constant across reads), its pixel memory then dozes
(`HUBPRET_MEM_PWR_STATUS` = 0x10), and the panel shows black.

Ruled out on the way, each tested with the user watching or with the line counter: the memory
clock switch alone (15 forced switches), the display-clock floor (200 vs 960 MHz), Linux's
memory-clock-change and retraining watermarks (all four sets were 0), Linux's
`DF_REQ_OUTSTAND`, keeping the pixel memory awake (`PIXCDC_MEM_PWR_DIS`: it stayed awake, the
pipe still froze).

## Fix

`dcn_wm=linux` now also writes Linux's pipe-0 urgency registers (`DCN_TTU_QOS_WM`,
`DCN_GLOBAL_TTU_CNTL`, `DCN_SURF0_TTU_CNTL0/1`) and clears `TTU_DISABLE`, plus the
memory-clock-change/retraining/urgent-bandwidth watermarks and `DF_REQ_OUTSTAND`
(`akuma_amdgpu::dcn36::{WM_SET_A, SCANOUT, with_ttu}`); `dcn_wm=boot` restores all of it.
`/proc/power` gains `dcn_scanout=moving|stuck` (the line counter read 4096 times), so a dark
panel shows in the data without anyone looking.

**No Linux code was used.** The values are register reads from the hardware while Pop!_OS's
amdgpu drove the same panel and mode (1920x1200, 60 Hz), through `amdgpu_regs` debugfs
(`overlays/yoga7/dcn-survey.py --range 0x4e0:0x6d0`), diffed against Akuma's dump
(`dcn_peek=`, `overlays/yoga7/dcn-peek.py`). Register names come from AMD's MIT headers in
OpenBSD's import (`THIRD_PARTY_NOTICES.md`).

## Verified

Fresh boot of entry 14, untouched: `stutter=1 dcn_scanout=moving`, FCLK 400, socket 2.72 W; then
4 x 64 MB `dd` and 15 forced memory clock switches, scanout moving throughout; the user saw the
herdr console, and the battery read 5.0-5.1 W unplugged at idle (backlight 30 %).

## Open

Only urgency was copied: Linux's other per-pipe deadline registers (prefetch, vblank, nominal
delivery) are computed for its tiled, compressed surface and were not applied. A different
mode or surface (another panel, an external display) needs its own values.

With urgency on, herdr's bars still blink under stutter (2026-12-21/22, open), and the
`dcn_underflow=` readout used here could not show an underflow (the clear bit was held at 1):
`YOGA7_STUTTER_DCFCLK_FLICKER.md`.

## Background

`POWER_EXPERIMENT_YOGA7.md` § The fabric clock and § The fabric ladder; Sol's research brief
(OpenBSD amdgpu, MIT) named `TTU_DISABLE` as the first suspect.
