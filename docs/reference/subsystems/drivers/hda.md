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
> (below) heard there 2026-12-10: a whole 11-minute video under `kiosk-mpv`. Capture (input stream 0) verified
> under QEMU 2026-12-24 ([`microphone.md`](microphone.md)); yoga7's microphone is not on this codec.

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

### OSS playback and software mixing

`akuma-oss` owns the wire ABI, geometry and application-byte counters;
`akuma-vmix` owns eight fixed virtual channels and linear rate conversion;
`akuma-virtio-sound::oss` serializes their non-waiting backend steps.
Each HDA open of `/dev/dsp` or `/dev/audio` gets its own generation-tagged channel.
The ninth concurrent open returns `EBUSY`. Dup/fork share the original channel;
independent opens have independent parameters, queues, triggers and counters.
AArch64 virtio-snd retains its existing single-stream behavior and three parameter
ioctls, and has no software mixer node.

The physical HDA stream always uses **48 kHz, S16_LE, stereo**. Each virtual
channel accepts U8, S16_LE, S24_LE (low 24 bits of a 32-bit word), or S32_LE
(`0x1000`), mono/stereo, and exact rates from 8,000 through 192,000 Hz.
Positive rates outside this range negotiate the nearest endpoint; zero queries the current rate.
Mono is duplicated into stereo. A rational phase accumulator interpolates
linearly and persists across writes and mix calls. There is no anti-alias
low-pass filter for downsampling; applications needing that filtering can
convert before writing. The mixer sums in wide integers and saturates once.
No other channel is restarted or reset when a channel joins or leaves.

Supported playback ioctls: `RESET`/`HALT`, `SYNC`, `SPEED`, `STEREO`, `SETFMT`,
`CHANNELS`, `GETBLKSIZE`, `POST`, `SETFRAGMENT`, `GETFMTS`, `GETOSPACE`, `NONBLOCK`,
`GETCAPS`, `GETTRIGGER`, `SETTRIGGER`, `GETOPTR`, `GETODELAY`,
`SOUND_PCM_READ_RATE/BITS/CHANNELS`, `GETPLAYVOL`, `SETPLAYVOL`, `OSS_GETVERSION`.
Unknown requests return `ENOTTY`; mmap is not advertised. Capture (`DSP_CAP_INPUT`, `DSP_CAP_DUPLEX`) is advertised
when the codec has a microphone or line in that an ADC reaches: input stream 0, `read`/`POLLIN`/`GETISPACE`/`GETIPTR`.
See [`microphone.md`](microphone.md).

**Output tap (`akuma_oss::TAP`, `_IO('P', 0xa0)`).** One `/dev/dsp` open may take the mixed
output: after the ioctl the mixer stops feeding HDA and writes its 48 kHz S16_LE stereo mix into
a 2048-frame ring that the tapping fd reads with `read()` (`poll` reports `POLLIN`; `O_NONBLOCK`
gives `EAGAIN`). The mixer clock is paced by what the tap consumes, and is rebased on every
switch so channels see no jump in their counters. A second tap is `EBUSY`. Closing the tapping
fd gives the output back to the card. The `bt` daemon uses it to play every `/dev/dsp` program
on Bluetooth headphones (`userspace/bt/README.md`). Lock order: VMIX, then TAP, then HDA.

* Each channel has a 32 KiB raw-byte ring (256 KiB total), with geometry in
  application bytes. The default is eight 4 KiB fragments. SETFRAGMENT is a
  bounded hint; queries report the accepted frame-aligned geometry. Late or
  repeated valid hints leave it unchanged. Partial frames persist across writes.
* `GETOSPACE` and write readiness depend only on this channel's software space.
  A complete fragment is the readiness threshold. O_NONBLOCK/FIONBIO/NONBLOCK
  writes return partial progress or EAGAIN when full. Blocking writes yield
  outside every sound lock and honor interruption; short/full writes rearm
  EPOLLOUT through the existing write-blocked helper.
* `GETOPTR` advances when source bytes are consumed into the mix, excluding
  silence, and wraps its byte counter at 2^32. Its pointer wraps at logical
  capacity; fragment transitions are acknowledged only after successful copyout.
