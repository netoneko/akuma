# Sound on the yoga: AMD HDA, ALSA through /dev/dsp, PI futexes (2026-12-09)

Branch `sound-yoga`. Goal: sound from the yoga7's speakers, from the programs that
have it (mpv, Chromium, aplay), not only from `wavplay`.

## Result

| What | Where | Outcome |
|---|---|---|
| `wavplay`, `aplay` (44.1 kHz via `plug`, 48 kHz), `speaker-test` | yoga7 (ALC287) | **heard** by the user; 3 s files take 3.1-3.2 s |
| `mpv --ao=alsa` in the kiosk, 30 s 1080p H.264 + MP3 | yoga7 | **heard**; 0 dropped frames, avsync +0.00, no underrun |
| the same programs | QEMU q35 `intel-hda`, WAV audiodev | sample-exact (440/660 Hz L/R, peak 12000, no gaps) |
| Chromium `<video>` with sound | yoga7 | froze, did not play (user, 2026-12-09); see Open |
| Chromium `<video>` with sound | QEMU rig | audio service opens `/dev/dsp` and writes 25 s of **silence**; see Open |

## The path

```
mpv / aplay / Chromium ─ libasound ─ /etc/asound.conf: plug (48 kHz S16 2ch) ─ pcm_oss (alsa-plugins)
   ─ /dev/dsp ioctls + write + poll ─ glue term.rs / fs.rs / poll.rs ─ akuma_virtio_sound::oss ─ HDA ring
```

