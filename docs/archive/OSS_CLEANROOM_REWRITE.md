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
