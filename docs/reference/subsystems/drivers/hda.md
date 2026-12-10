# HD Audio (amd64: Intel and AMD controllers)

Source: `crates/akuma-hda` (pure, host-tested, `forbid(unsafe_code)`),
`crates/akuma-drivers-amd64/src/hda.rs` (registers, DMA memory, the `/dev/dsp` backend),
`crates/akuma-virtio-sound/src/lib.rs` (`hda_backend`: the one dispatch point).
Bring-up history and the failed first attempt: the runbook
[`../../../archive/AKUMA_AMD64_HDA_AUDIO_BRIEF.md`](../../../archive/AKUMA_AMD64_HDA_AUDIO_BRIEF.md).

> **Stability: B.** Rewritten 2026-09-30 against the specification. Verified
> sample-for-sample under QEMU's emulated controller, and **heard** on the
> trashcan's ALC662 (front headphone jack) the same day: a 3 s test tone and the
> 3-minute `tokyo_rider` track both play cleanly. AMD (yoga7's ALC287 speakers)
> heard 2026-12-09 through `wavplay`, `aplay`, `speaker-test` and mpv. The clean-room OSS layer
> (below) heard there 2026-12-10: a whole 11-minute video under `kiosk-mpv`.

## Shape

```
OSS program ─ write/ioctl/poll ─► syscall glue ─► akuma_virtio_sound::oss ── akuma-oss
                                                       │
                                  hda_backend::Ops.{write_step,progress,...}
                                                       │
                                  Hda::write / observe / drain_step
                                  to_s16_stereo() + akuma-hda::stream
                                  256 KiB ring (32 × 8 KiB) ── SD0 ── DAC ── pin
```

`/dev/dsp` and HDA exist only in a kernel built with `--features sound`.

### OSS playback

`crates/akuma-oss` owns the OSS wire ABI, bounded buffer geometry and
application-byte accounting. `akuma-virtio-sound::oss` owns the fixed device state;
`akuma-syscalls-glue` serves the ioctl, open, stack-buffered write and readiness paths.
The amd64 backend implements the extended `hda_backend::Ops`. The AArch64
virtio-snd backend retains its existing three parameter ioctls and blocking PCM path.

Supported ioctls: `RESET`/`HALT`, `SYNC`, `SPEED`, `STEREO`, `SETFMT`, `CHANNELS`,
`GETBLKSIZE`, `POST`, `SETFRAGMENT`, `GETFMTS`, `GETOSPACE`, `NONBLOCK`, `GETCAPS`,
`GETTRIGGER`, `SETTRIGGER`, `GETOPTR`, `GETODELAY`, `SOUND_PCM_READ_RATE/BITS/CHANNELS`,
and `OSS_GETVERSION`. Unknown OSS requests return `ENOTTY`. There is no recording,
mmap, duplex, mixer, or independent multi-stream mixing capability.

* Geometry is in application bytes. SETFRAGMENT is a bounded hint; queries report
  the accepted geometry. A late/repeated valid hint leaves the active geometry alone.
* U8, S16_LE, S24_LE (LSB-aligned in a 32-bit word), and S32_LE accept mono/stereo;
  DMA always receives S16 stereo. The OSS S32 code is `0x1000`.
* GETOSPACE reports immediately writable bytes and whole writable fragments.
  GETODELAY reports queued application bytes; it does not measure the analog DAC
  pipeline. GETOPTR excludes underrun/tail silence, wraps bytes at 2^32, reports a
  pointer modulo logical buffer capacity, and consumes fragment transitions only
  after successful copyout.
* O_NONBLOCK, FIONBIO and NONBLOCK are honored. A full queue gives a short write
  or EAGAIN; blocking writes yield with every sound lock dropped and honor signals.
  Split PCM frames persist across writes in an eight-byte staging buffer.
* poll/select/epoll report writable when a whole logical fragment fits. The
  existing timed poll backstop observes DMA progress without an IRQ wakeup.
  A full/short write re-arms EPOLLOUT using the existing write-blocked helper,
  even if DMA frees space before the next edge-triggered readiness scan.
* Normal writes start at one logical fragment. Disabling the output trigger
  before writing permits prefill; re-enabling starts queued audio immediately.
  As in the OSS manual, SETTRIGGER is not a pause/resume API after playback starts.
  Once data is submitted with output enabled, disabling has no effect until SYNC
  or RESET; a second opener cannot inhibit restart of the shared active stream.
  POST explicitly starts queued audio; RESET immediately discards it.
* SYNC and close drain in individual backend steps, including the existing 100 ms
  hardware tail padding. Writes see backpressure during drain. An interrupted
  SYNC resets the queue and returns EINTR, releasing that backpressure.
  Drain enables output in both OSS state and HDA before submitting partial frames,
  and leaves automatic playback enabled for surviving writers after completion.
  RESET cancels both drain states and restores enabled output immediately.
* Opens share one physical stream. Opening during playback does not reset it;
  identical parameter negotiations remain valid. Changing active parameters is
  rejected; RESET permits fresh negotiation. Closing any descriptor drains that
  shared stream. This is not a per-open mixer and does not advertise MULTI.

The clean-room scope, source inventory and validation record are in
[`OSS_CLEANROOM_REWRITE.md`](../../../archive/OSS_CLEANROOM_REWRITE.md).

### OSS for ALSA programs

ALSA programs (mpv, Chromium, `aplay`) reach `/dev/dsp` through alsa-plugins' `oss` PCM. The yoga7 overlay's
`/etc/asound.conf` makes the default PCM a `plug` (48 kHz, S16, stereo) over it, so any rate, format and channel count
is converted in userspace; `alsa-plugins-oss` and `alsa-utils` are installed on p5 with `apk.static`. Running these
programs and observing them is fine; their source (LGPL) is not read for Akuma's code (`CLAUDE.md`).

* **The plugin offers only power-of-two periods, and a request just off that grid fails.** `snd_pcm_set_params`
  reports `Unable to set period time N for PLAYBACK: Invalid argument`: `aplay -B 42652` and `-F 10663` fail, while
  `-B 42666` (2048 frames at 48 kHz), 40000 and 50000 pass. The refinement makes no ioctl, and changing the device's
  probe answers (`GETCAPS`, `GETFMTS`, `CHANNELS`) does not change the outcome, so the kernel cannot fix it. Chromium
  derives its latency from the stream, so only some streams come out silent (`PcmSetParams: default, Invalid argument`
  in its log). `CHROMIUM_FLAGS=--audio-buffer-size=1024` moves the request.
* `alsamixer` finds no card: there is no ALSA ctl or `/dev/mixer` (FUTURE_WORK F13).
* To see what a program asks of the device, preload a small `ioctl` logger (`LD_PRELOAD`, built with p5's gcc)
  that prints every `'P'`-group request with its argument and result (p5 has no strace).

Record: [`OSS_CLEANROOM_REWRITE.md`](../../../archive/OSS_CLEANROOM_REWRITE.md) § On yoga7.

### Locking

`HDA` (a plain spinlock) is held for **one step** of a `/dev/dsp` operation, never
across a wait: `Hda::write`, `push_silence` and `drain_step` return when the ring is
full, and `dsp_write`/`drain` call `pause()` with the lock dropped. Control ioctls
reach `HDA.lock()` holding the BKL, so a holder that yields wedges every core
([SOUND_DSP_LOCK_HELD_ACROSS_YIELD](../../../archive/SOUND_DSP_LOCK_HELD_ACROSS_YIELD.md)).
Readiness and accounting take the device lock and then HDA for one bounded
observation. The lock order is always OSS state -> HDA; neither is held across a yield.

### Controllers and codecs

* `akuma_hda::controller::family`: Intel (`8086`, TCSEL/DEVC snoop path) and AMD
  (`1022`, snoop bit at config `0x42`). GPU HDMI functions (`1002`, `10de`) are
  skipped; the first matching function is used.
* `akuma_hda::quirks::PIN_OVERRIDES`: per-board pin configs keyed on codec vendor
  and AFG subsystem id (`F20`), for pins firmware marks N/A that the board wires
  (yoga7's ALC287 bass speakers, pin `0x17`). The boot log prints `pin overrides N`.
* A DAC without 44.1 kHz starts at 48 kHz.

The registered backend adds non-waiting submission, progress, trigger, reset,
parameter query and drain-step callbacks. Legacy `play` and the virtio-snd path
remain available. There is no architecture conditional inside the OSS logic.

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
  the next stream setup. Rate negotiation selects the nearest converter-supported
  rate. Parameter setters do not yield or drain while holding an audio lock.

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
# yoga7 p5: /root/snd/tone48.wav, /root/video-test/bbb-1080-audio.mp4 (30 s with sound),
# /root/khorne-berserker.mp4 (11 min with sound). mpv's log: `AO: [alsa] 48000Hz` and
# `STAT ... drop=0`; Chromium: its audio thread holds /dev/dsp (`ls -l /proc/*/fd | grep dsp`).
```

## Background

* [`../../../archive/AKUMA_AMD64_STREAMLINING.md`](../../../archive/AKUMA_AMD64_STREAMLINING.md)
* [`../../../archive/SOUND_YOGA7_ALSA_AND_PI_FUTEXES.md`](../../../archive/SOUND_YOGA7_ALSA_AND_PI_FUTEXES.md) — AMD HDA, the ALC287, OSS for ALSA
* Intel High Definition Audio Specification 1.0a §3.3 (registers), §4.3–4.5
  (reset, CORB, RIRB), §7 (verbs).
