# llama.cpp port: removed 2026-12-11

**Removed 2026-12-11.** `userspace/llama.cpp` (a Rust crate whose `build.rs` cross-compiled the
`llama.cpp` submodule with CMake into static AArch64 `llama-cli`/`llama-server`/`llama-bench`) is
gone, along with the submodule (github.com/netoneko/llama.cpp). Alpine packages llama.cpp, and
the Akuma guest runs Alpine packages: `apk add llama-server llama-cli` (also `llama.cpp` for
the rest of the tools). `scripts/benchmarks/bench_llama.py` already measured Alpine's package,
not the port. The port's sources are in git history: the last commit with them is `031aa225`.

## Checked before removing

Alpine edge's package, on the yoga7 (AMD Ryzen AI 7 445, Zen 5) under Akuma at `e42f2590`, installed
into a separate root so the box's own packages stayed untouched:

```sh
apk --root /root/llama-root --initdb --arch x86_64 --no-scripts add llama-cli llama-server   # edge repos
L="/root/llama-root/lib/ld-musl-x86_64.so.1 --library-path /root/llama-root/usr/lib/llama.cpp:/root/llama-root/usr/lib"
$L /root/llama-root/usr/bin/llama-server -m SmolLM2-135M-Instruct-Q8_0.gguf --port 8099 -t 4 -c 1024
```

The separate root needs the two library directories by hand (the binary's `RUNPATH` is
`/usr/lib/llama.cpp`) and has to run from a directory holding the `libggml-cpu-*.so` backends;
neither applies to a normal `apk add`.

| Run | Result |
|---|---|
| every ggml CPU backend present | **dies at once**, `[Fault] #UD invalid opcode (ring 3, no handler)` in `llama-server`. ggml picks a backend from `cpuid`, which advertises AVX-512, and loads its `zen4` build; Akuma's `XCR0` does not enable AVX-512 state, so the first AVX-512 instruction traps |
| only `libggml-cpu-haswell.so` (AVX2) present | **works**: `/completion` for "The capital of France is" answered " Paris. Paris is the largest city in the European Union…", prompt 235 tok/s, generation 158 tok/s, clean shutdown |

So the stock package does the job, with two caveats:

- **It is in edge/community only** (llama.cpp 1.1.1, ggml 1.2.0; x86_64 and aarch64); 3.23 does not
  have it. Its `libggml` still depends on OpenBLAS.
- **On a CPU with AVX-512 (yoga7's Zen 5, ryzen's Zen 4) keep ggml off AVX-512** until the kernel
  enables that state: install only the AVX2 backend's file where ggml looks, or remove the
  `libggml-cpu-{zen4,icelake,sapphirerapids,skylakex,cascadelake,cooperlake,cannonlake}.so`
  variants. The kernel fix is `proposals/FUTURE_WORK.md` Y7.

This is the same failure the port's amd64 notes recorded on 2026-09-20 under Firecracker
([`LLAMA_CPP_AMD64_BUILD.md`](LLAMA_CPP_AMD64_BUILD.md)), blamed there on OpenBLAS's runtime
dispatch. On the yoga it was ggml's own backend choice; the root cause in both is a CPU feature
the CPU reports and the kernel has not enabled. Not checked: AArch64, and the Firecracker vCPU.

## What changed with it

- `userspace/build.sh` no longer builds `llama-cpp` (the `EXTERNAL_MEMBERS` row and the
  `MEMBERS` entry are gone); `--llama-cpp-only` no longer exists.
- The port's docs moved here: [`LLAMA_CPP_PORT.md`](LLAMA_CPP_PORT.md) (its README, the AArch64
  build), [`LLAMA_CPP_AMD64_BUILD.md`](LLAMA_CPP_AMD64_BUILD.md),
  [`LLAMA_CPP_MMAP_PATCH.md`](LLAMA_CPP_MMAP_PATCH.md).
- `docs/reference/userspace-layout.md`, `userspace/README.md`, `docs/userspace/llama.cpp.md` and
  `scripts/run_two_vms.sh` point at the package.

## Background

- [`AKUMA_AMD64_UD_CRASH_CONTAINMENT.md`](AKUMA_AMD64_UD_CRASH_CONTAINMENT.md): why a ring-3 `#UD` no
  longer takes the machine down (it killed only `llama-server` here).
- [`LLAMA_CPP_AKUMA_VS_ALPINE_PERFORMANCE_GAP.md`](LLAMA_CPP_AKUMA_VS_ALPINE_PERFORMANCE_GAP.md),
  [`LLAMA_MMAP_OOM_KERNEL_ABORT.md`](LLAMA_MMAP_OOM_KERNEL_ABORT.md),
  [`CROSS_CORE_THREAD_COLLAPSE.md`](CROSS_CORE_THREAD_COLLAPSE.md): kernel work llama.cpp drove.
- [`TCC_PORT_REMOVAL.md`](TCC_PORT_REMOVAL.md): the same move for tcc, the same day.
