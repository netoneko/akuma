# OSS playback clean-room rewrite — 2026-12-10

## Scope and design

New BSD-2-Clause code implements the classic OSS playback contract from the
4Front OSS 4.x developer documentation and the permitted BSD implementation.
No application source was used to decide the interface. No web access, source
package downloads, sub-agents, forbidden repository files, or sound-file history
were used. The external source inventory below is exhaustive; source directory
names were also listed to locate the permitted files.

`akuma-oss` is no_std, forbids unsafe code, and depends only on `akuma-pod`.
It owns ioctl numbers, padding-free wire structs, bounded fragment requests,
frame-aligned geometry changes, written/played byte accounting, and fragment
transition acknowledgements. None of the existing crates owned OSS semantics;
wire marshalling reuses akuma-pod and readiness reuses akuma-syscalls-poll.

The allocation-free device adapter in akuma-virtio-sound uses a fixed eight-byte
partial-frame buffer. The HDA syscall write path uses a 4096-byte stack buffer before
the generic allocating write path; virtio-snd retains its original chunking. No new unsafe code, heap allocations or
allocating console formatting were introduced on the HDA OSS paths.

HDA supplies individual non-waiting submission, progress, configuration, reset,
and drain steps. Only the caller waits; neither HDA nor the OSS-state spinlock is
held across a scheduler pause. Parameter callbacks no longer drain under a
nested audio-state lock. Progress counts complete frames from cumulative ring
positions, including observations that land part-way through a frame. A missed
ring lap retires the outstanding audio once, resets the hardware stream and
preserves monotonic application accounting. Ring setup clears stale DMA audio.
PlayRing's buffered count saturates after underrun rather than underflowing.

The legacy HDA format constants were corrected against the BSD header: S32_LE is
0x1000, and S24_LE uses the low 24 bits in a 32-bit word. AArch64's existing
virtio-snd constants and parameter/write behavior remain unchanged. The expanded
ioctl dispatch and DSP readiness probe apply to the registered HDA backend only.

## API decisions from the specification

The reference driver document lists the complete implemented ioctl surface.
GETOSPACE bytes count immediately writable application data, including partial
fragments. GETODELAY is queued application bytes. GETOPTR bytes wrap at 32 bits,
ptr wraps at logical capacity, and blocks count fragment transitions since the
last successful query; failed copyout does not acknowledge them. Hardware
underrun and drain padding do not become application bytes.

SETFRAGMENT is explicitly a hint, so unsupported sizes are bounded to existing
DMA capacity and late/repeated valid requests leave the active geometry alone.
Invalid shifts/counts are rejected before any shift or multiplication. PCM
frame alignment takes precedence over the requested power-of-two fragment size.

Triggers support disable-before-prefill and explicit start. Like the manual,
this implementation does not promise pause/resume after playback starts. SYNC
and close drain with DAC tail padding. O_NONBLOCK/FIONBIO/NONBLOCK writes return
partial progress or EAGAIN, and blocking writes honor interruption. An interrupted
SYNC discards queued data and cancels its drain state before returning EINTR.
Readiness requires space for a complete fragment; existing timed poll/epoll
backstops supply progress observation without adding an interrupt waker.
The DSP writer reuses epoll_on_fd_write_blocked after short/full submissions,
using the last logical queue state before a new DMA sample can hide the
full-to-free transition. The readiness test also covers this edge rearm.

Playback, output triggering and the four accepted PCM formats are reported.
Capture, duplex, mmap, independent multi-stream mixing, and mixer controls are
not advertised. Multiple opens share physical state: an additional open cannot
reset playback, resize an active queue, or change its parameters; identical
negotiation succeeds. Close drains shared audio. This does not provide isolated
per-open counters or software mixing. Analog pipeline latency is not measured
by GETODELAY; the drain conservatively retains the driver's existing tail pad.

## Validation

All Cargo checks run offline using the already installed toolchains and dependency
cache. The host target is x86_64-unknown-linux-gnu, as reported by rustc -vV.

