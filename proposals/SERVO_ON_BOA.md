# Servo on Boa: a Rust-first browser for live.akuma.sh

AI-generated (Claude Opus 5.5, Anthropic), 2026-12-14. Status (2026-12-15): **done through M6** - Servo on Boa boots live.akuma.sh on Linux, on Akuma under KVM and on the
yoga7's panel (`docs/archive/SERVO_ON_BOA_AKUMA.md` on branch `linux-tid`). Open: speed, memory reclamation, the
Boa-native bindings.

The wasm port's presentation (`bootstrap/public/akuma-kernel-wasm/index.html` on `wasm-port-timeline`, "How much
Rust is enough?") lists Firefox/Gecko and the JavaScript browser glue as the non-Rust layers between native Akuma and
akuma.wasm, and suggests Servo. Servo itself runs JavaScript on SpiderMonkey (C++, through `mozjs`). The goal here is
Servo with Boa (pure Rust) in SpiderMonkey's place, opening https://live.akuma.sh and booting its kernel, first on
Linux, then on Akuma under QEMU/KVM, then on the yoga7.

## Repositories (forks on GitHub; push branches only, never to servo/servo)

| Repo | Branch | What |
|---|---|---|
| `~/github.com/netoneko/boa` | `webassembly` | `JsArrayBuffer::from_external` (engine) and `core/webassembly` (`boa_webassembly`) |
| `~/github.com/netoneko/live.akuma.sh` | `boa-runner` | `run-boa/`, `STAGE(akuma)`: the kernel boot of `run-node.mjs` on Boa |
| `~/github.com/netoneko/servo` | `boa-js` | `third_party/mozjs_sys_boa` (bindgen types, no C++) and `third_party/mozjs_boa` (the `mozjs` API on Boa) |

## Milestones

| | Milestone | State |
|---|---|---|
| M0 | Boa + a `WebAssembly` API on wasmtime boots akuma.wasm through the unmodified `host.js` | **done** |
| M1 | the same, as a static musl binary on native Akuma (amd64, KVM) | **done** |
| M2 | a `mozjs`-compatible crate on Boa; Servo's `script` compiles and links against it | **done** |
| M3 | headless Servo runs live.akuma.sh's modules, `fetch`, timers, `WebAssembly`; the kernel boots | **done** (Linux: 33 s to the prompt) |
| M4 | xterm.js draws and takes keys on Linux | **done** on the yoga7 instead (typed `ls`, clicked examples) |
| M5 | Servo on Akuma under KVM | **done** differently: the glibc build bundled with its own loader and Mesa's software EGL (`overlays/yoga7/servo-bundle.sh`), not a musl build over `wl_shm`; 104-159 s to the prompt |
| M6 | yoga7 bare metal | **done**: 32-49 s to the prompt on 12 cores, examples answer within 7-11 s |

### M0: Boa + WebAssembly (generic, for upstream boa-dev/boa#4379)

