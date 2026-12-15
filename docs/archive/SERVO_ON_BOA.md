# Servo on Boa: a browser with no C++ JavaScript engine boots live.akuma.sh

2026-12-14/15. A concluded experiment, kept as a record: it set out to prove a point, it did, and the work stops here.

![Servo on Boa, on Akuma on the yoga7, running RustPython inside live.akuma.sh](images/servo-boa-rustpython-yoga7.png)

The screenshot is the whole chain on one laptop. Akuma boots the yoga7 on bare metal and runs **Servo**. That Servo
runs JavaScript on **Boa**, not SpiderMonkey. It opens https://live.akuma.sh, compiles the page's 64-bit WebAssembly
Akuma kernel with Boa's `WebAssembly` (on wasmtime), and boots it. The page's "06 / run python" button then runs
`uname -a` and a Python script under **RustPython** in that guest.

## Why

The wasm port's write-up (`bootstrap/public/akuma-kernel-wasm/index.html`, "How much Rust is enough?") counts the
layers between native Akuma and the Akuma kernel running in a page. With Firefox, the browser and its JavaScript
engine are C++. Servo is a browser written in Rust, but it still runs JavaScript on SpiderMonkey (C++, through
`mozjs`). Boa is a JavaScript engine written in Rust. The question was whether Servo can run on Boa, with nothing else
from SpiderMonkey, well enough to boot a real application: live.akuma.sh, an xterm.js terminal over a 64-bit
WebAssembly kernel that emulates an AArch64 CPU.

## The stack in the screenshot

| Layer | What | Language |
|---|---|---|
| Machine | Akuma, amd64, on the yoga7 (GRUB entry 9, 12 cores) | Rust |
| Browser | Servo `servoshell` (`netoneko/servo` branch `boa-js`) | Rust |
| JavaScript engine | Boa, through `mozjs_boa`: Servo's `mozjs` API implemented on Boa | Rust |
| WebAssembly | `boa_webassembly` on wasmtime, memory64 on (`netoneko/boa` branch `webassembly`) | Rust |
| Graphics | Mesa llvmpipe through EGL, under Akuma's `/bin/kiosk` compositor | C, Rust |
| Page | live.akuma.sh: xterm.js and the page's glue | JavaScript |
| CPU emulator | kwemu, compiled into the wasm kernel | Zig |
| Guest kernel | Akuma, `akuma-kernel-wasm` (wasm64) | Rust |
| Guest userspace | Alpine (musl, BusyBox) | C |
| Python | RustPython 0.6.1, static aarch64 musl | Rust |

What is not Rust: musl and BusyBox in the guest, kwemu, the page's own JavaScript, and Mesa. Mesa is there only
because Servo's window draws through OpenGL on a machine with no GPU driver.

## How it was built

### Boa learns WebAssembly (`netoneko/boa`, branch `webassembly`, 6 commits)

Boa had no `WebAssembly` object. The page needs `WebAssembly.instantiate` of a 64-bit module, imports calling back
into JavaScript, and `Memory.buffer` as an `ArrayBuffer` the page reads and writes.

- **ArrayBuffers over memory Boa does not own** (`feat(engine)`). A buffer's data is either Boa's own allocation or an
  external region with an owner. External buffers cannot be resized or transferred, and detach only with their key.
- **The WebAssembly JS API on wasmtime** (`feat(webassembly)`). One wasmtime store per realm. Calls re-enter in both
  directions: JavaScript to Wasm to JavaScript to Wasm, through the innermost `Caller`. A JavaScript exception unwinds
  through Wasm as itself, and a trap becomes a `RuntimeError`. `Memory.buffer` detaches at the next crossing after a
  grow. memory64 and 64-bit tables take BigInt addresses.
- **Parallel compilation**, with Winch and Pulley as options. Cranelift on one thread took 28 s for the kernel, on all
  threads 5.7 s, and Winch 1.5 s.
- **Host-defined exotic objects**: the hook the Servo shim needed for DOM proxies.

First check (M0): a small Rust runner, `run-boa` (live.akuma.sh branch `boa-runner`), boots the kernel through the
page's unmodified `host.js` on Boa. Its output is byte-identical to Node's, with boot to `uname` in 3.0 s against
Node's 3.2 s. Built as a static musl binary, the same runner boots the kernel on native Akuma under KVM (M1), about
11 s a run, with no kernel changes.

### Servo learns Boa (`netoneko/servo`, branch `boa-js`)

Servo's DOM is welded to SpiderMonkey. `script` and five other crates use about 600 distinct `mozjs` items: rooting,
`JSClass` with reserved slots, the JIT-info calling convention the generated WebIDL bindings use for every method,
proxy trap tables, promises, the job queue, module loader hooks, realms. 709 of `script`'s 879 files touch `js::`.
Rewriting the bindings was out of reach for a proof. So the experiment kept Servo and replaced the engine underneath
the API:

- `third_party/mozjs_sys_boa` carries the bindgen types, with no C++ behind them.
- `third_party/mozjs_boa` (about 9,250 lines of Rust) implements `mozjs`'s module paths on Boa. `JS::Value` is
  NaN-boxed over stable addresses; Boa's GC does not move objects. `JSClass` objects, slots, finalizers, proxies,
  promises, modules and realms map onto Boa's.
