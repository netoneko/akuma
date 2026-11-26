// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! Links unkernel's kwemu, built by `zig build` in the unkernel checkout:
//!
//! - `KWEMU_JIT_OBJ` = the path of `kwemu-jit.o`: kwemu **with its JIT tier**, which compiles hot guest blocks to
//!   wasm through the host imports `unkernel.kw_host_jit_{caps,compile,free}` and installs them into this module's
//!   function table, so the table is exported (`__indirect_function_table`) for the host to write.
//! - else `KWEMU_LIB_DIR` = the directory holding `libkwemu.a`: the interpreter alone.
//!
//! With neither nothing is linked, so `cargo check` works on a machine with no unkernel checkout.
fn main() {
    println!("cargo:rerun-if-env-changed=KWEMU_LIB_DIR");
    println!("cargo:rerun-if-env-changed=KWEMU_JIT_OBJ");
    if let Ok(obj) = std::env::var("KWEMU_JIT_OBJ") {
        println!("cargo:rerun-if-changed={obj}");
        println!("cargo:rustc-link-arg={obj}");
        println!("cargo:rustc-link-arg=--export-table");
    } else if let Ok(dir) = std::env::var("KWEMU_LIB_DIR") {
        println!("cargo:rustc-link-search=native={dir}");
        println!("cargo:rustc-link-lib=static=kwemu");
    }
}
