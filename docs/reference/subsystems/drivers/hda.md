# HD Audio (amd64: Intel and AMD controllers)

Source: `crates/akuma-hda` (pure, host-tested, `forbid(unsafe_code)`),
`crates/akuma-kernel-amd64/src/hda.rs` (registers, DMA memory, the `/dev/dsp` backend),
`crates/akuma-virtio/src/audio.rs` (`hda_backend`: the one dispatch point).
Bring-up history and the failed first attempt: the runbook
[`../../../archive/AKUMA_AMD64_HDA_AUDIO_BRIEF.md`](../../../archive/AKUMA_AMD64_HDA_AUDIO_BRIEF.md).

> **Stability: B.** Rewritten 2026-09-30 against the specification. Verified
> sample-for-sample under QEMU's emulated controller, and **heard** on the
> trashcan's ALC662 (front headphone jack) the same day: a 3 s test tone and the
> 3-minute `tokyo_rider` track both play cleanly. AMD (yoga7's ALC287 speakers)
> heard 2026-12-09 through `wavplay`, `aplay`, `speaker-test` and mpv.

## Shape

```
wavplay ─ write(2) ─► glue fs.rs ─► audio::play ─► hda_backend::Ops.write
                                                     │
                       hda.rs: Hda::write ───────────┘
                         to_s16_stereo()   akuma-hda::stream   (U8/S16/S24/S32, mono/stereo -> S16 stereo)
                         256 KiB ring (32 × 8 KiB) ── BDL ── SD0 DMA ──► DAC ──► pin
```

`/dev/dsp` and HDA exist only in a kernel built with `--features sound`.

### ALSA programs

The OSS layer that alsa-plugins' `oss` PCM needs beyond `write` and the format, rate and
channel ioctls (removed from this branch 2026-12-10: it was written after reading alsa-plugins' LGPL source; a clean-room rewrite replaces it).

### Locking

`HDA` (a plain spinlock) is held for **one step** of a `/dev/dsp` operation, never
across a wait: `Hda::write`, `push_silence` and `drain_step` return when the ring is
full, and `dsp_write`/`drain` call `pause()` with the lock dropped. Control ioctls
reach `HDA.lock()` holding the BKL, so a holder that yields wedges every core
([SOUND_DSP_LOCK_HELD_ACROSS_YIELD](../../../archive/SOUND_DSP_LOCK_HELD_ACROSS_YIELD.md)).
Readiness and accounting (`played_frames`, `free_frames`) use `try_lock` with the
published atomics as fallback.

### Controllers and codecs

* `akuma_hda::controller::family`: Intel (`8086`, TCSEL/DEVC snoop path) and AMD
  (`1022`, snoop bit at config `0x42`). GPU HDMI functions (`1002`, `10de`) are
  skipped; the first matching function is used.
* `akuma_hda::quirks::PIN_OVERRIDES`: per-board pin configs keyed on codec vendor
  and AFG subsystem id (`F20`), for pins firmware marks N/A that the board wires
  (yoga7's ALC287 bass speakers, pin `0x17`). The boot log prints `pin overrides N`.
* A DAC without 44.1 kHz starts at 48 kHz.

One seam, six functions (`is_available`, `play`, `stop`, `set_rate`,
`set_format_oss`, `set_channels`); `audio.rs` dispatches to the registered
backend if there is one and to virtio-snd otherwise. There is no `cfg` inside
either driver.

## What the crate decides (and tests)

* `verb` — every verb word is a function of its fields. **The NID is bits
  27:20.** The first bring-up hand-wrote hex literals with it one nibble high
  (`0x0220_2011` is "verb 0 to widget 0x22"), so it configured a widget that
  does not exist and read back that widget's zeros as success.
* `codec` — `discover` reads the widget graph through a `VerbBus`;
  `find_path` walks connection lists from an output pin to a DAC;
  `path_verbs` powers every node on the route, selects connections, and
  **unmutes every amplifier on it** (a muted mixer input is silence with every
  readable register looking healthy); `stream_verbs` binds a DAC to a tag/format.
* `stream` — the format word, PCM conversion, BDL entries, and `PlayRing`
  (write/consume accounting from `LPIB`).

## Register facts that cost the first attempt weeks

| register | offset | note |
|---|---|---|
| `GCAP` | 0x00 | `OSS[15:12] ISS[11:8] BSS[7:3] NSDO[2:1] 64OK[0]` |
| CORB / RIRB | 0x40–0x5E | RIRB is **not** at 0x70; `CORBCTL` RUN is bit 1 |
| `SDnCTL` | +0x00 (3 bytes) | SRST bit 0, RUN bit 1, **tag bits 23:20** |
| `SDnSTS` | +0x03 | write-1-to-clear; do not write it as part of a 32-bit CTL write |
| `SDnLPIB` | +0x04 | |
| `SDnCBL` | +0x08 | |
| `SDnLVI` | +0x0C | the old code used +0x10 (`FIFOS`, read-only) |
| `SDnFMT` | +0x12 | the old code used +0x14 (reserved) |
| `SDnBDPL/U` | +0x18 / +0x1C | |
| output SD 0 | `0x80 + 0x20 × GCAP.ISS` | 0x100 on the 8-series (ISS = 4) |

* **Aligned, exact-width MMIO only.** A halfword read straddling a dword returns
  `0xff` on real decoders; that produced `version=255.0` for three boots.
* **CRST is software-driven** (write 0, poll 0, write 1, poll 1) — it does not
  self-clear.
* **Never cycle PCI D3→D0 on a healthy controller**; it wedges (all-`0xff`).
* Pin VREF is `[2:0]` of `SET_PIN_WIDGET_CONTROL`; verb `0x701` is *connection
  select*.

## The bug that kept the metal silent for days: no-snoop

Firmware left **`DEVC` (PCI config 0x78) bit 11, no-snoop enable, set**
(`devc 0x0800` in the boot log). With it set, controller DMA does not snoop the
CPU caches, so a ring the CPU had just filled was read from stale RAM: the
stream ran, the codec was bound and unmuted, every register read back correctly,
and the DAC was fed zeros. The first attempt saw it as "`LPIB` frozen /
unimplemented on this silicon"; it was the DMA engine not getting real data.

Linux's `azx_init_pci` clears it, and clears `TCSEL` (config 0x44, `[2:0]`,
route all traffic through traffic class 0). `init` does both and prints the
before/after values (`[HDA] pci tcsel .. devc ..`). The driver also flushes
(`clflush`) every span it writes for the device to read, and the span the device
writes for it to read (RIRB, position buffer), so ordering does not depend on
the snoop bit. **If a future machine is silent with a healthy-looking stream,
read that `[HDA] pci` line first.**

## Behaviour

* `init(selftest)` runs at boot (multiboot2 path unconditionally, PVH path with
  the `pci` flag). Best-effort: any failure prints one line and boots without
  sound. Every wait is bounded.
* Transport: CORB/RIRB; falls back to the immediate command registers if the
  rings do not answer. Unsolicited RIRB entries are skipped.
* Every connected output pin (headphone, line-out, speaker) is routed to a DAC
  and enabled; DACs share stream tag 1. The DAC amp is set to a percentage of
  its 0 dB step: 64 % for a jack (`DAC_PCT`, the level Linux left the trashcan at
  when its headphones were audible), 85 % for built-in speakers
  (`SPEAKER_DAC_PCT`, about -10 dB on yoga7's ALC287). The level is fixed at
  boot: there is no mixer (FUTURE_WORK F13); per-program volume (a player's own
  slider) works, being software.
* Position comes from `LPIB`; if that has not moved 60 ms after `RUN` the
  driver moves to the DMA position buffer (`DPLBASE`, enabled at init), then to
  the clock. The boot log names the switch.
* The state dump (`[HDA] state after init`) prints, for every DAC, mixer and
  output pin: power, stream/format, pin control, EAPD, jack presence
  (`sense=0x80000000` means a plug is in), connection select, and every amp
  (`80` = muted, `00` = unmuted at gain 0). Read it before suspecting anything
  Realtek-specific.
* `write` blocks (yielding) while the ring is full. Underrun (the hardware caught
  up with the writer) or a missed lap stops and restarts the stream cleanly.
  If `LPIB` does not advance within 60 ms of `RUN`, playback is paced by the
  TSC instead (logged once).
* **The ring is cyclic and free-running**: the hardware never stops on its own.
  A player killed mid-song (Ctrl-C) never reaches `close`, and until 2026-09-30
  the controller kept replaying the last ~370 ms until the next open ("it
  jitters and keeps going"). Fixed at the root: `release_fd_entry` in
  `akuma-exec` has a `FileDescriptor::DevDsp` arm calling
  `ExecRuntime::dsp_close` (`= akuma_virtio::audio::stop` on both kernels), so
  the stream stops however the descriptor dies. Consumed ring spans are also
  zeroed as they are observed, so a stall between writes plays silence rather
  than stale audio.
* `close` (`stop`) appends 100 ms of silence, waits for the ring to drain and
  stops the stream — the position register runs ahead of the converter, and
  stopping at the last real sample truncates the tail.
* Parameters (`SNDCTL_DSP_SPEED/SETFMT/CHANNELS`) are stored and take effect on
  the next stream setup; the first bring-up accepted them and ignored them.

## Verify

```sh
# host tests (pure half)
cargo test -p akuma-hda --target $(rustc -vV | grep '^host:' | cut -d' ' -f2)

# QEMU, objective: the WAV backend records what the driver played
qemu-system-x86_64 -M q35 -cpu max -m 1024 -kernel target/x86_64-unknown-none/release/akuma \
  -append "pci hdatest skiptests" -audiodev wav,id=a0,path=hda.wav \
  -device intel-hda -device hda-output,audiodev=a0 -serial file:hda.log -display none -no-reboot
# hda.log: "[HDA] ready (/dev/dsp)", then the recorded tone matches the generated
# triangle wave sample-for-sample (44 100 frames, 0 mismatches).

# metal: boot with `hdatest` on the kernel command line, or `wavplay file.wav`
# ALSA (yoga7 overlay: /etc/asound.conf, alsa-plugins-oss, alsa-utils):
aplay tone.wav; speaker-test -c 2 -r 48000 -t sine -l 1; kiosk-mpv clip.mp4
```

## Background

* [`../../../archive/AKUMA_AMD64_STREAMLINING.md`](../../../archive/AKUMA_AMD64_STREAMLINING.md)
* [`../../../archive/SOUND_YOGA7_ALSA_AND_PI_FUTEXES.md`](../../../archive/SOUND_YOGA7_ALSA_AND_PI_FUTEXES.md) — AMD HDA, the ALC287, OSS for ALSA
* Intel High Definition Audio Specification 1.0a §3.3 (registers), §4.3–4.5
  (reset, CORB, RIRB), §7 (verbs).
