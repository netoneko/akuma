# A framebuffer Wayland kiosk for Akuma

2026-11-28. **Proposal, not implemented or tested.** Run an ordinary Wayland
Chromium fullscreen on the amd64 Akuma kernel using a port of
[kiosk-rs](https://github.com/quinnjr/kiosk-rs), a Rust/Smithay compositor.
Use software composition and the existing boot framebuffer first; a GPU driver,
hardware acceleration, modesetting and a general desktop are separate projects.

## Why

[`kami`](../docs/archive/KAMI.md) already runs headless Chromium and presents
CDP screencast PNGs on `/dev/fb0`. A Wayland compositor would let Chromium use
its normal window and input path and avoid the screencast PNG round trip. It is
not yet known whether it improves latency or stability on Akuma. Keep Kami as a
working baseline and compare on the same hardware and browser build.

kiosk-rs provides a one-application fullscreen policy, xdg-shell surfaces and
popups; its upstream display and input stack is designed for Linux DRM/KMS, not
Akuma's fbdev interface. Porting it is more than changing a device path. It has
an MIT license; preserve its copyright and license, and check the licenses of
all incorporated files and dependencies.

The source review below refers to kiosk-rs commit
[`a5c9ae7f9276cf53d188ace7dde8c09546db44bc`](https://github.com/quinnjr/kiosk-rs/tree/a5c9ae7f9276cf53d188ace7dde8c09546db44bc).
This is a reading assessment, not a build or runtime result. Upstream's manual
test matrix includes other clients; it does not establish Chromium on Akuma.

### Existing Akuma wgpu backend

[akuma-cli-wgpu](https://github.com/netoneko/akuma-cli-wgpu/tree/d84903db95599b0a5ee67ecaa62948356bf64538)
already has a CPU rasterizer behind a wgpu custom backend and an fbdev surface.
Its `src/wgpu_backend/surface.rs` renders into a RAM texture and presents whole
rows through `FbDevice::present_raw`. The [Rio port](https://github.com/netoneko/rio/tree/a705eeea350ab49f934226b925d2df63cba09938)
uses `wgpu::Instance::from_custom` in sugarloaf and supplies its own fb window
and tty input platform. See the [Rio build record](../docs/archive/AKUMA_AMD64_RIO_FBDEV_BUILD.md).
Rio running a shell on the panel is documented; it is not a Wayland server.

This is a real alternative to Pixman, and its fbdev mapping and presentation
code can be reused either way. It does not provide a Smithay renderer: using
the full wgpu backend requires implementing or finding a Smithay renderer that
imports `wl_shm`, draws Wayland surface trees with correct alpha, clipping and
damage, and presents via wgpu. Verify the wgpu version and renderer API before
choosing it. The existing surface copies full rows, so damage-aware presentation
needs additional work. It is software rendering, not AMD GPU acceleration; the
backend's shader and graphics features are scoped and must be tested against
the compositor's actual shaders. Rio's raw tty events do not solve the Wayland
keyboard press/release gap. Compare a small real-client Pixman prototype against
this wgpu path on identical hardware before choosing by performance or size.

## Repository layout

Use `userspace/graphics/` as the home for the graphics integration, with a
separate Cargo workspace for first-party integration crates. Fork kiosk-rs to
the user's GitHub account and include the fork as a submodule named `kiosk-rs`;
make compositor changes in that fork instead of copying its source into Akuma.
Keep its existing name and retain the upstream license and copyright notices.
Group the existing Rio, `akuma-cli-wgpu` and `akuma-wgpu` repositories there as
submodules too, subject to checking their actual repository names, roles and
current contents before wiring them. In particular, the Rio build record calls
the proposed standalone backend `akuma-wgpu-backend` and describes it as empty
at that time; do not assume that extraction has already happened.

Intended shape (the renderer crate name and the wgpu backend repository name
are provisional):

```text
userspace/graphics/
├── Cargo.toml                 # integration workspace
├── kiosk-rs/                  # submodule: user's fork of kiosk-rs
├── rio/                       # submodule: user's Rio fork
├── akuma-cli-wgpu/            # submodule: demo and existing custom backend
├── akuma-wgpu/                # submodule: confirm repository and backend role
└── smithay-wgpu-renderer/     # proposed separate bridge crate
```

The bridge crate should implement the Smithay renderer integration over wgpu;
the kiosk fork owns kiosk policy and the Akuma display/input backend. Determine
the exact API boundary with a working shared-memory client before committing to
a stable public interface. Pin submodule revisions and document checkout,
build, license and update instructions. Cargo submodules with their own workspace
roots may need their own builds or explicit path dependencies; resolve that from
their manifests rather than assuming one workspace can own every crate. Preserve
independent builds of the existing userspace workspace when submodules are not
checked out. Moving or adding repositories and creating the fork are future
implementation steps, not actions performed by this proposal.

## Source-level gaps

| Area | kiosk-rs at the reviewed revision | Akuma work |
|---|---|---|
| Display and renderer | `src/backend/drm.rs`, `discovery.rs` and `main.rs` set up DRM/GBM/EGL, udev and seat management; state refers to `DrmBackend` and `GlesRenderer` | Replace the backend and decouple renderer-specific types, not just DRM discovery. Map fbdev and introduce a software render target. |
| Composition | The backend renders through GLES and presents on KMS. [Smithay 0.7's Pixman renderer](https://github.com/Smithay/smithay/blob/v0.7.0/src/backend/renderer/pixman/mod.rs) supports software rendering and Wayland shared-memory imports. | Evaluate Pixman with the actual surface types and Smithay APIs; add its native library and build dependencies. Render to RAM and copy to fbdev. Benchmark copies and damage behavior. |
| Input | `src/backend/input.rs` consumes libinput; xkbcommon handles keymaps. | Translate Akuma's mouse records. Add or expose raw keyboard events for proper key press/release and modifiers; tty bytes alone cannot faithfully supply them. Adapt or replace seat/session handling. |
| Wayland | `handlers/compositor.rs`, `xdg_shell.rs`, `seat.rs`, `focus.rs` and shell policy are candidates for reuse. `handlers/dmabuf.rs` is tied to a GPU buffer path. | Preserve the relevant handlers while removing unsupported dmabuf advertising; validate shm, surface lifetime, popups, focus and clipboard rather than assuming the handlers work unchanged. |
| Presentation | KMS presentation and the upstream pacing logic depend on the backend's timing. | Adapt frame callbacks and pacing to a timer; no hardware flip or vblank exists in the fbdev interface. |
| Platform | Linux TTY, libseat, udev, libinput, GBM and EGL are upstream requirements. Pixman and xkbcommon remain native dependencies in the proposed path. | Build and stage required libraries; test startup, syscalls, process supervision and cleanup on Akuma. Remove unused Linux-specific dependencies where practical. |
| Socket ownership | `src/main.rs` uses `ListeningSocketSource::new_auto`; Wayland socket setup may rely on lock files. | Akuma's amd64 `flock` currently returns success without taking a lock ([dispatch](../crates/akuma-kernel-amd64/src/usermode/dispatch.rs)). Use a private unique runtime directory or provide real exclusion; verify cleanup and pass `XDG_RUNTIME_DIR` and `WAYLAND_DISPLAY` to the child. |

Akuma's [`input.rs`](../crates/akuma-kernel-amd64/src/input.rs) aggregates
translated console input from several sources; it does not by itself establish
the raw key events needed for `wl_keyboard`. Pointer `LIFT` ends a stroke; it
is not necessarily a Wayland pointer leave. The keyboard source is a material
piece of kernel or input-stack work, not just a compositor key mapping.

## Existing Akuma interfaces

* [`fbdev.rs`](../crates/akuma-kernel-amd64/src/fbdev.rs) exposes the GRUB boot
  framebuffer: one fixed mode, one thread-group owner, geometry ioctls and a
  write-combining shared mapping. The console is muted while owned and restored
  on release. It has one scanout buffer: panning away from the origin fails;
  there is no page-flip or vblank interface. PVH/microvm has no framebuffer.
* kami's `src/fb.rs` (retired; [record](../docs/archive/KAMI.md)) demonstrated opening, querying,
  mapping, checking geometry and using the channel offsets and stride. Its
  implementation accepts 32 bpp. It is a useful reference, not a compositor.
* [`ptp.rs`](../crates/akuma-touchpad/src/ptp.rs) defines the non-evdev,
  eight-byte `/dev/input/mouse0` records: absolute pointer motion, buttons,
  wheel and lift. Kami uses tty input; keyboard event fidelity needs investigation.
* Unix sockets, `SCM_RIGHTS`, shared file mappings and `memfd_create` have
  implementations; Chromium's headless path exercised fd passing and shared
  files ([Kami's record](../docs/archive/KAMI.md)). This is evidence to
  build on, not proof that a Wayland client and server interoperate. The memfd
  implementation is backed by an unlinked `/tmp` file
  ([source](../crates/akuma-kernel-amd64/src/usermode.rs)); test the required
  sealing and mapping semantics rather than assuming Linux equivalence. Seal
  operations are accepted as no-ops in the current shim.

## Proposed approach

Retain the Wayland and kiosk policy that proves useful from kiosk-rs. Add an
Akuma backend that opens `/dev/fb0`, creates one fixed-size Wayland output,
composites `wl_shm` buffers in software into a RAM backbuffer, and copies damaged
regions to the mapped framebuffer. Translate the pointer records and a suitable
keyboard source into Wayland seat events. Start Chromium with its Wayland Ozone
backend and software rendering. Confirm the exact Chromium flags and shared
buffer path experimentally for the version staged on Akuma.

The one scanout buffer means the RAM backbuffer is not an atomic hardware
page flip: copies can tear. Honor framebuffer stride and color fields, clip
damage, and avoid reading write-combining framebuffer memory. Frame callbacks
need pacing without a real vblank; choose and measure a timer-based policy.
Support Chromium's surfaces, subsurfaces, popups, cursor, buffer release and
keyboard focus before considering the kiosk usable. Do not advertise dmabuf or
explicit synchronization unless actually implemented.

## Validation and milestones

1. Create the kiosk-rs fork and establish the `userspace/graphics/` layout,
   checking the existing wgpu backend repository and submodule/workspace
   boundaries first. Build the reviewed kiosk-rs revision on Linux. Record
   dependencies and identify the state, rendering and input boundaries to
   change. Exercise a simple Wayland client and Chromium on Linux as controls.
2. Independently probe on Akuma: Unix socket fd passing and live `MAP_SHARED`
   visibility between processes, memfd/sealing behavior, event-loop wakeups,
   key events and framebuffer geometry/ownership. Include the process exits
   and cleanup needed by a client and compositor. Compare against Linux.
3. Implement the backend and show a small software `wl_shm` client on Akuma.
   Verify resizing, damage, alpha, buffer lifetime, redraw pacing, cursor,
   keyboard and pointer, and console restoration on exit and compositor death.
4. Run the staged Chromium with a local test page, then network pages. Check
   navigation, text entry, scrolling, popups and shutdown/restart. Compare
   latency, CPU and memory to Kami at the same resolution; record tearing and
   any browser or kernel failures. A static page alone is not acceptance.

Use a GRUB framebuffer boot or real hardware for display tests; a Firecracker
or PVH microvm without `/dev/fb0` can still run transport probes. Keep repeated
Chromium process-tree kill tests controlled: Kami documents past kernel wedges.

## Assessment and decisions to make

The size of the backend and compatibility work is unmeasured. In particular,
verify that the selected Smithay renderer can consume the buffers Chromium
actually produces without EGL, GBM or dmabuf, and that the tty can supply the
key presses, releases, modifiers and repeat needed by Wayland. If either fails,
resolve that prerequisite before committing to a full port. Check syscall and
library dependencies on the selected binary rather than assuming that Linux
compatibility demonstrated by headless Chromium covers them.

## Status and plan on branch `kiosk-rs-fb` (2026-11-30)

The record is [`docs/archive/KIOSK_RS_WGPU_FRAMEBUFFER.md`](../docs/archive/KIOSK_RS_WGPU_FRAMEBUFFER.md).

1. **Full framebuffer first.** kiosk-rs, with an `akuma` backend, owns all of `/dev/fb0` and runs
   Chromium (Wayland Ozone, software, `wl_shm`) as its one client; it exits when Chromium does.
2. **Then herdr.** kiosk takes a sub-rectangle of the framebuffer, at a position and size read from
   herdr's pane layout, so Chromium sits in a herdr pane. No graphics cross a terminal stream.
3. **Kami goes — done 2026-11-30.** Once kiosk is verified running Chromium, `userspace/kami` (and the kitty-graphics
   path it needed in `akuma-fbcon`) is removed completely **before this branch merges**.

The keyboard prerequisite in the assessment above is met by a kernel node rather than the tty:
`/dev/input/kbd0`, press/release records in evdev codes (`crates/akuma-keys`).
