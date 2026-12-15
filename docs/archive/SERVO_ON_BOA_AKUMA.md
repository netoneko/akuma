# Servo on Boa boots live.akuma.sh: Linux, Akuma under KVM, the yoga7 panel

2026-12-14/15. A Servo built with **Boa in place of SpiderMonkey** (no C++ JavaScript engine in the browser) opens
https://live.akuma.sh, compiles its 64-bit WebAssembly kernel with Boa's wasmtime-backed `WebAssembly`, boots it to
`akuma:~#`, and runs commands typed or clicked into the page. It does this on Linux, on Akuma under QEMU/KVM, and on
Akuma on the yoga7's panel. The plan and milestones: `proposals/SERVO_ON_BOA.md` (branch `servo-boa`).

## What runs

| Layer | What | Where |
|---|---|---|
| Browser | Servo, `servoshell`, profile `medium`, `--no-default-features --features default_base` | `netoneko/servo` branch `boa-js` |
| JS engine | Boa, through `third_party/mozjs_boa` (Servo's `mozjs` API implemented in Rust on Boa; `mozjs_sys_boa` carries the bindgen types, no C++) | same |
| WebAssembly | `boa_webassembly` (wasmtime, memory64 on), registered on every global | `netoneko/boa` branch `webassembly` |
| On Akuma | the glibc servoshell, stripped (910 -> 172 MB), bundled by `overlays/yoga7/servo-bundle.sh` with its own loader, libraries, Mesa software EGL, CA bundle and DejaVu fonts (405 MB, `/root/servo-root`) | this branch |
| Kernel | amd64 with `linux-tid` (winit needs `gettid() == getpid()`; `SERVO_KIOSK_YOGA7.md`) | this branch |

## Measured

| Where | Boot to `akuma:~#` | Interaction |
|---|---|---|
| Linux workstation, headless, page served locally | 33 s | - |
| Akuma under KVM (amd64 headless + `linux-tid`, `-smp 4 -m 5120`, page from the host) | 104-159 s (two runs) | - |
| yoga7, GRUB entry 7 (one core), https://live.akuma.sh over the MT7925 | about 2-3 min | `ls` typed at the laptop, answered |
| yoga7, GRUB entry 9 (12 cores), same | 32-49 s | "02 / uname" clicked (`KIOSK_CTL`): done within 7 s; "06 / run python" (MicroPython): within 11 s |

On the yoga `kiosk-servo` runs Servo in a window under `/bin/kiosk` at 1920x1200 with Mesa's llvmpipe. Entry 9
boots Chromium's kiosk session; it was stopped over ssh and `KIOSK_CTL=/tmp/kiosk-ctl kiosk-servo
https://live.akuma.sh/` started in its place.

## What it took in the engine shim

Each was the first abort of a run of `servoshell -z -o` against the page, fixed in `mozjs_boa` (commits on `boa-js`
up to `5909edc7a1`):

- DOM proxies: `js::ProxyClass` carries `JSCLASS_IS_PROXY`, forwarding handlers are in the DOM handler family,
  `IsWrapper`/`Unwrap*` see through the window proxy to the Window.
- `JS_ForwardGetPropertyTo` passes the receiver: every getter on `document` threw "does not implement interface".
- The resolve hook is not re-entered for the same key (Boa's define looks the key up again: a stack overflow).
- `NewPromiseObject` keeps its resolvers when given an executor: Servo settles every promise from Rust, so
  `document.fonts.ready` never settled and no screenshot was ever taken.
- `DetachArrayBuffer` on a detached buffer succeeds, as in SpiderMonkey: every fetch body read failed.
- `WebAssembly` registered on each new global, under the guard that keeps Servo's resolve hook off a global it has
  not registered yet.
- A module graph's host-defined load state ends with its load: a later `import()` read a finished load's state
  (`hash table capacity overflow`).

## What the bundle needed on a bare Akuma root

The yoga's Alpine root hid three gaps that a minimal `mkdisk.sh` image showed: `libEGL.so.1` (glvnd; surfman opens it
by name), a CA bundle (rustls; `SSL_CERT_FILE`), and fonts with a fontconfig file mapping `sans-serif`, `serif` and
`monospace` (without the aliases xterm.js drew the terminal proportionally), plus Droid Sans Fallback for the page's
悪魔 title (DejaVu has no CJK). Commits `4957fc54`, `1c197226` and the CJK font after them.

## Open

- **Speed.** Boa interprets JavaScript (xterm.js and the page's glue); the kernel itself is Cranelift-compiled by
  wasmtime. The `medium` profile is not `release`. Next levers: a `release` build, then the Boa-native bindings
  (`third_party/mozjs_boa/docs/BOA_NATIVE_BINDINGS_RESEARCH.md` in the Servo fork).
- **Memory is never freed**: the shim keeps every object (no GC integration yet). Fine for a page boot, not for long
  sessions.
- **GRUB**: no entry runs Servo by itself with all cores and autoreboot; entry 9 runs Chromium's session.
- ~~`amd64/mkdisk.sh` pins Alpine package versions that `latest-stable` no longer serves (404).~~ Fixed 2026-12-15
  (`f4ad394f`): it reads the versions from the APKINDEX.
- busybox `timeout 600` did not end servoshell under KVM in one run; not investigated.

## Background

`docs/archive/SERVO_KIOSK_YOGA7.md` (the official nightly on the panel, `linux-tid`).
