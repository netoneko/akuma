# Sound: the HDA lock held across a yield hung the whole machine (2026-12-09)

**Diagnosis credit: the user's theory, confirmed.** See Cause.

## Symptom

yoga7 (amd64, AMD HDA, Chromium in the kiosk with sound). With one Chromium having
played a clip, killing the kiosk and starting a second `kiosk-chromium` took the
machine off the network for good within a minute; it needed a reset. The persisted
log ended with the second Chromium starting normally: no panic, no `[BKL] stuck`.

## Cause

`dsp_write` (`crates/akuma-drivers-amd64/src/hda.rs`) took the `HDA` spinlock and
called `Hda::write`, which on a full ring called `idle()` -> `sched::yield_now()`
**with the lock still held**. A playing writer is on that path continuously: it
runs ahead of real time, and Chromium keeps writing silence after a clip ends. The
silence padding and the wait inside `drain` (`SNDCTL_DSP_SYNC`, every parameter
ioctl, `close`) did the same.

Any other `/dev/dsp` operation that takes `HDA` -- `SPEED`/`SETFMT`/`CHANNELS`
(drain first), `RESET`, `SETTRIGGER`, `SYNC`, `close` -- arrives from a syscall
that holds the BKL, and spun on `HDA` while holding it. The parked writer needs the
BKL to be scheduled again, so it could never release `HDA`; every other core then
queued for the BKL at its next syscall, fault or switch: compositor, wifi station
daemon and sshd included. A second Chromium configuring the device (or the first
one's own teardown closing it) is exactly that second operation.

**The user called it before anyone read the code:** "what if chrome didn't die with
kiosk and held the dev dsp and another chrome trying to access it caused a
deadlock". That is this bug. The only refinements are that the old Chromium only
has to be *using* the device (writing, or closing as it dies), not merely alive,
and that the second user can be any operation that takes `HDA`. An independent read
of the source (`YOGA_CHROMIUM_HANG_HYPOTHESES.md`) ranked the same cycle first, and
the hold had been flagged by the lock audit (`UNNECESSARY_LOCKS_AUDIT.md` D1) the
same day.

## Fix

`Hda::write`, `push_silence` and the new `Hda::drain_step` never wait: they do what
the ring has room for and return. `dsp_write` and `drain` loop them, taking `HDA`
for one step and calling `pause()` (yield in a process, spin at boot) with the lock
dropped. `dsp_stop` prints its underrun count after the lock is gone.

## Verified

QEMU rig (q35, KVM, `intel-hda`, 4 vCPUs): `dd if=/dev/zero of=/dev/dsp` parks on a
full ring, then `aplay` configures the device.

| kernel | result |
|---|---|
| before | guest stops after the second user starts; `aplay` never returns (150 s) |
| after | `aplay` rc 0 in 3.6 s, the writer finishes, script completes |

Build: amd64 `headless,fbcon,sound` and the yoga set (`no-tests,vfat,ext4,sound`);
clippy clean on `akuma-drivers-amd64`. Only the main amd64 kernel links the driver.

## Second bug behind it: a held stream outlived its opener

With the deadlock fixed, the same restart sequence on the yoga left the machine up,
but every Chromium after the first played no sound and froze mid-clip: its video
waits on the audio clock. When Chromium shuts a stream down, ALSA's `stop` sends
`SNDCTL_DSP_SETTRIGGER(0)`, which discards the ring and **holds** the stream until
output is enabled again. `oss::opened` reset only the OSS accounting, and set its
trigger to "enabled", while the HDA side stayed held: the next opener's writes
filled the ring, a held stream never starts, and the writer waited forever
(unkillable, F14). A plain `dd of=/dev/dsp` hung the same way. `opened` now resets
the backend unheld (`crates/akuma-virtio-sound/src/lib.rs`).

## Verified on yoga7

`/root/restart.sh`: three rounds of start Chromium on the clip, 50 s, `kill` the
kiosk, 3 s; then a final start. Audio teed through an `.asoundrc` `file` plugin.

| kernel | machine | audio per round |
|---|---|---|
| neither fix (20:21 UTC) | off the network after the first restart; reset | - |
| lock fix only | up, load 0 | round 1 only; later Chromiums frozen mid-clip, `dd` to `/dev/dsp` hangs |
| both fixes | up, load 0 | all four: 7.3-7.7 MB each, the soundtrack's levels second by second; the final clip ends at 0:30 |

## YouTube on the everyday boot (2026-12-10)

The first real-world run of both fixes, on the everyday boot (`grub.cfg` entry 0: all
12 cores, herd defaults, wifi auto), with kernel `06d8aa4c` (both fixes, speakers at
0 dB, the wifi changes of `YOGA7_WIFI_MISSED_SCANS.md`). Chromium ran under the kiosk
compositor in herdr's second pane (`KIOSK_HERDR=1 kiosk-chromium <url>`), opened
paused on

**[KHORNE BERSERKER Takes Me To The GYM](https://youtu.be/8Myur8gGo9I)**
(Deadlifts For The Dark Gods, 11:01).

The user pressed play: **"it plays fine and the sound works too"**. Picture and sound
came from YouTube through Chromium, ALSA, `/dev/dsp` and the HDA, on Akuma, in a
terminal multiplexer pane, on the laptop's own speakers.

## Still open

- A write or drain still waits **without a time bound** if the controller stops
  advancing, and does not notice a pending kill (now a stuck process, not a stuck
  machine). `proposals/FUTURE_WORK.md` F14.
- One shared stream: any opener's `close` drains and stops it, and a second
  opener's parameter ioctls change the first one's device. OSS's answer is
  `EBUSY` on a second open. F14.
- yoga7, later the same evening (old kernel): after a replay the panel showed black
  with the player controls and Super+q did nothing, while sshd answered, load was 0
  and the kiosk still answered its screenshot signal with a frame. Not this
  deadlock (the machine was alive); likely the held stream above, if Chromium
  reopened the device for the replay. Unconfirmed. F11.
- Killing the kiosk leaves one or two `chrome_crashpad_handler` processes per
  Chromium behind (six after three restarts).

## Background

- [YOGA_CHROMIUM_HANG_HYPOTHESES](YOGA_CHROMIUM_HANG_HYPOTHESES.md)
- [UNNECESSARY_LOCKS_AUDIT](UNNECESSARY_LOCKS_AUDIT.md) § D1, which flagged the hold
- [SOUND_YOGA7_ALSA_AND_PI_FUTEXES](SOUND_YOGA7_ALSA_AND_PI_FUTEXES.md)
