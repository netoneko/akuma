# Microphone support (2026-12-24, branch `mic`)

The ask had two parts:
- a virtio microphone that live.akuma.sh can later embed as a device in the wasm build;
- microphone support on yoga7.

The first is done and verified under KVM. The second needs a driver for the AMD audio coprocessor, which in turn needs
an observation run on yoga7's Linux install (§ Open). Current behaviour and rules:
[`../reference/subsystems/drivers/microphone.md`](../reference/subsystems/drivers/microphone.md).

## What was built

| Piece | Where | Notes |
|---|---|---|
| virtio-snd wire format | `akuma-virtqueue::snd` | request codes, `pcm_info`/`set_params`/xfer/status layouts, format and rate tables, a pure `choose()` |
| Device model | `akuma-virtio-mic` (new) | virtio-mmio v2, one capture stream, §5.14.6.6.1 state machine, 16 KiB FIFO; no allocation, `forbid(unsafe)`, wasm64 builds; 17 host tests, driven by `akuma-virtqueue`'s `SplitQueue` |
| virtio-snd driver | `akuma-virtio::sound` | replaces `virtio-drivers`' `VirtIOSound`, which has no rx transfer API. Playback was moved over too, so the tree no longer depends on `virtio-drivers` at all, and `akuma-virtio-sound` went from 9 `unsafe` sites to 0 (now `forbid`) |
| OSS capture ABI | `akuma-oss::capture` | `GETISPACE`, `GETIPTR`, `SETDUPLEX`, `DSP_CAP_INPUT`/`DUPLEX`; S16 to U8/S16/S32 and mono/stereo |
| Capture ownership | `akuma-virtio-sound::capture` | one owner, the backend registry; HDA and virtio-snd both register into it |
| HDA capture | `akuma-hda::codec` (`pick_input`, `find_input_path`, `input_path_verbs`), `akuma-drivers-amd64::hda` | input stream 0, LPIB-tracked ring |
| Syscalls | `akuma-syscalls-glue` `fs.rs`/`poll.rs`/`term.rs`, `akuma-syscalls-poll` | `read`, `POLLIN`, capture ioctls; `DevDsp { capture }` |
| Test program | `userspace/wavrec` | records a WAV, prints peak and a zero-crossing frequency; `-p` polls before each read |

Sources: the virtio 1.2 specification §5.14 and the HDA 1.0a specification. The virtio-snd constants were
cross-checked against `virtio-drivers` 0.13 (MIT/Apache-2.0); the OSS capture request numbers come from FreeBSD's
`sys/sys/soundcard.h` (BSD-2-Clause). Both are credited in `THIRD_PARTY_NOTICES.md`. No GPL source was read.

## Bugs found on the way (never shipped)

1. **`wavrec` hung in its first `read`** (spinning, with a `[bkls>] ... spins=1048576` warning from the other core).
   - Cause: the rx virtqueue had 16 descriptors, and a capture buffer takes three, so 8 buffers need 24. The fifth
     `post_rx` failed. `capture_start` returned the error without stopping the stream, and every following `read`
     re-sent `SET_PARAMS`/`PREPARE` and failed again (the control trace showed `0x101`, `0x102` repeating).
   - Fix: `RX_Q = 32` with a compile-time `3 * RX_BUFS <= RX_Q`, and a failed start reclaims whatever it posted.
   - The completion loop (`next_completed`) was also unbounded. It is now one pass over the buffers, so a device that
     returns empty periods cannot hold the caller.
2. **The microphone stayed claimed after the recorder exited.** A second `wavrec` after the first finished got `EBUSY`.
   - Cause: `sys_close` has its own `DevDsp` arm in `fs.rs`, and it called `stop()` (playback) rather than the fd
     table's release hook, so capture was never released.
   - Fix: both paths call `akuma_virtio_sound::close(capture)`, where `capture` is recorded on the fd at `open`.

## Verification

Both runs used QEMU with KVM on ryzen. A PipeWire null sink `akuma_mic` played a 1 kHz sine (ffmpeg), and its monitor
was the guest's microphone.

- **virtio-snd** (`-M microvm`, `virtio-sound-device`, amd64 `headless,sound`):
  - 2 s and 10 s at 48 kHz stereo, and 2 s at 16 kHz mono, read back ~1000 Hz.
  - A host DFT of the fetched WAV peaks at exactly 1000 Hz; L equals R.
  - The sine recurrence `x[n] = 2cos(w)x[n-1] - x[n-2]` holds at all but one of 96 000 samples, the first period edge.
  - A second recorder gets `EBUSY`; `ppoll` mode works; reopening after close works.
  - Playback through the new driver: the guest's `wavplay` of a 440 Hz file, captured on the host with `parec`, peaks
    at 440 Hz over 2.0 s.
- **HDA** (`-M q35`, `intel-hda` + `hda-micro`, `wavrec` as init from a USB root):
  - The route printed is `capture mic: 04 05`.
  - Stereo and mono recordings both read back 995-1000 Hz.
  - `EBUSY`, `ppoll` and reopen behave as on virtio.
  - Recording while `wavplay` plays works (duplex).
- `premerge_build.sh --fast` 9/9; the pre-commit hook (clippy and host tests, every crate) passed both commits.

## Open

- **yoga7's internal microphone.** The ALC287 has no connected input pin. The microphone is a PDM microphone on the
  ACP 7.x (`c1:00.5`, `1022:15e2`).
  - Sound Open Firmware (BSD-3-Clause) describes the ACP's PDM block, from the DSP's side, for Rembrandt
    (`ACP_WOV_PDM_*`):
    - enable, DMA enable, ring address and size, linear position, watermark, channel count, decimation, clock control;
    - S32_LE samples, 2 or 4 channels.
  - Nothing permissive covers the host's side on ACP 7.x: power-up, reset, the memory window the PDM DMA writes
    through, and the register offsets on this generation.
  - Plan: on yoga7's Pop!_OS, observe Linux (allowed: running a GPL program and watching it, not reading its source):
    - `arecord -l`;
    - an `mmiotrace` of the ACP BAR while `arecord -D hw:<acp card> -f S32_LE -c 2 -r 48000` records 5 s;
    - `lspci -vvv -s c1:00.5`;
    - the HDA `pin_configs`.
  - Then write the PDM driver as a capture backend.
- **HDA capture gain.** The route is unmuted at 0 dB; there is no capture volume control (`SOUND_MIXER_MIC`/`IGAIN`).
- **No capture resampler.** HDA reads back 48000 for any `SPEED`, which is legal OSS, but some programs refuse it.
- **One device-side virtqueue implementation.** `akuma-svm-amd64`'s virtio-blk model and `akuma-virtio-mic` each
  walk a split queue from the device side; they should share one.
- **Wire `akuma-virtio-mic` into the wasm kernel's host page** (the browser side: `getUserMedia`, an `AudioWorklet`,
  `feed_f32`) when that work resumes (`FUTURE_WORK` W).