* Combined host tests of all six touched crates with
  `--features akuma-syscalls-glue/sound,akuma-drivers-amd64/hda`: **99 passed**.
  Counts: akuma-oss 6, akuma-hda 35, akuma-syscalls-poll 51,
  akuma-virtio-sound 1, akuma-syscalls-glue 6, akuma-drivers-amd64 0.
  All doc-tests passed. The simulated device test exercises split frames,
  format conversion accounting, disabled-trigger prefill, short writes/full
  buffers, shared opens, reset, failed position copyout, fragment boundaries,
  drain backpressure, tail silence exclusion, unlocked waits, and backend errors.
* Clippy over all six crates, `--all-targets`, the same sound/HDA features,
  `--target x86_64-unknown-linux-gnu -- -D warnings`: **passed**. Cargo emits an
  existing manifest-level unused-dependency warning for akuma-virtio in the
  virtio-snd-feature-off host configuration. Three unrelated test-only clippy
  warnings in the touched fs.rs were fixed (format interpolation and method refs).
* AArch64: `cargo check -p akuma --release --features sound --offline`: **passed**.
* amd64: `cargo build -p akuma --target x86_64-unknown-none --release
  --no-default-features --features headless,sound --offline`: **passed**.
* `scripts/check_unsafe_budget.py`: **passed**, 334 production unsafe sites,
  within the existing budget. The counter was installed offline under
  `/tmp/oss-cloc` using AKUMA_CLOC_ROOT because the default install location is
  outside this session's writable roots. No budget increase was made.
* `git diff --check`: **passed**. New files were formatted with the already
  installed stable rustfmt (the pinned nightly lacks that component).

The QEMU rig was not run: /dev/kvm is absent. Therefore real aplay plugin
negotiation, two consecutive aplay runs, simultaneous dd/aplay completion,
recorded tone continuity, and audible hardware output remain unverified.
The headless sound build avoids the unchecked-out font submodule; no fbcon rig
kernel was staged and no rig disk or guest script was changed.

Git metadata is mounted read-only. scripts/install-hooks.sh could not write
.git/config, and the staging attempt failed to create .git/index.lock with
"Read-only file system". Commits on oss-cleanroom cannot be created in this
session; the working tree contains the deliverable. Nothing was pushed. A complete patch is
also exported to `/tmp/oss-cleanroom.patch`; a ready commit message is at
`/tmp/oss-cleanroom-commit-message.txt`.

## External files consulted

All source files below are under
`/tmp/claude-1001/s/898114413130/scratchpad/oss-sources/`.
The HTML is the supplied 4Front Technologies documentation; the three FreeBSD
files are the supplied BSD-2-Clause sources. Only the relevant BSD ioctl, ABI,
format, buffer and poll sections were consulted. No other external source file
was opened, searched or quoted.

- `oss-manual/DSP.html`
- `oss-manual/ioctl.html`
- `oss-manual/programming.html`
- `oss-manual/SNDCTL_DSP_GETOSPACE.html`
- `oss-manual/SNDCTL_DSP_GETOPTR.html`
- `oss-manual/SNDCTL_DSP_SETFRAGMENT.html`
- `oss-manual/SNDCTL_DSP_SETTRIGGER.html`
- `oss-manual/SNDCTL_DSP_SYNC.html`
- `oss-manual/SNDCTL_DSP_GETODELAY.html`
- `oss-manual/SNDCTL_DSP_POST.html`
- `oss-manual/SNDCTL_DSP_HALT.html`
- `oss-manual/SNDCTL_DSP_NONBLOCK.html`
- `oss-manual/SNDCTL_DSP_GETCAPS.html`
- `oss-manual/SNDCTL_DSP_GETBLKSIZE.html`
- `oss-manual/SNDCTL_DSP_GETFMTS.html`
- `oss-manual/SNDCTL_DSP_GETTRIGGER.html`
- `oss-manual/SNDCTL_DSP_SPEED.html`
- `oss-manual/SNDCTL_DSP_SETFMT.html`
- `oss-manual/SNDCTL_DSP_CHANNELS.html`
- `oss-manual/write.html`
- `oss-manual/open.html`
- `oss-manual/formats.html`
- `freebsd-soundcard.h`
- `freebsd-pcm-dsp.c`
- `freebsd-pcm-channel.c`

