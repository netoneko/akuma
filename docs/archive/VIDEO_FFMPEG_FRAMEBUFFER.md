# H.264 video on Akuma: ffmpeg into `/dev/fb0` (2026-12-09)

Can Akuma play ordinary video (720p and 1080p H.264, what YouTube serves) onto its framebuffer, and how fast? First
pass by Codex (`gpt-6.1-sol`) in its own sandbox, then measured under KVM on the workstation. The run on real hardware
(the yoga) is in progress; see **Open**.

## Answer so far

**Yes for ffmpeg.** `ffmpeg ... -pix_fmt bgra -f fbdev /dev/fb0` draws into Akuma's framebuffer, and 720p plays in
real time. 1080p does not keep up once each frame is also scaled and converted for the panel. mpv and Chromium were not
measured: mpv has no framebuffer output and its bundle was broken, and Chromium dies at start on the rig.

## Samples

Big Buck Bunny, © 2008 Blender Foundation, CC BY 3.0. Stream-copied extracts of the Blender downloads, video only:

| clip | source | video | length |
|---|---|---|---|
| `bbb-720.mp4` (12.2 MB) | `big_buck_bunny_720p_h264.mov`, from 120 s | H.264 Main 3.1, 1280x720, 24 fps, 3.9 Mb/s | 25 s, 601 frames |
| `bbb-1080.mp4` (7.9 MB) | `bbb_sunflower_1080p_30fps_normal.mp4`, from the key frame at 122.4 s | H.264 High 4.1, 1920x1080, 30 fps, 2.5 Mb/s | 25 s, 752 frames |

## Players

- **johnvansickle.com static ffmpeg 7.0.2** (glibc, 80 MB). Aborted with `FATAL: kernel too old` on every run until
  `uname -r` became `6.6.6-akuma-<version>` ([UNAME_LINUX_COMPAT_RELEASE](UNAME_LINUX_COMPAT_RELEASE.md)).
- **A minimal static ffmpeg 9.1** Codex built from source (musl, 5.3 MB, H.264 decoder and the `fbdev` output only).
- **Alpine 3.25's ffmpeg 9.1 and mpv 0.42**, run from an unpacked library bundle. Codex's trimmed bundle left out
  libplacebo, libarchive, rubberband and lua, so mpv died on symbol relocations (`pl_gpu_set_cache`,
  `lua_createtable`): a packaging error, not a kernel one. mpv's outputs include `drm`, `wlshm` and `image` but **no
  `fbdev`**, so on Akuma it can only show video through the kiosk compositor (`wlshm`).

## Results

### KVM, workstation (Ryzen 7 8845HS), 4 vCPUs

The amd64 kernel (default features, built from 098e8fb6 with the first, `6.6.0-akuma` release) on the kiosk rig, `amd64/run-kiosk.sh`: OVMF, GRUB's
1280x800x32 GOP framebuffer, NVMe root. 600 frames each. "to fb" scales to 1280x800, letterboxed, and converts to
BGRA; "real time" is ffmpeg's `-re`.

| case | glibc 7.0.2, 720p | musl 9.1, 720p | glibc 7.0.2, 1080p | musl 9.1, 1080p |
|---|---:|---:|---:|---:|
| decode only, 1 thread | 21 fps | 23 fps | 7.3 fps | 7.7 fps |
| decode only, all threads | 58 fps | 61 fps | 20 fps | 27 fps |
| to fb, as fast as possible | 33 fps | 39 fps | 10 fps | 12 fps |
| to fb, real time | 24 fps (1.0x) | 21 fps (0.89x) | 11 fps (0.38x) | 11 fps (0.37x) |

The host itself (Linux, Alpine's ffmpeg 9.1, measured while a parallel build ran) decodes 720p at 28 fps on one thread
and 99 fps on all 16; 1080p at 9 and 35. One-thread decode under Akuma is within ~20 % of the host's. The 1080p
framebuffer runs are bound by the single-threaded scale and pixel conversion, not by decoding (decode alone reaches
20-27 fps).

A box (`box run`, overlay root) running the glibc ffmpeg decoded 200 frames of 720p at 37 fps on 2 vCPUs.

### TCG, Codex's sandbox

Codex had no `/dev/kvm`, so its VM ran under QEMU's software CPU: 0.2-0.5 fps. Those numbers only show that the path
works; it captured a frame drawn by ffmpeg into the 1280x800 framebuffer.

## Chromium

The kiosk rig with Chromium in `--kiosk` on a local page that plays the clips in `<video>` and counts frames
(`requestVideoFrameCallback`, `getVideoPlaybackQuality`) did not get as far as the page: Chromium exits 191 after
`FATAL:mojo/core/channel_linux.cc:192 Check failed: . : Invalid argument (22)` (`proposals/FUTURE_WORK.md` F6).

## Open

- **The yoga** (Ryzen AI, real panel): the kernel and the payload were staged and Akuma came up over wifi (43 s), then
  left the network before the matrix ran (2026-12-09).
- **Ryzen**: not reachable from the workstation that day.
- Chromium's `EINVAL` (F6), then `<video>` frame rates through the kiosk.
- mpv through the kiosk's `wlshm`, with a complete library bundle.
- Audio was off in every run.

## Background

- [UNAME_LINUX_COMPAT_RELEASE](UNAME_LINUX_COMPAT_RELEASE.md): why the glibc ffmpeg could not start.
- [KIOSK_RS_WGPU_FRAMEBUFFER](KIOSK_RS_WGPU_FRAMEBUFFER.md): the kiosk compositor and the framebuffer it draws on.
