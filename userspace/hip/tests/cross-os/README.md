# The same GPU machine code on Linux and on Akuma

`xos.hip` is compiled once to one offload bundle; `host.cpp` registers it by hand, so the same file runs on ROCm's
runtime (glibc) and on Akuma's `libamdhip64.so` (musl). What differs between two runs is the driver, not the kernels.
Results of 27 December 2026 on the yoga7 (Radeon 840M, ~2.93 GHz on both): `linux.txt`, `akuma-uncached.txt`,
`akuma-cached.txt`. What they showed: `docs/archive/AMDGPU_GART_INVALIDATE_RANGE.md`.

`build.sh` runs in an Alpine root with clang 23 and Akuma's HIP headers. For Linux, build `host.cpp` with g++ against ROCm's
`libamdhip64.so` and the defines `build.sh` writes to `defs`. The host allocates 4 MiB first, to get past the 2 MiB Akuma maps
uncached; `akuma-uncached.txt` was taken before that, with everything uncached, where it makes no difference.
