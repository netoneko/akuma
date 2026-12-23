# yoga7: herdr's bars blink with display stutter on (2026-12-21/22)

**Status: open (cosmetic).** Stutter is off by default, which costs no measured power (§ Stutter is
not needed). The underflow readout that hid the evidence is fixed. Machine: Lenovo Yoga 7 (Krackan Point, DCN 3.6), everyday entry 0 (all 12 threads, `bt`),
herd's `display-power` and `powersaved policy=trial`, kernel `01b5078c` (which has the pipe-0
urgency fix from `YOGA7_STUTTER_BLACKOUT.md`).

## Symptom

With `stutter=1`, herdr's top bar blinks, and the vertical pane borders lose whole segments and
blink row-band by row-band (a "stripe pattern"). The screen flickers generally. Text mostly
survives. The panel does not go dark and the scanout keeps moving (`dcn_scanout=moving`).
`stutter=0` brings a clean picture back at once (user, at the panel, 2026-12-22).

## What was ruled out (2026-12-22, live, the user watching)

| Change, stutter on | Result |
|---|---|
| Display-clock floor 960 MHz instead of the 400 this boot got (`dcfclk_min=960`) | still flickers |
| Fabric ceiling open, FCLK 2000 (`powersaved` stopped, `fclk_max=2000`) | still flickers |
| DCFCLK deep sleep forbidden (`DRAM_STATE_CNTL` `0x20021000`) | still flickers |
| Linux's `HUBP_UNBOUNDED_REQ_MODE` (pipe 0 `DCHUBP_CNTL` bit 10) set | "less", then "worse"; reverted |

So it is stutter itself, not the fabric clock, the fabric switches or the display-clock floor.
The first theory (written up on 2026-12-21: the floor came back as 400 MHz instead of the clean
runs' 960) was wrong.

## Stutter is not needed for the power saving (2026-12-22)

The interim fix shipped `dcfclk_min=960` with stutter off, and the battery read **9.97 W**: FCLK /
MEMCLK 2000/1000, socket 6.1 W, while powersaved asked for a 400 ceiling. The user pointed out that
stutter off had idled near 5 W before. The start of this session had recorded exactly that
(`stutter=0`, floor 400, FCLK 937, socket 4.26 W). Live, with stutter still off, `dcfclk_min=200`
put FCLK/MEMCLK at 400/400 and the socket at **2.73 W**.

So **the display-clock floor is the power knob, and stutter is not one**. A 960 floor pins the
fabric at the top. `POWER_EXPERIMENT_YOGA7.md` § The fabric clock lists stutter as step 1 of three;
stutter off with the floor at 200 reaches the same clocks, so that step is unnecessary. In the
earlier runs the floor "read back as 960" while FCLK sat at 400. That reading is either the
firmware's answer and not the floor it applies, or it depended on state not recorded; it is
unexplained. `display-power` now sends `dcn_wm=linux` and `dcfclk_min=200`, with no stutter. The
flicker is cosmetic only: stutter's own saving (the earlier battery-side A/B, about 0.6 W at the
top clocks) is not measured at 400/400.

## The underflow readout was blind

`/proc/power`'s `dcn_underflow=` read 0 throughout, which first looked like "no underflow". Two
bugs:

- `HUBP_UNDERFLOW_STATUS` is bits 28-30 (`0x70000000` in `dcn_3_6_0_sh_mask.h`); Akuma tested only
  bit 28.
- `clear_underflow` wrote `HUBP_UNDERFLOW_CLEAR` (bit 31) as 1 and never back to 0. Pipe 0 read
  `0x800e0000`, with the clear still set, which holds the status at 0. Under Pop it reads
  `0x000e0400`.

With the clear released by hand (`dcn_poke=5f3:000e0000`), the status read `0x3` once after
the deep-sleep experiment, then stayed 0 for 20 s of 1 s samples while the panel was flickering.
So underflow happens, but not on every blink. Fixed: the clear is now a pulse (1, then 0) and
the whole three-bit field counts (`akuma_amdgpu::dcn36::HUBP_UNDERFLOW_STATUS`, test
`underflow_is_the_three_bit_field_not_the_clear_bit`).

## Leads

What the pipe still runs on from the boot firmware, while Linux's arbiter watermarks and urgency
assume Linux's own setup:

- **DET/compressed-buffer split** (`DCHUBBUB_DET0..3_CTRL`, `DCHUBBUB_COMPBUF_CTRL`, segment 2
  `0x4ba..0x4be`). Never compared with Pop: it lies below `dcn36::PEEK_RANGE` (`0x4e0..`). With the
  three spare pipes powered, the firmware may have given pipe 0 a quarter of the DET, which is
  much less buffer than the self-refresh watermarks assume. Linux's unbounded-request bit belongs
  to its own DET/compbuf allocation, which would explain why setting it alone made things worse.
- **Pipe 0's request and deadline registers** (`DCHUBP_REQ_SIZE_CONFIG` `0x5f1`, `PREFETCH_SETTINGS`,
  `VBLANK_PARAMETERS_*`, `NOM_PARAMETERS_*`, `PER_LINE_DELIVERY*`, `0x643..0x65a`). In range, but
  left alone in the blackout fix as Linux computes them for a tiled, compressed surface.
- **`DCHUBBUB_ARB_DF_REQ_OUTSTAND`** at Linux's `0x0283fd00` against the firmware's `0x00040100`:
  Linux's outstanding-request limit applied to the firmware's request shape.

**Next step:** one Pop boot to dump `0x4b0..0x6d0` (extend `PEEK_RANGE` down to `0x4b0` so
Akuma's side can be read too), then diff the DET/compbuf and pipe-0 request registers.
`overlays/yoga7/dcn-peek.py` and `dcn-survey.py --range` already print in matching formats. Then
A/B one register group at a time with stutter on and someone at the panel. Now that the readout is
fixed, `dcn_underflow=` and powersaved's `[powersaved] display underflow:` line can be trusted.

## Background

`YOGA7_STUTTER_BLACKOUT.md` (the dark panel, pipe 0 urgency), `POWER_EXPERIMENT_YOGA7.md` § The
fabric clock and § The fabric ladder. Register names and fields: AMD's MIT `dcn_3_6_0_offset.h` /
`dcn_3_6_0_sh_mask.h` in OpenBSD's import (`THIRD_PARTY_NOTICES.md`).