- `feat(engine): ArrayBuffers over embedder-owned memory` - the `[[ArrayBufferData]]` slot is Boa's `AlignedVec` or
  an external region with an `Rc` owner; external buffers cannot resize or transfer and detach only with their key.
  (Upstream's #5466 attempts the same; its tester reports hangs with wasmtime after an atomics rework.)
- `feat(webassembly)`: one wasmtime store per realm; JS -> Wasm -> JS -> Wasm re-entry through the innermost
  `Caller`; a JS exception unwinds through Wasm as itself, a trap is a `RuntimeError`; `Memory.buffer` is an external
  buffer detached at the next Wasm->JS crossing after a grow or move; memory64 and 64-bit tables with BigInt
  addresses; exported-function identity. 8 tests (text-format modules). Not yet: streaming, exceptions, shared
  memory, v128 at the boundary.
- Measured on the dev box (loaded): compile is the boot. Single-threaded Cranelift 28 s; parallel 5.7 s; **Winch
  1.5 s** (memory64 works). Boot to `uname`: Node 3.2 s, run-boa + Winch 3.0 s. A heavier command (md5sum busybox,
  micropython): Node 4.4 s, run-boa 8.2 s (Winch code is baseline-quality; tiering up to Cranelift is future work).
  Output is byte-identical to `run-node.mjs`.

### M1: on Akuma

`run-boa` built for `x86_64-unknown-linux-musl` (static-pie; wasmtime's C helpers compile with the host `gcc`:
they include only `stdbool/stdint/stdlib`), stripped to 28.5 MB, on a copy of `amd64-root.img` with the site in
`/opt/site`, kernel 1bf37a6f (the yoga7 build), `-smp 4 -m 4096`. Akuma -> Boa/wasmtime -> akuma.wasm -> kwemu ->
AArch64 busybox/micropython: ~11 s per run with Winch (compile ~4.9 s), 23 s with Cranelift; three runs identical.
No kernel changes were needed: Winch/Cranelift code, `PROT_EXEC`, and wasmtime's signal handling all worked first
time.

## M2: the size of the mozjs surface

Servo's `script`, `script_bindings`, `script_webgpu`, `script_webcrypto`, `dom_struct` and `jstraceable_derive` use
about 600 distinct `mozjs` items (inventory below). 709 of `script`'s 879 files touch `js::`; the WebIDL bindings are
generated SpiderMonkey code (`script_bindings/codegen/codegen.py`, 10k lines, 589 `.webidl` files), and `layout`
imports `script::layout_dom` directly, so the DOM cannot be swapped under layout.

| Module | Items | What |
|---|---|---|
| `js::rust::wrappers2` | 214 | handle-taking wrappers of `JS_*` / `JS::*` functions |
| `js::jsapi` | 206 | raw SpiderMonkey types and functions: `JSClass`, `JSJitInfo`, `CallArgs`, `Heap`, realms, GC params |
| `js::rust` | 47 | `Runtime`, `JSEngine`, rooting (`Rooted`, `Handle`, `MutableHandle`), `Trace`, `CompileOptionsWrapper` |
| `js::glue` | 46 | Servo's C++ glue: proxy handlers and traps, job queue, principals, structured clone, tracers |
| `js::typedarray`, `gc`, `jsval`, `conversions`, ... | ~90 | typed array views, `RootedTraceableBox`, `JS::Value` |

### Design: one crate, `mozjs`'s module paths, on Boa

`js = { package = "mozjs-boa" }` in Servo's workspace, so Servo's own diff stays small. The hard parts, in order:

1. **`JS::Value` and pointers.** A 64-bit NaN-boxed value whose object and string payloads are stable addresses. Boa's
   GC does not move objects, so a `JsObject`'s allocation can stand in for `JSObject*`; strings need an intern table
   (Boa strings are reference-counted, not GC'd).
2. **Rooting and tracing.** Servo's DOM objects are owned by their JS reflectors and traced through
   `trace(*mut JSTracer)`. A reflector's native data must implement Boa's `Trace` by calling Servo's hook with a
   `JSTracer` that marks Boa objects; `Rooted`/`Heap` must keep `JsObject`s alive in between.
3. **`JSClass` + reserved slots + finalizers**, and the JIT-info calling convention (`CallJitGetterOp` etc.) the
   generated bindings use for every DOM method and attribute.
4. **Proxies** (`WindowProxy`, cross-origin wrappers): Boa has `Proxy` objects; Servo's handlers are C++-shaped trap
   tables (`ProxyTraps`).
5. Promises and the job queue, modules (Servo's loader hooks), realms/compartments (one realm per global), structured
   clone, `WebAssembly` from `boa_webassembly`.

Start with every function present and panicking `unimplemented!("mozjs-boa: <name>")`, so `script` compiles and the
panics, run against live.akuma.sh, name the next function to write.

### How M2-M6 went

The shim was grown by running `servoshell -z -o` against the page and implementing whatever aborted first
(`gen_stubs.py` makes every unimplemented export abort with its name; `inert.txt` lists the ones that are no-ops).
The fixes that mattered, and the measurements, are in `docs/archive/SERVO_ON_BOA_AKUMA.md` (branch `linux-tid`).

## Next

- **Speed**: a `release` build; Boa interprets the page's JavaScript (the kernel is wasmtime-compiled).
- **The Boa-native path** (user, 2026-12-14): one backend, Boa only, never upstreamed. Research by Sol:
  `third_party/mozjs_boa/docs/BOA_NATIVE_BINDINGS_RESEARCH.md` in the Servo fork - keep Servo's WebIDL parser and
  `*Methods` traits, emit Boa-native bindings, one `boa_gc` heap that owns the DOM structs; ~6-12 engineer-months
  by its estimate, staged so servoshell keeps working.
- **Memory**: the shim never frees an object yet.

## Licences

Servo MPL-2.0, Boa MIT/Unlicense, wasmtime Apache-2.0. `public/jit-host.js` (GPL-2.0-or-later) is loaded and run
unmodified by the runner and was never opened; unkernel (GPL) was not read.

## Inventory

Generated from Servo `main` at f16003e2be by parsing every `use js::...` tree and `js::path::Item` reference in the
six crates above (`.rs` and the codegen `.py`); the full list is kept with the plan's working files
(`mozjs-items.txt`, 604 lines).