## Suggested commit messages

The intended commits, once Git metadata is writable, are:

1. `Add host-tested OSS playback ABI and bounded accounting`
   (new akuma-oss crate and its lockfile entry).
2. `Wire OSS playback accounting, control and readiness through HDA`
   (reuses akuma-pod and akuma-syscalls-poll; remaining implementation and docs).

Both messages must end with this exact provenance line:

Clean-room: written from the OSS specification and BSD sources only; see docs/archive/OSS_CLEANROOM_REWRITE.md

## Follow-up: shared writer stranded after close (2026-12-10)

The supplied QEMU run of 321959ec played three consecutive tones successfully,
but dd stopped completing writes after a concurrent aplay closed. The log does
not record ioctl arguments, so it cannot establish the exact trigger ordering.
Code inspection found a reproducible lifecycle defect: HDA's drain enables
output, while the OSS adapter retained `enabled = false` from SETTRIGGER(0).
After close stopped DMA, a surviving writer's next configure step disabled
hardware auto-start again. It could fill the logical queue and then retry
forever with no playback to free space. Another late SETTRIGGER(0) on a shared
active stream could create the same stopped-on-restart state.

The fix stays in akuma-virtio-sound's existing OSS adapter. Drain now enables
output in both layers before flushing a staged partial frame, retains that
setting after completion, and prevents a trigger-disable request from changing
it mid-drain. A separate latch records submission with output enabled; late
disable requests succeed without changing active playback. This follows the
manual's disable-before-prefill sequence and its explicit exclusion of
pause/resume through SETTRIGGER. It also lets another opener perform that
setup request without failing or stopping an existing writer. SYNC completion
and HALT/RESET clear the latch; reset cancels software and backend drain state
together. Intentional disabled prefill still requires an explicit enable,
drain, or reset to resume when its buffer fills.

Two new serialized host tests use the same OSS accounting and a backend that
models automatic fragment start and drain's forced output enable. The close
regression fills disabled prefetch, blocks another write, drains/closes a
second descriptor, and completes 200 further write/consume cycles without
reopening or explicitly triggering. It failed against the old adapter (output
remained disabled). The other test covers late disable with a full active
queue, disable during drain, HALT/RESET before and during drain with a staged
partial frame, and overlapping closer drain steps. The existing protocol test
continues to cover split writes, disabled prefill/re-enable, errors and unlocked
pauses. No allocation, unsafe code, wire ABI, or virtio-snd path changed.

External files consulted for this follow-up, all under the permitted
`/tmp/claude-1001/s/898114413130/scratchpad/oss-sources/` root:

- `oss-manual/SNDCTL_DSP_SETTRIGGER.html`
- `oss-manual/SNDCTL_DSP_SYNC.html`
- `oss-manual/SNDCTL_DSP_HALT.html`
- `rig/snd-test.sh` (the user-supplied guest script)
- `rig/serial-run1.log` (the user-supplied observed output)

No other external source was consulted. No web access, source downloads,
sub-agents, forbidden repository files, or Git sound history were used.
The original implementation's external inventory above remains its own record.

Follow-up validation (offline, host `x86_64-unknown-linux-gnu`):

- Host tests of akuma-oss, akuma-hda, akuma-syscalls-poll,
  akuma-virtio-sound, akuma-syscalls-glue and akuma-drivers-amd64 with
  `--features akuma-syscalls-glue/sound,akuma-drivers-amd64/hda`: **101 passed**
  (including 6 OSS tests and 3 device tests); all doc-tests passed.
- Clippy over those six crates, the same features, `--all-targets -- -D warnings`:
  **passed**. The existing Cargo manifest unused-dependency warning for
  akuma-virtio in the feature-off host build remains.
- `cargo build -p akuma --target x86_64-unknown-none --release
  --no-default-features --features headless,sound --offline`: **passed**.
