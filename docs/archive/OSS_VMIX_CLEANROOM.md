# OSS virtual playback clean-room implementation — 2026-12-11

## Incident and scope

Independent opens used one physical OSS queue and one set of parameters and
counters. Concurrent mpv/aplay on yoga7 therefore interleaved source bytes instead
of summing frames. The new HDA path assigns a virtual channel to each open and
mixes its samples. The AArch64 virtio-snd path retains its current single stream.
No web access, source downloads, sub-agents, forbidden repository files, or
sound-file Git history were used. All Cargo commands use the local dependency
cache with `--offline`.

## Design and reused code

The new BSD-2-Clause `akuma-vmix` crate is no_std and forbids unsafe code. It
contains no allocator, device access, locks or waits. Eight channels each have a
32,768-byte statically sized raw PCM ring. Source formats are the four accepted
by `akuma-oss`: U8, S16_LE, S24_LE (low 24 bits of a 32-bit word), S32_LE. Mono
is duplicated into stereo; stereo is retained. Source rates are exact integers
from 8,000 through 192,000 Hz. Every hardware frame is 48 kHz S16_LE stereo.

Before implementation, `crates/` was searched for the existing sound, DMA,
accounting, descriptor and readiness abstractions. The implementation reuses
`akuma-oss::{Playback,Geometry}`, `akuma-hda::stream::SampleFormat`, `akuma-pod`
wire copies, the `akuma-syscalls-poll::FdState::DevDsp` readiness map and its
existing EPOLLOUT rearm, the fd table's centralized clone/release effects, and
HDA's existing `akuma-dma` ring. No existing crate supplied a software mixer.

The resampler uses general DSP linear interpolation, with an integer phase
numerator modulo 48,000. Each output adds the source rate to phase and consumes
the integer number of source frames crossed; fractional phase survives buffer
and write boundaries. Lookahead is retained until available. During drain, the
final sample is extended to its remaining fractional duration; an incomplete
final frame is padded with format-correct silence. Accounting consumes only
bytes the application wrote. Rates above the output Nyquist frequency have no
anti-alias low-pass filter; this is a documented quality limit of the linear
implementation. Its fixed, integer-only work is appropriate for bounded kernel
critical sections; a polyphase filter would need a separate cost/quality study.

Per-channel stereo gain precedes the wide integer sum; master VOLUME and PCM
gains multiply the sum in i64, then it clips once to S16. There is no automatic
normalization or limiter. Thus channel order does not change the clipped result,
and an unrelated channel joining/leaving never resets a continuing source's
phase or queue. A discontinuous newly introduced waveform can itself click;
there is no automatic fade that would change the requested samples.

## Execution and locks

`akuma-virtio-sound::oss` keeps one static Device containing all virtual state
and a 1,024-byte retained output quantum. Every service call mixes **at most 256
output frames across eight channels**, at most four source frames consumed per
channel per output frame. The hardware queue target is **4,096 frames / 85.333
ms** (2,048 / 42.667 ms as first written; see Rig results). If a submission
is partial or errors, its unsent bytes remain in the fixed quantum and are retried before any new mixing. Source bytes cannot be consumed
twice on retry.

Hardware startup prebuffers 1,024 frames (21.333 ms); drains and exhausted
short output explicitly start a smaller queue. This prevents a quiet DAC from
starting on one quantum before the refill task yields.

A kernel daemon is started after scheduler bring-up through the Sound class's
`spawn` callback on both multiboot2 and PVH boot paths. Successful refill turns
yield before another quantum; idle/full turns park for 1 ms. Deadline wakeup can
be late by a scheduler tick. Writers, readiness and status operations also help
with one bounded refill. Mixing does not run in an IRQ and does not depend on a
writer staying runnable. Scheduling stalls beyond the target remain underruns.
No new architecture conditional is added to the machine's sound logic.

Lock order is VMIX -> HDA. `PreemptGuard` protects a single VMIX hold against
same-core rescheduling (and masks local interrupts in SMP builds). Each hold
has bounded array copies/mixing and individual non-waiting backend callbacks.
HDA never calls back into VMIX. Progress queries outside that hold release HDA
before acquiring VMIX. No scheduler wait, drain loop or pause retains either
lock or a preemption guard. Write and SYNC wait under the existing driver BKL
drop guard; the last explicit close now uses it too. The audio daemon waits
only after its service call has returned.

The daemon uses the existing scheduler's one-time boot thread/stack allocation;
playback channels and mix buffers are static, with no audio heap allocation on
open/write/ioctl/poll/close/refill. Existing generic descriptor-table allocation
is unchanged. HDA still owns its existing 256 KiB statically allocated DMA ring;
software source rings and retained output are never handed to DMA.