* `GETODELAY` includes unmixed application bytes **and** the remaining hardware
  distance to this channel's tail, converted to application bytes. When data is
  still unmixed, it includes the existing mixed queue it must follow.
  Empty channels exclude unrelated audio appended after their last sample.
  Analog DAC pipeline latency is not measured.
* A channel starts automatically at one fragment. Disable-before-prefill and
  explicit enable/POST work independently per channel. SETTRIGGER is not a
  pause/resume interface after start; use RESET to discard queued source audio.
* `SYNC` and the last explicit close wait only for that channel's queued audio
  and hardware tail, without stopping or draining another channel. A partial
  final frame is padded with digital silence and counted only for bytes written.
  Interrupted SYNC resets that channel and returns EINTR. Process-exit/exec/dup2
  release cannot wait: final release starts a daemon-owned drain, and its slot
  is recycled after that tail is consumed. Already mixed audio cannot be removed
  individually: RESET can leave up to 85.3 ms in the physical queue.

Hardware startup prebuffers 1,024 frames (21.333 ms); drains and exhausted
short output explicitly start a smaller queue. This prevents a quiet DAC from
starting on one quantum before the refill task yields.

A dedicated kernel daemon refills at most **256 output frames per turn** (5.33 ms),
with a 4,096-frame target ahead of the observed DMA position (**85.33 ms**).
It yields between successful quanta and parks for 1 ms when idle or at the target;
scheduler lateness is absorbed by that target. Writes and status operations can
also perform one refill step. No audio mixing runs in an IRQ. Hardware underruns
use HDA's existing recovery; scheduler stalls longer than the target can cause
an audible underrun. Source rings add only their actual queued duration.
At 48 kHz S16 stereo their default full capacity is 170.67 ms per channel.

`/dev/mixer` implements classic stereo `SOUND_MIXER_READ/WRITE_VOLUME` and
`SOUND_MIXER_READ/WRITE_PCM`, plus DEVMASK/STEREODEVS (VOLUME|PCM), RECMASK=0,
CAPS=0 and GETVERSION. Values pack left in bits 7:0 and right in 15:8, clamped
individually to 0..100. VOLUME and PCM multiply as master gains before clipping.
`GETPLAYVOL`/`SETPLAYVOL` set only this open channel's gain. All defaults are
100%; these controls do not alter codec amplifier programming.

The allocation-free state, lock bounds, source inventory and validation record
are in [`OSS_VMIX_CLEANROOM.md`](../../../archive/OSS_VMIX_CLEANROOM.md).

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
* `alsamixer` still requires an ALSA control device; `/dev/mixer` supplies classic OSS controls only.
* To see what a program asks of the device, preload a small `ioctl` logger (`LD_PRELOAD`, built with p5's gcc)
  that prints every `'P'`-group request with its argument and result (p5 has no strace).

Record: [`OSS_CLEANROOM_REWRITE.md`](../../../archive/OSS_CLEANROOM_REWRITE.md) § On yoga7.

### Locking

`HDA` (a plain spinlock) is held for **one step** of a `/dev/dsp` operation, never
across a wait: `Hda::write`, `push_silence` and `drain_step` return when the ring is
full, and `dsp_write`/`drain` call `pause()` with the lock dropped. Control ioctls
reach `HDA.lock()` holding the BKL, so a holder that yields wedges every core
([SOUND_DSP_LOCK_HELD_ACROSS_YIELD](../../../archive/SOUND_DSP_LOCK_HELD_ACROSS_YIELD.md)).
Readiness and accounting take the VMIX lock and then HDA for one bounded
observation. The lock order is always VMIX -> HDA; neither is held across a yield.
GETOPTR user copy runs unlocked; an epoch and acknowledgement mark preserve
fragment transitions when playback or RESET happens during the copy.

### Controllers and codecs

* `akuma_hda::controller::family`: Intel (`8086`, TCSEL/DEVC snoop path) and AMD
  (`1022`, snoop bit at config `0x42`). GPU HDMI functions (`1002`, `10de`) are
  skipped; the first matching function is used.
* `akuma_hda::quirks::PIN_OVERRIDES`: per-board pin configs keyed on codec vendor
  and AFG subsystem id (`F20`), for pins firmware marks N/A that the board wires
  (yoga7's ALC287 bass speakers, pin `0x17`). The boot log prints `pin overrides N`.
* Every DAC uses 48 kHz; virtual channels convert their own source rates.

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
