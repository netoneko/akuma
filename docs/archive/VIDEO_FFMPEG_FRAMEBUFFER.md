# H.264 video on Akuma: ffmpeg into `/dev/fb0` (2026-12-09)

Can Akuma play ordinary video (720p and 1080p H.264, what YouTube serves) onto its framebuffer, and how fast? First
pass by Codex (`gpt-6.1-sol`) in its own sandbox, then measured under KVM on the workstation and on bare metal (the
yoga).

## Answer so far

**Yes for ffmpeg.** `ffmpeg ... -pix_fmt bgra -f fbdev /dev/fb0` draws into Akuma's framebuffer. On the yoga both 720p
and 1080p play in real time on the 1920x1200 panel, with headroom of 15-20x: scaled to the panel and converted to BGRA,
ffmpeg pushes 470-570 frames a second when it is not paced. **Chromium plays both in real time too**, full screen in the
kiosk: 24.0 of 24 fps at 720p and 29.5 of 30 fps at 1080p, after an `eventfd2` fix that it needed to start at all (see
**Chromium**). mpv plays too, inside the kiosk, after a `wp_viewporter` fix in the compositor and with a PI-futex shim (**mpv on the yoga**).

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

### Bare metal: the yoga (Ryzen AI, 12 threads), 1920x1200 panel

Akuma at a674777f (`6.6.6-akuma-0.0.10`), GRUB entry 0, ssh over the MT7925 wifi. 600 frames each; "to fb" scales to
1920x1200, letterboxed, and converts to BGRA; "real time" is ffmpeg's `-re`. Rates are 600 frames over ffmpeg's
`rtime` (its own `fps=` column reads 0.0 when a run ends in under a second).

| case | glibc 7.0.2, 720p | musl 9.1, 720p | glibc 7.0.2, 1080p | musl 9.1, 1080p |
|---|---:|---:|---:|---:|
| decode only, 1 thread | 354 fps | 360 fps | 206 fps | 211 fps |
| decode only, all threads | 1435 fps | 1357 fps | 1017 fps | 962 fps |
| to fb, as fast as possible | 568 fps | 545 fps | 468 fps | 469 fps |
| to fb, real time | 24.4 fps (1.0x) | 24.4 fps (1.0x) | 30.1 fps (1.0x) | 30.1 fps (1.0x) |

All 16 runs exited 0. The two ffmpeg builds are within a few per cent of each other; the glibc one only runs at all
because of the Linux-shaped release.

### KVM, workstation (Ryzen 7 8845HS), 4 vCPUs: clock-throttled, read as "it works"

**The workstation's cores were held at ~700 MHz** throughout (on AC, battery full, `performance` governor, amd-pstate
`active`, `scaling_max_freq` 5.1 GHz): the same glibc ffmpeg decodes the 720p clip on the host itself at 21 fps on one
thread, against 354 on the yoga. Every number below is therefore 7-17x low and says only that the path works under
KVM, not how fast it is.

The amd64 kernel (default features, built from 098e8fb6 with the first, `6.6.0-akuma` release) on the kiosk rig, `amd64/run-kiosk.sh`: OVMF, GRUB's
1280x800x32 GOP framebuffer, NVMe root. 600 frames each. "to fb" scales to 1280x800, letterboxed, and converts to
BGRA; "real time" is ffmpeg's `-re`.

| case | glibc 7.0.2, 720p | musl 9.1, 720p | glibc 7.0.2, 1080p | musl 9.1, 1080p |
|---|---:|---:|---:|---:|
| decode only, 1 thread | 21 fps | 23 fps | 7.3 fps | 7.7 fps |
| decode only, all threads | 58 fps | 61 fps | 20 fps | 27 fps |
| to fb, as fast as possible | 33 fps | 39 fps | 10 fps | 12 fps |
| to fb, real time | 24 fps (1.0x) | 21 fps (0.89x) | 11 fps (0.38x) | 11 fps (0.37x) |

