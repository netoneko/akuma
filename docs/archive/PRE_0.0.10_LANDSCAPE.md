# Pre-0.0.10 landscape — measured 2026-12-08

A snapshot of the project and its peer group taken on the eve of the 0.0.10
release, in one sitting, with `akuma-cloc` (installed that day at
`/usr/local/bin/akuma-cloc`). Everything below was re-measured, not carried
over — per the standing rule in [`LINE_COUNT_ANALYSIS.md`](LINE_COUNT_ANALYSIS.md)
that stale numbers are wrong numbers. Scope note: `src` + `crates` unless
stated; `userspace/` measured separately; peer kernels measured on shallow
clones of their current HEAD with the same token/line methodology.

## 1. Scale and trajectory

| release | date | prod (src+crates) | fixes | test/prod |
|---|---|---:|---:|---:|
| v0.0.7-aws | 2026-08-21 | 43,190 | 667 | 0.67x |
| v0.0.8 | 2026-09-13 | 63,091 | 1,102 | — |
| v0.0.9 | 2026-11-04 | 97,641 | 1,493 | — |
| HEAD | 2026-12-08 | **149,471** | **1,758** | 0.52x |

`userspace/` adds 43,072 prod lines (first-party only; tinycc/rump/llama.cpp
submodules not checked out). Marginal defect density per interval:
21.9 → 11.3 → **5.1 fixes/kLoC of new code**, while expansion accelerated to
1.5 kLoC/day — the port-era tax (amd64) paid once, then additive reuse grew
the tree cheaply. SMP fix inflow decayed monotonically (+31 → +19 → +8); VFS
took the port shock (+88 in one interval) and settled; Rump froze at 26.

## 2. Syscalls

The `akuma-syscalls-abi` `syscall_table!` holds **186 rows** (80 on
2026-09-07 per CLAUDE.md); `nr.rs` carries 227 asm-generic numbers; the
August deck claimed ~170. The honest measure is the B10-census method:
**76 distinct calls measured served** for unmodified tokio programs on
Taoxichuan; mainline runs redis/git/Go/firefox-class programs.

## 3. Safe Rust across releases (crates scope, same binary at each tag)

| | v0.0.7-aws | v0.0.8 | v0.0.9 | HEAD |
|---|---:|---:|---:|---:|
| prod unsafe sites | 332 | 465 | 400 | **333** |
| sites/kLoC prod | 14.3 | 7.4 | 4.1 | **2.2** |
| prod lines outside `unsafe` | 94.9% | 97.2% | 98.6% | **99.3%** |
| forbid-enforced crates | 0/14 | 50/70 | 87/117 | **120/159** |

All 333 sites live in 38 crates (cpu 78, switch 22, alloc 21, …) frozen by
`docs/reference/unsafe-budget.json` and the pre-commit gate. Absolute sites
*fell* through 3x code growth; marginal unsafe per new kLoC since v0.0.8 is
negative. Test-side unsafe grew 16 → 93 (acceptable direction).

## 4. Peer group (own-code, raw `unsafe` tokens/kLoC incl. comments)

