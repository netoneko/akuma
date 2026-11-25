// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! Links unkernel's `libkwemu.a` (a wasm64 static archive built by `zig build` in the unkernel checkout)
//! when `KWEMU_LIB_DIR` names the directory that holds it. Without the variable nothing is linked, so
//! `cargo check` works on a machine with no unkernel checkout.
fn main() {
    println!("cargo:rerun-if-env-changed=KWEMU_LIB_DIR");
    if let Ok(dir) = std::env::var("KWEMU_LIB_DIR") {
        println!("cargo:rustc-link-search=native={dir}");
        println!("cargo:rustc-link-lib=static=kwemu");
    }
}
