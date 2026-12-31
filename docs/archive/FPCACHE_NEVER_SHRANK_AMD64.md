# The amd64 kernel never took memory back from the file-page cache

**Status:** fixed 2026-12-31, verified under KVM and on the yoga7 (`dd3bdc17`). Main amd64 kernel; every kernel gains the second half.

## Symptom

On the yoga7 (kernel `3d1bf630`, 30 hours up, a llama-server under steady load) the server died in the middle of an
answer. The machine stayed up:

```
[MM] fault REFUSED #3 va=0x53b297a000 why=oom
[MM] fault REFUSED #4 va=0x53b297a000 why=populate
[Fault] #PF page fault in ring 3 on cpu 0 ... pid=369504
  [memwatch-at-kill] pmm_free=0 fpcache_len=602485 fpcache...
```

No page was free, and 602,485 pages (2.3 GiB) were in the file-page cache. It had happened once before in the same boot, and
the [LFM3 record](LFM3_GPU_DECODE_840M.md) has an earlier refusal of the same kind that was never explained.

## Cause

- `akuma_fpcache::shrink` gives back cached pages that nobody maps. The AArch64 kernel registers it as
  `PmmHooks::shrink_page_cache`. The amd64 kernel registered `|_| 0` (`crates/akuma-kernel-amd64/src/mem.rs`), written before it
  used the cache and not changed when it started to.
- Its anonymous page fault called `alloc_page_zeroed`, which has no pressure ladder, not `alloc_page_zeroed_user`.

So the cache grew to its cap (an eighth of RAM plus 20 %) and stayed there. `free` counts it as available, which it was not.

## Fix

- amd64 registers `akuma_fpcache::shrink`, and `populate_page` allocates with `alloc_page_zeroed_user`. That also puts the
  retired-process rung on the path and leaves the kernel its 16-page reserve.
- A plain `alloc_page` that finds nothing takes 64 pages from the cache before it answers `None`: page tables, copy-on-write
  copies, full file pages and exec go through it. `alloc_pages_contiguous_zeroed` does not, because the kernel heap grows through
  it, possibly from inside a cache insert that holds the cache's lock.
- `shrink` allocates nothing. It used to collect its victims in two `Vec`s, at the moment memory had run out, and it walked the
  table from the start under one hold with interrupts masked. It now works in batches of 32, looks at no more than 1024 entries
  per hold, and resumes where it stopped.

## Verified

- Host: `akuma-fpcache`'s test fills an arena until no page is free, all of it cached, and both allocators still answer. Mapped
  pages stay cached.
- KVM, 1 GiB, 2 cores: a program maps and reads a 133 MB file, unmaps it, then touches 40 MB less than was free before. Old
  kernel: `SIGSEGV` 3 of 3, `pmm_free=0 fpcache_len=34179`. New kernel: 3 of 3 complete, with the memory's contents right and the
  file reading the same afterwards; three such programs at once, 9 of 9. Boot suite 863 passed, 0 failed.
- yoga7, 16 GiB: with 2,053 MB in the cache and 6,051 MB free the same program touched 7,804 MB, and the file read the same
  afterwards. No refusal in the kernel log.

## Open

- Pages of a file that a live process still **maps** are not taken back on amd64 (`evict_clean_file_pages` is `|_| 0` there).
- The cache is not the whole story on the yoga7. After the server's death 3.4 GB were available with the cache counted as
  free, against 8.1 GB right after the next boot. In the next run the llama-server's own resident size grew to 1.4 GB in 1 h 50 min and
  the machine lost about 600 MB an hour (`proposals/FUTURE_WORK.md` A9). That does not explain what was missing after its death.