| kernel | prod lines | tokens/kLoC | note |
|---|---:|---:|---|
| **akuma** | 149,471 | **4.6** | strict sites 2.2/kLoC |
| Theseus | 52,033 | 7.4 | intralingual research OS (OSDI '21) |
| Hubris | 107,340 | 7.6 | kernel crate alone 23.0; capability-based |
| Asterinas | 182,565 | 7.8 | kernel 150.8k at **0** unsafe; ostd 33.7k at 44.1 |
| Hermit | 32,645 | 25.7 | unikernel |
| Redox (kernel) | 35,225 | 31.6 | ecosystem spans many repos |

A ~5–8/kLoC whole-project norm has emerged among safe-first kernels;
kernel-core crates cluster at 20–45 everywhere. The distinctives: Asterinas
concentrates all unsafe in one wall (verified in-tree: its `kernel/` has four
`unsafe` tokens, all prose); akuma spreads 333 budgeted sites over 38 crates
with a mechanical ratchet, which none of the peers has.

## 5. AI policy landscape

Redox banned LLM contributions (Feb 2026); Asterinas welcomes them with an
`AGENTS.md` agent manual and review automation; Theseus and Hubris publish no
policy at all. Akuma — the "no policy" control row in the 600-bugs deck —
answered with machinery instead: deny-by-default ratchets, budget gates, and
a 60 KB CLAUDE.md. For agent-driven development the gate replaces the review,
and this session is the proof: every number above is gated, and the one doc
with no checker (`KNOWN_ISSUES.md`) rotted and was archived.

## 6. Composed unsafe — the audit surfaces (`akuma-cloc --audit`)

The audit builds each kernel and counts exactly what rustc reads. First
measured for Taoxichuan and akuma-amd64 this session; **`denver-amd64` was
added to the audit target list this session** (see §7).

| surface | crates | audit lines | sites | own code | workspace | third-party |
|---|---:|---:|---:|---:|---:|---:|
| taoxichuan-amd64 | 108 | 86,729 | 671 | 0 | 214 (3.3/kLoC) | 457 (20.9/kLoC) |
| denver-amd64 | 109 | 86,740 | 671 | 0 | 214 | 457 |
| akuma-amd64 | 142 | 148,230 | 935 | 0 | 217 (1.9/kLoC) | 718 (21.3/kLoC) |

The surprise, and the reason this section exists: **68–77% of compiled unsafe
sites in every surface are third-party** (smoltcp, heapless, lock_api-class
infrastructure at ~21/kLoC). `unsafe-budget.json` gates first-party crates
only; the dependency-side debt is real, uncounted by the ratchets, and
invisible in every headline this repo or its peers publish. The platform
shells themselves are 13–24 lines of own code with zero unsafe — a new
capable kernel costs ~25 lines and inherits the composed posture.

## 7. Tooling change made this session

`akuma-cloc --audit` gained the `denver-amd64` target
(`denver/Cargo.toml`, package `denver`, `x86_64-unknown-none`, default
features; `"denver"` expands to `denver-amd64` in `run()`). Denver is
amd64/KVM-only like Taoxichuan; `taoxichuan-aarch64` does not build today.
The composed graphs of denver and taoxichuan are near-identical (86,740 vs
86,729 audit lines; 671 sites each) — both compose the same shared workspace
over different thin front crates (JVM substrate vs tokio kernel).

## 8. Ledger categories over time (curated BUG_FIX_LIST counts)

Share drift, Aug → Dec: Syscall 19.0→15.5% (peak inflow +82 in the
MISSING-wave interval), Memory 16.9→11.7%, SMP 12.9→**8.2%** (only
monotonically decaying category), VFS 2.5→8.8% (port shock), Boot & Drivers
3.4→9.2% (steady climb), Containers 2.8→4.6%, Misc 3.3→5.7%, Rump frozen.
Core-kernel categories fell from 60.2% to 44.8% of the ledger; the surface
categories rose 27% → 42% — the kernel stopped discovering its own bugs and
started discovering its interfaces' bugs.

## 9. Continuities from the 600-bugs deck (2026-08-17)

"Run X" became the 19-doc MISSING taxonomy; self-hosting became the field's
shared milestone (Asterinas landed it 2026-10-13 on NixOS; akuma on amd64
metal); Go remained the richest bug source with the boss moved from compiling
to IPC; the deck's "no policy" row matured into policy-by-machinery; and its
own warning — densities measure attention, not defects — was proven by VFS,
which sat at 2.5% until the port examined it and delivered +88 fixes.

---

Method sources: `akuma-cloc src crates` and `--audit` runs on this tree and
shallow clones in `/tmp/osbench` (hubris, hermit, redox-os/kernel, Theseus,
asterinas); `git show <tag>:docs/archive/BUG_FIX_LIST.md` for ledger history;
`LINE_COUNT_ANALYSIS.md` and `LINE_COUNT_ANALYSIS_POST_AMD64.md` for the
prior series. This doc follows the living-snapshot convention: re-measure
before citing, replace in place, keep dated series out of each other's scope.
