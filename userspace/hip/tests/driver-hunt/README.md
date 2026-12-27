# Two reviews of the GPU driver (27 December 2026)

`BRIEF.md` is what both reviewers got; `REPORT-sol.md` is GPT Sol's, `REPORT-glm.md` GLM-5.3-flash's. They are unverified
model output. The brief is wrong in one place: it calls the GPU mapping cached (`NC`), and it was uncached (`UC`).

What came of them (`docs/archive/AMDGPU_GART_INVALIDATE_RANGE.md`):

- Sol's first hypothesis, cached memory with uncached control pages, is now the default: +10 % decode.
- Sol's stale-argument hazard explains the crash of `mtype=nc` at a 512-token prefill.
- GLM noticed that brief and code disagreed on the memory type, and that no comparison was on record.
- Neither found why comparisons failed: the TLB invalidation covered page 0 only. GLM listed that code as fine.
- GLM put caching at 5 % at most and fragments at 3 % for random access only; they are worth 10 % and 5 % of decode.

Tried since: a lighter `RELEASE_MEM` per launch (1 % slower), unsnooped pages (same bandwidth, then a hang). Copies that do
not drain the queue have nothing to win: the GPU has no idle time in a token (`docs/archive/LFM3_GPU_DECODE_840M.md`).
Not tried: fewer L0/L1 invalidations.

`*-astra*` is a later review of the decode kernels by `gpt-6.3-astra`; what came of it is in `docs/archive/LFM3_GPU_DECODE_840M.md`.
