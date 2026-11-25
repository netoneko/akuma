# akuma-kernel-wasm

Akuma's wasm64 machine half (proof of concept): the kernel as a wasm module, aarch64 user space run by
unkernel's kwemu CPU. Architecture, build, verification and the work list: `docs/reference/subsystems/wasm.md`.

Empty on every target but `wasm64-unknown-unknown`. Build the module with unkernel's `poc/akuma/build.sh`
(it supplies `libkwemu.a` and the host page), or directly:

```bash
KWEMU_LIB_DIR=/dir/with/libkwemu.a cargo rustc --release -Zbuild-std=core \
    --target wasm64-unknown-unknown -p akuma-kernel-wasm --crate-type cdylib
```