The host itself (Linux, Alpine's ffmpeg 9.1, the same clock) decodes 720p at 28 fps on one thread and 99 fps on all 16;
1080p at 9 and 35. One-thread decode under Akuma is within ~20 % of the host's at the same clock.

A box (`box run`, overlay root) running the glibc ffmpeg decoded 200 frames of 720p at 37 fps on 2 vCPUs.

### TCG, Codex's sandbox

Codex had no `/dev/kvm`, so its VM ran under QEMU's software CPU: 0.2-0.5 fps. Those numbers only show that the path
works; it captured a frame drawn by ffmpeg into the 1280x800 framebuffer.

## Chromium

The kiosk rig with Chromium in `--kiosk` on a local page that plays the clips in `<video>` and counts frames
(`requestVideoFrameCallback`, `getVideoPlaybackQuality`) did not get as far as the page: Chromium exits 191 after
`FATAL:mojo/core/channel_linux.cc:192 Check failed: . : Invalid argument (22)` (`proposals/FUTURE_WORK.md` F6).

The check is a probe, not a failure of a real call: at start mojo calls `eventfd2(0, ~0)` and `PCHECK`s that it
**fails** with `EINVAL`, `ENOSYS` or `EPERM`. `akuma-syscalls-eventfd` refused the flags, but the glue's
`eventfd_create` turned the refusal into eventfd id 0 and `sys_eventfd2` handed back a descriptor, so the probe
succeeded and Chromium aborted with the stale `errno` (`EINVAL`, from an earlier `readlink`). Fixed in 8b70df2d: the
glue propagates the crate's `EINVAL` before any fd exists. Found with `strace_err` on the kiosk rig; the failing call
was not in the trace because it succeeded.

With the fix Chromium on the rig starts, loads the page (served by the system `/bin/busybox httpd`; the test bundle's
busybox has no `httpd` applet) and plays both clips. It reports H.264 Main and High as `probably` supported. On the
throttled workstation (above), at 1280x800, 20 s samples:

| clip | frames decoded | dropped | delivered | media clock |
|---|---:|---:|---:|---:|
| 720p, 24 fps | 137 | 110 | 1.3 fps | 0.28x |
| 1080p, 30 fps | 52 | 33 | 0.9 fps | 0.45x |

Those say Chromium's software decode, its compositor and the kiosk's `wl_shm` path all work on Akuma, not how fast they
are: ffmpeg at the same clock did 24 fps for the same clip.

### Chromium on the yoga

Akuma at 8b70df2d (the fix), GRUB entry 7, the yoga's own Chromium 158 and `/bin/kiosk`, the same flags as the rig
(`--no-zygote --no-sandbox --disable-gpu ... --kiosk`). The page is opened as `file://` with
`--allow-file-access-from-files`, and its counters read from Chromium's stderr (`--enable-logging=stderr
--log-level=0`): the yoga's busybox has no `httpd` applet either. On the kernel without the fix the same run aborted
in mojo, as on the rig. 20 s samples, the video scaled to the 1920x1200 panel:

| clip | frames decoded | dropped | delivered | `requestVideoFrameCallback` | media clock |
|---|---:|---:|---:|---:|---:|
| 720p, 24 fps | 482 | 2 | 23.98 fps | 23.98/s | 1.00x |
| 1080p, 30 fps | 600 | 10 (1.7 %) | 29.49 fps | 29.54/s | 1.00x |

### mpv on the yoga

Alpine's mpv 0.42 with its whole dependency closure (`apk.static --root ... add mpv mesa-dri-gallium`, 166 packages,
410 MB), unpacked into p5's `/root/mpv-root` and run through that root's own loader
(`/root/mpv-root/lib/ld-musl-x86_64.so.1 --library-path ...`), so Chromium's system libraries are untouched. Same
kernel and entry as above, inside `/bin/kiosk`, `--vo=wlshm --hwdec=no --no-audio --fs --length=20`. Two blockers,
in order:

- **`Compositor doesn't support the required wp_viewporter protocol!`**: fatal for every mpv Wayland output (`wlshm`,
  `gpu`); `drm` has no `/dev/dri`. Fixed in kiosk-rs 4c61d77 (`ViewporterState` + `delegate_viewporter!`; smithay's
  surface render elements already apply the viewport).
- **`Assertion 'r == 0 || r == 95' failed ... pa_mutex_new()`**, `SIGABRT`, even with `--no-audio`. libpulse asks for a
  `PTHREAD_PRIO_INHERIT` mutex; musl's `pthread_mutexattr_setprotocol` probes `FUTEX_UNLOCK_PI` and returns the
  kernel's errno as is, and Akuma answers every PI futex op with `ENOSYS` (`akuma-syscalls-sync` `op.rs`). glibc maps
  that `ENOSYS` to `ENOTSUP`, which pulse accepts; musl does not. **Not fixed**: the runs below preload a 6-line shim
  (`--preload nopi.so`) whose `pthread_mutexattr_setprotocol` returns `ENOTSUP` for anything but `PTHREAD_PRIO_NONE`.

With both, 20 s samples, scaled to the panel (mpv's `frame-drop-count`; the compositor's `KIOSK_STATS=1`):

| clip | mpv played | dropped | compositor |
|---|---:|---:|---|
| 720p, 24 fps | 19 s of 20 | 0 | |
| 1080p, 30 fps | 19 s of 20 | 0 | 61 frames per 2.0 s, render 0.56 ms, present 0.85 ms, 140 Mpx/2 s copied |

One 2 s window in the 1080p run had a 1.67 s gap; `fbshot` was reading the framebuffer at that moment, and its PNG
shows the frame in place (letterboxed 1920x1080 in 1920x1200).

## Open

- **Wifi dropped for ~50 minutes** on the yoga after boot: Akuma answered ssh at 43 s, then the MAC left the LAN's ARP
  table, and the same boot (uptime 1:00) answered again later with the `mt7925` link counters clean.
- **`getrusage` user time is wrong**: ffmpeg's `-benchmark` reports `utime=0.003s` for a 1.7 s single-thread decode
  on the yoga (and `utime` below `rtime` on all-thread runs), so CPU time per frame could not be read from it. Cause:
  `group_cpu_time_us` sums only the group's live threads, and ffmpeg reads it after its decode threads have exited
  (`proposals/FUTURE_WORK.md` F7).
- **The workstation's 700 MHz clock** (above): re-measure the KVM table once it runs at its rated clock.
- **Ryzen**: not reachable from the workstation that day.
- **PI futexes** (`FUTEX_LOCK_PI`/`UNLOCK_PI`/`TRYLOCK_PI`): mpv needs a preload shim until they exist or the
  kernel's answer satisfies both libc probes (`proposals/FUTURE_WORK.md` F8). *Closed 2026-12-09: implemented,
  [SOUND_YOGA7_ALSA_AND_PI_FUTEXES](SOUND_YOGA7_ALSA_AND_PI_FUTEXES.md); no errno satisfies both probes.*
- Audio was off in every run.

## Background

- [UNAME_LINUX_COMPAT_RELEASE](UNAME_LINUX_COMPAT_RELEASE.md): why the glibc ffmpeg could not start.
- [KIOSK_RS_WGPU_FRAMEBUFFER](KIOSK_RS_WGPU_FRAMEBUFFER.md): the kiosk compositor and the framebuffer it draws on.
