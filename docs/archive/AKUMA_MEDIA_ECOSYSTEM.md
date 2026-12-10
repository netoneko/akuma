# Akuma's media ecosystem: from headless Chromium to YouTube with sound (2026-10-07..12-10)

On 2026-12-10 the yoga7 played
**[KHORNE BERSERKER Takes Me To The GYM](https://youtu.be/8Myur8gGo9I)** on YouTube, with picture and sound, in
Chromium, in herdr's second pane, on the everyday boot. The user pressed play: "it plays fine and the sound works too".

That run used the first OSS layer, which was written after reading LGPL source and was removed the same day. Its
replacement, written clean-room from the OSS specification and BSD sources, played the whole 11-minute video with sound
that evening: under mpv, in herdr's second pane, beside a late.sh chat, from a copy sent in over Akuma's own sshd.
The user: "worked perfectly fine, both ssh and the video".

This page tells how Akuma got there and how the parts fit together today. Each step's detail is in the record it links.

## Timeline

| Date | Step | Record |
|---|---|---|
| 2026-09-25..30 | **HDA from scratch** on the trashcan (ALC662): controller reset, CORB/RIRB, then a rewrite against the spec, with routes derived from the codec graph. `wavplay` played music through `/dev/dsp`. | [`AKUMA_AMD64_HDA_REWRITE.md`](AKUMA_AMD64_HDA_REWRITE.md), [`AKUMA_AMD64_HDA_AUDIO_BRIEF.md`](AKUMA_AMD64_HDA_AUDIO_BRIEF.md) |
| 2026-10-05 | **wgpu on `/dev/fb0`** (`akuma-cli-wgpu`, then the rio terminal). This was the first GPU-style userspace on the framebuffer. | [`AKUMA_AMD64_WGPU_KERNEL_WORK.md`](AKUMA_AMD64_WGPU_KERNEL_WORK.md) |
| 2026-10-07..09 | **Headless Chromium via kami.** Chromium's DevTools screencast was blitted onto `/dev/fb0`. It took 36 kernel fixes: AF_UNIX `SCM_RIGHTS`, shared-writable unlinked files, RWX maps, a 448-thread table, the realtime clock, pipe and fd limits, native `SIGKILL`. | [`CHROMIUM_ON_AKUMA.md`](CHROMIUM_ON_AKUMA.md), [`AKUMA_AMD64_CHROMIUM_KERNEL_WORK.md`](AKUMA_AMD64_CHROMIUM_KERNEL_WORK.md) |
| 2026-11-30 | **The kiosk compositor** (`userspace/graphics/kiosk-rs`) puts Chromium on `/dev/fb0` through wgpu as a **native Wayland client**, and kami was retired. The same day added `/dev/fb0` regions (the kiosk fills herdr's second pane), touchpad pointer routing and Super+q. The user scrolled akuma.sh and played the dinosaur game. | [`KIOSK_RS_WGPU_FRAMEBUFFER.md`](KIOSK_RS_WGPU_FRAMEBUFFER.md), [`KIOSK_HERDR_POINTER.md`](KIOSK_HERDR_POINTER.md) |
| 2026-11-30 | **Kiosk speed-ups:** every core on the yoga, damage-only presents, and a fixed vblank grid, giving 60 fps scrolling. | [`KIOSK_RS_WGPU_FRAMEBUFFER.md`](KIOSK_RS_WGPU_FRAMEBUFFER.md) |
| 2026-12-05 | **Sound becomes optional** and lives in its own crate, `akuma-virtio-sound`, which holds the OSS layer and the HDA backend seam. It sits behind the kernel's `sound` feature. | — |
| 2026-12-05..08 | **Firefox** runs in the same kiosk. This needed memfd seals, seccomp `TSYNC`, `clone` on `child_stack` for the fork server, `pipe2(O_NONBLOCK)`, `PR_SET_PDEATHSIG` and more. | [`FIREFOX_ON_AKUMA.md`](FIREFOX_ON_AKUMA.md) |
| 2026-12-09 | **Video.** ffmpeg plays 720p and 1080p H.264 into `/dev/fb0` in real time. Chromium `<video>` needed one fix (`eventfd2` with unknown flags must fail). After it, Chromium plays 24.0 of 24 fps at 720p and 29.5 of 30 fps at 1080p, full screen on the yoga. mpv got `wp_viewporter` in the kiosk and drops 0 frames. | [`VIDEO_FFMPEG_FRAMEBUFFER.md`](VIDEO_FFMPEG_FRAMEBUFFER.md) |
| 2026-12-09 | **Sound on the yoga:** the AMD HDA controller and the ALC287 codec, plus ALSA programs through `/dev/dsp` (alsa-plugins' OSS plugin, `/etc/asound.conf`). It also needed PI futexes, because libpulse aborted on `ENOSYS`. mpv played with sound, avsync +0.00. | [`SOUND_YOGA7_ALSA_AND_PI_FUTEXES.md`](SOUND_YOGA7_ALSA_AND_PI_FUTEXES.md) |
| 2026-12-09 | **Chromium with sound hung the machine.** The HDA lock was held across a yield while the BKL was held. The user diagnosed it: a Chromium that did not die held `/dev/dsp`, and the next one deadlocked. A second bug: a stopped stream stayed held for good. Both were fixed, and four restart rounds then played audio. | [`SOUND_DSP_LOCK_HELD_ACROSS_YIELD.md`](SOUND_DSP_LOCK_HELD_ACROSS_YIELD.md), [`YOGA_CHROMIUM_HANG_HYPOTHESES.md`](YOGA_CHROMIUM_HANG_HYPOTHESES.md) |
| 2026-12-09 | **Speaker level:** 64 % of 0 dB was too quiet, so it went to 0 dB. On 12-10 that was too loud, so it went to 85 % (about -10 dB). | [`../reference/subsystems/drivers/hda.md`](../reference/subsystems/drivers/hda.md) |
| 2026-12-09 | **Wifi joins faster and stays joined.** It tries the last network first and moves off a network the driver cannot find. This matters because the browser needs the network. | [`YOGA7_WIFI_MISSED_SCANS.md`](YOGA7_WIFI_MISSED_SCANS.md) |
| **2026-12-10** | **YouTube with picture and sound**, on the everyday boot, in a herdr pane. | [`SOUND_DSP_LOCK_HELD_ACROSS_YIELD.md`](SOUND_DSP_LOCK_HELD_ACROSS_YIELD.md) § YouTube |
| 2026-12-10 | **The OSS layer is rewritten clean-room.** The first layer was written after reading alsa-plugins' `pcm_oss.c` (LGPL), so it was removed from the branch's history. The new one was written from the 4Front OSS manual and BSD sources by an agent that had not read the old one. It adds the crate `akuma-oss` (wire ABI, fragment geometry, byte accounting; `forbid(unsafe_code)`, no allocation). A follow-up fix (`e42f2590`) makes a surviving writer restart playback after another opener's close. The project rule that came out of this is in `CLAUDE.md`: no GPL or LGPL source is read for committed work. | [`OSS_CLEANROOM_REWRITE.md`](OSS_CLEANROOM_REWRITE.md), [`SOUND_SOURCE_PROVENANCE.md`](SOUND_SOURCE_PROVENANCE.md) |
| 2026-12-10 | **The new layer on the yoga.** mpv and Chromium played a local clip through `/dev/dsp` to the end (mpv: 0 of 429 stats with dropped frames, A/V sync within 0.3 ms). Chromium's YouTube player stopped at 0:42 on every load (open, below). | [`OSS_CLEANROOM_REWRITE.md`](OSS_CLEANROOM_REWRITE.md) § On yoga7 |
| **2026-12-10** | **The whole video with sound, heard, on the clean-room layer**: `kiosk-mpv /root/khorne-berserker.mp4` (fetched with yt-dlp; 11:02, H.264 1080p, AAC 44.1 kHz resampled to 48 kHz by ALSA's `plug`). It was copied in over Akuma's sshd on wifi: 223 MB in 6 m 50 s, md5 intact. | [`OSS_CLEANROOM_REWRITE.md`](OSS_CLEANROOM_REWRITE.md) § On yoga7 |

## How the parts connect

```
                         YouTube (TLS over wifi)
                                  │
   ┌──────────────────────── Chromium (Alpine musl build, --no-sandbox --no-zygote) ─────────────────────┐
   │  renderers (≤4), V8, software raster ─► wl_shm buffers          audio: ALSA (libasound) ─► plug      │
   └───────────────┬────────────────────────────────────────────────────────────────┬────────────────────┘
                   │ Wayland (AF_UNIX + SCM_RIGHTS, memfd)                        │ alsa-plugins `oss`
                   ▼                                                                ▼
   kiosk compositor (/bin/kiosk, kiosk-rs + wgpu)                         /dev/dsp (OSS ioctls)
     owns a /dev/fb0 region = herdr's pane                                          │
     pointer from /dev/input/mouse0, keys from the console                          ▼
                   │                                                  akuma-virtio-sound::oss (device)
                   ▼                                                  over akuma-oss (ABI, geometry)
   /dev/fb0 regions (kernel) ── fbcon draws the rest (herdr)                         │ hda_backend seam
                   │                                                                ▼
                   ▼                                                  akuma-drivers-amd64::hda (`hda` feature)
              panel (1920x1200)                                         BDL ring DMA ─► controller ─► ALC287
                                                                          codec routes from akuma-hda ─► speakers
```

**Kernel side**
- **Display.** `/dev/fb0` comes from the multiboot2 framebuffer, with regions so that one owner can claim a rectangle. `fbcon` (feature `fbcon`) draws the console and herdr everywhere else.
- **Input.** The touchpad feeds `/dev/input/mouse0` and routes pointer events to the region's owner. The keyboard goes to the console, which the kiosk drains while it holds focus.
- **Sound.** `/dev/dsp` is a single OSS device. `akuma-oss` (pure, host-tested) owns the OSS wire ABI, the bounded fragment geometry and the byte accounting. `akuma-virtio-sound::oss` keeps the one device's state (triggers, drain, the shared stream). Both are clean-room code ([`OSS_CLEANROOM_REWRITE.md`](OSS_CLEANROOM_REWRITE.md)). `akuma-drivers-amd64::hda` is the backend: a ring of buffer descriptors, step-wise writes, and never a wait with its lock held. `akuma-hda` is the host-tested codec half: graph walk, routes, verb encoders, gain.
- **What Chromium itself needs from the kernel.** The Linux ABI it already expects: AF_UNIX with fd passing, memfd and shared mappings, futexes (PI included), eventfd and epoll, about 450 threads, timers. Every one of these was a fix in the records above.
- **Networking.** The MT7925 station in the kernel does the WPA2 handshake. `/bin/wifi auto` picks the network. smoltcp provides TCP, and Chromium does its own TLS.

**Userspace side**
- **Chromium** is Alpine's package, run directly as `/usr/lib/chromium/chromium` with flags that turn off the GPU, the sandbox and the zygote.
- **kiosk-rs** is the Wayland compositor. It is the only process that draws Chromium's pixels onto the screen.
- **The ALSA plumbing.** `/etc/asound.conf` makes the default PCM a `plug` (48 kHz, S16, stereo) over alsa-plugins' `oss` PCM on `/dev/dsp`. alsa-plugins-oss and alsa-utils were installed by hand with `apk.static`.
- **Launchers.** `overlays/yoga7/rootfs/usr/local/bin/kiosk-{chromium,ff,mpv}` start each program under the kiosk. Run with `KIOSK_HERDR=1`, they start it in a herdr pane. Use these for sound: GRUB entry 9's own session (`overlays/kiosk`'s `/usr/local/bin/kiosk`) is the pointer click test, and it starts Chromium with `--mute-audio`.
- **Media on the yoga's p5.** `/root/khorne-berserker.mp4` (the whole video, with sound), `/root/video-test/bbb-1080-audio.mp4` (30 s with sound), `bbb-{720,1080}.mp4` (picture only) and `/root/snd/tone{48,441}.wav` (for `aplay`).
- **herdr** manages the panes. `herdr pane run <pane> "<cmd>"` started the browser for this result.

## Volume today

There is no mixer (FUTURE_WORK F13). These are the ways to set the volume:

| Where | How | Takes effect |
|---|---|---|
| **The player** | YouTube's slider, or mpv's `9`/`0` keys (software scaling) | Immediately, for that program only |
| **ALSA, every ALSA program** | Add a `ttable` scaling to the `plug` in `/etc/asound.conf`, e.g. `ttable.0.0 0.5` and `ttable.1.1 0.5` for half amplitude (-6 dB). **Not yet tried on Akuma.** | At the next stream open |
| **The kernel default** | `SPEAKER_DAC_PCT` (speakers, 85) and `DAC_PCT` (jacks, 64) in `crates/akuma-drivers-amd64/src/hda.rs`; rebuild and redeploy | At boot |

`alsamixer` fails with "cannot find card '0'", because there is no ALSA ctl device.

## Still open

- **F13: no mixer.** A `/dev/mixer` with OSS `SOUND_MIXER_*` over the DAC amp would let alsa-plugins' `ctl_oss` give `alsamixer` and a volume key something to drive.
- **F14:** `/dev/dsp` is one shared stream with no `EBUSY`, and any opener's `close` drains it. Since the clean-room layer, writes and `SYNC` give way to signals and a second opener cannot change active parameters. `close` still waits for the drain with no bound and no signal check.
- **Chromium start-up** takes tens of seconds, because amd64 exec loads the whole image eagerly. Demand paging would bring it closer to Linux.
- **`chrome_crashpad_handler` processes** outlive their browser.
- **YouTube stops at 0:42.** On the 2026-12-10 kiosk boot (entry 9), every load of the video stopped at 0:42–0:43 with "Something went wrong", one of them launched with `--mute-audio`. So it is a stream fetch, not sound. The same video had played in Chromium in the morning, on a different boot.
- **ALSA's OSS plugin refuses some latencies.** `snd_pcm_set_params` fails with "Unable to set period time" when the request lands just off a power-of-two period (`aplay -B 42652` fails, `-B 42666` passes). The device's answers do not change this, so the kernel cannot fix it. Chromium's request depends on the stream, so only some videos come out silent; `CHROMIUM_FLAGS=--audio-buffer-size=1024` avoided it once ([`../reference/subsystems/drivers/hda.md`](../reference/subsystems/drivers/hda.md) § OSS for ALSA programs).
- **sshd throughput over wifi** was about 540 KB/s for the 223 MB copy. Nobody has measured a baseline on Pop's sshd over the same link yet.

## Background

- [`CHROMIUM_ON_AKUMA.md`](CHROMIUM_ON_AKUMA.md), [`FIREFOX_ON_AKUMA.md`](FIREFOX_ON_AKUMA.md), [`VIDEO_FFMPEG_FRAMEBUFFER.md`](VIDEO_FFMPEG_FRAMEBUFFER.md)
- [`SOUND_YOGA7_ALSA_AND_PI_FUTEXES.md`](SOUND_YOGA7_ALSA_AND_PI_FUTEXES.md), [`SOUND_DSP_LOCK_HELD_ACROSS_YIELD.md`](SOUND_DSP_LOCK_HELD_ACROSS_YIELD.md)
- [`OSS_CLEANROOM_REWRITE.md`](OSS_CLEANROOM_REWRITE.md), [`SOUND_SOURCE_PROVENANCE.md`](SOUND_SOURCE_PROVENANCE.md)
- [`KIOSK_RS_WGPU_FRAMEBUFFER.md`](KIOSK_RS_WGPU_FRAMEBUFFER.md), [`KIOSK_HERDR_POINTER.md`](KIOSK_HERDR_POINTER.md)