## API and accounting

An HDA fd holds a generation-tagged channel ID and non-waiting retain/release
callbacks. The pure descriptor crate does not depend on the sound driver.
`clone_fd_refs` and `release_fd_entry` handle dup/fork, exec/dup2 replacement,
close-range and process teardown using the same lifetime as other refcounted
objects. Temporary descriptor snapshots are not owned references. Stale IDs
cannot address a recycled channel. A ninth active open returns EBUSY.

Geometry, accepted format/rate/channels, triggers, partial frames, played/written
positions, fragment acknowledgements, drain backpressure, non-blocking writes
and readiness belong to the open description. Dup/fork share them. A full queue
on one channel does not prevent another from writing. The current ioctl surface
and gain encodings are listed in the [HDA reference](../reference/subsystems/drivers/hda.md).

GETOPTR counts **mixer consumption**, not DMA consumption. This avoids a per-frame
hardware-to-source retirement ledger and keeps hardware observation under the
existing VMIX -> HDA order. Counters exclude generated silence and partial-frame
padding; bytes remain monotonic until RESET and wire bytes wrap at 2^32.
User copy runs with VMIX and its IRQ mask dropped because it may prefault pages.
A captured acknowledgement mark and accounting epoch prevent lost transitions
or acknowledgement of a later RESET. Failed copyout acknowledges nothing.

GETODELAY adds queued source bytes to the hardware distance to this channel's
last rendered frame, scaled back into application bytes. Unmixed enabled data
must follow the entire existing rendered queue, including a pending quantum;
this also covers a channel joining a stream before its first samples mix.
For an exhausted channel, audio appended later by others does not extend its
delay. Hardware position and software snapshots can differ by the elapsed query
time; analog DAC pipeline latency is unmeasured. Boot initializes the mix timeline from HDA progress, including an optional
self-test played before the daemon starts. The hardware queue component
is bounded by the 85.333 ms target and source-frame rounding.

SYNC/last explicit close enable and drain only their channel, including any
partial frame, then wait for its hardware tail. They never stop or globally
drain HDA. The continuing physical ring supplies silence after exhausted audio,
so closing one player does not truncate another or disable its next write.
Final release from process teardown cannot wait: it marks the channel draining,
and the daemon recycles it after consumption. RESET cancels that channel's
unmixed data/counters/drain; already mixed samples can remain for up to 85.333
ms. Changing parameters is rejected after startup until reset. Trigger disable
is for prefill, not pause/resume after start, as the OSS manual specifies.

`/dev/mixer` implements the classic VOLUME and PCM read/write controls with
stereo 0..100 values, DEVMASK/STEREODEVS=17, RECMASK=0, CAPS=0, and GETVERSION.
DSP GETPLAYVOL/SETPLAYVOL apply only to that channel. Levels default to 100%.
Devfs reports the mixer only when an HDA backend is registered; virtio-snd's
visible devices and playback behavior are preserved. Mixer controls do not
consume a playback channel or change the physical codec amplifier gains.

## Memory and latency

The eight source rings use exactly **262,144 bytes**. On the amd64 host, `Channel` is **32,864 bytes**, `Mixer` is **262,920 bytes**,
and `Device` is **263,976 bytes**, excluding the spinlock wrapper. This includes
source rings, state, gains, epochs and the 1,024-byte retained output quantum. HDA's existing DMA
ring is unchanged. The syscall user-copy buffer remains 4,096 stack bytes;
HDA retains its existing 2,048-byte conversion scratch. The source mixer is
const-initialized directly into static storage; it never constructs a full mixer
on a kernel stack. Host tests may use large host thread stacks.

The quantum is 5.333 ms and the mixed hardware target is 85.333 ms. A fully
queued default source ring adds 170.667 ms at 48 kHz S16 stereo (other source
formats/rates have their corresponding byte duration). Linear interpolation
requires one lookahead source frame. Analog pipeline latency and real scheduler
worst-case service times have not been measured on yoga7.

## Validation

Final host target: `x86_64-unknown-linux-gnu`, from `rustc -vV`
(rustc 1.100.0-nightly, 2026-09-18). The deterministic
core tests cover exact sums, both clipping directions, no intermediate clipping,
silence, channel joins/leaves, all formats, mono/stereo, split and incomplete
frames, ring wrap, bounded work, capacity, stale IDs, phase continuity, source
accounting, per-channel gains and master gains before clipping.

