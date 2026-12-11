# llama.cpp

Removed from `userspace/` on 2026-12-11: use Alpine's `llama.cpp` package (edge/community,
`apk add llama-server llama-cli`). Why, how it was checked, and the AVX-512 caveat:
[`../archive/LLAMA_CPP_PORT_REMOVAL.md`](../archive/LLAMA_CPP_PORT_REMOVAL.md).

The port's own docs are archived: [`../archive/LLAMA_CPP_PORT.md`](../archive/LLAMA_CPP_PORT.md) (AArch64 build),
[`../archive/LLAMA_CPP_AMD64_BUILD.md`](../archive/LLAMA_CPP_AMD64_BUILD.md),
[`../archive/LLAMA_CPP_MMAP_PATCH.md`](../archive/LLAMA_CPP_MMAP_PATCH.md).

See also: `archive/LLAMA_MMAP_OOM_KERNEL_ABORT.md`,
`archive/LLAMA_CPP_AKUMA_VS_ALPINE_PERFORMANCE_GAP.md`.
