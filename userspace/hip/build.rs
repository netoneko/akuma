//! Link arguments of the shared library.
fn main() {
    // Without a soname the linker records the path it was given: consumers then load /opt/hip/lib's copy
    // whatever LD_LIBRARY_PATH says.
    println!("cargo:rustc-cdylib-link-arg=-Wl,-soname,libamdhip64.so");
}