The simulated HDA test exercises independent negotiation and triggers, a full
queue while another is writable, mixed-vs-hardware delay, failed GETOPTR copyout,
per-channel reset, shared descriptor references, asynchronous release/reuse,
partial backend submission, EIO with retained output, unlocked close waits,
disabled prefill drain, channel exhaustion and volume control isolation. Backend
reset, global drain, blocking write and physical negotiation callbacks panic if
called, so channel operations cannot silently fall back to shared-stream control.

The one-second 44.1 kHz, 660 Hz sine test yields exactly **48,000 output frames**,
**660 positive-going zero crossings**, RMS **8,478.572354** for input peak 12,000
(ideal RMS 8,485.281374; **0.0791%** amplitude reduction). Changing write chunk
sizes leaves output bit-identical. Duration/constant-amplitude tests also cover
8,000, 11,025, 16,000, 22,050, 32,000, 48,000, 88,200, 96,000, 176,400,
192,000 and 47,999 Hz.

### Host and build results

- Host unit tests: **356 passed, zero failed, zero ignored**. Counts:
  akuma-vmix 6, akuma-oss 7, akuma-virtio-sound 1, akuma-hda 35,
  akuma-exec 119, akuma-exec-core 39, akuma-syscalls-glue 6,
  akuma-syscalls-poll 51, akuma-vfs 90, akuma-vfs-glue 2,
  akuma-drivers-amd64 0. Doc-tests pass (two existing non-runnable examples ignored).
  Features: `akuma-syscalls-glue/sound,akuma-drivers-amd64/hda`; all commands offline.
- Production amd64 kernel library Clippy: **passed**, `--lib --target
  x86_64-unknown-none --features sound -- -D warnings`.
- Host tests/`--all-targets` Clippy of `akuma-kernel-amd64` were attempted and
  cannot compile for the Linux host: the existing kernel panic handler conflicts
  with std, and bare-metal-only MMU/BKL/usermode exports and cross-crate test
  helpers are unavailable there. The real-target library lint and kernel builds
  cover its production changes; its host tests remain unavailable.
- The expanded host lint found five existing constant assertions and an unused
  Arc clone in exec/exec-core tests. They now use const blocks and move the Arc;
  no production process behavior changed for these lint fixes.
- `scripts/check_unsafe_budget.py`: **passed**, **334 production unsafe sites**,
  within the unchanged budget. The counter uses `/tmp/oss-cloc` via
  `AKUMA_CLOC_ROOT`, with Cargo offline.
- New mixer/adapter files: stable rustfmt, edition 2024. `git diff --check`: passed.

- Host Clippy over the eleven host-buildable crates above: **passed**, with
  `--all-targets --target x86_64-unknown-linux-gnu -- -D warnings` and the same
  sound/HDA features. Cargo still emits the pre-existing manifest-level unused
  akuma-virtio dependency warning when virtio-snd's real feature is off.
- HDA driver production Clippy: **passed**, `cargo clippy -p
  akuma-drivers-amd64 --lib --target x86_64-unknown-none --features hda
  --offline -- -D warnings`.

- amd64: **passed**, `cargo build -p akuma --target x86_64-unknown-none
  --release --no-default-features --features headless,sound --offline`.
- AArch64: **passed**, `cargo check -p akuma --release --features sound --offline`.

Final logs are saved under `/tmp/vmix-results/`; the validation command runner
and JSON exit statuses are included there. The two real-target Clippy commands
cover the actual kernel/HDA production code, in addition to host crate linting.

### End-to-end status and reproducible rig inputs

Codex's session had no `/dev/kvm`, so it prepared the rig inputs below and did not boot.
The rig runs that follow were made afterwards, outside that session, and are in
**Rig results**. Real yoga7 sound, mpv/Chromium A/V synchronization, kill/restart
behaviour and scheduler load on the metal still need a boot there.

Prepared artifacts:

- `scripts/sound/vmix_wave.py --generate /tmp/vmix-waves` generates 48 kHz 440 Hz,
  44.1 kHz 660 Hz, long and short stereo WAV inputs, each tone at 6,000 peak.
- `scripts/sound/vmix-guest.sh` is ready to install as `/root/snd/snd-test.sh`.
  It explicitly uses `aplay -D oss` so 44.1 kHz reaches the kernel; it logs each
  exit status and uptime boundary, tests a single player, simultaneous players,
  repeated short players over a long one, and a finite zero writer over a tone.