- `cargo check -p akuma --release --features sound --offline`: **passed**.
- `scripts/check_unsafe_budget.py`: **passed**, 334 production unsafe sites.
  Its first invocation failed to run the cached counter; rebuilding the counter
  offline under `/tmp/oss-cloc` and rerunning the check succeeded.
- Stable rustfmt on the changed Rust file and `git diff --check`: **passed**.
- The bug-fix index was updated and its category counts/totals verified; an
  already stale syscall-category header and summary totals were reconciled.

The follow-up QEMU test could not be rerun: `/dev/kvm` is absent. The font
submodule is also absent, so the requested headless sound image was built;
no fbcon rig kernel was staged. The supplied script/log are observations of
the old commit, not verification of this fix. Tone continuity, concurrent
aplay/dd completion in a guest, and real hardware playback remain unverified
for this fix. The working tree is deliberately uncommitted, nothing was pushed,
and the requested commit message is in
`/tmp/claude-1001/s/898114413130/scratchpad/oss-cleanroom-out/fix-msg.txt`.

## On yoga7 (2026-12-10)

Kernel `e42f2590` (`--features no-tests,vfat,ext4,sound`, md5 `6ff9a9d1…`), grub.cfg entry 9 (kiosk, all
cores, wifi, `autoreboot`), driven over ssh with `KIOSK_CTL` pointer input and `fbshot`. Nobody listened at
the laptop, so "sound" here means the program held `/dev/dsp` and its audio clock advanced in real time.

| Test | Result |
|---|---|
| `kiosk-mpv /root/video-test/bbb-1080-audio.mp4` (mp3 48 kHz, `AO: [alsa] 48000Hz stereo`) | ran to `End of file`, exit 0; 429/429 `STAT` lines `drop=0`, A/V sync within 0.3 ms, 30 fps; `/dev/dsp` released after close |
| `kiosk-chromium` on the same file | `/dev/dsp` open, played 0:30/0:30 in real time (Chromium clocks video off the audio output) |
| `kiosk-chromium` on YouTube (`8Myur8gGo9I`) | page, video and controls render; on the run without ALSA errors Chromium held `/dev/dsp` unmuted. Every load (three, including one launched with `--mute-audio`) stopped at **0:42–0:43** with YouTube's "Something went wrong": a stream fetch, not audio; open |
| entry 9's own session (`overlays/kiosk`'s `/usr/local/bin/kiosk`) | starts Chromium with `--mute-audio` and no autoplay policy: the click-test kiosk, not a sound test. Use `kiosk-chromium` |

**One ALSA refusal, not the kernel's.** On one YouTube load Chromium logged
`snd_pcm_set_params: Unable to set period time 10663 for PLAYBACK: Invalid argument` for `default` and `plug:default`
and had no sound. It reproduces with `aplay -D oss -B 42652` (and `-F 10663`, `-F 10667`, `-B 42700`), while 40000,
42666, 50000 and every other buffer time tried pass: requests just off a 2048-frame boundary have no answer in the
OSS plugin's power-of-two period grid. The refinement issues no ioctl (an `LD_PRELOAD` logger saw only the open-time
probe), and rewriting each probe answer (`GETCAPS`, `GETFMTS`, `CHANNELS` > 2) changed nothing, so the plugin
stack refuses it whatever the device answers. Chromium's latency follows the stream it plays, which is why only some
loads hit it. `--audio-buffer-size=1024` avoided it on the next load. Not fixed; the plugin's source is LGPL and was
not read.

**Heard on the laptop (2026-12-10, evening).** `/root/khorne-berserker.mp4` (the same YouTube video fetched with yt-dlp:
11:02, H.264 1080p, AAC 44.1 kHz, 223 MB, copied in over Akuma's own sshd on wifi in 6 m 50 s with the md5
intact) played under `kiosk-mpv` on the speakers; the user: "worked perfectly fine, both ssh and the video". That is
the clean-room layer's first by-ear confirmation on real hardware, and a 44.1 kHz source resampled by ALSA's `plug`.
