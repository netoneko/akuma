# 2 MiB user pages on amd64: measured, not built (2026-12-25)

## Question

llama.cpp decode on the yoga7 streams ~1.09 GB of weights per generated token and is
memory-bandwidth bound. With 4 KiB pages one token touches ~266 000 distinct pages, with 2 MiB pages ~520.
The plan (`sol-pages-brief`, part 2) was to back large private anonymous mappings with 2 MiB pages (PDE `PS`)
if TLB misses are a measurable part of that cost.

## Measurement

`userspace/probes/memprobe/c/hugestream.c`: a 2 MiB-aligned 1 GiB anonymous buffer, first-touched one write
per page, then 20 passes of a streaming u64 sum, split across N threads. `hugestream 1 N` asks for huge pages
(`MADV_HUGEPAGE`), `hugestream 0 N` refuses them (`MADV_NOHUGEPAGE`); `AnonHugePages` from
`/proc/self/smaps_rollup` confirms what the kernel did.

Ryzen 7 8845HS (the workstation, "ryzen"), 2 runs each, Linux host with THP in `madvise` mode; Akuma is the
amd64 `headless` kernel (ef68fe57) under KVM, `-cpu host`, SMP 8, 12 GiB.

| | Linux, 4 KiB | Linux, 2 MiB (1024 MB `AnonHugePages`) | Akuma (KVM), 4 KiB |
|---|---|---|---|
| stream, 1 thread | 43.4 / 44.0 GB/s | 43.3 / 43.4 GB/s | 41.8 / 41.9 GB/s |
| stream, 8 threads | 47.4 / 47.4 GB/s | 47.4 / 47.3 GB/s | 47.0 / 47.6 GB/s |
| first touch, 1 GiB | 0.347 / 0.347 s | 0.056 / 0.046 s | 0.226 / 0.263 s |

## Conclusion

- **Page size does not change streaming bandwidth on this CPU.** 4 KiB and 2 MiB stream within 1 %, single
  thread and eight. A sequential stream's TLB misses are hidden: the page walks hit the cache (one 4 KiB page
  of PTEs covers 2 MiB of data) and overlap the prefetched loads. Decode reads weights in exactly this
  pattern, and its per-op rate on Linux (~45-50 GB/s for the matmuls, 2 or 8 threads) is this probe's
  number: it is at the bandwidth limit already.
- **Akuma's 4 KiB stream already matches Linux** (within ~4 % single-thread, equal at 8 threads), even under
  nested paging.
- **The only gain is first touch**: ~0.2 s per GiB on Akuma, once per load. That is load time, which the
  unlocked fault paths (`anonfault`, `filefault`, `docs/archive/IDLE_TICK_BKL_CONVOY.md`) already address.

Against that gain, 2 MiB user pages need: contiguous aligned frame runs from `akuma-pmm` with a 4 KiB fallback,
shattering before any partial `munmap`/`mprotect`/`mremap`/`MADV_DONTNEED`, huge-page CoW across fork (copy
2 MiB or shatter), the frame ledger (`akuma-user-space`) and CoW refcounts per 4 KiB frame inside a run, and
`/proc` accounting. Not built.

## What would reopen it

- A workload with **random** access over a large footprint (a hash table, a KV cache read out of order), where
  TLB reach rather than bandwidth is the limit: measure it with a random-index variant of `hugestream`
  first.
- A CPU whose stream rate does move with page size: rerun `hugestream 0|1` on it (Linux first, as above).
- First-touch time becoming the dominant cost of a load after the fault paths are on by default.

## Background

- `docs/archive/IDLE_TICK_BKL_CONVOY.md`: the unlocked fault paths and their load-time numbers.
- `docs/reference/subsystems/memory.md`: user mappings and the fault path.