- Servo's workspace says `js = { package = "mozjs-boa" }`. **Servo's own diff, outside `third_party/` and the
  lockfile, is 10 lines.**

The shim was grown against the page. Every unimplemented export aborted with its own name (`gen_stubs.py`), so each
run of `servoshell -z -o` against live.akuma.sh named the next function to write. The bugs that mattered most, each
the first abort of a run:

- DOM proxies: the window proxy must look like a wrapper, and unwrapping has to reach the Window through it.
- `JS_ForwardGetPropertyTo` dropped the receiver, so every getter on `document` threw "does not implement interface".
- The resolve hook re-entered itself for the same key, because Boa's define looks the key up again: a stack overflow.
- `NewPromiseObject` with an executor lost its resolvers. Servo settles promises from Rust, so `document.fonts.ready`
  never settled and no screenshot was ever taken.
- `DetachArrayBuffer` on an already detached buffer must succeed, as in SpiderMonkey; otherwise every fetch body read
  failed.
- `WebAssembly` has to be registered on each new global, before Servo's resolve hook sees that global.
- A module graph's load state must end with its load: a later `import()` read a finished load's state.

### Akuma learns to run Servo

- **Thread ids.** winit insists on its main thread: it checks `gettid() == getpid()` with raw syscalls. On Akuma a
  tid was the kernel's thread slot, by design. The `linux-tid` kernel feature makes user-visible thread ids pids
  (`docs/archive/SERVO_KIOSK_YOGA7.md`).
- **A glibc browser on a musl root.** `overlays/yoga7/servo-bundle.sh` packs servoshell with its own glibc loader and
  libraries, Mesa's software EGL (with glvnd's `libEGL.so.1`), a CA bundle for rustls, and fonts. The fonts are
  DejaVu with a fontconfig mapping for `sans-serif`, `serif` and `monospace`, plus Droid Sans Fallback for the page's
  悪魔 title. Without the `monospace` alias, xterm.js drew the terminal proportionally.
- `kiosk-servo` runs it full-screen under `/bin/kiosk`. With `KIOSK_CTL` set, it moves the pointer, clicks and takes
  screenshots from a script, which is how the examples were clicked unattended.

## Results

| Where | Boot to `akuma:~#` | Examples |
|---|---|---|
| Linux workstation, headless, page served locally | 33 s | uname, python (harness clicks) |
| Akuma under QEMU/KVM (`-smp 4`, page from the host) | 104-159 s | - |
| yoga7, one core, over the MT7925 | about 2-3 min | `ls` typed at the laptop |
| yoga7, 12 cores, https://live.akuma.sh | 32-49 s; within 45 s in the RustPython run | uname within 7 s of a click, MicroPython within 11 s, RustPython within 25 s |

The first yoga7 screenshot, with MicroPython, is `images/servo-on-boa-yoga7.png`. The RustPython run is the one at the
top. Its build, the 48 MiB root limit that shaped it, and the temporary swap of the live site are in
`docs/archive/SERVO_BOA_RUSTPYTHON.md`. Measurements and the bundle's details are in `docs/archive/SERVO_ON_BOA_AKUMA.md`.

Where the time goes: Boa interprets the page's JavaScript (xterm.js and the glue), while wasmtime compiles the kernel
itself. A `release` servoshell instead of `medium` changed little: 82 s against 96 s on Linux to the Python output.

## Where it stops

The point is proved, and nothing below will be done. Each is what a real browser on Boa would still need:

- **Memory is never freed.** The shim keeps every object; there is no GC integration between Servo's tracing and
  Boa's collector. A page boot fits, a long session does not.
- **Speed.** Boa interprets the page's JavaScript, and that is the cost.
- **The shim is a translation layer.** A Boa-native Servo would generate bindings straight to Boa and keep one heap.
  `third_party/mozjs_boa/docs/BOA_NATIVE_BINDINGS_RESEARCH.md` in the Servo fork estimates 6-12 engineer-months.
- The shim covers what live.akuma.sh and its fonts, fetches and modules exercise, not the web.

## Repositories

| Repo | Branch | What |
|---|---|---|
| `netoneko/boa` | `webassembly` | ArrayBuffers over external memory, `boa_webassembly`, exotic-object hooks |
| `netoneko/servo` | `boa-js` | `third_party/mozjs_sys_boa`, `third_party/mozjs_boa` (status in its `README.md`), the workspace switch |
| `netoneko/live.akuma.sh` | `boa-runner` | `run-boa`: the page's kernel boot on Boa without a browser |
| `netoneko/akuma` | this tree | `linux-tid`, `overlays/yoga7/servo-bundle.sh`, `kiosk-servo` |

Licences: Servo MPL-2.0, Boa MIT/Unlicense, wasmtime Apache-2.0, RustPython MIT. live.akuma.sh's `jit-host.js`
(GPL-2.0-or-later) was loaded and run unmodified by the runner and never opened, and unkernel (GPL) was not read.

## Background

`docs/archive/SERVO_ON_BOA_AKUMA.md` (the runs and measurements), `docs/archive/SERVO_BOA_RUSTPYTHON.md` (RustPython in
the guest), `docs/archive/SERVO_KIOSK_YOGA7.md` (the official Servo nightly on the panel, and `linux-tid`),
`docs/archive/NESTING_RUST_RUNTIMES_EXTRAS.md` (the earlier RustPython and Servo-nightly experiments).
