# kiosk-rs on Akuma's framebuffer, through wgpu (2026-11-30)

Branch `kiosk-rs-fb` (from `main` at `542292c1`). The plan is in
[`proposals/KIOSK_RS_FRAMEBUFFER.md`](../../proposals/KIOSK_RS_FRAMEBUFFER.md) (FUTURE_WORK F1).
This is the record of the first prototype.

## What was built

Chromium runs as a native Wayland client of a compositor that owns `/dev/fb0`. No graphics
cross a terminal stream. The earlier experiment on branch `compositor-for-chrome` sent Chromium's
frames as kitty graphics through herdr (`33fe732c`); the user rejected it and it stays on that branch.

```
chromium --ozone-platform=wayland (software, wl_shm)
   |  Wayland socket ($XDG_RUNTIME_DIR/wayland-1)
kiosk (userspace/graphics/kiosk-rs, feature `akuma`)
   |  smithay 0.7: xdg-shell, wl_shm, seat, output; OutputDamageTracker
smithay-wgpu-renderer (userspace/graphics/smithay-wgpu-renderer)
   |  wgpu 30, custom backend
akuma-cli-wgpu (submodule): CPU wgpu; its surface is /dev/fb0
   |
/dev/fb0 (GRUB GOP framebuffer, 32 bpp)
```

### Layout: a separate graphics workspace

As agreed in the proposal, the graphics stack is its own Cargo workspace under `userspace/graphics/`,
and anything forked is a submodule:

| Path | What | Origin |
|---|---|---|
| `userspace/graphics/kiosk-rs` | submodule, branch `akuma` | fork of quinnjr/kiosk-rs at `a5c9ae7`; to be pushed as github.com/netoneko/kiosk-rs |
| `userspace/graphics/akuma-cli-wgpu` | submodule | github.com/netoneko/akuma-cli-wgpu |
| `userspace/graphics/smithay-wgpu-renderer` | new crate in this repo | Smithay `Renderer` over a `wgpu::Device` |
| `userspace/graphics/build.sh` | static musl build (`build`, `test`) | fetches Alpine's `libxkbcommon-static` with `apk.static --usermode` |

`kiosk-rs` keeps its upstream DRM/EGL backend behind the default `drm` feature. The `akuma`
feature replaces it, and exactly one of the two must be enabled (`compile_error!` otherwise).

### Why wgpu, not EGL

Akuma has no GPU driver, so there's no EGL, GBM or dmabuf. The proposal names wgpu because the
repo already has a wgpu implementation that draws to `/dev/fb0`: akuma-cli-wgpu, a CPU backend
that runs naga-compiled shaders. Smithay's GLES renderer needs an EGL display, so it can't run here.
`smithay-wgpu-renderer` implements Smithay's renderer traits on wgpu instead:

- `ImportMem`/`ImportMemWl`: ARGB8888/XRGB8888 `wl_shm` only, uploading only the damaged rows.
- `ImportDma` refuses, and kiosk doesn't advertise `zwp_linux_dmabuf_v1`.
- A frame is a list of ops. A 1:1, opaque, fully-alpha texture draw becomes
  `copy_texture_to_texture` (the common Chromium case: an XRGB buffer the size of the output).
  Everything else becomes a scissored, premultiplied-alpha quad.
- The tests run against the real CPU backend (`cargo test -p smithay-wgpu-renderer`).

The same renderer will run on a real wgpu GPU backend unchanged, if Akuma ever gets one.

### Output: no vblank

fbdev has one scanout buffer and no flip or vblank. The surface is one persistent texture, so
every frame after the first is a buffer of age 1 and only damage is redrawn. kiosk's `FramePacer`
is used unchanged; its "flip completed" is a 16 ms timer armed after each present. `SIGUSR1` writes
the composited screen to `/tmp/kiosk-shot.ppm`, which is how a remote session sees the panel. Opening
`/dev/fb0` mutes Akuma's console, and closing it (exit or crash) restores it.

The framebuffer must be 32 bpp. Left alone on QEMU's std VGA, GRUB's `all_video` picks the bochs
driver at 800x600x24. The rig (`amd64/run-kiosk.sh`) loads `efi_gop` only and asks for
`gfxmode=1280x800x32`.

### Input: `/dev/input/kbd0`

The console tty can't express key releases, held keys or bare modifiers, and Wayland's
`wl_keyboard` needs all of them. A first cut decoded tty bytes back into synthetic keys. The user
asked for a device instead, so the amd64 kernel now exposes one:

