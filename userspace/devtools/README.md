# Developer tools

Tools for developing Akuma rather than parts of the system:

- `cloc/`: `akuma-cloc`, the Rust line counter. It runs on the development host
  and is the only member of this folder's own Cargo workspace.
- `scratch/`: the minimal git client that runs on Akuma (`/bin/scratch`). It is
  built by the `userspace/` workspace (`package.workspace = "../.."`), which is
  why this workspace excludes it.
- `meow/`: the AI coding assistant that runs on Akuma, a submodule
  (`netoneko/meow`) with its own Cargo workspace; `userspace/build.sh --meow-only`
  builds it.

## cloc

This folder's Cargo workspace builds tools run on the development host. Cargo still discovers `userspace/.cargo/config.toml`
when invoked here, so host builds must explicitly select the host target:

```sh
host=$(rustc -vV | sed -n 's/^host: //p')
cargo build --release --manifest-path userspace/devtools/Cargo.toml --target "$host"
userspace/devtools/target/"$host"/release/akuma-cloc src crates
```

The Rust counter supports JSON, Rust and other source languages, test and
unsafe metrics, revision comparisons, kernel and Linux audits, and external
and ELF reports. It walks files in parallel and deduplicates overlapping paths.
Run `scripts/akuma-cloc` from the repository root: it installs the host counter into `~/.local/bin`
(`AKUMA_CLOC_ROOT` to change) the first time, reinstalls it only when a file under `cloc/` or
`Cargo.lock` is newer than the binary, and otherwise just runs it. `AKUMA_CLOC_REBUILD=1` forces a reinstall.
The safety ratchets use the same launcher. JSON includes `by_driver_platform`,
a subset of `by_component` aggregated over the dedicated device, controller,
bus and transport crates listed in [driver-components.txt](cloc/driver-components.txt).
Add newly extracted driver crates there. Generic memory and protocol libraries
and device glue embedded in mixed kernel crates are outside this category.
Driver rows use each default-feature kernel's Cargo dependency graph. Drivers
outside both graphs appear separately. Failed graph resolution produces an
unresolved row. Shared counts
are included once. These are whole-crate source counts. Use `--audit` for
target- and feature-filtered compiled source.

`--audit [KERNEL ...]` builds each kernel with `cargo check` and counts every
source line rustc read for it. KERNEL is `akuma` (both architectures),
`akuma-amd64`, `akuma-aarch64`, `taoxichuan` (or one arch), or `wasm`
(`akuma-wasm`: `akuma-kernel-wasm` for `wasm64-unknown-unknown` with
`-Zbuild-std=core,alloc`, as unkernel builds it). With no KERNEL it runs
`taoxichuan`, `akuma-amd64` and `akuma-wasm`; `denver` (or `denver-amd64`)
audits the JVM gate kernel (amd64/KVM only). For wasm, "kernel" means both
`akuma-kernel-wasm` and `akuma-kernel-wasm-core`, and the build-std sysroot
crates are left out, as the other kernels' precompiled `core` is.

The text report lists production crates with code in the scan, zero production
unsafe sites, and no detected crate-level forbid. Scan the full crate and
compile its supported targets before promoting a candidate.

Tests: `cargo test --release --manifest-path userspace/devtools/Cargo.toml --target "$host"`,
plus `akuma-cloc --self-test` (the lexer cases in `cloc/src/self_test_cases.json`).

See [LEXER.md](LEXER.md) for candidates to replace the hand-written lexer and
the compatibility checks that would be needed.
