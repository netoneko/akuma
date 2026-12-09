# glibc's "kernel too old": `uname -r` gets a Linux version (`linux-compat`)

2026-12-09. Follows [UNAME_BUILD_IDENTITY](UNAME_BUILD_IDENTITY.md), which made every kernel answer
`Akuma <node> 0.0.10 <commit> <machine>` earlier the same day.

## Symptom

A prebuilt static ffmpeg (johnvansickle.com 7.0.2, glibc, `file`: "for GNU/Linux 3.2.0") aborted on every run, on
the amd64 kernel at 0.0.9, with exit 134 and one line:

```
FATAL: kernel too old
```

Found while testing whether ffmpeg can play H.264 into `/dev/fb0` (the video rig below). A static musl ffmpeg built
from source ran in the same VM.

## Cause

glibc parses the leading `X.Y.Z` of the kernel's release at startup and aborts if it is below the minimum Linux
version the library was configured for (`--enable-kernel`; 3.2.0 for this build, recorded in the binary's
`.note.ABI-tag`). Akuma's release was its own version, `0.0.x`, which is below every possible minimum, so **every**
glibc program failed this way, static or dynamic, on every Akuma kernel. musl performs no such check, which is why
Akuma's own userspace and Alpine never hit it.

It cannot be worked around from userspace. A static binary has no dynamic loader, so `LD_PRELOAD` is ignored; a
dynamic one runs the check inside the loader, before preloaded objects are mapped, and asks the kernel directly
rather than through libc's `uname()`.

Taoxichuan had answered `6.6.0-akuma` for a while for a related reason
([TAOXICHUAN_UNAME_SAYS_AKUMA](TAOXICHUAN_UNAME_SAYS_AKUMA.md)); after that it reported `0.1.0-<sha>-taoxichuan`, which
fails the same check.

## Fix

A `linux-compat` feature, **on by default for every kernel**, makes `uname -r` answer `6.6.6-akuma-<version>`
(`6.6.6-akuma-0.0.10`): a real Linux release first (6.6.6, from the 6.6 LTS series, December 2023; first tried as
6.6.0, then 6.6.6 for the theme), so any minimum-version comparison passes, and Akuma's version after it.

- `akuma-build-identity` emits `AKUMA_LINUX_COMPAT_RELEASE` from `LINUX_COMPAT_VERSION` (`6.6.6`) and the workspace
  version, so the string is made in one place.
- `akuma-syscalls-glue`'s `version::UNAME_RELEASE` is that string under `linux-compat` and `RELEASE` without it; the
  main kernel's `UTSNAME` and both tokio machine halves' `set_uts_identity` read it. The wasm kernel
  (`akuma-kernel-wasm-core`, which cannot depend on glue) has its own `linux-compat` reading the same variable.
- Defaults: the root `default`, `akuma-kernel-amd64`'s `default` (and with it `headless`, `server`, `vm-guest`), the
  rump devbox feature list (`scripts/build_devbox.sh`, `overlays/devbox/run.sh`, `scripts/premerge_build.sh`),
  `akuma-tokio-kernel`'s `default` (Taoxichuan, Shanghai, Denver) and `akuma-kernel-wasm-core`'s `default`.
- Without the feature a kernel reports the plain version, as before.
- `akuma-kernel` now takes `akuma-kernel-amd64` with `default-features = false`. It took the defaults, so every amd64
  build had `linux-compat` (and `linux-extra-syscalls`) whatever its feature list said; the root's feature sets
  already name `akuma-kernel-amd64/default` where they want it.

`uname -s` stays `Akuma`, `uname -v` the build id; the boot banners keep the plain version.

## Verified

The amd64 kernel (`--release`, default features) on the kiosk rig (`amd64/run-kiosk.sh`: OVMF, GRUB's 1280x800x32 GOP
framebuffer, NVMe root) under KVM on the workstation, 4 vCPUs:

```
Akuma akuma 6.6.0-akuma-0.0.10 098e8fb6 x86_64 GNU/Linux
```

(With 6.6.6, the amd64 `headless` kernel under KVM answers `Akuma akuma 6.6.6-akuma-0.0.10 e856fa6b x86_64` and the
same ffmpeg starts; the same kernel built without `linux-compat` answers `0.0.10` and ffmpeg dies `FATAL: kernel too
old`.)

The same johnvansickle ffmpeg then ran every case, exit 0 (Big Buck Bunny, H.264, 600 frames each; `fb` is
`-pix_fmt bgra -f fbdev /dev/fb0` scaled to the 1280x800 panel):

| case | 720p | 1080p |
|---|---:|---:|
| decode only, 1 thread | 21 fps | 7.3 fps |
| decode only, all threads | 58 fps | 20 fps |
| to `/dev/fb0`, as fast as possible | 33 fps | 10 fps |
| to `/dev/fb0`, real time (`-re`) | 24 fps (1.0x) | 11 fps (0.38x) |

For scale, the same binary on the host (Linux, loaded by a parallel build) decoded 720p at 28 fps on one thread.

## Open

- `uname -r` no longer starts with Akuma's own version. Anything that read it as Akuma's version must parse the part
  after `-akuma-`; nothing in the tree did.
- Glibc's other probes (the vDSO, `/proc/sys/kernel/osrelease`) were not audited here; `osrelease` is not served.

## Background

- [UNAME_BUILD_IDENTITY](UNAME_BUILD_IDENTITY.md): the identity this changes one field of.
- [TAOXICHUAN_UNAME_SAYS_AKUMA](TAOXICHUAN_UNAME_SAYS_AKUMA.md): Taoxichuan's earlier `6.6.0-akuma`.
- [UNAME](UNAME.md): where the release came from before.
