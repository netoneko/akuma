// The build identity `uname` reports, the same way every Akuma kernel derives it (akuma-build-identity): the commit
// in `version` and the workspace's kernel release in `release`. `AKUMA_BUILD_PROFILE` names this kernel.
fn main() {
    akuma_build_identity::emit("../../Cargo.toml");
    println!("cargo:rustc-env=AKUMA_BUILD_PROFILE=release-wasm64");
}
