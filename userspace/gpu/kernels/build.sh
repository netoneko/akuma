#!/bin/sh
# Build the GPU kernels into kernels.elf (an HSA code object for gfx1153).
# Needs the nightly toolchain with rust-src (`-Zbuild-std=core`).
set -eu
cd "$(dirname "$0")"
RUSTFLAGS="-Ctarget-cpu=gfx1153" cargo +nightly build --release --target amdgcn-amd-amdhsa -Zbuild-std=core
cp target/amdgcn-amd-amdhsa/release/gpu_kernels.elf kernels.elf
echo "kernels.elf: $(wc -c < kernels.elf) bytes"