- **`crates/akuma-keys`** (pure, `forbid(unsafe_code)`, host-tested):
  - 8-byte records: kind 1, down, evdev code (u16 LE), padding. Same width as `mouse0`'s.
  - `KeyQueue<N>`, which drops the oldest event when full.
  - `set1::Decoder`: PS/2 set 1 to evdev. Un-prefixed codes pass through; `E0` keys use a table;
    the fake shifts and Pause are swallowed.
  - `hid::BootDiff`: consecutive USB boot reports to press/release edges, releases first.
    Roll-over reports are ignored.
- **Kernel**:
  - `drivers::KeyEvents` class slot (`crates/akuma-kernel-amd64/src/drivers.rs`).
  - `FileDescriptor::DevKbd` through glue's chardev, poll readiness (the `DevMouse` state) and
    `/proc/<pid>/fd`.
  - Node `(13, 64)`, mode 0600. It's opened through `open_control`, so host root only and absent
    in a box, because it carries every keystroke.
- **Driver** (`crates/akuma-drivers-amd64/src/keys.rs`): one 256-event queue, filled from the
  same i8042 scancodes and USB reports that the console's decoders read. It fills while nothing
  has it open. Reads never block.

kiosk reads `kbd0` and passes code + 8 to XKB. It still drains the tty and discards the bytes,
then flushes it on exit, so the shell never sees what was typed into the browser. Without `kbd0`
it falls back to decoding the tty. The pointer comes from `/dev/input/mouse0` (touchpad records).

### Lifetime

kiosk spawns Chromium and watches its pidfd. When Chromium exits, kiosk exits with its status and
the console returns. The session script (`overlays/kiosk/rootfs/usr/local/bin/kiosk`) then execs
a shell. Hiding or controlling the browser more gracefully is for later.

## Verification

- Host: `akuma-keys` 7 tests; `smithay-wgpu-renderer` 4 (real CPU backend); kiosk-rs 102 + 10
  (`userspace/graphics/build.sh test`). That script runs in the dev profile, because three upstream
  `should_panic` pacing tests rely on `debug_assert!`.
- Builds: the amd64 kernel, default and `headless`; kiosk as a 9.4 MB static musl binary.
- QEMU rig (OVMF, GRUB, NVMe, std VGA at 1280x800x32, KVM):
  - kiosk took fb0 and logged `input keyboard="/dev/input/kbd0"`.
  - It composited its first frame; the console went black.
  - Chromium started as its Wayland client: it bound the globals and created its window surface.
  - It got no further in 15 minutes. All four vCPUs were in `nvme::read_bytes`/`Nvme::submit`
    (sampled RIPs through QMP), so the browser was starved by the emulated disk; see F2.
- **yoga7, real hardware, verified by the user 2026-11-30.** GRUB entry 8 (`overlays/yoga7`), `nosmp`,
  MT7925 wifi:
  - akuma.sh loaded in Chromium and reacted to scrolling.
  - The dinosaur game was playable, which takes keys from `/dev/input/kbd0`.
  - Open: network connectivity was flaky, and ASCII art rendered wrong.

## Open

- **Slow exec of large binaries (FUTURE_WORK F2).** Chromium's 296 MB binary read at about
  2.7 MB/s on the NVMe rig, so starting the browser takes minutes. This needs measuring, not guessing.
- **herdr (F3).** The next step is kiosk on a sub-rectangle of the framebuffer, placed from
  herdr's pane geometry.
- ~~**Kami (F4).**~~ Done 2026-11-30: `userspace/kami` is removed; its README is
  [`KAMI.md`](KAMI.md). There was no kitty-graphics code on this branch to remove (that path lived only
  on `compositor-for-chrome`).
- **ASCII art renders wrong** on akuma.sh in Chromium, cause unknown. A monospace font fallback
  is the first suspect: p5 has DejaVu, Liberation, Noto and Open Sans.
- **Flaky connectivity** under Chromium's load, on the MT7925 with `nosmp`.
- The kiosk-rs fork isn't on GitHub yet; the submodule's `origin` points where it will be.

## Background

- [`proposals/KIOSK_RS_FRAMEBUFFER.md`](../../proposals/KIOSK_RS_FRAMEBUFFER.md)
- [`AKUMA_YOGA7.md`](AKUMA_YOGA7.md), the yoga test box and its loop
