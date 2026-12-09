// The build identity `uname` reports, the same way every Akuma kernel derives it (akuma-build-identity): the
// workspace's kernel release in `release`, and the build id (the commit, plus the profile on a non-release build)
// in `version`.
fn main() {
    akuma_build_identity::emit("../../Cargo.toml");
}