The OSS layer between `/dev/dsp` and the HDA ring that ALSA programs need
(removed from this branch 2026-12-10: it was written after reading alsa-plugins' LGPL source; a clean-room rewrite replaces it).

## The yoga's controller and codec

* PCI `c1:00.6` is AMD `1022:15e3`; `c1:00.1` (`1002:1640`) is the GPU's HDMI function and
  is skipped. AMD needs the snoop bit at config `0x42` (`(v & 0xf8) | 0x02`, from FreeBSD's
  `hdac`); on this machine it reads back 0 after the write. The driver flushes every DMA
  span anyway, so it does not matter here.
* The codec is a Realtek ALC287, subsystem `17aa:394c`. Speaker pin `0x14` is in the
  firmware's config; pin `0x17`, the second (bass) pair, is marked N/A (`0x411111f0`) but
  Pop!_OS drives it as an output. `akuma_hda::quirks` overrides it to `0x90170111`, keyed
  on codec vendor + AFG subsystem id (verb `F20`). No Linux source was read; the value
  comes from what Pop drives.
* The DACs have no 44.1 kHz; the default rate is 48 kHz.

## Bug: `/dev/dsp` was ENODEV on every amd64 kernel since 0c514604

0c514604 made sound opt-in: the root's `sound` feature lists `akuma-syscalls-glue/sound`,
but on amd64 glue is a dependency of `akuma-kernel-amd64`, not of the root, so the feature
never reached it and the `/dev/dsp` open arm was compiled out. `akuma-kernel-amd64`'s
`sound` now forwards `akuma-syscalls-glue/sound`, as `linux-compat` already did.
Verified: `wavplay` on QEMU and the yoga.

## Bug: libpulse aborted every musl program that links it (PI futexes)

mpv and Chromium's audio service died at start:

```
Assertion 'r == 0 || r == 95' failed at ../src/pulsecore/mutex-posix.c:57, function pa_mutex_new(). Aborting.
```

libpulse makes `PTHREAD_PRIO_INHERIT` mutexes. musl's `pthread_mutexattr_setprotocol`
probes `FUTEX_LOCK_PI` + `FUTEX_UNLOCK_PI` on a zero word and returns the kernel's errno
as is; Akuma answered `ENOSYS`. glibc's probe is a bare `UNLOCK_PI` and reads **only**
`ENOSYS` as "no PI", so no errno makes both libcs fall back: the ops were implemented
(they had been `ENOSYS` on purpose, on the grounds that a non-inheriting PI lock is worse
than none; Akuma has no thread priorities, so there is nothing to inherit).

* `akuma_syscalls_sync::pi`: word transitions (owner TID | `FUTEX_WAITERS`), a fixed-size
  FIFO waiter queue (no allocation on the contended path; full = `EAGAIN`), the
  `LOCK_PI`/`LOCK_PI2` deadline.
* `akuma_user_access::cmpxchg_user_u32`: userspace releases an uncontended PI lock with its
  own `cmpxchg` on another core, so the kernel's change to the word must be atomic against
  it (`WAKE_OP`'s read-then-write would lose that unlock). `ldaxr`/`stlxr` on AArch64,
  `lock cmpxchg` in the x86_64 fixup range.
* Glue: the three ops under one `IrqSpinlock`, so the queue and the waiters bit move
  together against `UNLOCK_PI`'s hand-off; the word is faulted in writable before the hold
  (a self-swap, which breaks CoW too), so nothing under the hold can fault.
* `taoxichuan` and the wasm kernel use `body.rs` and still answer `ENOSYS`.

Verified with a static musl test (`pthread_mutexattr_setprotocol` → 0; 4 threads
contending; `trylock` → `EBUSY`; `timedlock` → `ETIMEDOUT` after 300 ms; hand-off): Linux,
Akuma amd64 (KVM, 4 cores, 80 000 pairs; 18 s, each contended hand-off is a park/wake),
Akuma aarch64 (TCG, 4 cores, 800 pairs).

## Bug: exec of a large binary resolved its path once per 64 KiB

The eager loader (`akuma-elf`, amd64's only mode) reads a binary through
`ElfSource::Path`, and `read_at(path, …)` walked the directories for every
`SEGMENT_READ_WINDOW` (64 KiB): ~4 700 lookups of `/usr/lib/chromium/chromium` in
`/usr/lib`'s thousands of entries for one exec. Measured on the QEMU rig:

| | before | after |
|---|---:|---:|
| `cat` of the 299 MB binary | 10 s | 10 s |
| `chromium --version` (exec) | 108 s | 18 s |

The amd64 kernel does not preempt kernel code, so a core in that load was gone for the
duration, and Chromium execs itself once per child (GPU, renderer, utilities): with four
cores the rig stopped running anything else for minutes (a `sleep 60` took 300 s, the
`[PSTATS]` lines stopped). Fix: `ElfSource::path` resolves `(mount id, inode)` once and the
windows read by inode (`VfsHooks::read_at_by_inode`, from both exec runtimes); a refusal
falls back to the path read. FUTURE_WORK F2 (exec at ~2.7 MB/s) was this.

## Open

* **Chromium plays silence.** On the rig, with the exec fix, the audio utility opens
  `/dev/dsp` and the device receives zeros for 25 s; `Media` and `VideoFrameCompositor`
  sit in futex waits and the BKL spin counter reached 33 M. The device path is fine
  (aplay, mpv); the renderer is not feeding it.
* **A `/proc` reader hangs while Chromium starts.** A shell loop doing `readlink
  /proc/*/fd/*` and `cat /proc/*/cmdline` (and `ps`, `pgrep`) stopped for good, twice
  taking the whole guest with it (output cut mid-line). It also ran when the yoga
  dropped off the network. Not yet reduced.
* **The yoga froze with Chromium** (the user's report). Unreproduced on the machine; the
  rig's freezes above are the candidates.
* No mixer (`/dev/mixer`, ALSA ctl): mpv prints "Mixer attach error" and has no volume.
* The headphone jack on the yoga is N/A in firmware and untested.

## Background

* [AKUMA_AMD64_HDA_AUDIO_BRIEF.md](AKUMA_AMD64_HDA_AUDIO_BRIEF.md) — the HDA driver's bring-up
* [VIDEO_FFMPEG_FRAMEBUFFER.md](VIDEO_FFMPEG_FRAMEBUFFER.md) — video on the yoga, mpv, the PI shim
* [KIOSK_RS_WGPU_FRAMEBUFFER.md](KIOSK_RS_WGPU_FRAMEBUFFER.md) — where the slow exec was first measured