- `python3 scripts/sound/vmix_wave.py out.wav --start SECONDS --end SECONDS
  --windows-json windows.json` analyzes an isolated scenario. It reports both
  fitted tone levels, durations, 50 ms low-level windows, adjacent-window phase
  discontinuities, peak and residual RMS.
  Select boundaries from the recorded transitions, using serial uptime markers
  for scenario identification; QEMU WAV time need not share the guest's origin.
  Compare full-duration/interior levels with the single-player reference, inspect
  per-window data around joins, and check serial exit statuses. The script gives
  measurements rather than claiming an automatic hardware pass without a
  calibrated codec gain and scenario boundaries.

Analyzer self-check only (a synthetic host sum, **not a kernel recording**):
3.000 s, 60 windows, 440 Hz peak **5,999.998157**, 660 Hz peak **6,000.008366**,
zero interior windows below 90% level, maximum residual RMS **0.288218** S16 units.
The single-tone generator/analyzer and shell syntax checks also pass.

### Rig results (2026-12-11)

QEMU q35 under KVM, 4 vCPUs, `intel-hda` + `hda-output` recording to a 48 kHz S16 stereo
`out.wav`; kernel `--no-default-features --features headless,fbcon,sound`; guest script
`scripts/sound/vmix-guest.sh` (with the rig's PATH and busybox `poweroff`); tones from
`vmix_wave.py --generate` (6,000 peak; the codec path records them at 3,788).

**With the first target (2,048 frames, 42.7 ms)** every `aplay` and `dd` returned 0, the
single tone was clean (level 3,788, 0 low windows, residual 1), and the pair summed:
440 Hz at 48 kHz and 660 Hz at 44.1 kHz both at full level for the whole 3 s, residual 1 in
every interior window, 3.1 s for two 3 s files. **The join test failed**: about 150 ms before
each short `aplay` sounded, the long tone dropped to about half level for one 50 ms window
with a jump in the waveform (second difference up to 4,965 against ~13 for a clean tone)
and no silence. QEMU records only while the stream runs, so the hardware stream had
stopped and restarted: the ring ran empty while the second player set up its channel.
Three `aplay --version` execs during a long tone did not disturb it, so it is the
channel setup, not exec. Which part of the setup holds the mixer off for over 42 ms
is not yet found; the driver's underrun counter is only printed on a drain, so it
stayed silent.

**With 8,192 frames (170.7 ms)** the join dips were gone, but each tone gained 10-16 ms of
silence about 170 ms after it started: that target equals one whole 32 KiB source ring, so
the mixer emptied the channel faster than `aplay` refilled it.

**With 4,096 frames (85.3 ms), the committed value**, two join-only runs and the full
scenario were clean: no silence inside any tone, waveform jumps only at the tones' own
starts and stops, single tone 3,788 with residual 1, pair 3,788 / 3,785 with 0 low windows,
`aplay` over `dd` audible at full level, every exit status 0.

Still open: why opening a second channel stalls the mixer for over 42 ms (a rate-limited
underrun line at the stop site would show when), and the idle cost: the daemon parks for
1 ms at a time even with no channel open.


## External source inventory (exhaustive)

All consulted external source/document files are under
`/tmp/claude-1001/s/444275545049/scratchpad/mixer-sources/`:

1. `oss-manual/DSP.html`
2. `oss-manual/open.html`
3. `oss-manual/SNDCTL_DSP_SPEED.html`
4. `oss-manual/SNDCTL_DSP_GETODELAY.html`
5. `oss-manual/SNDCTL_DSP_SETTRIGGER.html`
6. `oss-manual/SNDCTL_DSP_SYNC.html`
7. `oss-manual/MIXER.html`
8. `oss-manual/SNDCTL_DSP_GETPLAYVOL.html`
9. `oss-manual/SNDCTL_DSP_SETPLAYVOL.html`
10. `freebsd-soundcard.h` — BSD-2-Clause; mixer indices, masks, request encodings.

The manuals are the supplied 4Front documentation. Only the relevant ABI/mixer
parts of the BSD header were consulted. No FreeBSD/NetBSD mixing or resampling
implementation was consulted; the algorithms are new code using general DSP
knowledge. The BSD header's facts are credited in the ABI code and in the
existing FreeBSD sound notice table in `THIRD_PARTY_NOTICES.md`. The rig's files
and any installed program's source were not read. Running build/test tools and
reading their diagnostics does not add implementation sources to this inventory.

## Commit status

Codex's session could not write `.git` (read-only in its sandbox), so its work was
committed outside it, unchanged except for the queue target and the rig results above.
Nothing in it was rewritten by an agent that had read a forbidden source.

## Background

- [Current HDA behavior](../reference/subsystems/drivers/hda.md)
- [Original OSS clean-room rewrite](OSS_CLEANROOM_REWRITE.md)
