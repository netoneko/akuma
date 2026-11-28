# akuma-kernel-wasm

Akuma's wasm64 machine half (proof of concept): the kernel (`akuma-kernel-wasm-core`) as a wasm module, aarch64 user
space run by unkernel's kwemu CPU. This crate is only kwemu, the JavaScript imports, guest RAM, the heap and the exports. Architecture, build, verification and the work list: `docs/reference/subsystems/wasm.md`.

Empty on every target but `wasm64-unknown-unknown`. Build the module with unkernel's `poc/akuma/build.sh`
(it supplies `libkwemu.a` and the host page), or directly:

```bash
# with kwemu's JIT tier; KWEMU_LIB_DIR=/dir/with/libkwemu.a instead links the interpreter alone
KWEMU_JIT_OBJ=/path/to/kwemu-jit.o cargo rustc --release -Zbuild-std=core,alloc \
    --target wasm64-unknown-unknown -p akuma-kernel-wasm --crate-type cdylib
```

## License

GPL-2.0-or-later (`LICENSE`), the license of kwemu, which this crate links (`libkwemu.a`): the combined wasm module is
a GPL-2.0-or-later work. The rest of the Akuma tree keeps its own licenses; the crates this one depends on are
linked into the same module.
