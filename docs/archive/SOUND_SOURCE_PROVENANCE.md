# Sound and video work: what outside source was read (2026-12-05..12-10)

Branch `sound-yoga`. On 2026-12-10 the user asked which outside source the sound and video work touched, under
which licence, and whether our files owe credit. We want to be **extra respectful towards the developers whose work
taught us**. This record comes from the tool calls in the Claude session transcript and in Codex's session logs, not
from memory.

No Linux kernel source was read. No GPL-only code was read by us. Nothing below was copied into Akuma.

## Acknowledgements

- **The ALSA project, and Takashi Iwai** for alsa-plugins' OSS plugins (`pcm_oss`, `ctl_oss`). Every ALSA program
  that plays on Akuma (Chromium, mpv, aplay) does so through his `pcm_oss`, unmodified.
- **The FreeBSD sound developers, Stephane E. Potvin, Ariff Abdullah and Alexander Motin** for `hdac.c`. It
  told us how AMD HD Audio controllers turn on PCIe snoop.
- **Hannu Savolainen and 4Front Technologies** for the OSS API, and FreeBSD for keeping `soundcard.h`.
- **The Chromium, FFmpeg and mpv developers.** Their programs are what we test against.

## What was read

| When | Who | Source | Licence | How | What it informed |
|---|---|---|---|---|---|
| 12-09 14:20 | Claude | alsa-plugins `oss/pcm_oss.c` | LGPL-2.1-or-later | Downloaded; read almost all of it | The OSS layer behind `/dev/dsp` (a crate of its own, the ioctl handling in glue, the state in `akuma-virtio-sound`, the backend's trigger and position hooks and the poll readiness). **Removed from the branch's history on 2026-12-10** (below). |
| 12-09 14:20, 23:29 | Claude | alsa-plugins `oss/ctl_oss.c` | LGPL-2.1-or-later | Searched with grep (14:20); read the open and ioctl sections (23:29) | A `/dev/mixer` prototype, **not committed**, by the user's decision. A mixer, if wanted, is to be written clean-room. |
| 12-09 14:21 | Claude | FreeBSD `sys/dev/sound/pci/hda/hdac.c`, `hdac.h` | BSD-2-Clause | Searched for the AMD snoop setting | `crates/akuma-hda/src/controller.rs` `AMD_SNOOP_REG`/`amd_snoop` (one fact); credited in the code comment and in `THIRD_PARTY_NOTICES.md` |
| 12-09 15:08 | Claude | Chromium `media/audio/linux/audio_manager_linux.cc` | BSD-3-Clause | Searched for its audio switches | The Chromium flags in `overlays/yoga7/rootfs/usr/local/bin/kiosk-chromium`; no code |
| 12-09 23:29 | Claude | FreeBSD `sys/sys/soundcard.h` | BSD-2-Clause | Read the mixer numbers and the `mixer_info` layout | Only the uncommitted mixer prototype |
| 12-09 23:59 | Claude | FreeBSD ports `audio/alsa-plugins` (Makefile, file list) | BSD-2-Clause (ports) | To check whether FreeBSD has its own `ctl_oss`. It has not: the port builds alsa-project's source. | Nothing |
| 12-09 22:46 | Codex | alsa-plugins `oss/pcm_oss.c` | LGPL-2.1-or-later | Opened, searched for `SETTRIGGER` | Prose in [`YOGA_CHROMIUM_HANG_HYPOTHESES.md`](YOGA_CHROMIUM_HANG_HYPOTHESES.md) |
| 12-09 02:38 | Codex | FFmpeg `libavdevice/fbdev_enc.c`, `fbdev_common.c`, the FFmpeg 9.1 source tarball; mpv `player/video.c` | LGPL-2.1-or-later (parts of FFmpeg GPL) | Downloaded into Codex's sandbox and searched | Measurements and prose in [`VIDEO_FFMPEG_FRAMEBUFFER.md`](VIDEO_FFMPEG_FRAMEBUFFER.md); no code |

Binaries from Alpine packages (alsa-plugins, alsa-utils, Chromium, mpv, FFmpeg) were installed on the yoga and on
scratch QEMU images and run as programs, as any distribution does. None is in this repository.

## What was done about it (2026-12-10)

At the user's request:

- The branch was deleted from `origin` (public on GitHub from 2026-12-10 01:22 to about 02:20 +02:00). It lives on
  in the private `litter` remote only.
- The downloaded alsa-plugins sources were deleted from the session scratch space.
- The branch's history was rewritten with `git filter-branch`: every commit lost the OSS layer. What stayed is the
  HDA hardware work (AMD controllers, the ALC287 and its quirks, the ring, the lock fix, the speaker level), which
  came from the HD Audio specification, the hardware and FreeBSD's BSD-licensed `hdac.c`, and `/dev/dsp`'s plain
  write, format, rate and channel calls, which predate this work.
- Codex (`gpt-6.1-sol`) rewrites the OSS layer from scratch, from the OSS 4Front programmer's guide, FreeBSD's
  BSD-licensed sound sources and the observed behaviour of programs, without reading alsa-plugins, ALSA or Linux,
  or this branch's sound records.

## The rule from here

The user's rule, 2026-12-10: **code we commit must not be written after reading GPL or LGPL source.** BSD and other
permissive sources may be read, and are credited in `THIRD_PARTY_NOTICES.md` when they tell us a fact. A
component that needs knowledge of a GPL/LGPL program's behaviour is written clean-room, from public specifications,
permissive sources and observed behaviour, by an agent that has not read the program.

The removed OSS layer was written under the earlier rule ("FreeBSD, NetBSD and alsa-plugins sources are fine").

## Background

- [`SOUND_YOGA7_ALSA_AND_PI_FUTEXES.md`](SOUND_YOGA7_ALSA_AND_PI_FUTEXES.md), [`AKUMA_MEDIA_ECOSYSTEM.md`](AKUMA_MEDIA_ECOSYSTEM.md)
- `THIRD_PARTY_NOTICES.md` § "Written from observation, not copied"
