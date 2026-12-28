//! Process Management
//!
//! Manages user processes including creation, execution, and termination.

/// User memory access: the range check, the prefault, and the copy.
///
/// **Moved here from `mmu/` on 2026-08-30** (`docs/archive/AKUMA_EXEC_SPLIT_AGAIN.md`
/// §3.5). It sat under `mmu/` because it edits PTEs, but every one of its upward
/// references — `address_space_owner_pid_for_fault`, `lookup_process_shared`,
/// `lazy_region_lookup`, `LazySource::File`, `read_current_pid` — is a *process*
/// concept, and those eight references were the whole of the `mmu <-> process`
/// cycle. Prefaulting a lazy file page needs to know which process owns the
/// address space and what the region is backed by; page-table mechanics do not.
/// Moving the file moved the cycle, rather than papering it over with a callback.
/// The EL0 memory boundary moved to its own crate on 2026-09-02
/// (`AKUMA_EXEC_AUDIT.md` §6 item A) — all ~15 of its user-copy `unsafe` sites
/// with it. Re-exported here so every `akuma_exec::process::user_access::…` call
/// site (syscalls-glue, exceptions, the boot suite) resolves unchanged. The
/// demand-paging half stayed: [`lazy_prefault`].
pub use akuma_user_access as user_access;
mod seccomp;
pub use seccomp::{Seccomp, Tsync};
pub mod lazy_prefault;
pub mod address_space;
pub mod maps_rows;
pub mod types;
pub mod cells;
pub mod table;
pub mod channel;
pub mod children;
pub mod signal;
pub mod stats;
pub mod fd;
pub mod image;
mod adopted;
mod fresh;
pub mod spawn;
pub mod exec;
pub mod lifecycle;
pub mod bkl_guard;
pub mod reclaim;
pub mod user_tid;

pub use lifecycle::LifecycleGuard;
// `execve`'s load/install seam — see `image::ImageInstall`. Re-exported beside
// the other process types because both kernels' syscall layers build one.
pub use image::ImageInstall;
#[cfg(feature = "elf-loader")]
pub use image::{load_exec_bytes, load_exec_path, LoadedExec};
pub use fresh::FreshProcess;
pub use address_space::{AddressSpaceGuard, AssistedSpinlock, ProcAddressSpace};
pub use bkl_guard::{process_bkl_drop_enabled, set_process_bkl_drop_enabled, ProcessBklGuard};

pub use types::*;
pub use cells::{ChannelCell, OptPidCell, OptTidCell, PidCell, StrCell, U64Cell, UsizeCell};
pub use table::*;
pub use channel::*;
pub use children::*;
pub use signal::*;
pub use stats::*;
pub use fd::*;
pub use spawn::*;
pub use exec::*;
pub use akuma_isolation::creds::{Creds, SharedCreds};

use akuma_user_access::UserAddr;
use alloc::boxed::Box;
use alloc::collections::BTreeSet;
use alloc::collections::BTreeMap;
use alloc::string::String;
use alloc::vec::Vec;
use alloc::sync::Arc;
use core::sync::atomic::{AtomicU64, AtomicBool, AtomicI32, AtomicU32, AtomicUsize, Ordering};

/// Rate-limit counter for the `[KTG-MISMATCH]` tripwire in [`kill_thread_group`].
static KTG_MISMATCHES: AtomicUsize = AtomicUsize::new(0);

/// Rate-limit counter for the `[KTG]` caller trace in [`kill_thread_group`].
static KTG_TRACES: AtomicUsize = AtomicUsize::new(0);

/// Rate-limit counter for the `[KTG-STALE]` tripwire: a grace-expired hard kill
/// aimed at a thread slot that had been recycled to an unrelated process.
/// Only the `kernel_bkl_smp` grace-wait has that window, so only it reports.
#[cfg(kernel_bkl_smp)]
static KTG_STALE_SKIPS: AtomicUsize = AtomicUsize::new(0);

/// Rate-limit counter for the `[KTG-STALE-CH]` tripwire: PHASE 2 about to evict
/// and exit-stamp a per-tid channel whose slot has been recycled to an unrelated
/// process. Unlike `KTG_STALE_SKIPS` this is not smp-shared-only: PHASE 2 runs
/// in every build, and the snapshot can be stale on entry (a sibling that died
/// before the group kill started keeps its recorded `thread_id`).
static KTG_STALE_CH_SKIPS: AtomicUsize = AtomicUsize::new(0);

/// Rate-limit counter for the `[ORPHAN-KILL]` tripwire in
/// [`kill_children_whose_parent_in`]: a forked child (e.g. a linker) being
/// force-reaped because its parent is exiting while the child is still alive.
/// Investigating the truncated/empty linker-output failure
/// (docs/archive/J4_WRITE_PERM_FAULT_AND_HALF_WRITTEN_LINKER_OUTPUT.md §4) — a
/// child killed here mid-write would explain a `0666`, never-`chmod`-to-`0777`
/// output exactly.
static ORPHAN_KILL_TRACES: AtomicUsize = AtomicUsize::new(0);

pub static FORK_IN_PROGRESS: AtomicBool = AtomicBool::new(false);
use spinning_top::Spinlock;

use crate::mmu::{self, UserAddressSpace};
use crate::runtime::{PhysFrame, FrameSource, runtime, config, with_irqs_disabled, track_frame};
use akuma_tty as terminal;

/// A `core::fmt::Write` sink over a caller-supplied stack buffer, truncating on
/// overflow rather than allocating.
///
/// `pub` so `akuma-virtio`'s drivers can format their boot diagnostics under the
/// same no-alloc console discipline the kernel requires (CLAUDE.md § "Kernel
/// conventions": no `format!`/`String` on any path ending at the console)
/// without hand-rolling a fifth copy of this type. It is exposed for reuse for
/// the same reason `runtime::OnceCopy` was — see
/// `docs/archive/TRIM_FAT_EMBARASSING_DUPLICATIONS.md` §8.5 Phase 0 item 3.
///
/// Re-exported from `akuma_primitives::console`, which now owns the one stack
/// writer the tree has (there were five). Kept as a re-export so
/// `crate::process::FmtBuf` and `akuma_exec::process::FmtBuf` — the latter used
/// by `akuma-virtio` — keep resolving.
pub use akuma_primitives::console::FmtBuf;

/// Is fork/exec/thread-spawn lifecycle tracing on? (`SYSCALL_DEBUG_INFO_ENABLED`)
///
/// These traces are step-by-step markers left over from the fork and
/// thread-spawn investigations. They were unconditional, which put ~20 serial
/// lines on every `fork()`, 5 on every `execve`, and 2 on every thread spawn —
/// measured at ~3.5 K lines from a single short boot plus a few probes. A `-j4`
/// in-VM cargo build does all three continuously, so the UART cost is large and,
/// worse, it perturbs the timing of exactly the paths where the remaining
/// thread-spawn race lives. Keep them (they are genuinely useful when a fork
/// wedges) but behind the flag.
/// Two gates, and the order matters.
///
/// `cfg!` is first so that with `debug-info` off the whole expression folds to
/// `false` at compile time: the `config()` read disappears, and so does every
/// caller's string construction and format-string literal. It was a pure runtime
/// read before, which meant 43 call sites carried ~1.6 KB of `.rodata` and their
/// formatting code in `.text` in *every* build, plus a load and a branch each.
///
/// With the feature on, the runtime flag still works — so a build can compile the
/// traces in and still toggle them. See `docs/archive/SYSCALL_TRACE_AUDIT.md`.
#[inline]
pub(crate) fn lifecycle_trace_on() -> bool {
    cfg!(feature = "debug-info") && config().syscall_debug_info_enabled
}

/// Emit one lifecycle trace line, when [`lifecycle_trace_on`].
#[inline]
pub(crate) fn lifecycle_trace(s: &str) {
    if lifecycle_trace_on() {
        (runtime().print_str)(s);
    }
}

/// Page count to copy `len` bytes one page at a time. Returns [`None`] if the
/// computation overflows `usize` (would otherwise wrap and loop forever).
#[must_use]
pub fn fork_page_count_for_len(len: usize) -> Option<usize> {
    if len == 0 {
        return Some(0);
    }
    len.checked_add(mmu::PAGE_SIZE - 1)?.checked_div(mmu::PAGE_SIZE)
}

/// Lowest VA [`fork_process`] scans for the child's code+data (`code_start`), from
/// the parent's `memory.code_end`.
///
/// Three binary layouts, and the middle one is a regression fix rather than a
/// tidy default:
///
/// - `code_end >= 256 MB` — a large PIE binary, loaded at or above `0x1000_0000`.
/// - `code_end < 4 MB` — **Go AArch64 binaries load at ~`0x40000`**, so the scan
///   must start at [`mmu::PAGE_SIZE`], not `0x400000`. It used to return
///   `0x400000` unconditionally for this case, which made `fork_process`'s
///   `if parent.brk > code_start` **false** for a Go binary (`brk = 0x229000`) —
///   so no code page was ever shared with the child, and the child SIGSEGV'd on
///   its own text at `0xa4600`. Anything that lowers this floor back above a Go
///   binary's `brk` reinstates that crash.
/// - otherwise — a typical musl/TCC static binary at `0x400000`.
///
/// Pure, and deliberately so: both fork arms call it and its four regression
/// cases are host tests in this file. It previously existed as an inline
/// expression in each arm plus a **third copy in the boot suite**
/// (`crates/akuma-kernel-tests-aarch64/src/process_tests.rs`, a `fork_code_start` helper the tests exercised
/// *instead of* this logic — so they could not fail when production drifted).
/// See `docs/archive/TRIM_FAT_EMBARASSING_DUPLICATIONS.md` §5.11.
#[must_use]
pub fn fork_code_start(code_end: usize) -> usize {
    if code_end >= 0x1000_0000 {
        0x1000_0000
    } else if code_end < 0x400000 {
        mmu::PAGE_SIZE // binary loads below 4 MB (e.g. Go AArch64 at ~0x40000)
    } else {
        0x400000
    }
}

/// Upper bound on **brk/heap** pages copied eagerly during [`fork_process`].
/// Without this, a huge `brk` (common for Go) can spend minutes in the copy
/// loop and appear as a full-system hang. Raise if legitimate workloads exceed
/// this (clear error instead of silent multi‑minute copy).
const MAX_FORK_BRK_COPY_PAGES: usize = 8 * 1024 * 1024; // 32 GiB of pages

const FORK_COPY_PROGRESS_INTERVAL_PAGES: usize = 8192;

/// Pages handled per `as_lock` hold in [`fork_process`]'s CoW share/demote pass —
/// the `no-bkl-process` carve-out's chunk size (see [`bkl_guard`] constraint 2).
///
/// Each hold masks local IRQs, so it must stay short and bounded: the whole point of
/// the carve-out is that the BKL is dropped for the copy, and a hold spanning the
/// entire copy would starve this core's timer for milliseconds *and* reopen the AB-BA
/// wedge (this core holding `as_lock` while a nested IRQ hard-spins for the BKL,
/// against a peer holding the BKL and waiting on `as_lock` in `munmap`). Each hold
/// also carries fixed overhead (lock, DSB, TLB range invalidate), so it must not be
/// tiny either. 64 pages = 256 KiB of VA per hold, and stays well under
/// `flush_tlb_range_all_asid`'s 512-page full-flush threshold so the per-chunk
/// invalidate remains a targeted `tlbi vaae1is` sweep.
pub const FORK_AS_CHUNK_PAGES: usize = 64;

/// Sets [`FORK_IN_PROGRESS`] for its lifetime and clears it on **every** exit path.
///
/// The flag only drives the timer handler's `[TMR]` log frequency (`src/timer.rs`), but
/// the old inline `store(true)`/`store(false)` pair leaked it permanently whenever the
/// copy loop took a `?` early-return (OOM mid-fork), leaving the console logging 10×
/// for the rest of the boot. RAII also pins the ordering the `no-bkl-process` carve-out
/// wants: declared BEFORE [`ProcessBklGuard`], so the flag is set while still BKL-held
/// and cleared only after the BKL has been re-acquired (locals drop in reverse
/// declaration order).
struct ForkInProgressGuard;

impl ForkInProgressGuard {
    #[inline]
    fn new() -> Self {
        FORK_IN_PROGRESS.store(true, Ordering::Release);
        Self
    }
}

impl Drop for ForkInProgressGuard {
    #[inline]
    fn drop(&mut self) {
        FORK_IN_PROGRESS.store(false, Ordering::Release);
    }
}

/// CoW-share one VA range from a parent address space into a child, **and demote the
/// parent's copy of it to read-only** in the same pass.
///
/// For each mapped page in `[va_start, va_start + len)`: increment the CoW refcount,
/// map the same PA into `child_as` as RO (preserving UXN/PXN from the parent's PTE),
/// track the frame in the child's address space, and drop the parent's PTE to RO so the
/// parent's own later writes fault too. Returns the number of pages shared.
///
/// The work is split across a chunked [`Process::address_space`] lock hold (see
/// [`FORK_AS_CHUNK_PAGES`]) into two phases, and the split is what makes
/// [`fork_process`]'s `no-bkl-process` window sound:
///
/// - **Phase A, under `as_lock`** — snapshot the parent PTEs, take the CoW reference,
///   demote, invalidate. These four MUST be one atomic step against a peer core's CoW
///   fault on this address space. Split them and this race is live: fork reads a PTE
///   naming frame X, a peer's fault breaks X (`cow_ref_dec` → 0 → frame freed, VA
///   remapped to Y), and fork then `cow_ref_inc`s the freed X and hands it to the child.
///   The fault handler performs its own break under this same lock, so one hold
///   serializes the two. The phase is allocation-free apart from the refcount map:
///   `scratch` must be pre-reserved to `FORK_AS_CHUNK_PAGES` by the caller, outside
///   every lock, so the collect reuses capacity instead of growing under an IRQ mask.
///
/// - **Phase B, unlocked** — build the child's page tables. This is the expensive,
///   allocating half (page-table frames, the user-frame Vec) and must stay OUT of an
///   IRQ-masked hold. The child is private stack-local state until `fork_process`'s
///   step 8, so no other core can observe it regardless.
///
/// The demote used to be a separate second walk over every range after all sharing was
/// done; merging it here is what makes the per-page transition atomic, and it drops a
/// full redundant page-table walk of the parent.
///
/// # Safety-relevant preconditions
/// `parent_l0` must be the live L0 root of the address space that `as_lock` guards —
/// for a `CLONE_THREAD` group that is the **leader's** lock, resolved by
/// [`address_space_owner_pid_for_fault`], not the calling thread's.
/// Share a `MAP_SHARED | MAP_ANONYMOUS` range with a forked child as **one object**:
/// the child maps the parent's frames with the parent's own permissions, and the
/// parent is **not** demoted.
///
/// This is the deliberate opposite of [`cow_share_and_demote_range`]. That one exists
/// to make a write *diverge* — demote both sides to RO so the first write allocates a
/// private copy. Running it over a `MAP_SHARED` anonymous mapping gives parent and
/// child separate pages, so a child's write becomes invisible to the parent: the flag
/// is silently ignored (probe: `userspace/probes/forktest/c_stress/shmanon.c`, which read
/// back the parent's own value where Linux returns the child's).
///
/// The reference accounting is identical to the CoW path and for the same reason —
/// `COW_REFCOUNTS` counts **address spaces**, so one increment per distinct PA per
/// address space, deduped against frames the child already tracks from an earlier
/// chunk and against duplicates inside this one. What differs is only that no PTE is
/// demoted and the child's flags are copied verbatim rather than forced to
/// `AP_RO_ALL`.
///
/// No TLB maintenance is needed here: the parent's PTEs are untouched, and the
/// child's address space has never been on a CPU.
pub fn share_rw_range(
    parent_as: &ProcAddressSpace,
    va_start: usize,
    len: usize,
    child_as: &mut mmu::UserAddressSpace,
    scratch: &mut alloc::vec::Vec<(usize, usize, u64)>,
) -> Result<usize, &'static str> {
    let pages = fork_page_count_for_len(len).ok_or("shared-anon share page count overflow")?;
    // The L0 to read comes from `parent_as` itself, not a separate raw pointer:
    // inside fork the live TTBR0 *is* the leader's address space (§6.E group 3).
    let parent_l0 = mmu::phys_to_virt(parent_as.l0_phys()) as *const u64;
    let mut count = 0usize;
    let mut done = 0usize;
    while done < pages {
        let chunk = (pages - done).min(FORK_AS_CHUNK_PAGES);
        let chunk_va = done
            .checked_mul(mmu::PAGE_SIZE)
            .and_then(|off| va_start.checked_add(off))
            .ok_or("shared-anon share VA overflow")?;
        {
            let _asg = parent_as.lock();
            mmu::collect_mapped_pages_with_flags_into(parent_l0, chunk_va, chunk, scratch);
            for (idx, &(_, pa, _)) in scratch.iter().enumerate() {
                let seen_in_earlier_chunk = child_as.tracks_user_frame(pa);
                let seen_in_this_chunk =
                    scratch[..idx].iter().any(|&(_, prev_pa, _)| prev_pa == pa);
                if seen_in_earlier_chunk || seen_in_this_chunk {
                    continue;
                }
                akuma_pmm::cow_ref_inc(pa);
            }
        }
        // Child gets the parent's permissions verbatim — that is the whole point.
        for &(va, pa, pte_flags) in scratch.iter() {
            child_as.map_page(va, pa, pte_flags)?;
            child_as.track_user_frame(PhysFrame::new(pa));
        }
        count += scratch.len();
        done += chunk;
    }
    Ok(count)
}

pub fn cow_share_and_demote_range(
    parent_as: &ProcAddressSpace,
    va_start: usize,
    len: usize,
    child_as: &mut mmu::UserAddressSpace,
    scratch: &mut alloc::vec::Vec<(usize, usize, u64)>,
    label: &str,
) -> Result<usize, &'static str> {
    let pages = fork_page_count_for_len(len).ok_or("CoW share page count overflow")?;
    // The L0 to walk is `parent_as`'s own — it used to arrive as a separate raw
    // `*const u64` snapshot of the live TTBR0, but inside fork the live TTBR0
    // *is* the leader's address space, so the two were always the same L0. One
    // source removes the `unsafe { demote_range_to_ro(raw_ptr) }` and the
    // mismatch it invited (`AKUMA_EXEC_AUDIT.md` §6.E group 3).
    let parent_l0 = mmu::phys_to_virt(parent_as.l0_phys()) as *const u64;
    let mut count = 0usize;
    let mut done = 0usize;
    while done < pages {
        let chunk = (pages - done).min(FORK_AS_CHUNK_PAGES);
        let chunk_va = done
            .checked_mul(mmu::PAGE_SIZE)
            .and_then(|off| va_start.checked_add(off))
            .ok_or("CoW share VA overflow")?;

        // ── Phase A: parent page table, under the AS lock, IRQs masked ──
        {
            let mut asg = parent_as.lock();
            mmu::collect_mapped_pages_with_flags_into(parent_l0, chunk_va, chunk, scratch);
            // ONE reference per address space, not per VA.
            //
            // `COW_REFCOUNTS` counts address spaces — the first share inserts 2,
            // "parent + child" — while `scratch` holds one entry per mapped *VA*.
            // A parent that maps one frame at several VAs used to increment once
            // per VA, so the count outran the number of holders and the frame
            // outlived its last unmapper: a leak. The release side counts address
            // spaces (`remove_user_frame` reports only the last VA, and only then
            // does the CoW break decrement — `exceptions.rs`), so this is the
            // increment that has to match it. See
            // `docs/archive/CARGO_NULL_RC_MEMORY_REFERENCE_AUDIT.md` §13.9.
            //
            // Two ways the same frame reaches this loop twice, and both are covered:
            //   - a *later* chunk, when the child already tracks it from an earlier
            //     one (Phase B of chunk i runs before Phase A of chunk i+1);
            //   - *this* chunk, caught by the scan over the entries already seen.
            // The scan is over at most `FORK_AS_CHUNK_PAGES` (64) entries and stops
            // at the first match, so the duplicate-free case stays a linear pass.
            //
            // The increment must stay here in Phase A, before `demote_range_to_ro`:
            // a frame that is demoted read-only while its count is still 0 sends a
            // faulting parent thread down `cow_ref_get(pa) == 0` → "not CoW, already
            // writable", and it writes into a page the child is about to share.
            for (idx, &(_, pa, _)) in scratch.iter().enumerate() {
                let seen_in_earlier_chunk = child_as.tracks_user_frame(pa);
                let seen_in_this_chunk =
                    scratch[..idx].iter().any(|&(_, prev_pa, _)| prev_pa == pa);
                if seen_in_earlier_chunk || seen_in_this_chunk {
                    continue;
                }
                // Inserts with count=2 on first share.
                akuma_pmm::cow_ref_inc(pa);
            }
            // `asg` derefs to `&mut UserAddressSpace` — the same address space
            // `parent_l0` names — so the demote is a safe method call on it
            // rather than `unsafe { demote_range_to_ro(raw_ptr) }`. Still under
            // the `as_lock` hold (`asg`), still before the TLB flush below.
            asg.demote_range_to_ro(chunk_va, chunk);
            // Invalidate before releasing the lock so a sibling thread on a peer core
            // can't keep writing through a stale RW TLB entry for a page the child now
            // references. (The old code demoted every range and then flushed once at
            // the very end; with the demote merged into the share, that single trailing
            // flush would leave this window open for the whole copy instead of for one
            // chunk.) `chunk` <= FORK_AS_CHUNK_PAGES keeps this a targeted
            // `tlbi vaae1is` sweep, under `flush_tlb_range_all_asid`'s full-flush
            // threshold.
            let _ = mmu::flush_tlb_range_all_asid(chunk_va, chunk, mmu::TlbTarget::AllCores);
        }

        // ── Phase B: child page table, unlocked, BKL-free ──
        for &(va, pa, pte_flags) in scratch.iter() {
            // Force AP to RO, preserving UXN/PXN from the original PTE
            let child_flags = (pte_flags & !(mmu::flags::AP_RO_ALL)) | mmu::flags::AP_RO_ALL;
            child_as.map_page(va, pa, child_flags)?;
            child_as.track_user_frame(PhysFrame::new(pa));
        }
        count += scratch.len();
        done += chunk;
    }
    if config().syscall_debug_info_enabled && count > 0 {
        log::debug!("[fork-cow] {} shared {} pages", label, count);
    }
    Ok(count)
}

/// Initialize the process subsystem
pub fn init() {
    init_box_registry(); // Init Box 0
    crate::threading::set_cleanup_callback(on_thread_cleanup);
}

/// Callback invoked by the threading subsystem when a thread slot is recycled.
fn on_thread_cleanup(tid: usize) {
    let pid_opt = table::thread_pid_map_remove(tid);

    if let Some(pid) = pid_opt {
        let remaining_threads = with_irqs_disabled(|| {
            let map = table::THREAD_PID_MAP.lock();
            map.values().filter(|&&p| p == pid).count()
        });

        if remaining_threads == 0 {
            table::unregister_process(pid);
        }
    }
    // No fallback scan needed: spawn_process_with_channel now registers
    // in THREAD_PID_MAP, so the primary path above handles all processes.
}

// Box registry re-exports
pub use crate::box_registry::{
    BoxInfo, register_box, unregister_box, list_boxes,
    find_box_by_name, get_box_name, get_box_info, find_primary_box,
    init_box_registry, registry_snapshot,
    BoxOption, UnameRelease, set_box_option, box_uname_release,
};

/// Box permission checks. Every syscall that crosses a box boundary — register,
/// kill, spawn-into, set-stack — gates on these; see
/// `docs/reference/subsystems/containers.md`.
pub use crate::box_registry::access as box_access;

/// How many INTR characters the line discipline has consumed, for the
/// rate-limited `[ISIG]` trace in [`write_to_process_stdin`].
static INTR_TRACES: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// An INTR byte reached a process's stdin and was **not** turned into a signal.
///
/// The positive trace (`[ISIG]`, below) says a `^C` became a `SIGINT`. Its
/// absence says nothing at all on its own — the byte may never have arrived —
/// which is exactly the hole that made "`^C` does not interrupt `tail -f` on
/// amd64" cost a session to attribute: keystrokes plainly reached the shell, so
/// the write path was working, and the silence had to be read as evidence
/// before it could be. This is that evidence, and it names which of the two
/// preconditions failed.
///
/// Shares `INTR_TRACES`' budget: one interactive session sends one INTR per
/// keystroke and a stuck client must not be able to flood the console.
fn intr_miss(pid: Pid, data: &[u8], why: &str, lflag: u32) {
    // 0x03 rather than `cc[VINTR]`: in the "not a terminal" case there is no
    // terminal state to read one from, and every caller of this path has the
    // RFC default anyway.
    if data.contains(&0x03)
        && INTR_TRACES.fetch_add(1, core::sync::atomic::Ordering::Relaxed) < 8
    {
        crate::safe_print!(112, "[ISIG-MISS] pid={} {} lflag={:#x}\n", pid, why, lflag);
    }
}

/// Write data to a process's stdin, returning how many bytes were accepted.
///
/// This is a **short write**, not all-or-nothing: the channel's stdin buffer is
/// bounded and no longer drops buffered bytes to make room (see
/// [`ProcessChannel::write_stdin`]), so a caller that gets back less than
/// `data.len()` must retry the remainder rather than treat it as delivered.
/// `Ok(0)` means the child has not drained anything yet.
pub fn write_to_process_stdin(pid: Pid, data: &[u8]) -> Result<usize, &'static str> {
    let proc = children::lookup_process_shared(pid).ok_or("Process not found")?;

    if let Some(target_pid) = proc.delegate_pid.get() {
        return write_to_process_stdin(target_pid, data);
    }

    // Real tty line-discipline behaviour for the INTR character: on an actual
    // pty session (`channel.is_terminal()` — never true for a plain `exec`
    // pipe, so a non-interactive client piping binary data can't trip this)
    // with ISIG enabled, the interrupt character is consumed here and never
    // reaches the process's stdin — it raises SIGINT on the terminal's whole
    // foreground process group instead. `fork`/`clone` propagate `.pgid` from
    // parent to child, so a shell's `tail -f` (spawned via plain fork+exec,
    // not the SPAWN syscall that keeps `foreground_pgid` current) is reached
    // by the group broadcast without this needing to track "whichever pid is
    // currently in the foreground". See `docs/archive/CTRL_C_SIGINT_DELIVERY.md`.
    // `Empty`/`Owned` rather than a bare `Option<Vec<u8>>`: the overwhelming
    // common case is one INTR byte alone (an interactive keystroke arrives
    // one byte at a time), which needs no allocation at all — only a pasted
    // chunk with an INTR byte buried in real data falls back to owning a
    // filtered copy.
    enum Filtered<'a> { Unfiltered(&'a [u8]), Empty, Owned(alloc::vec::Vec<u8>) }
    let filtered = if proc.channel.get().is_some_and(|ch| ch.is_terminal()) {
        let ts = crate::sync::lock_bounded(&proc.terminal_state);
        if let Some(vintr) = ts.intr_char() {
            if data.contains(&vintr) {
                let pgid = ts.foreground_pgid;
                let session_pgid = ts.session_pgid;
                drop(ts);
                // Which group did the INTR character actually reach? A `^C`
                // that raises SIGINT on the wrong `foreground_pgid` broadcasts
                // to nobody and is indistinguishable, from the terminal, from
                // one that never reached the line discipline at all — which is
                // the amd64 bare-metal symptom this line exists to split
                // (`docs/archive/AKUMA_AMD64_STALE_FALSE_HOOKS.md`). Rate-limited
                // to the first few: an interactive session sends one INTR per
                // keystroke, so a handful is the whole interesting window, and a
                // stuck client resending `0x03` must not be able to flood the
                // console.
                let members = signal::kill_foreground_group(pgid, session_pgid, 2 /* SIGINT */);
                if INTR_TRACES.fetch_add(1, core::sync::atomic::Ordering::Relaxed) < 8 {
                    crate::safe_print!(96,
                        "[ISIG] pid={} fg_pgid={} sig=2 members={}\n", pid, pgid, members);
                }
                if data.len() == 1 {
                    Filtered::Empty
                } else {
                    Filtered::Owned(data.iter().copied().filter(|&b| b != vintr).collect())
                }
            } else {
                Filtered::Unfiltered(data)
            }
        } else {
            // ISIG cleared by the program itself (`raw` mode): the byte is
            // data, correctly. Traced anyway, because "^C did nothing" reaches
            // a reader as one symptom and has three causes, and the other two
            // are defects. See `intr_miss`.
            intr_miss(pid, data, "ISIG clear", ts.lflag);
            Filtered::Unfiltered(data)
        }
    } else {
        // No channel, or a channel that is not a terminal — a plain `exec`
        // pipe. `^C` here is a byte by construction, which is right for a
        // non-pty session and *wrong* for a `pty-req` one whose channel never
        // got `set_terminal(true)`.
        intr_miss(pid, data, "not a terminal", 0);
        Filtered::Unfiltered(data)
    };
    let original_len = data.len();
    let data: &[u8] = match &filtered {
        Filtered::Unfiltered(d) => d,
        Filtered::Empty => &[],
        Filtered::Owned(v) => v,
    };
    // How many stripped INTR bytes are hiding in `original_len - data.len()`.
    // They're never written anywhere and never retried — a real tty line
    // discipline consumes the INTR character unconditionally, even if the
    // pty's data channel is fully backed up — so they must count as
    // "accepted" in the return value below. Getting this wrong (reporting
    // only the filtered-buffer accept count) makes the lone-keystroke case
    // (`data = [0x03]`, filtered to empty, `write_stdin(&[])` trivially
    // "accepts" 0 of 0) look like a **short write of the original 1-byte
    // input** to the caller — sshd's retry loop would then resend that same
    // already-handled `0x03` forever, re-broadcasting `SIGINT` every bridge
    // tick instead of once per keystroke.
    let stripped_count = original_len - data.len();

    // **The target's own fd 0, when that is a pipe, IS its stdin** — and a
    // `ProcessChannel` it never reads is not.
    //
    // On the AArch64 kernel a spawned child's fd 0 is a `FileDescriptor::Stdin`
    // served from `proc.channel`, so this arm is unreachable for every caller
    // that exists: the one writer of `/proc/<pid>/fd/0` in the tree is `sshd`'s
    // bridge, aimed at its own session child. On the amd64 kernel that same
    // child's fd 0 is a `PipeRead` (`fd::bind_stdio`, C2 slice 6), and routing
    // the bridge through here instead of through a kernel-private
    // `/proc/<pid>/fd/0` interception is what gives an `ssh` session the ISIG
    // branch above — `^C` as a signal rather than as a `0x03` byte.
    //
    // **After the filtering, never before it.** The INTR character is the line
    // discipline's, not the pipe's; a pipe route taken first would hand `0x03`
    // to the program as data, which is exactly the defect this closes.
    //
    // A `PipeRead` at fd 0 outranks the channel because it is what the process
    // actually reads. The case where both exist and disagree is a shell
    // pipeline's downstream child (`cat f | less`), which inherits its parent's
    // terminal channel and dup2s a pipe over fd 0; Linux delivers such a write
    // to the pipe, and nothing in this tree wrote to one before today.
    if let Some(FileDescriptor::PipeRead(id)) = proc.get_fd(0) {
        // Errors are the pipe's own (`EPIPE` for a hung-up reader) and are
        // reported as a failed write, the same answer the caller got when it
        // held a real `PipeWrite` descriptor.
        //
        // **An empty `data` is not offered to the pipe at all.** That is the
        // lone-INTR keystroke (`[0x03]`, filtered to nothing), which is the
        // commonest thing on this path and the one case where a write of zero
        // bytes could fail: a `^C` typed at a shell whose stdin pipe has already
        // lost its reader would come back `EPIPE` and be reported to `sshd` as a
        // failed write of a byte the line discipline had already consumed — and
        // `sshd` would resend it, re-raising `SIGINT` every bridge tick. Linux
        // does not signal a zero-length write either. `stripped_count` still
        // counts it as accepted, for the reason the comment above gives.
        let n = if data.is_empty() {
            0
        } else {
            (runtime().pipe_write)(id, data).map_err(|_| "Pipe write failed")?
        };
        return Ok(n + stripped_count);
    }

    let Some(channel) = proc.channel.get() else {
        // No channel: the legacy buffer is the only sink, and it has always taken
        // everything (clearing itself on overflow), so report a full write.
        proc.stdin.lock().write_with_limit(data, config().proc_stdin_max_size);
        return Ok(data.len() + stripped_count);
    };

    let accepted = channel.write_stdin(data);

    // Mirror only the accepted prefix into the legacy buffer, so the two sinks
    // cannot disagree about what was delivered when the channel comes up short.
    if accepted > 0 {
        proc.stdin
            .lock()
            .write_with_limit(&data[..accepted], config().proc_stdin_max_size);

        // `lock_bounded` disables preemption only for a single `try_lock` attempt, not
        // across the whole wait — see docs/archive/TERM_POLL_INPUT_PREEMPTION_FIX.md §10.
        let waker = crate::sync::lock_bounded(&proc.terminal_state).take_input_waker();
        if let Some(waker) = waker {
            waker.wake();
        }
    }
    Ok(accepted + stripped_count)
}

/// Signal end-of-input on a process's stdin (the SSH client closed its stdin
/// via CHANNEL_EOF). Marks the channel's stdin closed AND wakes a reader parked
/// in `read(stdin)` so it re-checks and returns 0 (EOF). Without the wake, a
/// blocked reader (e.g. `cat`) sleeps forever on `schedule_blocking(u64::MAX)` —
/// the bug that made `exec cat` hang for the full idle timeout. Mirrors the wake
/// path in `write_to_process_stdin`.
pub fn close_process_stdin(pid: Pid) -> Result<(), &'static str> {
    let proc = children::lookup_process_shared(pid).ok_or("Process not found")?;

    if let Some(target_pid) = proc.delegate_pid.get() {
        return close_process_stdin(target_pid);
    }

    if let Some(channel) = proc.channel.get() {
        channel.close_stdin();

        // Same per-attempt-guarded acquire as `write_to_process_stdin` above.
        let waker = crate::sync::lock_bounded(&proc.terminal_state).take_input_waker();
        if let Some(waker) = waker {
            waker.wake();
        }
    }
    Ok(())
}

/// The parts of a [`Process`] that `execve` replaces wholesale — held behind
/// one [`Spinlock`] ([`Process::image`]) so a peer core sees the whole old
/// image or the whole new one, never a half-swapped mix.
///
/// This is Phase 7f's answer to the destructive-window `unsafe`
/// (`AKUMA_EXEC_AUDIT.md` §6.E group 2b): `replace_image` locks this once and
/// mutates through `&self` instead of needing a `&mut Process` that
/// `table::with_process_exclusive` had to synthesise from a raw pointer.
pub struct ProcessImage {
    /// `argv[0]`-ish display name — Linux's `comm`. Read as a `Display` arg by
    /// `for_each_process` diagnostics and `/proc/<pid>/{comm,stat,status}`, and
    /// rewritten by `prctl(PR_SET_NAME)`.
    pub name: String,
    /// The executable this image was loaded from — what `/proc/<pid>/exe`
    /// reports. Set when an image is installed (spawn, `execve`) and inherited
    /// across `fork`; **nothing else writes it**.
    ///
    /// Split from [`Self::name`] 2026-10-08. `/proc/<pid>/exe` read `name`, and
    /// `PR_SET_NAME` writes `name`, so a program that named its main thread
    /// changed its own executable path. Chromium does exactly that: the browser
    /// read `/proc/self/exe` as `/usr/lib/chromium/chromium` at startup and as
    /// `chromium` a few calls later, computed its install directory as `""`,
    /// and then could not find `chrome_crashpad_handler`, its V8 snapshot, or
    /// itself (its zygotes `execvp`'d a bare `chromium` through `PATH`). On
    /// Linux the two are `task->comm` and `mm->exe_file`, and only `execve`
    /// touches the second.
    pub exe: String,
    /// The argument vector, for `/proc/<pid>/cmdline`.
    pub args: Vec<String>,
    /// The register state the *first* entry to EL0 `eret`s into. `Copy`, so
    /// readers take it out by value and drop the guard before the `eret`.
    pub context: UserContext,
    /// Marks [`Self::exe`]'s file as being executed, so the filesystem refuses to change its data (`ETXTBSY`,
    /// `akuma_primitives::text_busy`, `docs/archive/ETXTBSY_TEXT_BUSY.md`). Taken **before** the image is read, moved in by
    /// [`Process::set_text`] once an image is installed (`execve`, spawn), cloned for a fork/vfork/thread child
    /// ([`Process::inherit_from`]), and released when the process exits ([`Process::release_text`], from `publish_child_exit`) rather than
    /// when its `Process` is finally dropped after `wait4`. An inert pin for a process with no executable on a tracked filesystem.
    pub text: akuma_primitives::TextPin,
}

/// A user process
pub struct Process {
    pub pid: Pid,
    pub pgid: PidCell,
    /// Thread group leader PID (like Linux's tgid).
    /// For the group leader: tgid == pid.
    /// For clone_thread children: tgid == parent's tgid.
    /// kill() delivers signals to all threads with matching tgid.
    /// exit_group() kills all threads with matching tgid.
    pub tgid: Pid,
    /// `AtomicProcessState`, not a plain `ProcessState`: [`Process::run`] and
    /// [`Process::prepare_for_execution`] set it on a `&self`-only
    /// process-lifecycle path (first entry to EL0), and signal / exception
    /// teardown sets it from a peer core. Written under the BKL / a local IRQ
    /// mask, never atomically, before this change; `Relaxed` is the honest
    /// equivalent, the same call [`Process::brk`] made (`AKUMA_EXEC_AUDIT.md`
    /// §5a). Read `.load()`, write `.store()`.
    pub state: AtomicProcessState,
    /// This process's user address space, merged with the lock that serializes
    /// hardware page-table mutation on it (was a separate `as_lock:
    /// Spinlock<()>`). The lock-free scalar getters (`l0_phys`, `asid`,
    /// `ttbr0`, `is_shared`) read an atomic mirror; every other operation goes
    /// through `address_space.lock()` (was [`Process::with_address_space`] /
    /// `AsLockHold`). See [`ProcAddressSpace`] and
    /// `docs/archive/AKUMA_EXEC_AUDIT.md` §5-bis.
    pub address_space: ProcAddressSpace,
    /// Re-pointed on reparenting; see [`cells`].
    pub parent_pid: PidCell,
    /// The program break.
    ///
    /// `AtomicUsize`, not `usize`: [`Process::set_brk`] takes `&self`, and the
    /// store used to go through `&mut *(addr_of!(self.brk) as *mut usize)`. The
    /// `vm_lock` that guarded it gave real mutual exclusion, but a `&mut`
    /// derived from `&self` to a field that is not in a cell is UB under the
    /// aliasing model no matter how well locked it is — a lock provides
    /// exclusion, not provenance. An atomic says exactly what the old doc
    /// comment already claimed ("concurrent readers race the store"), and says
    /// it in a way the compiler agrees with. See
    /// `docs/archive/AKUMA_EXEC_AUDIT.md` §5.
    pub brk: AtomicUsize,
    /// `AtomicUsize` (§5a / §6.E group 2b): `execve`'s `replace_image` re-sets
    /// these on `&self`, and peers read them (`initial_brk` on the heap-stats
    /// path). `entry_point` has no live reader today but `replace_image` writes
    /// it, so it is atomic for the same reason.
    pub initial_brk: AtomicUsize,
    pub entry_point: AtomicUsize,
    pub memory: ProcessMemory,
    pub process_info_phys: AtomicUsize,
    /// `name` / `args` / `context` — the parts `execve`'s `replace_image` swaps
    /// wholesale — behind ONE lock, so a peer reader (`for_each_process` sweep
    /// formatting `name`, `/proc/<pid>/cmdline` reading `args`) sees the old
    /// image or the new one, never a mix. `context` is the first-run `eret`
    /// target; readers copy it out (`UserContext: Copy`) so the guard never
    /// crosses `enter_user_mode_checked`'s `!`. See `AKUMA_EXEC_AUDIT.md`
    /// §6.E group 2b.
    pub image: Spinlock<ProcessImage>,
    pub cwd: StrCell,
    /// The directory this process (and, via fork, its children) treats as `/` —
    /// a **real** absolute path, `/` until `chroot(2)`. Applied exactly once, in
    /// `akuma_vfs_glue::resolve_mount`, after the path is canonicalized against
    /// the chroot's own `/`; `cwd` and every stored `File::path` stay in the
    /// process's own view. Mutated like `cwd`, under `with_current_process`.
    pub root: StrCell,
    pub stdin: Arc<Spinlock<StdioBuffer>>,
    pub stdout: Arc<Spinlock<StdioBuffer>>,
    /// `AtomicBool` / `AtomicI32`, same reasoning as [`Process::state`]:
    /// [`Process::reset_io`] clears them on the `&self`-only first-run path, and
    /// exit teardown (`sys_exit`, signal, exception) sets them from a peer core.
    /// `Relaxed`. Read `.load()`, write `.store()`.
    pub exited: AtomicBool,
    pub exit_code: AtomicI32,
    /// Always empty in this tree — nothing pushes to it. `Process::drop` still
    /// drains it defensively. If a future change starts populating it,
    /// `replace_image` must reset it (it takes `&self` now, so it would need a
    /// lock or to move into [`Process::image`]).
    pub dynamic_page_tables: Vec<PhysFrame>,
    /// mmap region bookkeeping: every mapping the process made, eager and
    /// demand-paged (`MmapRegion::lazy`), sorted by `start_va` and never
    /// overlapping. A thread's own list is empty; its group's mappings are on
    /// the leader's.
    ///
    /// Inside the lock, not beside a `Spinlock<()>` — see
    /// `docs/archive/AKUMA_EXEC_AUDIT.md` §5-bis. `vm_with_regions` used to reach
    /// around the old `vm_lock` with `&mut *(addr_of!(..) as *mut Vec<_>)`
    /// because there is no way to get `&mut` out of a lock that guards nothing.
    pub mmap_regions: AssistedSpinlock<Vec<MmapRegion>>,
    /// The auxv table this process was exec'd with (`/proc/<pid>/auxv`):
    /// the pairs the initial stack block carries, retained at exec and copied
    /// at fork (a Linux child's auxv is the parent's until execve), so the
    /// pairs live where the process frees them (PHASE-2-PROCFS D28). `None`
    /// for a process the loader never started, and in a kernel built without
    /// the `procfs-diag` feature — where the file stays *absent rather than
    /// empty*, the `maps` rule.
    #[cfg(feature = "procfs-diag")]
    pub auxv: Spinlock<Option<Vec<(u64, u64)>>>,
    pub fds: Arc<SharedFdTable>,
    pub thread_id: OptTidCell,
    pub spawner_pid: Option<Pid>,
    /// The pseudo-terminal this process's session controls, as the encoded
    /// id `akuma-syscalls-glue`'s pty table hands out (`0` = none — the
    /// console, a pipe, nothing).
    ///
    /// Inherited by `fork`/`clone` and kept across `execve`, like Linux's
    /// `signal->tty`; cleared by `setsid` and `TIOCNOTTY`, set by `TIOCSCTTY`.
    /// The id carries the pair's generation, so a value outliving its pair
    /// (the emulator closed the master and the slot was reused) names nothing
    /// rather than someone else's terminal. Atomic because `TIOCSCTTY` and
    /// `setsid` set it on `&self` while peers read it for `/dev/tty`.
    pub ctty: AtomicU32,
    /// `prctl(PR_SET_PDEATHSIG)`: the signal this process gets when its parent exits, 0 for none. Cleared in a `fork`
    /// child and kept across `execve`, as on Linux; sent by [`reparent_children_to`] at the parent's exit, which is the
    /// whole process's exit rather than the creating thread's. `bwrap --die-with-parent` is built on it.
    pub pdeathsig: AtomicU32,
    pub terminal_state: Arc<Spinlock<terminal::TerminalState>>,
    pub box_id: u64,
    /// uid/gid/groups/umask, shared by the thread group (`Arc`, like `fds`):
    /// `fork`/`vfork` take a private copy, `clone_thread` shares, `execve` and
    /// box transitions leave them alone. See `akuma_isolation::creds` and
    /// `docs/archive/UNIX_PERMISSIONS.md` §4.
    pub creds: Arc<SharedCreds>,
    /// The Linux calling thread’s policy, retained when the image changes.
    pub seccomp: Seccomp,
    pub namespace: Arc<akuma_isolation::Namespace>,
    pub channel: ChannelCell,
    pub delegate_pid: OptPidCell,
    /// The pid currently holding this process's I/O via `sys_reattach` (`box
    /// grab`/`box use -i`), so a second `reattach` can tell "nobody's watching"
    /// from "already attached" and refuse (or, with `force`, detach the
    /// previous holder) instead of silently stealing the channel out from under
    /// it. `None` for a process that was never reattached, or whose most recent
    /// grabber has since exited — checked for liveness at read time rather than
    /// cleared on the grabber's exit, so a stale pid here is self-correcting the
    /// next time anyone asks. See `reattach_process_ext`.
    pub grabbed_by: OptPidCell,
    /// `AtomicU64` (§5a): written by `set_tid_address` and by `execve`'s reset,
    /// read at exit for the `CLONE_CHILD_CLEARTID` futex wake.
    pub clear_child_tid: AtomicU64,
    pub robust_list_head: U64Cell,
    pub robust_list_len: UsizeCell,
    pub signal_actions: Arc<SharedSignalTable>,
    pub signal_mask: u64,
    /// Per-page demand-paging serialization slots: `page_va -> holder_thread_id`.
    /// Maps each in-flight faulting page to the thread currently resolving it so a
    /// sibling faulting the same page can detect a holder that died mid-fault (its
    /// RAII release guard never ran) and reclaim the slot instead of spinning
    /// forever. See [`fault_slot_acquire`]/[`fault_slot_release`].
    pub fault_mutex: Spinlock<BTreeMap<usize, usize>>,
    /// `execve` disables the alt stack (it pointed into the old image). Atomics
    /// (§5a) so that reset needs no `&mut Process`. The per-*thread* alt stack
    /// the signal path actually consults lives in `akuma-threading`; these
    /// `Process` copies have no non-test reader today.
    pub sigaltstack_sp: AtomicU64,
    pub sigaltstack_flags: AtomicI32,
    pub sigaltstack_size: AtomicU64,
    pub start_time_us: u64,
    pub current_syscall: AtomicU64,
    pub last_syscall: AtomicU64,
    pub syscall_stats: ProcessSyscallStats,
}

/// The fields a clone-family child does **not** take verbatim from its parent.
///
/// [`fork_process`], [`vfork_process`] and [`clone_thread`] used to each write all
/// 45 `pub` fields of [`Process`] as a struct literal. Diffing those three
/// literals, exactly **six** values disagreed — the ones below, plus the child's
/// own `pid`. Everything else was either byte-identical inheritance from the
/// parent or a fresh per-child constant, and now lives in one place:
/// [`Process::inherit_from`]. (`docs/archive/COW_PILE_AUDIT.md` §2 counted nine
/// divergences; the other two — `fault_mutex`, and the lock inside
/// `address_space` (`ProcAddressSpace`) — are `fresh` at all three sites and so
/// are not divergences at all. See `inherit_from` for why fresh-per-child is
/// deliberate even on a shared address space.)
///
/// Every field here is **mandatory**. There is deliberately no `Default`, no
/// builder and no `..parent` rest-pattern: a seventh divergence discovered later
/// must be added to this struct, which makes it a compile error at all three call
/// sites rather than a silently-wrong inherited value at two of them. That is the
/// property the four hand-written literals never had — the compiler could tell
/// you a field was *missing*, never that it held the wrong value for that path.
pub struct InheritOverrides {
    /// The child's own pid. `fork`/`vfork` are handed one by the syscall layer;
    /// `clone_thread` allocates its own via [`allocate_pid`].
    pub pid: Pid,
    /// Thread-group leader. `child_pid` for `fork`/`vfork` (a new process, so
    /// `tgid == pid`); the **parent's** `tgid` for `clone_thread`, which creates a
    /// thread inside the parent's group, not a process. `kill()`/`exit_group()`
    /// fan out by this field, and lazy regions are keyed by it.
    pub tgid: Pid,
    /// `fork`: a fresh [`UserAddressSpace`] with the parent's pages CoW-shared
    /// into it. `vfork`: `UserAddressSpace::new_shared(parent_l0)` — the same
    /// L0 table under a new ASID. `clone_thread`:
    /// `UserAddressSpace::new_thread_view(parent_l0, parent_asid)` — the same L0
    /// under the parent's ASID, as on Linux, where the ASID is the mm's.
    pub address_space: UserAddressSpace,
    /// `fork`: a freshly allocated frame, mapped at `PROCESS_INFO_ADDR` and
    /// written with the child's identity. `vfork`/`clone_thread`: the **parent's**
    /// frame — they see it through the shared L0, so remapping it would corrupt
    /// the parent's own pid; their identity is resolved through `THREAD_PID_MAP`
    /// instead (see `read_current_pid`).
    pub process_info_phys: usize,
    /// `fork`/`vfork`: `Arc::new(parent.fds.clone_deep_for_fork())` — a private
    /// copy. `clone_thread`: `parent.fds.clone()`, i.e. the same table shared by
    /// `Arc` (`CLONE_FILES`).
    pub fds: Arc<SharedFdTable>,
    /// `fork`/`vfork`: a private **copy** of the parent's dispositions
    /// ([`SharedSignalTable::clone_for_fork`]) — POSIX inherits them across
    /// fork, and only `execve` resets caught handlers. `clone_thread`: the
    /// parent's table itself, shared by `Arc` (`CLONE_SIGHAND`).
    pub signal_actions: Arc<SharedSignalTable>,
    /// `fork`/`vfork`: a private copy of the parent's credentials — a later
    /// `setuid` in either must not reach the other. `clone_thread`: the parent's
    /// `Arc`, because credentials are per-process, not per-thread.
    pub creds: Arc<SharedCreds>,
    /// `0` for `fork`/`vfork`. For `clone_thread`, `child_tid_ptr` — but only when
    /// the caller passed `CLONE_CHILD_CLEARTID`, which is what earns the
    /// zero-and-futex-wake at exit.
    pub clear_child_tid: u64,
}

/// Shared signal action table for CLONE_SIGHAND semantics.
///
/// When threads are created with CLONE_THREAD (pthreads), they share this table
/// via Arc — matching Linux CLONE_SIGHAND behavior. Fork/Spawn creates a fresh table.
/// How [`kill_box`] ends one member, when the kernel has an answer of its own.
///
/// The default is [`kill_process`]: it marks the member's thread `TERMINATED`
/// from the killing core, which is right on AArch64 and wrong on a target whose
/// threads leave ring 3 only through their own syscall return or a tick — there
/// it strands the thread's own teardown (its fd refcounts, its thread row) and,
/// on a threaded member, costs the full `KILL_GRACE_US`
/// (`docs/archive/AKUMA_AMD64_SIGKILL_NATIVE_PATH.md`). amd64 registers a
/// function that pends `SIGKILL` the way its own `kill(2)` does and waits for
/// the death to run on the dying thread. `None` leaves AArch64 byte-identical.
static BOX_MEMBER_KILLER: Spinlock<Option<fn(Pid)>> = Spinlock::new(None);

/// Register the per-member terminator [`kill_box`] uses. Boot-time, once.
pub fn set_box_member_killer(kill: fn(Pid)) {
    *BOX_MEMBER_KILLER.lock() = Some(kill);
}

/// Kill all processes in a box (and any nested descendant boxes) and unregister them.
///
/// Boxes can be nested (`box_access::can_register_box` supports subdividing a box's
/// own jail), so killing just `box_id` would leave descendant boxes' registry
/// entries pointing at a dead parent. Cascade leaf-to-root via
/// `box_access::cascade_kill_order` instead.
pub fn kill_box(box_id: u64) -> Result<(), &'static str> {
    if box_id == 0 {
        return Err("Cannot kill Box 0 (Host)");
    }
    let killer = *BOX_MEMBER_KILLER.lock();

    let registry = registry_snapshot();
    let box_ids = box_access::cascade_kill_order(&registry, box_id);

    for id in box_ids {
        let pids: Vec<Pid> = table::collect_pids(|p| p.box_id == id);
        for pid in pids {
            // kill_process handles unregistering and thread termination
            match killer {
                Some(kill) => kill(pid),
                None => { let _ = kill_process(pid); }
            }
        }
        // The removed `BoxInfo` is not needed here — the box is being torn down.
        let _ = unregister_box(id);
    }

    Ok(())
}

impl Process {
    /// Build a clone-family child from `parent`, with the six values the three
    /// primitives disagree about supplied explicitly in `o`.
    ///
    /// This is the single constructor behind [`fork_process`], [`vfork_process`]
    /// and [`clone_thread`] — `docs/archive/COW_PILE_AUDIT.md` §8 item 4. Adding a
    /// `Process` field is now one edit here (plus [`Process::fresh`], which every
    /// kernel's new-process path builds through and which has no parent to copy).
    ///
    /// Fallible allocation (`Box::try_new`) on purpose: fork under memory pressure
    /// must return ENOMEM to the caller, not panic the kernel.
    pub fn inherit_from(
        parent: &Process,
        o: InheritOverrides,
    ) -> Result<Box<Process>, &'static str> {
        Box::try_new(Process {
            // ── the six that differ per primitive, plus the child's pid ──
            pid: o.pid,
            tgid: o.tgid,
            address_space: ProcAddressSpace::new(o.address_space),
            process_info_phys: AtomicUsize::new(o.process_info_phys),
            fds: o.fds,
            signal_actions: o.signal_actions,
            creds: o.creds,
            seccomp: parent.seccomp.inherit(),
            clear_child_tid: AtomicU64::new(o.clear_child_tid),

            // ── inherited verbatim from the parent ──
            pgid: PidCell::new(parent.pgid.get()),
            parent_pid: PidCell::new(parent.pid),
            entry_point: AtomicUsize::new(parent.entry_point.load(Ordering::Relaxed)),
            brk: AtomicUsize::new(parent.brk.load(Ordering::Relaxed)),
            initial_brk: AtomicUsize::new(parent.initial_brk.load(Ordering::Relaxed)),
            memory: parent.memory.clone(),
            #[cfg(feature = "procfs-diag")]
            auxv: Spinlock::new(parent.auxv.lock().clone()),
            cwd: StrCell::new(parent.cwd.get()),
            root: StrCell::new(parent.root.get()),
            stdin: parent.stdin.clone(),   // shared
            stdout: parent.stdout.clone(), // shared
            spawner_pid: parent.spawner_pid,
            ctty: AtomicU32::new(parent.ctty.load(Ordering::Relaxed)),
            pdeathsig: AtomicU32::new(0),
            terminal_state: parent.terminal_state.clone(),
            box_id: parent.box_id,
            namespace: parent.namespace.clone(),
            // The child keeps the parent's I/O channel so its stdout lands on the
            // same SSH stream. Exit notification uses a *separate* channel, created
            // in `spawn_child_thread_and_publish`, to avoid contaminating this one.
            channel: ChannelCell::new(parent.channel.get()),
            signal_mask: parent.signal_mask,
            sigaltstack_sp: AtomicU64::new(parent.sigaltstack_sp.load(Ordering::Relaxed)),
            sigaltstack_flags: AtomicI32::new(parent.sigaltstack_flags.load(Ordering::Relaxed)),
            sigaltstack_size: AtomicU64::new(parent.sigaltstack_size.load(Ordering::Relaxed)),

            // ── fresh for every child, regardless of primitive ──
            state: AtomicProcessState::new(ProcessState::Ready),
            // `name`/`args` inherited from the parent; `context` is overwritten
            // by `spawn_child_thread_and_publish`, which `entry_point_trampoline`
            // reads back out of the registered `Process`.
            image: Spinlock::new({
                let pimg = parent.image.lock();
                ProcessImage {
                    name: pimg.name.clone(),
                    exe: pimg.exe.clone(),
                    args: pimg.args.clone(),
                    context: UserContext::default(),
                    // The child runs the parent's image until it execs (a thread, for good): it holds the same executable busy.
                    text: pimg.text.clone(),
                }
            }),
            exited: AtomicBool::new(false),
            exit_code: AtomicI32::new(0),
            dynamic_page_tables: Vec::new(),
            // `fork` replaces this with `inherit_mmap_regions_for_cow_child`;
            // `vfork`/`clone_thread` leave it empty and see the parent's mappings
            // through the shared L0, and their faults resolve the leader's list.
            mmap_regions: AssistedSpinlock::new(Vec::new()),
            thread_id: OptTidCell::new(None),
            delegate_pid: OptPidCell::new(None),
            grabbed_by: OptPidCell::new(None),
            robust_list_head: U64Cell::new(0),
            robust_list_len: UsizeCell::new(0),

            // The per-address-space locks are fresh for EVERY child, including the
            // two primitives whose child SHARES its parent's address space (the
            // `address_space` lock is inside `ProcAddressSpace::new`, applied to
            // `o.address_space` above). That is deliberate and load-bearing, not an
            // oversight:
            //
            // the `address_space` lock / `fault_mutex` belong to the thread-group
            // LEADER, and every fault-path caller resolves the owning `Process`
            // through `address_space_owner_pid_for_fault()` rather than through
            // `self` — so a `CLONE_VM` member's own copy is never the lock anyone
            // waits on. Handing the child the parent's `Spinlock` instead would not
            // help (the fault path still would not reach it through the child) and
            // would need `Process` to hold them behind an `Arc`, which is a
            // different change. See `Process::address_space`'s field doc,
            // `fork_process`'s `parent_as` resolution, and COW_PILE_AUDIT.md §2's
            // "three fresh locks on a shared address space" row — which flags this
            // as suspect precisely because the reason lives at one call site.
            //
            // `mmap_regions` holds its own lock, which IS per-`Process` (see the empty `mmap_regions` above), so a
            // fresh lock is simply correct there.
            fault_mutex: Spinlock::new(BTreeMap::new()),

            start_time_us: (runtime().uptime_us)(),
            current_syscall: AtomicU64::new(!0),
            last_syscall: AtomicU64::new(0),
            syscall_stats: ProcessSyscallStats::new(),
        })
        .map_err(|_| "Failed to allocate Process struct (ENOMEM)")
    }

    /// Run `f` with exclusive access to [`Process::mmap_regions`], serialized by
    /// [`Process::mmap_regions`]'s own lock with IRQs disabled. This is the ONLY sanctioned way to
    /// touch `mmap_regions` — it prevents the data race where CLONE_VM threads
    /// concurrently push/remove/iter the shared `Vec` and corrupt it (kernel hang
    /// under llama's graph-buffer mmap burst).
    ///
    /// `f` MUST perform only pure `Vec` operations (push/remove/iter/clone) and
    /// MUST NOT allocate frames, map pages, free frames, read files, or yield —
    /// return any frames to unmap/free and do that work AFTER this returns, with
    /// the lock released. Holding it across a yield/alloc would risk a
    /// single-core deadlock.
    pub fn vm_with_regions<R>(&self, f: impl FnOnce(&mut Vec<MmapRegion>) -> R) -> R {
        with_irqs_disabled(|| {
            // The lock now holds the data, so the `&mut` comes from the guard
            // instead of a cast. IRQs stay masked around the hold for the same
            // reason as before: an IRQ handler that took this lock would
            // self-deadlock on a single core.
            let mut regions = self.mmap_regions.lock();
            f(&mut regions)
        })
    }

    /// Place `size` bytes of mmap VA space and **reserve** it, in one hold of
    /// the region lock: the placement is recorded as a `PROT_NONE` demand-paged
    /// region before the lock is released, so a `CLONE_VM` sibling's placement
    /// cannot take the same range while the caller allocates frames for it.
    /// The caller then puts the real mapping over the reservation
    /// ([`Process::vm_install_region`], or a lazy push, which replaces it), or
    /// gives it back with [`Process::vm_release_reservation`].
    ///
    /// A touch of a reserved page before that is a `PROT_NONE` fault, which is
    /// right: nothing has been returned to userspace yet.
    pub fn vm_alloc_mmap(&self, size: usize) -> Option<usize> {
        self.vm_with_regions(|r| {
            let base = self.memory.place(r, size)?;
            akuma_mmap::insert_region_sorted(r, MmapRegion::demand_paged(base, size.div_ceil(crate::mmu::PAGE_SIZE), Some(crate::mmu::Prot::NONE)));
            Some(base)
        })
    }

    /// Put an eager region in the list over whatever reservation (a lazy
    /// region with no file) covers its range.
    pub fn vm_install_region(&self, region: MmapRegion) {
        let (start, end) = (region.start_va, region.start_va + region.len_bytes());
        self.vm_with_regions(|r| {
            let _ = akuma_mmap::detach_lazy_regions_in_range(r, start, end);
            akuma_mmap::insert_region_sorted(r, region);
        });
    }

    /// Give back a reservation [`Process::vm_alloc_mmap`] made, when the
    /// mapping it was for failed.
    pub fn vm_release_reservation(&self, start: usize, size: usize) {
        self.vm_with_regions(|r| {
            let _ = akuma_mmap::detach_lazy_regions_in_range(r, start, start + size);
        });
    }

    /// Run `f` with `&mut UserAddressSpace` under this address space's lock (with
    /// IRQs masked on `smp-shared`) — the accessor that lets the shared-reference
    /// (`&Process`) syscall paths call the `&mut self` page-table mutators
    /// (`unmap_page*`, `update_page_flags*`, `unmap_and_free_page*`,
    /// `map_and_track`, …) without materializing a `&mut Process`.
    ///
    /// Since 2026-09-02 this is `self.address_space.lock()` and hands `f` a
    /// `&mut UserAddressSpace` straight from the guard — no `&self -> &mut` cast
    /// (`docs/archive/AKUMA_EXEC_AUDIT.md` §5-bis). The lock **is** what
    /// serializes every page-table mutator on this address space across cores.
    ///
    /// Keep the closure short — PTE edits, frame bookkeeping, TLB flushes. It
    /// MUST NOT allocate page frames (the PMM OOM/reclaim path re-enters this
    /// lock), do block I/O, or yield. Allocate frames before, free them after.
    #[inline]
    pub fn with_address_space<R>(&self, f: impl FnOnce(&mut UserAddressSpace) -> R) -> R {
        let mut g = self.address_space.lock();
        f(&mut g)
    }

    /// Set current working directory for this process
    pub fn set_cwd(&mut self, cwd: &str) {
        self.cwd.set(String::from(cwd));
    }

    /// Start executing this process (enters user mode)
    ///
    /// This function does not return normally - it jumps to user space.
    /// When the process makes a syscall or exception, control returns to kernel.
    /// Activate this process's address space and eret to its saved context.
    ///
    /// Called only from [`entry_point_trampoline`], for a thread's *first* entry to
    /// EL0.
    ///
    /// `&self`: the only field it mutates is [`Process::state`] (now an atomic),
    /// so the trampoline can reach it through a shared `&'static Process` from
    /// `table::active_process_ref` rather than a raw `&mut *proc_ptr`. Address
    /// space activation and `enter_user_mode_checked` are already `&self` / free
    /// functions. This is the first-run half of Phase 7f
    /// (`docs/archive/BKL_PHASE7_AUDIT.md` §5).
    pub fn run(&self) -> ! {
        // Last gate before installing an address space and eret'ing into it: this
        // thread slot must actually belong to this process. `THREAD_PID_MAP` naming a
        // *different* pid is proof it does not — running anyway would activate a
        // foreign address space and jump to this process's entry point inside it,
        // which is the `N × INTERP_BASE + 0x6c964` class (runbook §2h). A missing
        // entry is not proof of anything (some spawn paths register late), so only a
        // positive disagreement refuses.
        let tid = crate::threading::current_thread_id();
        if let Some(owner) = table::pid_for_thread(tid)
            && owner != self.pid
        {
            crate::safe_print!(128, "[RUN-REFUSED] tid={} belongs to pid={} but pid={} tried to run it\n",
                tid, owner, self.pid);
            crate::threading::mark_current_terminated();
            loop { crate::threading::yield_now(); }
        }

        // A thread cloned just before its group's `execve` is not yet a published slot, so the exec
        // could not stop it, and its space is a view of the root the exec replaced (and freed): loading
        // it triple-faults the machine (`docs/archive/DENVER_SCALA_CLI_CRASHES.md`). The group has a new
        // image; this thread belongs to the old one and ends instead of running.
        if self.pid != self.tgid
            && let Some(lead) = lookup_process_shared(self.tgid)
            && lead.address_space.ttbr0() != self.address_space.ttbr0()
        {
            crate::safe_print!(128, "[RUN-REFUSED] thread pid={} of tgid={} holds a replaced root; ending it\n", self.pid, self.tgid);
            crate::threading::mark_current_terminated();
            loop { crate::threading::yield_now(); }
        }

        self.state.store(ProcessState::Running);

        // Activate the user address space
        self.address_space.activate();

        // Jump to user mode, through the one hook whose implementations differ
        // in *who owns the exit path* — see [`crate::ExecRuntime::enter_user`].
        // On AArch64 the registered function is `enter_user_mode_checked`,
        // whose check validates `spsr` targets EL0: every context this kernel
        // builds sets `spsr = 0`, so it is one compare on a once-per-launch
        // path, and it removes this crate's last `eret` `unsafe`. On x86_64 it
        // is the whole ring-3 lifecycle, because `sysret` returns and `eret`
        // cannot.
        //
        // `context` is `Copy` — take it out and drop the `image` guard before a
        // call that never returns. Dropping it matters more here than the
        // `eret` made it look: the x86_64 arm runs a process's entire
        // `execve` loop and teardown inside this call, and both re-take this
        // very lock.
        let ctx = self.image.lock().context;
        (runtime().enter_user)(&ctx)
    }

    #[cfg(feature = "elf-loader")]
    /// Prepare process for execution (internal helper)
    ///
    /// Sets up process state and writes process info to the info page.
    /// Does NOT register in process table or enter userspace.
    pub(crate) fn prepare_for_execution(&self) {
        self.state.store(ProcessState::Running);

        // Reset per-process I/O state
        self.reset_io();

        // Write process info to the physical page (before activating address
        // space). `write_phys` range-checks the frame against PMM RAM — same
        // helper `fork_process` uses for the identical write at its own site.
        let info = ProcessInfo::new(self.pid, self.parent_pid.get(), self.box_id);
        let wrote = crate::mmu::write_phys(self.process_info_phys.load(Ordering::Relaxed), &info);
        debug_assert!(wrote, "process_info_phys outside PMM RAM");
    }

    // ========== Per-Process I/O Methods (thread-safe with size limits) ==========

    /// Set stdin data for this process (with size limit)
    pub fn set_stdin(&mut self, data: &[u8]) {
        let mut stdin = self.stdin.lock();
        stdin.set_with_limit(data, config().proc_stdin_max_size);
    }

    /// Read from this process's stdin
    /// Returns number of bytes read
    pub fn read_stdin(&self, buf: &mut [u8]) -> usize {
        let mut stdin = self.stdin.lock();
        stdin.read(buf)
    }

    /// Write to this process's stdout (with size limit)
    ///
    /// Applies "last write wins" policy: if adding data would exceed
    /// PROC_STDOUT_MAX_SIZE, clears buffer before writing.
    pub fn write_stdout(&self, data: &[u8]) {
        let mut stdout = self.stdout.lock();
        stdout.write_with_limit(data, config().proc_stdout_max_size);
    }

    /// Get current program break
    pub fn get_brk(&self) -> usize {
        self.brk.load(Ordering::Relaxed)
    }

    /// Set the program break; returns the break in effect afterwards, the old one
    /// when the request is refused (Linux's `brk` ABI). Both kernels' `brk`.
    ///
    /// - **Growth** maps zeroed pages, allocated outside `as_lock` (the PMM's OOM
    ///   path can re-enter it). It is refused, as on Linux, when it asks for more
    ///   than the PMM has free, or would land on
    ///   anything else: a region, or a page no region records (amd64's
    ///   interpreter sits 512 MiB above a PIE program). Out of memory undoes what
    ///   this call mapped and refuses.
    /// - **Shrinking** unmaps the pages past the new break, so a later growth gets
    ///   zeroed ones.
    ///
    /// The heap's pages are in no region; `MADV_DONTNEED` and fork know the heap.
    pub fn set_brk(&self, new_brk: usize) -> usize {
        let old = self.brk.load(Ordering::Relaxed);
        let initial = self.initial_brk.load(Ordering::Relaxed);
        if new_brk < initial {
            return old;
        }
        // `(new_brk + 0xFFF) & !0xFFF` wrapped for a `new_brk` near the top of the space: the result was a small page, so
        // `brk(usize::MAX - 5)` read as a shrink and `drop_pages(~0, old_top)` unmapped the process's own image and heap.
        // Linux answers a request it cannot honour with the old break, and so does this.
        let Some((top, old_top)) = brk_tops(new_brk, old) else {
            return old;
        };
        if top < old_top {
            self.drop_pages(top, old_top);
        } else if top > old_top && !self.grow_heap(old_top, top) {
            return old;
        }
        self.brk.store(new_brk, Ordering::Relaxed);
        new_brk
    }

    fn grow_heap(&self, from: usize, to: usize) -> bool {
        // More than the PMM has free cannot succeed, and bounds the walk below.
        if (to - from) / 0x1000 > akuma_pmm::stats().2
            || self.vm_with_regions(|r| !crate::process::regions_overlapping(r, from, to).is_empty())
            || self.with_address_space(|a| (from..to).step_by(0x1000).any(|va| a.is_mapped(va)))
        {
            return false;
        }
        for page in (from..to).step_by(0x1000) {
            let Some(frame) = akuma_pmm::alloc_page_zeroed().map(PhysFrame::new) else {
                self.drop_pages(from, page);
                return false;
            };
            track_frame(frame, FrameSource::ElfLoader);
            let mapped = self.with_address_space(|a| {
                a.map_and_track(page, frame, crate::mmu::user_flags::RW_NO_EXEC).is_ok() || {
                    let _ = a.remove_user_frame(frame);
                    false
                }
            });
            if !mapped {
                crate::pmm::free_page(frame);
                self.drop_pages(from, page);
                return false;
            }
        }
        true
    }

    fn drop_pages(&self, from: usize, to: usize) {
        let mut freed = Vec::new();
        self.with_address_space(|a| a.unmap_present(from, to, &mut freed));
        for frame in freed {
            crate::pmm::free_page_at(frame, akuma_pmm::FreeSite::MunmapRegion);
        }
    }

    /// A clone of the process name. `name` is behind [`Process::image`]
    /// (`execve` renames), so cold readers that would otherwise juggle the
    /// guard — `/proc/<pid>/{comm,stat,status}`, diagnostics — take a copy.
    pub fn image_name(&self) -> String {
        self.image.lock().name.clone()
    }

    /// A copy of the executable path, for `/proc/<pid>/exe`. Not
    /// [`Process::image_name`]: that is the `comm` a program can rename.
    pub fn image_exe(&self) -> String {
        self.image.lock().exe.clone()
    }

    /// A clone of the argument vector. See [`Process::image_name`].
    pub fn image_args(&self) -> Vec<String> {
        self.image.lock().args.clone()
    }

    /// Reset I/O state for execution. `&self`: `stdin`/`stdout` are `Arc<Spinlock>`
    /// and `exited`/`exit_code` are atomics.
    pub fn reset_io(&self) {
        self.stdin.lock().pos = 0;
        self.stdout.lock().clear();
        self.exited.store(false, Ordering::Relaxed);
        self.exit_code.store(0, Ordering::Relaxed);
    }
}

impl Process {
    /// This process's executable is the one `pin` marks: hold it for as long as the image runs. The previous pin (the image this one
    /// replaces) is released, after the image lock is dropped.
    pub fn set_text(&self, pin: akuma_primitives::TextPin) {
        let old = core::mem::replace(&mut self.image.lock().text, pin);
        drop(old);
    }

    /// The process no longer executes its image (it exited): the file may be changed again. Idempotent.
    pub fn release_text(&self) {
        self.set_text(akuma_primitives::TextPin::none());
    }
}

impl Drop for Process {
    fn drop(&mut self) {
        // Free any remaining dynamically allocated page table frames
        // This handles the case where the process is dropped without execute() being called
        for frame in self.dynamic_page_tables.drain(..) {
            akuma_pmm::free_page(frame.addr, akuma_primitives::preempt::current_tid() as u32);
        }
    }
}

/// Run `f` with a shared `&Process` for **the calling thread's own process** —
/// the `execve` destructive window.
///
/// Since `AKUMA_EXEC_AUDIT.md` §6.E group 2b this is **safe**: `replace_image`
/// and everything else the window does take `&self` (the mutated fields are
/// atomics, interior-locked, or behind [`Process::image`]), so no `&mut Process`
/// — and no raw pointer to synthesise one from — is needed.
///
/// The BKL check stays: until Phase 7f finishes, the BKL is still what keeps a
/// peer core out of EL1 while the image is half-swapped. A caller without it is
/// refused rather than allowed to race a peer's `for_each_process` sweep against
/// the `replace_image` in progress. `pid` is resolved here from
/// [`read_current_pid`] so there is no argument to get wrong.
pub fn with_own_process_exclusive<T, F: FnOnce(&Process) -> T>(f: F) -> Option<T> {
    let pid = read_current_pid()?;
    if !akuma_bkl::bkl::held_by_current() {
        crate::safe_print!(
            128,
            "[exec] with_own_process_exclusive without the BKL (pid={}) — refused\n",
            pid
        );
        return None;
    }
    Some(f(children::lookup_process_shared(pid)?))
}

pub use akuma_el0_entry::enter_user_mode;

/// Under `hooked-sched` the AArch64 root kernel enters EL0 through its hooked machine half
/// (`akuma-vectors-aarch64`'s `enter_user`, which also resets the thread's trap stack), not the
/// SGI path's `eret`: every EL0 entry has to land its later traps at the top of the thread's own
/// kernel stack. That is the registered [`crate::ExecRuntime::enter_user`], so `execve`'s direct
/// call (`akuma-syscalls-glue`) reaches it under the name it already uses.
pub fn enter_user_mode_checked(ctx: &UserContext) -> ! {
    (crate::runtime::runtime().enter_user)(ctx)
}


/// Return to kernel after process exit
/// 
/// Called from exception handler when process exits.
/// 
/// UNIFIED CONTEXT ARCHITECTURE:
/// Instead of restoring from KernelContext and returning to run_user_until_exit,
/// we now clean up directly and terminate the thread. This eliminates the dual
/// context system (THREAD_CONTEXTS vs KernelContext) that was a source of bugs.
/// 
/// The thread is marked as terminated and the scheduler will reclaim it.
/// Kill all threads in the same thread group (matching tgid).
/// Used by exit_group and when the address-space owner exits to prevent
/// sibling threads from running with freed page tables.
/// May a grace-expired hard kill terminate slot `tid` on behalf of sibling `sib_pid`?
///
/// Both halves are load-bearing, and each guards a distinct way the old
/// unconditional terminate went wrong:
///
/// 1. **Still a straggler.** The grace loop's own definition of a straggler is
///    "has not consumed its kill request". A sibling with no pending request either
///    already acted on it (it is self-terminating at its boundary) or never had one
///    armed — in neither case is force warranted. Measured on the pre-fix arm: 179
///    of 261 hard kills, 69 %, had `pending_kill=false`.
/// 2. **Slot still theirs.** `siblings` is a snapshot up to `KILL_GRACE_US` (2 s) old
///    and the thread-slot recycle cooldown is ~10 ms, so the recorded tid may have
///    been handed to an unrelated process many times over. Terminating it kills that
///    process's thread and strands the process itself: registered, un-exited, with no
///    thread to run — so it can never reach `exit_group`, is never reaped, and its
///    parent's `wait4` never returns.
///
/// Note the two overlap heavily but neither implies the other: the recycler clears
/// `PENDING_KILL` when it frees a slot, so a recycled slot usually fails (1) first.
/// (2) still has to be checked, for a slot recycled *and* re-armed within the window.
///
/// Same rule `unregister_process` applies (`table.rs`, "consult THREAD_PID_MAP");
/// see `docs/archive/STALE_THREAD_SLOT_KILL.md`.
pub fn grace_kill_should_terminate(sib_pid: Pid, tid: usize) -> bool {
    // The gate is **ownership alone**: THREAD_PID_MAP must still say this slot
    // belongs to the sibling we recorded it for. That is what stops the hard kill
    // from taking out an unrelated process's thread when the slot was recycled
    // during the 2 s window — the orphan class in
    // docs/archive/GRACE_EXPIRED_HARD_KILL_ORPHANS.md, and the reason this
    // predicate exists at all.
    //
    // It deliberately does **not** also require `has_pending_kill`. That conjunct
    // looked conservative and was not. The request is consumed at the EL1→EL0
    // boundary (`take_thread_kill_request`), and a thread parked in an *untimed*
    // `FUTEX_WAIT` never reaches one: `request_thread_kill` wakes it, it re-checks
    // its futex, finds it unsatisfied, and re-parks. Anything that clears the flag
    // without the thread dying therefore made this return false — the sibling was
    // spared and stayed parked forever, its `Process` never reaped and its parent's
    // `wait4` blocked for the rest of the boot. Measured on a *normal* rustc exit
    // (`[KTG] my_pid=122 code=0 siblings=2 first=Some((123, Some(16)))`) with tid=16
    // still in `FUTEX_WAIT` 557 s later and no `[KTG-STALE]` line to show for it.
    //
    // Ownership is the safety property; the pending flag was only ever evidence
    // about *timing*, and after a 2 s grace it is evidence of nothing.
    table::pid_for_thread(tid) == Some(sib_pid)
}

pub fn kill_thread_group(my_pid: Pid, _l0_phys: usize, exit_code: i32) {
    // Find tgid for the calling process
    let tgid = table::with_process(my_pid, |p| p.tgid).unwrap_or(my_pid);

    let mut siblings: Vec<(Pid, Option<usize>)> = Vec::new();
    // The recorded incarnation of each sibling, in the same order: the deferred kill below is an effect that happens after
    // the snapshot, so it goes through `ThreadRef::with_live` and cannot land on a recycled slot.
    let mut sibling_refs: Vec<Option<akuma_threading::ThreadRef>> = Vec::new();
    table::for_each_process(|p| {
        if p.pid != my_pid && p.tgid == tgid {
            siblings.push((p.pid, p.thread_id.get_live()));
            sibling_refs.push(p.thread_id.thread_ref());
        }
    });
    // Who is tearing down which group, ungated. A group kill is rare and always
    // interesting: it is the only path that terminates threads it does not own, so
    // when a long-lived process loses a worker thread this line is what names the
    // killer. `my_tgid` is printed separately from `my_pid` because the sibling set
    // is selected by tgid alone — a caller whose row carries somebody else's tgid
    // takes out somebody else's threads, and that is invisible from `my_pid`.
    // Gated 2026-08-30. "A group kill is rare" holds for a long-lived server and
    // not for a build: every `rustc` that exits takes its rayon workers with it, so
    // the 512-line budget is spent on routine process exits. The `[KTG-STALE]` /
    // `[KTG-STALE-CH]` tripwires below stay ungated — those report an invariant
    // violation, this one reports progress.
    if lifecycle_trace_on() && KTG_TRACES.fetch_add(1, Ordering::Relaxed) < 512 {
        crate::safe_print!(176,
            "[KTG] my_pid={} my_tgid={} by_tid={} code={} siblings={} first={:?}\n",
            my_pid, tgid, crate::threading::current_thread_id(), exit_code,
            siblings.len(), siblings.first());
    }

    // Tripwire: every slot this function is about to act on comes from the
    // recorded `p.thread_id`, which PHASE 2 below deliberately leaves set on dead
    // siblings. `unregister_process` already refuses to terminate a slot that
    // THREAD_PID_MAP proves was recycled (table.rs "stale tid"), but PHASE 1's
    // `request_thread_kill` and PHASE 2's `THREAD_PID_MAP.remove` have no such
    // guard — so a disagreement here is a kill (or a map eviction) aimed at
    // whoever holds the slot now. Print both readings and which siblings have no
    // live thread at all; silent when they agree, so it costs nothing in steady
    // state. Rate-limited: a teardown storm must not flood the console.
    for (sib_pid, sib_tid) in &siblings {
        let map_tid = table::thread_for_pid(*sib_pid);
        if map_tid != *sib_tid && KTG_MISMATCHES.fetch_add(1, Ordering::Relaxed) < 64 {
            crate::safe_print!(160,
                "[KTG-MISMATCH] my_pid={} tgid={} sib_pid={} thread_id={:?} map_tid={:?} \
                 slot_owner={:?}\n",
                my_pid, tgid, sib_pid, sib_tid, map_tid,
                sib_tid.and_then(table::pid_for_thread));
        }
    }

    // PHASE 1: prevent siblings from running further kernel work.
    //
    // Real shared-kernel SMP: a sibling preempted mid-EL1 may hold kernel
    // spinlocks (e.g. BLOCK_DEVICE during a demand-paging disk read). Hard-
    // marking it TERMINATED strands those locks forever — every later disk-
    // dependent path spins (the sshd "freeze"; lldb-confirmed 2026-07-22).
    // Instead post a deferred-kill request: the sibling stays schedulable,
    // finishes its critical section, releases every lock, and self-terminates
    // at its EL1→EL0 boundary (take_thread_kill_request, checked in
    // rust_sync_el0_handler). We then grace-wait for all siblings to reach
    // TERMINATED before PHASE 2 cleanup, so the sibling can't touch its
    // Process/fds while we tear them down.
    //
    // Single-core / non-SMP: the caller is the only EL1 thread, so no sibling
    // can be mid-critical-section; the direct mark is safe and the default
    // build stays byte-for-byte unchanged.
    #[cfg(kernel_bkl_smp)]
    {
        for ((sib_pid, sib_tid), sib_ref) in siblings.iter().zip(sibling_refs.iter()) {
            if let Some(tid) = sib_tid {
                // Ownership test before posting the kill: a sibling that died before
                // this group kill even started keeps its recorded `thread_id`, and by
                // now the slot can be FREE or another process's. Posting a deferred
                // kill to a FREE slot plants a flag its next claimant may inherit;
                // posting to a recycled slot aims at an innocent thread. Same rule as
                // the grace-expiry hard kill below.
                if grace_kill_should_terminate(*sib_pid, *tid) {
                    // `with_live`: the ownership test above and this post are not atomic; the slot could be recycled
                    // between them. With the recorded incarnation, a recycled slot is refused here.
                    match sib_ref {
                        Some(r) => { let _ = r.with_live(crate::threading::request_thread_kill); }
                        None => crate::threading::request_thread_kill(*tid),
                    }
                }
            }
        }
        // Grace-wait: yield (dropping the BKL under smp-shared) so preempted
        // siblings can run to their boundary and self-terminate. Bounded by a
        // timeout; a sibling stuck in a non-yielding EL1 loop (a separate bug)
        // is hard-terminated as a last resort — the lock may leak, but that is
        // strictly better than hanging the caller's exit_group forever.
        const KILL_GRACE_US: u64 = 2_000_000; // 2 s
        let started = (crate::runtime::runtime().uptime_us)();
        loop {
            let all_done = siblings.iter().all(|(sib_pid, t)| {
                t.is_none_or(|tid| {
                    // Only *death* completes a kill.
                    //
                    // This used to also accept `!has_pending_kill(tid)`, which
                    // conflates "the sibling consumed the request" with "the
                    // sibling acted on it". The request is consumed at the EL1→EL0
                    // boundary (`take_thread_kill_request`), and a thread parked in
                    // an **untimed** `FUTEX_WAIT` never reaches that boundary: it is
                    // woken by `request_thread_kill`, re-checks its futex, finds it
                    // unsatisfied and re-parks. Anything that clears the flag
                    // without the thread dying therefore made it read as done — so
                    // the loop broke immediately, the grace-expiry hard kill below
                    // never ran, and the sibling was left running forever with its
                    // `Process` un-reaped and its parent's `wait4` blocked.
                    //
                    // Measured: `[KTG] my_pid=122 my_tgid=122 code=0 siblings=2
                    // first=Some((123, Some(16)))` — a *normal* rustc exit — with
                    // tid=16 still parked in `FUTEX_WAIT` 557 s later and cargo's
                    // wait4 thread parked 583 s. No `[KTG-STALE]`, no hard kill.
                    //
                    // The second arm is the same ownership test the expiry path
                    // uses: if the slot is no longer this sibling's, there is
                    // nothing left for us to kill and waiting on it is pointless.
                    crate::threading::is_thread_terminated(tid)
                        || !grace_kill_should_terminate(*sib_pid, tid)
                })
            });
            if all_done { break; }
            if (crate::runtime::runtime().uptime_us)() - started > KILL_GRACE_US {
                // Count what the loop below will actually act on — live threads we
                // still own — not what still carries a pending flag: a sibling that
                // swallowed its request is exactly the case this path exists for.
                let stragglers = siblings.iter()
                    .filter(|(sib_pid, t)| t.is_some_and(|tid| {
                        !crate::threading::is_thread_terminated(tid)
                            && grace_kill_should_terminate(*sib_pid, tid)
                    }))
                    .count();
                log::warn!(
                    "[ktg] pid={}: grace expired, hard-terminating {} straggler(s)",
                    my_pid, stragglers);
                // Terminate only the actual stragglers, and only while the slot is
                // still the sibling's.
                //
                // `siblings` is a snapshot taken up to KILL_GRACE_US (2 s) ago, and a
                // thread slot's recycle cooldown is ~10 ms — so by the time this runs a
                // sibling that already died can have had its slot handed to any number
                // of unrelated processes. The old loop terminated every recorded tid
                // unconditionally, which meant:
                //   * it killed threads that were never stragglers (`has_pending_kill`
                //     false — either they consumed the request, or the recycler cleared
                //     the flag when the slot was reused), and
                //   * it killed whoever holds the slot NOW, leaving *that* process
                //     registered with no thread at all: unschedulable, unable to reach
                //     exit_group, never reaped, with its parent's wait4 blocked forever.
                // Measured directly: `[TERM] tid=23 pid=Some(92) state=5 pending_kill=false`
                // from this line, followed by `[PROC-ORPHAN] pid=92 tgid=14` for the rest
                // of the boot — an innocent cargo worker thread, killed as a "straggler".
                //
                // This is the same rule `unregister_process` already applies (table.rs,
                // "consult THREAD_PID_MAP"); the grace path simply never got it.
                for ((sib_pid, t), sib_ref) in siblings.iter().zip(sibling_refs.iter()) {
                    if let Some(tid) = t {
                        if crate::threading::is_thread_terminated(*tid) {
                            continue;
                        }
                        if !grace_kill_should_terminate(*sib_pid, *tid) {
                            let owner = table::pid_for_thread(*tid);
                            if KTG_STALE_SKIPS.fetch_add(1, Ordering::Relaxed) < 64 {
                                crate::safe_print!(160,
                                    "[KTG-STALE] my_pid={} sib_pid={} tid={} recycled to \
                                     pid={:?} — not terminating\n",
                                    my_pid, sib_pid, tid, owner);
                            }
                            continue;
                        }
                        // [KTG-HARD] is the candidate-2 marker for the page-table-UAF
                        // storm hunt: a hard-terminated straggler's core never runs the
                        // switch-out that would move its TTBR0_EL1 off the dying AS.
                        mmu::as_trace(format_args!(
                            "[KTG-HARD] my_pid={} sib_pid={} tid={} core={}\n",
                            my_pid, sib_pid, tid, crate::bkl::current_core_id()));
                        // `with_live` with the sibling's *recorded* incarnation: the ownership test above and this
                        // terminate are not atomic, and this is a 2-second-old snapshot. If the slot was reborn in
                        // between, the reference is refused and nothing is terminated. The terminate itself
                        // (atomics, a trace line, the futex purge) is short and takes no lock a slot claimant holds.
                        match sib_ref {
                            Some(r) => { let _ = r.with_live(crate::threading::mark_thread_terminated); }
                            None => crate::threading::mark_thread_terminated(*tid),
                        }
                    }
                }
                break;
            }
            crate::threading::blocking_relax();
        }
    }
    #[cfg(not(kernel_bkl_smp))]
    {
        // PHASE 1 (single-core): mark ALL sibling threads TERMINATED. The
        // caller is the sole EL1 thread, so none can be mid-critical-section.
        // Ownership-guarded like the smp-shared path: a sibling that died before
        // this group kill keeps its recorded `thread_id`, and the slot may have
        // been recycled to an unrelated process by now.
        for ((sib_pid, sib_tid), sib_ref) in siblings.iter().zip(sibling_refs.iter()) {
            if let Some(tid) = sib_tid {
                if grace_kill_should_terminate(*sib_pid, *tid) {
                    match sib_ref {
                        Some(r) => { let _ = r.with_live(crate::threading::mark_thread_terminated); }
                        None => crate::threading::mark_thread_terminated(*tid),
                    }
                }
            }
        }
    }

    // PHASE 2: Now safe to clean up resources - siblings can't run.
    for (sib_pid, sib_tid) in &siblings {
        if let Some(proc) = lookup_process_shared(*sib_pid) {
            cleanup_process_fds(proc);
        }

        if let Some(tid) = sib_tid {
            // Same staleness rule as the THREAD_PID_MAP eviction below: the per-tid
            // channel registry is re-registered by each slot's new owner at spawn, so
            // once the slot is recycled the entry is the new occupant's channel.
            // Removing it orphans that process's stdout bridge, and stamping
            // `set_exited()` on it FORGES AN EXIT for a live, unrelated process: its
            // parent's `wait4` sees `has_exited()`, reaps it mid-run, and
            // `unregister_process` terminates the running thread — whose abandoned
            // fd teardown then leaks pipe write refcounts, so the reader waiting on
            // that pipe never gets EOF. Measured 2026-08-07 (`-j4` self-host hang):
            // pid 113's group kill stamped exit(0) onto recycled tid 31 (= freshly
            // spawned `ld`, pid 140); collect2 reaped live ld; rustc hung forever in
            // `read()` on the leaked pipe. A slot that is FREE (owner None) is still
            // cleaned up — a dead thread's leftover entry is exactly what this
            // eviction exists to collect.
            let owner = table::pid_for_thread(*tid);
            if owner.is_none_or(|o| o == *sib_pid) {
                if let Some(channel) = remove_channel(*tid) {
                    // Use the GROUP's real exit code, not a hardcoded -9. When a
                    // goroutine calls exit_group(0), the leader is one of these
                    // "siblings" and its channel is the one the shell reads — a
                    // hardcoded -9 here made a clean exit report as "killed by
                    // signal 9" (-9). Never clobber a channel that already recorded
                    // a real code (matches teardown_forked_process_thread_group).
                    if !channel.has_exited() {
                        channel.set_exited(exit_code);
                    }
                }
            } else if KTG_STALE_CH_SKIPS.fetch_add(1, Ordering::Relaxed) < 64 {
                crate::safe_print!(160,
                    "[KTG-STALE-CH] my_pid={} sib_pid={} tid={} recycled to \
                     pid={:?} — not stamping channel\n",
                    my_pid, sib_pid, tid, owner);
            }
        }

        // Deliberately do NOT clear `p.thread_id` here, even though `kill_process` and
        // `kill_fork_subtree_recursive` do. Under `kernel_bkl_smp` PHASE 1 only
        // *requests* a deferred kill and its grace-wait exits as soon as each sibling
        // has consumed the request — which is before the sibling has actually marked
        // itself TERMINATED. `unregister_process` re-reading this field is the backstop
        // that finishes the job; clearing it here removes that backstop and lets a
        // sibling keep running against a RETIRED `Process` (measured: wedged the box
        // mid-`execve(ld)` at SMP=1, 99% CPU, SSH dead).
        //
        // The staleness hazard that motivated clearing it is handled precisely inside
        // `unregister_process` instead: it terminates the slot when the slot is still
        // this sibling's, and skips only when THREAD_PID_MAP proves the slot has been
        // recycled to an unrelated process. Backstop kept, innocent threads spared.
        // See docs/archive/STALE_THREAD_SLOT_KILL.md §5.

        // CLONE_THREAD siblings are NOT fork children — they don't need wait4
        // to reap them. On Linux, CLONE_THREAD children are auto-reaped.
        // Unregister immediately to prevent zombie accumulation that fills
        // the 256-slot table and causes ps/list_processes to hang.
        // DO NOT clear lazy regions here — they're keyed by the address-space
        // owner PID, and the owner is still alive.
        let _ = table::unregister_process(*sib_pid);

        if let Some(tid) = sib_tid {
            // Same staleness rule as the grace path above: evict the map entry only
            // while it still names THIS sibling. If the slot has been recycled, the
            // entry belongs to its new occupant, and dropping it makes that thread's
            // identity unresolvable — `read_current_pid` returns None, which silently
            // degrades its futex keys into the VA-only `tgid=0` namespace where every
            // process running the same binary collides (see `futex_key_tgid`).
            let owner = with_irqs_disabled(|| THREAD_PID_MAP.lock().get(tid).copied());
            if owner == Some(*sib_pid) {
                table::thread_pid_map_remove(*tid);
            }
            // The wake stays unconditional. Already marked terminated in phase 1 (or
            // self-terminated at the boundary under smp-shared); wake in case it is
            // still parked. Waking the slot's new occupant instead is harmless — every
            // park loop in the kernel already re-checks its condition and re-parks on a
            // spurious wake — whereas *not* waking a genuinely parked terminated sibling
            // leaves it queued forever. Only the map eviction above needs the guard.
            crate::threading::get_waker_for_thread(*tid).wake();
        }
    }

    if !siblings.is_empty() {
        log::debug!("[Process] Killed {} sibling thread(s) for PID {}",
            siblings.len(), my_pid);
    }
}

/// Debug: name every ACTIVE, un-exited process that has no live thread.
///
/// Such a process is unschedulable by construction: nothing can run in it, so it
/// can never reach `exit_group`, never publishes an exit code, is never reaped,
/// and its parent's `wait4` blocks forever. It is the terminal state of the
/// "stale thread slot" class (`docs/archive/STALE_THREAD_SLOT_KILL.md`) and it
/// leaves *no* trace in the futex tables — the waiter that is really stuck is in
/// the parent, correctly queued, waiting on a process that cannot move.
///
/// Ownership is resolved through `THREAD_PID_MAP` ([`table::thread_for_pid`]),
/// never `p.thread_id`: a dead process keeps its recorded slot number, so the
/// recorded field would report a thread that belongs to somebody else now.
/// Printed next to `[THR-DUMP]`; silent when the system is healthy.
/// `(current_syscall, tgid, l0_phys)` for a pid — the process-side data
/// `akuma-threading`'s `[THR-DUMP]` line correlates a stuck tid against. A hook
/// (`threading::ProcessHooks::proc_dump_info`) rather than a direct call because
/// `akuma-threading` sits below this crate and cannot name `Process`.
#[must_use]
pub fn proc_dump_info_for_thread_dump(pid: Pid) -> Option<(u64, u32, usize)> {
    lookup_process_shared(pid).map(|p| {
        (
            p.current_syscall.load(core::sync::atomic::Ordering::Relaxed),
            p.tgid,
            p.address_space.l0_phys(),
        )
    })
}

pub fn dump_orphan_processes() {
    // Snapshot under the table lock, then resolve the map outside it: every other
    // nested taker of both goes table -> map, and this keeps it that way.
    let mut candidates: Vec<(Pid, Pid, Option<usize>, bool)> = Vec::new();
    table::for_each_process(|p| {
        candidates.push((p.pid, p.tgid, p.thread_id.get(), p.exited.load(Ordering::Relaxed)));
    });
    for (pid, tgid, thread_id, exited) in candidates {
        if exited || table::thread_for_pid(pid).is_some() {
            continue;
        }
        crate::safe_print!(160,
            "[PROC-ORPHAN] pid={} tgid={} no live thread; recorded thread_id={:?} \
             now owned by pid={:?}\n",
            pid, tgid, thread_id, thread_id.and_then(table::pid_for_thread));
    }
}

/// Kill forked children whose `parent_pid` is in `parents`.
///
/// Used by [`kill_child_processes`] (single parent) and
/// [`kill_child_processes_for_thread_group`] (all pthread PIDs in a process).
fn kill_children_whose_parent_in(parents: &BTreeSet<Pid>) {
    // Do not skip `proc.exited`: children may already be Zombie(137) from a
    // prior kill_thread_group without unregister_process; they must still be
    // torn down here or `ps` shows zombies forever.
    let mut children: Vec<(Pid, Pid, Option<usize>, usize, bool, String)> = Vec::new();
    table::for_each_process(|p| {
        if parents.contains(&p.parent_pid.get()) {
            children.push((p.pid, p.parent_pid.get(), p.thread_id.get(), p.address_space.l0_phys(),
                p.exited.load(Ordering::Relaxed), p.image.lock().name.clone()));
        }
    });

    // A child force-reaped here *while still alive* (`already_exited=false`) never
    // got to run its own exit path — no fd flush, no `chmod`, no clean file close.
    // If that child is a linker (`cc`/`collect2`/`ld`/`rust-lld`), this is the
    // mechanism behind the truncated/empty linker-output failure: see
    // docs/archive/J4_WRITE_PERM_FAULT_AND_HALF_WRITTEN_LINKER_OUTPUT.md §4.
    for (child_pid, parent_pid, _, _, already_exited, name) in &children {
        if ORPHAN_KILL_TRACES.fetch_add(1, Ordering::Relaxed) < 512 {
            crate::safe_print!(176,
                "[ORPHAN-KILL] parent_pid={} child_pid={} already_exited={} name={}\n",
                parent_pid, child_pid, already_exited, name);
        }
    }

    for (child_pid, _, _, l0_phys, _, _) in &children {
        kill_fork_subtree_recursive(*child_pid, *l0_phys);
    }

    if !children.is_empty() {
        log::debug!("[Process] Killed {} forked child process(es) (parent set size {})",
            children.len(), parents.len());
    }
}

/// Tear down one forked process: its pthread group and all `PROCESS_TABLE` rows.
///
/// Without this, entries stay `Zombie(137)` until `return_to_kernel` — compile
/// workers often never get there, so `ps` shows zombies forever.
///
/// Drop order: CLONE_THREAD siblings (`shared == true`) first, address-space
/// owner (`shared == false`) last so `UserAddressSpace::drop` frees L0 once.
fn teardown_forked_process_thread_group(child_pid: Pid, l0_phys: usize) {
    let mut members: Vec<(Pid, Option<usize>, bool)> = Vec::new();
    table::for_each_process(|p| {
        if p.address_space.l0_phys() == l0_phys {
            members.push((p.pid, p.thread_id.get(), p.address_space.is_shared()));
        }
    });
    if members.is_empty() {
        return;
    }
    members.sort_by_key(|(_, _, shared)| if *shared { 0 } else { 1 });

    kill_thread_group(child_pid, l0_phys, 137);

    for (pid, tid, _) in &members {
        if let Some(proc) = lookup_process_shared(*pid) {
            cleanup_process_fds(proc);
        }
        table::with_process(*pid, |p| {
            p.exited.store(true, Ordering::Relaxed);
            p.exit_code.store(137, Ordering::Relaxed);
            p.state.store(ProcessState::Zombie(137));
            p.thread_id.set(None);
        });
        // Same Arc as register_child_channel / notify_child_channel_exited /
        // return_to_kernel::remove_channel.  If the child already called
        // exit_group / return_to_kernel, `has_exited` is true with the real code
        // (e.g. 0).  Do **not** overwrite with 137 — wait4 would report 137
        // while `[exit_group] … code=0` and confuse `go build` (buildID).
        // `publish_child_exit` keeps that guard AND raises SIGCHLD on the first
        // publish, so a parent tearing down a live subtree is notified.
        publish_child_exit(*pid, 137);
        if let Some(tid) = tid {
            if let Some(ch) = remove_channel(*tid) {
                if !ch.has_exited() {
                    ch.set_exited(137);
                }
            }
            crate::threading::mark_thread_terminated(*tid);
            crate::threading::get_waker_for_thread(*tid).wake();
            table::thread_pid_map_remove(*tid);
        }
        // NOTE: clear_lazy_regions(*pid) is intentionally NOT called here — the
        // per-process `lazy_regions` field drops inside `Process::drop` on the
        // reclaim path. Calling it from teardown would re-enter the lock an
        // OOM'd mutator frame may still hold (rule-2 hang).
        let _ = table::unregister_process(*pid);
    }
}

/// Depth-first: nested forked children (e.g. `go` → `compile` → sub-tools) are
/// torn down before their parent fork.
fn kill_fork_subtree_recursive(child_pid: Pid, l0_phys: usize) {
    let mut nested: Vec<(Pid, usize)> = Vec::new();
    table::for_each_process(|p| {
        if p.parent_pid.get() == child_pid {
            nested.push((p.pid, p.address_space.l0_phys()));
        }
    });
    for (npid, nl0) in nested {
        kill_fork_subtree_recursive(npid, nl0);
    }

    if lookup_process_shared(child_pid).is_none() {
        return;
    }
    teardown_forked_process_thread_group(child_pid, l0_phys);
}

/// Kill all forked child processes of the given parent PID only.
///
/// `fork_process` sets `parent_pid` to the **forking thread's** PID (each
/// CLONE_THREAD has its own `Process` entry).  Prefer
/// [`kill_child_processes_for_thread_group`] from `return_to_kernel` so
/// children forked by worker threads are not missed.
pub fn kill_child_processes(parent_pid: Pid) {
    let mut s = BTreeSet::new();
    s.insert(parent_pid);
    kill_children_whose_parent_in(&s);
}

/// Kill forked children whose parent is **any** thread in this address space.
///
/// Go and other runtimes call `clone`/`fork` from M-threads; each thread has a
/// distinct PID in `PROCESS_TABLE`, but `fork_process` records that thread's
/// PID as `parent_pid`.  When the main thread (TGID) exits, `kill_child_processes(main_pid)`
/// would miss compiles forked by worker PID 53 because `parent_pid == 53`, not `main_pid`.
/// This collects every PID sharing `l0_phys` (the whole pthread group) and kills
/// children of any of them.
pub fn kill_child_processes_for_thread_group(l0_phys: usize) {
    let parents: BTreeSet<Pid> = table::collect_pids(|p| p.address_space.l0_phys() == l0_phys)
        .into_iter()
        .collect();
    kill_children_whose_parent_in(&parents);
}

/// Exit code is communicated via ProcessChannel for async callers.
///
/// `#[unsafe(no_mangle)]` was dropped 2026-09-02: nothing references the C
/// symbol — every caller is a Rust `akuma_exec::process::return_to_kernel(..)`
/// call, and the sibling `return_to_kernel_from_fault` has always been mangled.
/// `forbid(unsafe_code)` rejects the attribute form outright.
pub extern "C" fn return_to_kernel(exit_code: i32) -> ! {
    // A BKL-opted-out syscall (Phase 7f per-syscall opt-out list) runs its whole EL0
    // excursion inside an open dropped-BKL window, and this function never returns to
    // that excursion's exit path — clear the thread's ledger and restore the "EL1
    // holds the BKL" invariant before the teardown below touches shared lifecycle
    // state (mirrors `return_to_kernel_from_fault`). No-op (depth 0) for every
    // non-opted-out caller, i.e. all of them until the opt-out list is populated.
    crate::bkl::reset_dropped_windows();
    // Serialize the entire teardown (channel notify, fd close, AS deactivate,
    // child/box kill, unregister) against concurrent lifecycle ops on peer cores.
    // Released explicitly before the terminal yield loop (this function never
    // returns, so the RAII guard would otherwise hold the lock forever — wedging
    // every future fork/exec/exit on the box). See `process/lifecycle.rs`.
    let lifecycle = LifecycleGuard::acquire();
    let lr: u64 = akuma_cpu::reg::lr();
    let tid = crate::threading::current_thread_id();
    log::debug!("[RTK] code={} tid={} LR={:#x}", exit_code, tid, lr);
    
    // Check if this thread was already killed externally (by kill_process or
    // kill_thread_group).
    let already_terminated = crate::threading::is_thread_terminated(tid);
    
    // Always try to resolve the PID so we can unregister the process later.
    // For kill_process: the process is already unregistered, current_process_shared()
    //   returns None → pid = None → cleanup section is skipped.
    // For kill_thread_group: the process is still registered (only marked
    //   zombie), current_process_shared() succeeds → pid = Some → we can unregister
    //   below, preventing the process from leaking in PROCESS_TABLE.
    let pid = if let Some(proc) = current_process_shared() {
        let pid = proc.pid;
        if !already_terminated {
            cleanup_process_fds(proc);
        }
        Some(pid)
    } else {
        None
    };

    // Publish the child exit + raise SIGCHLD BEFORE the thread-channel set_exited
    // below. `publish_child_exit`'s `has_exited` guard means: if a crash path
    // already called `notify_child_channel_exited_pub`, this is a no-op (no
    // duplicate SIGCHLD); if the process fell off the end of `main` without
    // calling `exit_group`, THIS is the first publish and the parent gets its
    // SIGCHLD. Must run first so the guard sees the un-exited channel.
    if let Some(pid) = pid {
        publish_child_exit(pid, exit_code);
    }

    // Set exit code on ProcessChannel if registered for this thread
    // This notifies async callers (SSH shell, etc.) that the process exited
    // Safe to call even if already removed by kill_process - just returns None.
    // Same Arc as the child channel above, so on the fall-off-the-end path this
    // is now a redundant re-set (harmless); on the crash path it is the wake for
    // async SSH pollers.
    if let Some(channel) = remove_channel(tid) {
        channel.set_exited(exit_code);
    }
    
    // Clean up THREAD_PID_MAP entry for thread clones
    table::thread_pid_map_remove(tid);

    // CLONE_CHILD_CLEARTID: write 0 to the TID address and wake futex.
    // Must happen while user address space is still active.
    // Verify the page is actually mapped before writing — the address may
    // point to a lazily-mapped page that was never faulted in, and writing
    // from EL1 won't trigger demand paging (only EL0 faults do).
    //
    // Deliberately NOT gated on `!already_terminated`, unlike the robust-list walk
    // below. A thread killed from outside (`kill_thread_group`, a fault-kill, a
    // consumed `PENDING_KILL`) is exactly the case that needs this most: it never ran
    // its own exit epilogue, so the *only* thing that can release what it held is the
    // kernel. musl leans on this directly — `pthread_create` passes
    // `&__thread_list_lock` (a `libc.bss` global) as the `CLONE_CHILD_CLEARTID` word,
    // so the kernel's store+wake here IS how the thread-list lock is released on
    // thread exit. Skipping it leaves that lock owned by a dead tid, and every
    // subsequent `pthread_create`/`pthread_exit` in the process parks in `__tl_lock`
    // forever — one killed thread wedges the whole process, with the futex table
    // showing a perfectly ordinary, correctly-queued waiter.
    if let Some(proc) = lookup_process_shared(pid.unwrap_or(0)) {
        let tid_addr = proc.clear_child_tid.load(core::sync::atomic::Ordering::Relaxed);
        if tid_addr != 0 {
            // `Prefault::No` EL1 write — an unmapped page is a no-op (Err), not a
            // kernel fault. A lazily-mapped-but-never-faulted `clear_child_tid`
            // word is exactly that case.
            let _ = akuma_user_access::write_user_val_with(
                tid_addr, &0u32, akuma_user_access::Prefault::No,
            );
            // Wake pthread_join waiters regardless of whether the page was
            // mappable: futex_wake reads the kernel waiter table, not user
            // memory, and a joiner must be woken even if we couldn't zero the
            // word (else join() futex-waits forever).
            (runtime().futex_wake)(proc.tgid, tid_addr as usize, i32::MAX);
        }
    }

    if !already_terminated {
        if let Some(proc) = lookup_process_shared(pid.unwrap_or(0)) {
            // Robust futex list cleanup: walk the list and mark owned futexes
            // with FUTEX_OWNER_DIED so waiters don't deadlock.
            //
            // Every user-memory access below goes through `akuma-user-access`'s
            // `Prefault::No` helpers: EL1 reads/writes of a user VA that turn an
            // unmapped page into `Err` (via the copy fault trampoline) instead of
            // faulting the kernel. `Prefault::No` because we hold no lock the
            // reclaim path takes but must not demand-page a dying thread's list.
            let robust_head = proc.robust_list_head.get();
            if robust_head != 0 {
                use akuma_user_access::{read_user_into_with, write_user_val_with, Prefault};
                /// `Ok(v)` or `None` if the read faulted.
                fn ru<T: akuma_user_access::Pod + Default>(addr: u64) -> Option<T> {
                    let mut v = T::default();
                    read_user_into_with(&mut v, addr, Prefault::No).ok().map(|()| v)
                }
                const FUTEX_OWNER_DIED: u32 = 0x40000000;
                const ROBUST_LIST_LIMIT: usize = 2048;
                let my_tid = proc.pid;
                let my_tgid = proc.tgid;
                // robust_list_head layout: { next: *mut robust_list, futex_offset: long, list_op_pending: *mut robust_list }
                let mark_owner_died = |futex_addr: usize| {
                    if let Some(word) = ru::<u32>(futex_addr as u64)
                        && (word & 0x3FFFFFFF) == my_tid
                        && write_user_val_with(futex_addr as u64, &(word | FUTEX_OWNER_DIED), Prefault::No).is_ok()
                    {
                        (runtime().futex_wake)(my_tgid, futex_addr, 1);
                    }
                };
                if let (Some(futex_offset), Some(pending_ptr), Some(first)) = (
                    ru::<i64>(robust_head + 8),
                    ru::<u64>(robust_head + 16),
                    ru::<u64>(robust_head),
                ) {
                    // Walk the linked list
                    let mut entry = first;
                    let mut count = 0usize;
                    while entry != robust_head && entry != 0 && count < ROBUST_LIST_LIMIT {
                        let futex_addr = (entry as i64 + futex_offset) as usize;
                        mark_owner_died(futex_addr);
                        // The `next` pointer; a faulted read ends the walk.
                        let Some(next) = ru::<u64>(entry) else { break };
                        entry = next;
                        count += 1;
                    }

                    // Handle pending operation
                    if pending_ptr != 0 {
                        mark_owner_died((pending_ptr as i64 + futex_offset) as usize);
                    }
                }
            }
        }
    }

    // Deactivate user address space - restore boot TTBR0
    // CRITICAL: This must happen BEFORE we unregister the Process, since TTBR0
    // must never point at page tables that could be freed out from under it.
    crate::mmu::UserAddressSpace::deactivate();

    // Now unregister (retire) the process. `unregister_process` no longer drops
    // it synchronously — see its doc comment — but the ordering constraint above
    // still holds: retiring makes it eligible for `reclaim_retired_processes` to
    // free after a cooldown, and TTBR0 must already be off these page tables by
    // then. When the deferred drop does run, it frees:
    // - All user pages (code, data, stack, heap, mmap)
    // - All page table frames (L0, L1, L2, L3)
    // - The ASID
    // This fixes the memory leak where processes would never free their pages.
    if let Some(pid) = pid {
        // Check if this was a primary process for an active box.
        // If so, the entire box should be shut down.
        let box_to_kill = find_primary_box(pid);

        if let Some(bid) = box_to_kill {
            log::debug!("[Process] Primary PID {} exited, shutting down box {:08x}", pid, bid);
            // kill_box handles unregistering the box and killing remaining PIDs
            if let Err(e) = kill_box(bid) {
                log::debug!("[Process] Error: Failed to kill box {:08x}: {}", bid, e);
            }
        }

        // Kill forked child processes (different address spaces) so they
        // don't become orphans.  `fork()` records the **forking thread's** PID
        // as parent_pid, not the TGID — so when the **address-space owner**
        // exits we must scan every pthread PID in the group.
        //
        // **Do not** run that full scan on **pthread** exit: CLONE_VM workers
        // share `l0_phys` with the main thread; `kill_child_processes_for_thread_group`
        // includes *all* thread PIDs in `parents`, so any child whose parent_pid
        // is the main thread would be matched whenever *any* worker exits — killing
        // live `compile` subprocesses still needed by other threads (exit 137).
        let (l0_phys, is_shared) = match lookup_process_shared(pid) {
            Some(p) => (p.address_space.l0_phys(), p.address_space.is_shared()),
            None => (0usize, true),
        };
        if l0_phys != 0 {
            if is_shared {
                kill_child_processes(pid);
            } else {
                kill_child_processes_for_thread_group(l0_phys);
            }
        }

        // If this process owns the address space (not shared), kill all
        // sibling CLONE_VM threads BEFORE dropping. Dropping the owner frees
        // all page tables; siblings still using them would cause EL1 faults.
        if !is_shared && l0_phys != 0 {
            kill_thread_group(pid, l0_phys, exit_code);
        }

        let (start_us, proc_name) = lookup_process_shared(pid)
            .map(|p| (p.start_time_us, p.image.lock().name.clone()))
            .unwrap_or((0, alloc::string::String::from("?")));
        let elapsed_us = (runtime().uptime_us)().saturating_sub(start_us);
        let secs = elapsed_us / 1_000_000;
        let frac = (elapsed_us % 1_000_000) / 10_000; // centiseconds

        if process_syscall_stats_enabled() {
            if let Some(proc) = lookup_process_shared(pid) {
                proc.syscall_stats.dump(pid, &proc_name, elapsed_us);
            }
        }

        // Read tgid BEFORE unregister (for future signal-based group exit).
        let _tgid = lookup_process_shared(pid).map(|p| p.tgid);

        // NOTE: clear_lazy_regions(pid) is intentionally NOT called here — the
        // per-process `lazy_regions` field drops inside `Process::drop` on the
        // reclaim path. Calling it from teardown would re-enter the lock an
        // OOM'd mutator frame may still hold (rule-2 hang).
        unregister_process(pid);
        log::debug!("[Process] PID {} thread {} exited ({}) [{}.{:02}s]", pid, tid, exit_code, secs, frac);

        // DO NOT kill the thread group leader from a goroutine thread's exit path.
        //
        // Previously this code killed the leader when a goroutine crashed (SIGSEGV etc).
        // This caused SIGSEGV at PC=0x20000000 — the leader's address space was destroyed
        // while its main thread was still running. The race is unfixable because:
        // 1. The crashing goroutine's return_to_kernel runs on one thread
        // 2. The leader's main thread is running user code on the same CPU (preemptive)
        // 3. Killing the leader frees page tables that the main thread's TTBR0 points to
        //
        // On Linux, a thread crash sends SIGSEGV to the process (exit_group), which
        // coordinates shutdown through the signal mechanism. Akuma should do the same
        // (pending future work). For now, the crashed goroutine just exits individually.
        // The leader and other goroutines continue running. If the leader itself crashes,
        // it handles its own cleanup via its own return_to_kernel.
        //
        // Orphaned goroutine zombies are cleaned up by on_thread_cleanup when their
        // thread slots are recycled, or by kill_process when the parent exits.
    } else {
        log::debug!("[Process] Thread {} exited ({})", tid, exit_code);
    }
    
    // Drop this thread's EL0 trap-frame pointer before the slot becomes eligible for
    // recycling. This function never returns to the SVC epilogue that would otherwise
    // clear it (`exceptions.rs`: `clear_current_trap_frame` sits *after* the
    // exited-process check that jumps here), so every syscall exit — i.e. essentially
    // every process — used to leave the entry pointing at its own kernel stack. The
    // recycler clears it too; doing it here closes the window in between, during which
    // the diagnostic readers (`current_trap_frame_elr`, `dump_thread_resume_points`)
    // would report this zombie's dead frame.
    crate::threading::clear_current_trap_frame();

    // Mark thread as terminated so scheduler stops scheduling it
    // Idempotent - safe to call even if already marked by kill_process
    crate::threading::mark_current_terminated();

    // Release the lifecycle lock before entering the terminal yield loop. The thread
    // is now zombie and will never run user code again; holding the lock past this
    // point would deadlock every future fork/exec/exit on the box. Drop is explicit
    // (rather than via the RAII guard's scope-end drop) because this function never
    // returns — the `loop` below is the function's end.
    drop(lifecycle);

    // Yield forever - thread is terminated, scheduler will reclaim it
    // Thread 0's cleanup routine will free the thread slot.
    // Defensive (mirrors return_to_kernel_from_fault): if this exit was reached
    // with IRQs masked, the yield loop could never switch away. Re-enable IRQs so
    // the terminated thread is always schedulable off-CPU.
    #[cfg(target_os = "none")]
    akuma_primitives::irq::unmask_irqs_sync();
    // Pressure-driven reclaim of previously RETIRED processes — the first of
    // `process::reclaim`'s vetted drain sites, and the one that matters under an
    // OOM-kill storm (`docs/archive/OOM_KILL_DEFERRED_RECLAIM_GAP.md` §5 candidate 1).
    // Everything that makes this context safe is above us: the lifecycle guard is
    // released (so a multi-thousand-page free cannot trip its 100 ms preemption
    // watchdog, and `Process::drop`'s fd-table close cannot re-enter it), the address
    // space is deactivated, the dropped-window ledger is reset, IRQs are back on, and
    // no drop-path lock is held. Our OWN slot was retired microseconds ago and is
    // still inside its cooldown, so this can never free the `Process` we just left.
    crate::process::reclaim::drain_retired_if_requested();
    loop {
        crate::threading::yield_now();
    }
}

/// Process exit path used when recovering from an EL1 data abort (EC=0x25).
///
/// Identical to `return_to_kernel` except it skips all user-memory reads/writes
/// (CLONE_CHILD_CLEARTID and robust-futex list cleanup). Those writes use the
/// same EL1→user-VA path that triggered the original fault; attempting them here
/// would cause a second EC=0x25, redirecting ELR back to this function and
/// overflowing the kernel stack.
///
/// Skipping CLEARTID and robust-futex cleanup is safe because:
/// - The process is already marked Zombie before this runs.
/// - `kill_thread_group` has already terminated all sibling threads, so there
///   are no live waiters to wake via FUTEX_OWNER_DIED.
pub extern "C" fn return_to_kernel_from_fault(exit_code: i32) -> ! {
    // This thread's kernel call stack was ABANDONED (ELR redirected here after an EL1
    // fault), so any live BKL-carve-out guard never ran its destructor. Clear the
    // thread's dropped-window ledger and restore the "EL1 holds the BKL" invariant
    // before touching shared teardown state — a stale window would otherwise make the
    // IRQ epilogues release the BKL mid-teardown (and poison the recycled slot).
    // No-op unless smp-shared.
    crate::bkl::reset_dropped_windows();
    // Serialize teardown against concurrent lifecycle ops (mirrors `return_to_kernel`).
    // Released explicitly before the terminal yield loop below — see the comment there.
    let lifecycle = LifecycleGuard::acquire();
    let tid = crate::threading::current_thread_id();
    log::debug!("[RTK-FAULT] code={} tid={}", exit_code, tid);

    let already_terminated = crate::threading::is_thread_terminated(tid);

    let pid = if !already_terminated {
        if let Some(proc) = current_process_shared() {
            let pid = proc.pid;
            cleanup_process_fds(proc);
            Some(pid)
        } else {
            None
        }
    } else {
        None
    };

    // Publish child exit + SIGCHLD before the thread-channel set_exited below —
    // same rationale as `return_to_kernel` (first-publish-wins via the
    // `has_exited` guard; covers the fault-exit fall-off-the-end path).
    if let Some(pid) = pid {
        publish_child_exit(pid, exit_code);
    }

    if let Some(channel) = remove_channel(tid) {
        channel.set_exited(exit_code);
    }

    table::thread_pid_map_remove(tid);

    // SKIP: CLEARTID write — would re-trigger EC=0x25
    // SKIP: robust futex list cleanup — would re-trigger EC=0x25

    crate::mmu::UserAddressSpace::deactivate();

    if let Some(pid) = pid {
        let box_to_kill = find_primary_box(pid);
        if let Some(bid) = box_to_kill {
            log::debug!("[Process] Primary PID {} exited, shutting down box {:08x}", pid, bid);
            if let Err(e) = kill_box(bid) {
                log::debug!("[Process] Error: Failed to kill box {:08x}: {}", bid, e);
            }
        }

        let (l0_phys, is_shared) = match lookup_process_shared(pid) {
            Some(p) => (p.address_space.l0_phys(), p.address_space.is_shared()),
            None => (0usize, true),
        };
        if l0_phys != 0 {
            if is_shared {
                kill_child_processes(pid);
            } else {
                kill_child_processes_for_thread_group(l0_phys);
            }
        }

        if !is_shared && l0_phys != 0 {
            kill_thread_group(pid, l0_phys, exit_code);
        }

        let start_us = lookup_process_shared(pid)
            .map(|p| p.start_time_us)
            .unwrap_or(0);
        let elapsed_us = (runtime().uptime_us)().saturating_sub(start_us);
        let secs = elapsed_us / 1_000_000;
        let frac = (elapsed_us % 1_000_000) / 10_000;

        // NOTE: clear_lazy_regions(pid) intentionally omitted (see return_to_kernel).
        unregister_process(pid);
        log::debug!("[Process] PID {} thread {} faulted ({}) [{}.{:02}s]", pid, tid, exit_code, secs, frac);
    } else {
        log::debug!("[Process] Thread {} faulted ({})", tid, exit_code);
    }

    // Drop the trap-frame pointer before the slot can be recycled — same reasoning as
    // `return_to_kernel`. Doubly needed here: the frame this thread published sits on
    // the kernel stack that the EL1 fault ABANDONED.
    crate::threading::clear_current_trap_frame();

    crate::threading::mark_current_terminated();

    // Release the lifecycle lock before entering the terminal yield loop — same
    // reasoning as `return_to_kernel`. The thread is zombie now; holding the lock
    // would deadlock future fork/exec/exit on the box.
    drop(lifecycle);

    // CRITICAL: this path is entered from the EL1 fault-recovery pad, which ERETs
    // with the *faulting* code's DAIF. If the fault hit a kernel critical section
    // (IRQs masked, SPSR.I=1), the terminal yield loop below can never switch away
    // — `yield_now` triggers the scheduler SGI, but a masked IRQ is never taken, so
    // the now-terminated thread spins forever and wedges the whole VM (observed:
    // an EL1 abort in ssh::server::run left tid=2 spinning in `yield_now with IRQs
    // masked`, killing SSH for the entire box). Re-enable IRQs so the scheduler can
    // preempt this terminated thread and reclaim it — turning a VM-wide hang back
    // into a clean single-process kill.
    #[cfg(target_os = "none")]
    akuma_primitives::irq::unmask_irqs_sync();

    // Same vetted drain site as `return_to_kernel` — see the comment there. Placed
    // after the IRQ re-enable above deliberately: this path inherits the *faulting*
    // code's DAIF, and running a multi-thousand-page free with IRQs still masked would
    // starve this core's timer for the duration.
    crate::process::reclaim::drain_retired_if_requested();

    loop {
        crate::threading::yield_now();
    }
}

/// Clean up all file descriptors owned by a process.
///
/// With shared fd tables (CLONE_FILES), only the last **live** user of the
/// table performs actual cleanup; while siblings are alive, their fds must not
/// be closed out from under them (the git sideband-thread bug `sys_exit`'s
/// comment documents).
///
/// "Live" is decided by scanning the process table for other not-yet-exited
/// processes sharing this same `Arc<SharedFdTable>` — NOT by
/// `Arc::strong_count == 1`, which this used to test. Phase 7e's "Free" half
/// defers `Process::drop` (RETIRED slots wait for `reclaim_retired_processes`),
/// so a killed CLONE_THREAD sibling's `Arc` clone now stays alive long after
/// the sibling is dead: under the old count test, an externally-killed
/// multithreaded group (`kill -9`, `kill_process*`) NEVER saw the count reach 1
/// and its pipes/sockets were released only by the deferred collector — which
/// during the synchronous boot self-test phase never runs at all. Same defect
/// class as `sys_exit_group`'s close-after-notify (BKL_PHASE7E §3b): a pipe
/// read end held forever hangs the peer. RETIRED processes are invisible to
/// `for_each_process`, and kill paths mark `exited` (or retire) each member
/// before/without ever re-entering here for it, so the last member's cleanup
/// correctly sees itself as the sole live user and closes. `close_all` stays
/// idempotent, so over-calling on already-emptied tables is harmless.
fn cleanup_process_fds(proc: &Process) {
    let mut live_sharers = 0usize;
    table::for_each_process(|p| {
        if !p.exited.load(Ordering::Relaxed) && Arc::ptr_eq(&p.fds, &proc.fds) {
            live_sharers += 1;
        }
    });
    // `live_sharers` counts `proc` itself unless it is already marked exited
    // or already retired; in every such caller the table should be closed.
    if live_sharers <= 1 {
        proc.fds.close_all();
    }
}

pub fn waitpid(pid: Pid) -> Option<(Pid, i32)> {
    if let Some(ch) = get_child_channel(pid) {
        if ch.has_exited() {
            return Some((pid, ch.exit_code()));
        }
    }
    None
}

/// Whether a clone-family child inherits the creating thread's alternate signal
/// stack — one of the two ways `clone_thread`'s publish tail diverges from
/// `fork`/`vfork`'s. A parameter rather than a defaulted flag on purpose: a
/// future fourth primitive must state which contract it wants.
pub enum ChildSigaltstack {
    /// `fork`/`vfork`: the child thread inherits the creating thread's alt stack.
    Inherit,
    /// `clone_thread`: Linux does **not** inherit `sigaltstack` across `clone(2)`,
    /// and Go depends on that. Each Go M-thread installs its own during `mstart1`,
    /// and the SIGURG guard reads a non-zero `alt_sp` as "this thread is ready for
    /// signal delivery" — a copied stack makes that guard lie while the M is still
    /// uninitialised, so a handler would run on a half-built thread. Slot reuse
    /// should already have scrubbed the child's; this forces `SS_DISABLE` if not.
    ForceDisabled,
}

/// Whether a clone-family child is a `wait4`-reapable child process or a member of
/// the parent's thread group — the second `clone_thread` divergence.
pub enum ChildReaping {
    /// `fork`/`vfork`: register the exit channel in `CHILD_CHANNELS` too, so the
    /// parent's `wait4`/`waitpid` can observe the child's exit.
    Reapable,
    /// `clone_thread`: `CLONE_THREAD` threads are NOT visible to `waitpid` on
    /// Linux — they belong to the same thread group and are never reaped by the
    /// parent. Registering them in `CHILD_CHANNELS` made `wait4(-1)` block forever
    /// on git's sideband demux pthread, which never exits because it waits on a
    /// pipe git itself holds open.
    ThreadGroupMember,
}

/// Which *kind* of child a clone-family call is building, for the one hook that
/// has to build a different thing for each.
///
/// Derived from [`ChildReaping`] rather than passed alongside it
/// ([`ChildReaping::child_kind`]), so a caller cannot say "reapable process"
/// to one and "thread-group member" to the other. It exists as its own type
/// because a target reading it is answering a different question — *what do I
/// allocate for this child* — from the one `ChildReaping` answers, and a hook
/// signature naming `ChildReaping` would read as if it could change the
/// reaping.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ChildKind {
    /// `fork`/`vfork`: a new process, in a thread group of its own.
    Process,
    /// `clone_thread`: another thread of the caller's thread group, sharing its
    /// address space and its file descriptors.
    Thread,
}

impl ChildReaping {
    /// The kind of child this reaping mode describes. One-to-one by
    /// construction: the reason `CHILD_CHANNELS` skips a `CLONE_THREAD` child
    /// is exactly that it is not a process.
    #[must_use]
    pub fn child_kind(&self) -> ChildKind {
        match self {
            ChildReaping::Reapable => ChildKind::Process,
            ChildReaping::ThreadGroupMember => ChildKind::Thread,
        }
    }
}

/// Give a freshly built child `Process` a thread, wire up its identity and
/// channels, publish it, and make it runnable — the ~40-line tail
/// [`fork_process`], [`vfork_process`] and [`clone_thread`] each carried a
/// near-verbatim copy of (`docs/archive/COW_PILE_AUDIT.md` §8 item 3).
///
/// Returns the child's **thread id** (kernel slot), which is `clone(2)`'s return
/// value; `fork`/`vfork` return `new_proc.pid` to their own callers instead.
///
/// The ordering here is the load-bearing part, and every step of it has cost a
/// bug at some point:
///
/// - `new_proc.context` is written **before** the thread is spawned, because
///   `entry_point_trampoline` erets to `proc.context`.
/// - `ExecRuntime::bind_child_task` runs **before** `THREAD_PID_MAP`, and is the
///   only fallible step after the slot is claimed. It is where a target binds
///   state keyed on the task slot — amd64's `CR3` root and `SPAWN` row — and
///   its failure path is the only caller of
///   `threading::release_initializing_thread`.
/// - `THREAD_PID_MAP` is populated **before** the child can run. Without it the
///   child's first `read_current_pid()` falls back to reading `PROCESS_INFO_ADDR`
///   — which for `vfork`/`clone_thread` is the *parent's* page — and resolves to
///   the parent, firing `vfork_complete` on the wrong pid and stranding the parent.
/// - `register_process` completes **before** `mark_thread_ready`, so the child's
///   first `THREAD_PID_MAP` → `with_process(child_pid)` lookup resolves.
/// - `seed_thread_signal_mask` runs **before** `mark_thread_ready`. POSIX: the
///   child inherits the creating thread's mask, and it must be in place before the
///   child is runnable — the slot claim scrubs the mask to 0, and the syscall
///   layer's own seed lands after this function returns, so without this the child
///   is briefly runnable with everything UNBLOCKED. `Command::spawn` blocks all
///   signals right before forking precisely to keep the pre-exec child from taking
///   one, and on SMP the child really can be executing by then.
///
/// `before_ready` runs after `register_process` and before the signal-mask seed and
/// `mark_thread_ready`, i.e. in the last window where the child provably has not
/// executed an instruction. It exists for `clone_thread`'s three extra steps
/// (lazy-region clone, the `CLONE_*_SETTID` tid publication, and the hand-off
/// diagnostic snapshot); `fork`/`vfork` pass a no-op.
fn spawn_child_thread_and_publish(
    mut new_proc: Box<Process>,
    slot: table::ProcessSlot,
    child_ctx: &UserContext,
    parent_tid: usize,
    sigaltstack: ChildSigaltstack,
    reaping: ChildReaping,
    before_ready: impl FnOnce(usize),
) -> Result<usize, &'static str> {
    // Both are set by `Process::inherit_from` (`pid: o.pid`, `parent_pid:
    // parent.pid`) and were passed separately by all three call sites; reading
    // them back off the struct removes the chance of a call site disagreeing with
    // the `Process` it just built.
    let child_pid = new_proc.pid;
    let parent_pid = new_proc.parent_pid.get();

    // `entry_point_trampoline` erets to `proc.context`, so this must land before
    // the thread exists.
    new_proc.image.get_mut().context = *child_ctx;

    lifecycle_trace("[FORK-DBG] child-publish: spawning child thread\n");
    // Allocate the thread slot but keep it INITIALIZING until everything below is
    // in place.
    let tid = crate::threading::spawn_user_thread_initializing(
        entry_point_trampoline as extern "C" fn() -> !,
        core::ptr::null_mut(),
    )?;
    new_proc.thread_id.set(Some(tid));

    // Per-target state keyed on the *task slot*, which did not exist until the
    // line above - on amd64 the child's `CR3` root and its `SPAWN` row; on
    // AArch64 nothing. Fallible (a full row table must reach the user as an
    // error, not as a child with no exit path), and placed before
    // `thread_pid_map_insert` so a failure has nothing to undo but the slot.
    if let Err(e) = (runtime().bind_child_task)(tid, &new_proc, reaping.child_kind()) {
        crate::threading::release_initializing_thread(tid);
        return Err(e);
    }

    // See the doc comment: this is what makes `current_process_shared()` resolve to
    // the child rather than to whatever `PROCESS_INFO_ADDR` currently says.
    table::thread_pid_map_insert(tid, child_pid);

    match sigaltstack {
        ChildSigaltstack::Inherit => {
            let (parent_sp, parent_size, parent_flags) =
                crate::threading::get_sigaltstack(parent_tid);
            crate::threading::set_sigaltstack(tid, parent_sp, parent_size, parent_flags);
        }
        ChildSigaltstack::ForceDisabled => {
            // Should already be clean from the thread-slot reuse scrub; force it if not.
            let (alt_sp, _, _) = crate::threading::get_sigaltstack(tid);
            if alt_sp != 0 {
                crate::threading::set_sigaltstack(tid, 0, 0, 2); // SS_DISABLE
            }
        }
    }

    crate::threading::update_thread_context(tid, child_ctx);

    // A ProcessChannel for exit notification only — deliberately NOT the child's
    // I/O channel, which it inherited from the parent in `Process::inherit_from`.
    let exit_channel = Arc::new(ProcessChannel::new());
    match reaping {
        ChildReaping::Reapable => {
            register_channel(tid, exit_channel.clone());
            register_child_channel(child_pid, exit_channel, parent_pid);
        }
        ChildReaping::ThreadGroupMember => register_channel(tid, exit_channel),
    }

    lifecycle_trace("[FORK-DBG] child-publish: registering process\n");
    table::register_reserved(child_pid, new_proc, slot);

    before_ready(tid);

    lifecycle_trace("[FORK-DBG] child-publish: marking child READY\n");
    crate::threading::seed_thread_signal_mask(tid, crate::threading::thread_signal_mask());
    crate::threading::mark_thread_ready(tid);

    Ok(tid)
}

/// **Give a fork child its `ProcessInfo` page** — the AArch64 implementation,
/// and the one `akuma-kernel-glue` registers as
/// [`crate::ExecRuntime::fork_alloc_process_info`]. Returns the page's physical
/// address.
///
/// This is `fork_process`'s step 2 verbatim; nothing about what it does changed
/// in the lift. It is a hook because the *question* it answers — does this
/// kernel keep a per-process identity page in the user address space at all? —
/// has two answers, and the amd64 one is `0`.
///
/// On this kernel the page is `read_current_pid`'s fallback when
/// `THREAD_PID_MAP` cannot answer, which is why `fork_process` re-maps it after
/// the share pass: that pass covers `PROCESS_INFO_ADDR` and would otherwise
/// leave the child reading its parent's pid — the bug that broke
/// `vfork_complete` and sent CoW faults to the wrong address space.
pub fn fork_alloc_process_info(
    space: &mut mmu::UserAddressSpace,
) -> Result<usize, &'static str> {
    let frame = akuma_pmm::alloc_page_zeroed()
        .map(PhysFrame::new)
        .ok_or("OOM process info")?;
    track_frame(frame, FrameSource::UserData);
    space
        .map_page(PROCESS_INFO_ADDR, frame.addr, mmu::user_flags::RO_NO_EXEC)
        .map_err(|_| "Failed to map process info")?;
    space.track_user_frame(frame);
    Ok(frame.addr)
}

/// **Populate a fork child's address space from its parent** — the AArch64
/// implementation, and the one `akuma-kernel-glue` registers as
/// [`crate::ExecRuntime::fork_share_memory`].
///
/// This is `fork_process`'s step 4, lifted verbatim into a function so that the
/// *decision* of how a child's memory is built can be registered rather than
/// compiled in. Nothing about what it does changed in the lift.
///
/// # Why this needed a seam at all
///
/// It reads as architecture-neutral and it is not. Every page it looks at goes
/// through `translate_user_va` / `collect_mapped_pages_with_flags_into` /
/// `for_each_mapped_user_pte` / `demote_range_to_ro` — an `akuma-mmu` family
/// that takes a raw `*const u64` root and walks it with **AArch64 descriptor
/// semantics**: `flags::VALID`, `flags::TABLE`, the ARM block/table
/// distinction, and `AP_RO_ALL`/`UXN`/`PXN` for permissions. None of it is
/// `#[cfg]`-gated, so it compiles for x86_64 and would happily be handed a
/// PML4.
///
/// The bits do not disagree loudly, they **near-miss**: ARM's `VALID` is bit 0
/// and so is x86's `Present`; ARM's `TABLE` is bit 1, where x86 has `R/W`. A
/// walk would descend or stop according to whether the parent's pages happen to
/// be writable and build a child whose address space is garbage, with nothing
/// returning an error. That is why the seam is a hook and not a `cfg`: the
/// other kernel does not want a variant of this function, it has a correct
/// implementation of the same job already (`amd64`'s `Image::fork_of`, over
/// `UserAddressSpace::rewrite_leaves_in_range` — the leaf iterator that *does*
/// have both arms).
///
/// `parent_pid`/`parent_tgid` are read off `parent` rather than passed: they
/// were locals of `fork_process` and a caller that disagreed with the `Process`
/// it just handed over is a class of bug worth not having.
/// Pin, in a fork child's address space, every file its inherited regions read.
/// Takes `&mut`: the child is not published yet, so nothing else can hold it.
pub fn pin_region_files(aspace: &mut UserAddressSpace, regions: &[MmapRegion]) {
    for f in regions.iter().filter_map(|r| r.file) {
        aspace.pin_mapped_inode(f.inode);
    }
}

pub fn fork_share_parent_memory(
    parent: &Process,
    new_proc: &mut Process,
) -> Result<(), &'static str> {
    let parent_pid = parent.pid;
    // Every mapping — eager and lazy, including each pthread's stack — is
    // recorded on the *thread-group leader* (`sys_mmap` resolves `proc.tgid`).
    // fork must read the leader's list, NOT the forking thread's — otherwise a
    // worker-thread fork (pid != tgid) drops every sibling's mapping from the
    // child, and the child's libc `fork()` thread-list fixup faults
    // dereferencing a sibling pthread node that was never replicated
    // (docs/RUST_TOOLCHAIN.md §4). For a single-threaded process pid == tgid.
    let parent_tgid = parent.tgid;
    // The process whose `mmap_regions` describes this address space: the
    // thread-group leader, where `sys_mmap` records every mapping (`proc.tgid`).
    // A worker thread's own list is empty, so a worker's fork read nothing from
    // it until the region records were taken from here.
    let regions_owner: &Process = if parent.pid == parent_tgid {
        parent
    } else {
        lookup_process_shared(parent_tgid).unwrap_or(parent)
    };
    // 4. Perform memory copy
    let stack_top = parent.memory.stack_top.load(Ordering::Relaxed);
    let stack_size = config().user_stack_size; 
    let stack_start = stack_top - stack_size;
    
    // Snapshot parent's L0 page table pointer so we can translate VAs to
    // physical addresses without relying on TTBR0 staying valid across
    // potential context switches during the (long) copy.
    let parent_l0 = {
        let ttbr0 = mmu::get_current_ttbr0();
        let l0_addr = ttbr0 & 0x0000_FFFF_FFFF_F000;
        mmu::phys_to_virt(l0_addr) as *const u64
    };

    // The address space (and its lock) that serializes THIS address space's page
    // tables — the very lock the CoW fault handler takes
    // (`owner.address_space.lock()` in src/exceptions.rs). The `no-bkl-process`
    // carve-out holds it in bounded chunks around every parent-PTE access below,
    // which is what lets the BKL be dropped for the copy.
    //
    // It is the thread-group LEADER's, not necessarily this thread's:
    // `CLONE_THREAD` siblings each get their own `ProcAddressSpace` (see the
    // struct literal above) — a shared L0 view under a fresh lock — and the fault
    // handler resolves its owner from the live TTBR0 via
    // `address_space_owner_pid_for_fault`. A worker-thread fork (pid != tgid) that
    // took `parent.address_space` would hold a lock no fault handler ever waits
    // on, and the window would exclude nothing. Inside fork the live TTBR0 *is*
    // the parent's address space, so this resolves to exactly the pid the fault
    // handler would pick.
    let parent_as: &ProcAddressSpace = {
        let owner_pid = address_space_owner_pid_for_fault().unwrap_or(parent_pid);
        if owner_pid == parent_pid {
            &parent.address_space
        } else {
            lookup_process_shared(owner_pid)
                .map_or(&parent.address_space, |p| &p.address_space)
        }
    };

    fn copy_range_phys(
        parent_l0: *const u64,
        src_va: usize,
        len: usize,
        dest_as: &mut mmu::UserAddressSpace,
        max_pages: Option<usize>,
        label: &'static str,
    ) -> Result<(), &'static str> {
        let pages = fork_page_count_for_len(len).ok_or("Fork copy page count overflow")?;
        if let Some(cap) = max_pages {
            if pages > cap {
                return Err("Fork brk copy exceeds kernel page cap");
            }
        }
        let mut copied = 0usize;
        for i in 0..pages {
            let page_off = i
                .checked_mul(mmu::PAGE_SIZE)
                .ok_or("Fork copy VA overflow")?;
            let va = src_va
                .checked_add(page_off)
                .ok_or("Fork copy VA overflow")?;
            if i > 0 && (i % FORK_COPY_PROGRESS_INTERVAL_PAGES == 0) {
                if config().syscall_debug_info_enabled {
                    log::debug!(
                        "[fork] {} copy progress: {} / {} pages (va={:#x})",
                        label,
                        i,
                        pages,
                        va
                    );
                }
                // Serial — `log::debug!` often does not appear on QEMU console; brk is the long path.
                if label == "brk" && config().fork_brk_serial_progress {
                    (runtime().print_str)(
                        "[fork] brk copy still running (enable SYSCALL_DEBUG_INFO for page numbers in log)…\n",
                    );
                }
            }
            if let Some(src_phys) = mmu::translate_user_va(parent_l0, va) {
                let frame = dest_as.alloc_and_map(va, mmu::user_flags::RW)?;
                if !mmu::copy_phys_page(frame.addr, src_phys) {
                    return Err("Fork copy: source or destination frame not in PMM RAM");
                }
                copied += 1;
            }
        }
        if config().syscall_debug_info_enabled && copied < pages {
            log::debug!(
                "[fork] copy_range WARNING {}: 0x{:x}..0x{:x}: {}/{} pages copied ({} unmapped)",
                label,
                src_va,
                src_va.saturating_add(len),
                copied,
                pages,
                pages.saturating_sub(copied)
            );
        }
        Ok(())
    }

    if config().cow_fork_enabled {
        // ── CoW fork: share physical pages read-only instead of copying ──
        //
        // `no-bkl-process` (docs/archive/BKL_PROCESS_CARVE_OUT.md §9): this pass runs
        // with the Big Kernel Lock DROPPED. Everything it touches is either private to
        // the not-yet-published child, or covered by an inner lock: the parent's page
        // tables by `as_lock` (taken per chunk below — the same lock, and the same
        // discipline, the CoW fault handler already uses BKL-free), the CoW refcounts
        // by `COW_REFCOUNTS`, the frame pool and heap by the PMM/allocator's own locks.
        // Steps 5–8 that follow stay fully BKL-held: they touch `THREAD_CONTEXTS` and
        // the process table, which have no inner lock and where the BKL *is* the lock.
        lifecycle_trace("[FORK-DBG] step4: CoW fork\n");
        let cow_start_us = (runtime().uptime_us)();
        let mut total_shared: usize = 0;


        // Lowest VA to scan for code/data pages — see `fork_code_start`, which
        // carries the three layouts and the Go-AArch64 regression it exists for.
        let code_start = fork_code_start(parent.memory.code_end.load(Ordering::Relaxed));
        // Wherever this image's dynamic linker was loaded (random per exec).
        let interp_base = parent.memory.interp_base.load(Ordering::Relaxed);
        let interp_scan_size = 2 * 1024 * 1024;

        // ── Collected BKL-held, BEFORE the dropped window opens ──
        //
        // Sibling-thread EAGER mmap regions. Each thread has its own `Process` with a
        // private `mmap_regions` Vec, and `mmap` pushes eager mappings (e.g. a small
        // pthread stack ≤256 pages) onto the *calling* thread's struct. When a worker
        // thread forks we must replicate every sibling's eager mappings too —
        // otherwise the child's libc `fork()` thread-list fixup faults dereferencing a
        // sibling pthread node whose stack was never copied (docs/RUST_TOOLCHAIN.md
        // §4b′). All threads share one address space (`parent_l0`), so the same CoW
        // share applies. `for_each_process` runs IRQs-disabled and forbids allocation
        // in its callback, so collect (va,len) into a pre-reserved Vec (push within
        // capacity does not allocate), then share afterwards.
        //
        // This scan walks the PROCESS TABLE, which the `no-bkl-process` carve-out does
        // NOT cover — the table hands out `&'static mut Process` under nothing but a
        // local IRQ mask, so the BKL is its only cross-core lock. It therefore has to
        // run before the window opens. The code already collected into a local Vec; the
        // only change is that it now happens up front rather than mid-copy.
        //
        // Two passes, not one fixed-capacity guess: a long-lived heavily-threaded
        // process (e.g. `cargo`/`rustc` mid-build — many live worker threads, each
        // with its own musl-malloc mmap arenas registered as its own eager region)
        // routinely carries *tens of thousands* of live sibling regions, blowing past
        // any small fixed cap. A silent truncation here isn't a size hiccup: it drops
        // whichever sibling stacks/arenas didn't fit from the CHILD's address space,
        // and the child faults the moment it touches one of them (observed as an
        // EFAULT chdir() on a heap/stack pointer moments after fork — see
        // docs/archive/SELFHOST_CARGO_BUILD_REGRESSION.md). Count first (still
        // IRQs-disabled, no alloc), allocate exactly that many between passes (IRQs
        // enabled here), then collect. The `overflow` guard stays as a fallback for the
        // narrow TOCTOU window where a sibling mmaps concurrently on another core
        // between the two passes — now a rare race instead of a routine drop.
        let sibling_ranges: alloc::vec::Vec<(usize, usize)> = {
            let mut needed: usize = 0;
            table::for_each_process(|p| {
                if p.tgid == parent_tgid && p.pid != parent_pid && p.pid != regions_owner.pid {
                    needed += p.mmap_regions.lock().iter().filter(|r| r.pages > 0).count();
                }
            });

            let mut ranges: alloc::vec::Vec<(usize, usize)> = alloc::vec::Vec::with_capacity(needed);
            let mut overflow = false;
            table::for_each_process(|p| {
                if p.tgid == parent_tgid && p.pid != parent_pid && p.pid != regions_owner.pid {
                    for region in p.mmap_regions.lock().iter() {
                        if region.pages > 0 {
                            if ranges.len() < ranges.capacity() {
                                ranges.push((region.start_va, region.len_bytes()));
                            } else {
                                overflow = true;
                            }
                        }
                    }
                }
            });
            if overflow {
                lifecycle_trace("[FORK-COW] WARNING: sibling mmap region list truncated (grew between count and collect passes)\n");
            }
            ranges
        };

        // The leader's regions, eager and lazy, likewise snapshotted BKL-held, as
        // `(start, len, shared_anon)`: the share below takes `as_lock` per chunk,
        // which must not nest inside `mmap_regions`' lock. A lazy region's resident
        // pages are shared like any other; its record reaches the child through
        // `inherit_mmap_regions_for_cow_child` below, which is what keeps a page the
        // parent never touched demand-pageable in the child
        // (docs/archive/FORK_EXEC_HEAP_LAZY_REGION_SIGSEGV.md). Counted first and
        // filled within capacity, so the hold allocates nothing; the margin covers
        // a sibling's concurrent `mmap`, and a region past it is reported.
        let region_ranges: alloc::vec::Vec<(usize, usize, bool)> = {
            let needed = regions_owner.vm_with_regions(|r| r.len());
            let mut ranges = alloc::vec::Vec::with_capacity(needed + 16);
            let overflow = regions_owner.vm_with_regions(|r| {
                for region in r.iter().filter(|region| region.pages > 0) {
                    if ranges.len() == ranges.capacity() {
                        return true;
                    }
                    // A writable `MAP_SHARED` file mapping is shared by identity like an
                    // anonymous one: its frames are the shared writable table's.
                    ranges.push((region.start_va, region.len_bytes(), region.shared_anon || region.shared_write.is_some()));
                }
                false
            });
            if overflow {
                lifecycle_trace("[FORK-COW] WARNING: region list truncated (grew between count and collect)\n");
            }
            ranges
        };

        // Per-chunk PTE snapshot buffer, reserved ONCE here so no `as_lock` hold below
        // ever has to grow it (see `FORK_AS_CHUNK_PAGES`).
        let mut chunk_scratch: alloc::vec::Vec<(usize, usize, u64)> =
            alloc::vec::Vec::with_capacity(FORK_AS_CHUNK_PAGES);

        {
            // Locals drop in reverse declaration order, so on every exit path —
            // including the `?` early-returns below — `_bkl` re-acquires the BKL first
            // and only then `_forking` clears FORK_IN_PROGRESS, BKL-held again.
            let _forking = ForkInProgressGuard::new();
            let _bkl = ProcessBklGuard::new();

            // Share stack
            total_shared += cow_share_and_demote_range(parent_as, stack_start, stack_size,
                new_proc.address_space.get_mut(), &mut chunk_scratch, "stack")?;

            // Share code+brk.
            if parent.brk.load(Ordering::Relaxed) > code_start {
                let brk_len = parent.brk.load(Ordering::Relaxed) - code_start;
                total_shared += cow_share_and_demote_range(parent_as, code_start, brk_len,
                    new_proc.address_space.get_mut(), &mut chunk_scratch, "brk")?;
            }

            // Share interpreter region
            if mmu::translate_user_va(parent_l0, interp_base).is_some() {
                total_shared += cow_share_and_demote_range(parent_as, interp_base, interp_scan_size,
                    new_proc.address_space.get_mut(), &mut chunk_scratch, "interp")?;
            }

            // Share mmap regions, eager and lazy.
            //
            // Sized from `region.pages`, NOT `region.frames.len()`: when the
            // parent is itself a CoW-forked child its regions are `inherited` (extent
            // known, no owned frames), and using the frame count would compute a
            // zero-length range and silently skip the region — leaving this child with
            // no mapping at all for a VA its parent has resident and will hand it a
            // live pointer into. That is exactly the deterministic SIGSEGV in
            // docs/archive/FORK_EXEC_HEAP_LAZY_REGION_SIGSEGV.md: a grandchild of the
            // process that ran `mmap` (`( cmd; cmd ) &` — shell forks a subshell,
            // subshell forks to exec) faulted on musl's first malloc arena.
            for &(start_va, len, shared) in &region_ranges {
                // `MAP_SHARED` (anonymous, or a writable file) must survive fork as ONE object. CoW-sharing
                // it would give parent and child separate pages on the first write,
                // silently ignoring the flag — see `share_rw_range`.
                total_shared += if shared {
                    share_rw_range(parent_as, start_va, len, new_proc.address_space.get_mut(), &mut chunk_scratch)?
                } else {
                    cow_share_and_demote_range(parent_as, start_va, len,
                        new_proc.address_space.get_mut(), &mut chunk_scratch, "mmap")?
                };
            }

            for (va_start, len) in &sibling_ranges {
                total_shared += cow_share_and_demote_range(parent_as, *va_start, *len,
                    new_proc.address_space.get_mut(), &mut chunk_scratch, "sibling-mmap")?;
            }

            // Belt-and-braces global invalidate on top of the per-chunk range flushes.
            // MUST be flush_tlb_all() (tlbi vmalle1): user processes run under their
            // own non-zero ASID (ttbr0 = (asid<<48)|l0), so flush_tlb_asid(0) only
            // invalidates ASID 0 and MISSES the parent's stale RW entries — the parent
            // would then write through to a still-shared CoW page (no fault), clobbering
            // the child's snapshot (e.g. saved return addresses on a shared stack page)
            // and the child later ret's to a garbage/zero LR → SIGSEGV. (Intermittent
            // because the next context switch's activate()/deactivate() flush_tlb_all
            // closes the window; only writes before the parent is preempted corrupt.)
            let _ = mmu::flush_tlb_all(mmu::TlbTarget::AllCores);
        }
        // ── BKL re-acquired from here ──

        // CoW fork doesn't track per-region frame lists — frames are shared,
        // not owned.  On write fault, new frames are allocated and tracked in
        // user_frames.  We keep each region's VA *and page count* so munmap can
        // size it and so this child's own forks can share it (see `MmapRegion`).
        let child_regions = inherit_mmap_regions_for_cow_child(&regions_owner.mmap_regions.lock());
        pin_region_files(new_proc.address_space.get_mut(), &child_regions);
        *new_proc.mmap_regions.lock() = child_regions;
        new_proc.memory.next_mmap.store(parent.memory.next_mmap.load(Ordering::Relaxed), Ordering::Relaxed);

        let cow_elapsed_us = (runtime().uptime_us)() - cow_start_us;
        if lifecycle_trace_on() {
            crate::safe_print!(96, "[FORK-COW] shared {} pages in {}µs\n", total_shared, cow_elapsed_us);
        }
    } else {
        // ── Eager-copy fork (legacy path) ──
        //
        // Deliberately NOT carved out of the BKL. `COW_FORK_ENABLED` is `true`
        // (src/config.rs), so this branch is unreachable on every shipping build and
        // there is no contention here to relieve — and unlike the CoW path it copies
        // page *contents* out of the parent, which would need `as_lock` held across the
        // 4 KiB copy (not just the PTE read) to be safe against a peer core's CoW break
        // freeing the source frame mid-copy. Carving it would mean auditing that for a
        // path nothing runs; the playbook's "scope the window as narrowly as possible"
        // says leave it.
        lifecycle_trace("[FORK-DBG] step4: copying stack\n");
        copy_range_phys(
            parent_l0,
            stack_start,
            stack_size,
            new_proc.address_space.get_mut(),
            None,
            "stack",
        )?;
        lifecycle_trace("[FORK-DBG] step4: stack done\n");

        let code_start = fork_code_start(parent.memory.code_end.load(Ordering::Relaxed));
        if parent.brk.load(Ordering::Relaxed) > code_start {
            let brk_len = parent.brk.load(Ordering::Relaxed) - code_start;
            if lifecycle_trace_on() {
                crate::safe_print!(96, "[FORK-DBG] step4: brk copy 0x{:x}..0x{:x} ({} pages)\n",
                    code_start, parent.brk.load(Ordering::Relaxed), brk_len / mmu::PAGE_SIZE);
            }
            copy_range_phys(
                parent_l0,
                code_start,
                brk_len,
                new_proc.address_space.get_mut(),
                Some(MAX_FORK_BRK_COPY_PAGES),
                "brk",
            )?;
            lifecycle_trace("[FORK-DBG] step4: brk done\n");
        }

        lifecycle_trace("[FORK-DBG] step4: copying interp\n");
        // Wherever this image's dynamic linker was loaded (random per exec).
        let interp_base = parent.memory.interp_base.load(Ordering::Relaxed);
        let interp_scan_size = 2 * 1024 * 1024;
        if mmu::translate_user_va(parent_l0, interp_base).is_some() {
            copy_range_phys(
                parent_l0,
                interp_base,
                interp_scan_size,
                new_proc.address_space.get_mut(),
                None,
                "interp",
            )?;
        }
        lifecycle_trace("[FORK-DBG] step4: interp done\n");

        const MAX_FORK_MMAP_PAGES: usize = 2048;
        let mmap_snapshot: Vec<MmapRegion> = regions_owner.mmap_regions.lock().clone();
        // RAII so a `?` early-return (OOM mid-copy) can't strand the flag set for the
        // rest of the boot, as the bare store/store pair did.
        let _forking = ForkInProgressGuard::new();
        let mut total_copied_pages: usize = 0;
        let mut child_mmap_regions: Vec<MmapRegion> = Vec::new();

        for (region_idx, region) in mmap_snapshot.iter().enumerate().filter(|(_, r)| !r.lazy) {
            let va_start = &region.start_va;
            let parent_frames = &region.frames;
            if lifecycle_trace_on() {
                crate::safe_print!(128, "[FORK-DBG] mmap region {}/{} va=0x{:x} pages={}\n",
                    region_idx, mmap_snapshot.len(), va_start, parent_frames.len());
            }
            if total_copied_pages + parent_frames.len() > MAX_FORK_MMAP_PAGES {
                if config().syscall_debug_info_enabled {
                    log::debug!("[fork] skipping mmap region 0x{:x} ({} pages) — would exceed cap",
                        va_start, parent_frames.len());
                }
                continue;
            }
            let mut child_frames: Vec<PhysFrame> = Vec::new();
            let mut ok = true;
            for (i, pf) in parent_frames.iter().enumerate() {
                let page_va = va_start + i * mmu::PAGE_SIZE;
                // Reject frames outside usable RAM, or VAs inside the kernel RAM
                // identity map. Both bounds scale with detected RAM (were hardcoded
                // to a 2GB machine, which mis-rejected valid frames/VAs at >2GB).
                if pf.addr < mmu::ram_base() || pf.addr >= mmu::ram_end() {
                    ok = false;
                    break;
                }
                if page_va >= ProcessMemory::KERNEL_VA_START && page_va < mmu::kernel_va_end() {
                    ok = false;
                    break;
                }
                match akuma_pmm::alloc_page_zeroed().map(PhysFrame::new) {
                    Some(frame) => {
                        track_frame(frame, FrameSource::UserData);
                        if !mmu::copy_phys_page(frame.addr, pf.addr) {
                            ok = false;
                            break;
                        }
                        if new_proc.address_space.get_mut().map_page(page_va, frame.addr, mmu::user_flags::RW).is_err() {
                            ok = false;
                            break;
                        }
                        new_proc.address_space.get_mut().track_user_frame(frame);
                        child_frames.push(frame);
                    }
                    None => {
                        lifecycle_trace("[FORK-PG] OOM in inner loop\n");
                        ok = false; break;
                    }
                }
            }
            if ok {
                total_copied_pages += child_frames.len();
                // Carry the parent's recorded protection: the child's copy of an
                // eagerly-forked region is the same mapping, and losing `flags` here
                // would cost the child the fault handler's eager-region repair path.
                //
                // Carry *whether it was recorded* too, not just the value. Using
                // `owned_with_prot` unconditionally turns a parent that never
                // stated a protection into a child that states `NONE`, and the
                // write-fault handler then refuses the child's legitimate CoW
                // breaks — the same shape as the `mremap` bug this pattern caused
                // (`akuma_mmap::Protection`).
                let mut child_region = MmapRegion::owned_with_prot(
                    *va_start, child_frames, region.grant_prot());
                child_region.set_protection(region.protection());
                child_mmap_regions.push(child_region);
            } else {
                if config().syscall_debug_info_enabled {
                    log::debug!("[fork] OOM copying mmap region 0x{:x}, skipping rest", va_start);
                }
                break;
            }
        }

        // The lazy regions' records go to the child whole; their resident pages
        // are copied just below. Without the records a page the parent never
        // touched would be neither copied nor demand-pageable in the child
        // (docs/archive/FORK_EXEC_HEAP_LAZY_REGION_SIGSEGV.md).
        let parent_lazy: Vec<MmapRegion> = mmap_snapshot.into_iter().filter(|r| r.lazy).collect();
        child_mmap_regions.extend(parent_lazy.iter().cloned());
        child_mmap_regions.sort_by_key(|r| r.start_va);
        pin_region_files(new_proc.address_space.get_mut(), &child_mmap_regions);
        *new_proc.mmap_regions.lock() = child_mmap_regions;
        new_proc.memory.next_mmap.store(parent.memory.next_mmap.load(Ordering::Relaxed), Ordering::Relaxed);
        lifecycle_trace("[FORK-DBG] step4: mmap done\n");

        {
            const MAX_FORK_LAZY_PAGES: usize = 4096;
            let lazy_start_us = (runtime().uptime_us)();
            let num_regions = parent_lazy.len();
            let mut lazy_pages_copied = 0usize;
            let mut lazy_pages_scanned = 0usize;
            if lifecycle_trace_on() {
                crate::safe_print!(64, "[FORK-DBG] lazy: {} regions\n", num_regions);
            }
            'lazy_copy: for (region_idx, region) in parent_lazy.iter().enumerate() {
                let (va, size) = (region.start_va, region.len_bytes());
                let pages = match fork_page_count_for_len(size) {
                    Some(p) => p,
                    None => continue,
                };
                let mapped_pages = mmu::collect_mapped_pages_sparse(parent_l0, va, pages);
                lazy_pages_scanned += pages;
                for (page_va, src_phys) in mapped_pages {
                    if lazy_pages_copied >= MAX_FORK_LAZY_PAGES {
                        break 'lazy_copy;
                    }
                    if let Ok(frame) = new_proc.address_space.get_mut().alloc_and_map(page_va, mmu::user_flags::RW) {
                        let copied_ok = mmu::copy_phys_page(frame.addr, src_phys);
                        debug_assert!(copied_ok, "fork lazy-page copy: frame not in PMM RAM");
                        lazy_pages_copied += 1;
                    }
                }
                if lifecycle_trace_on() && (region_idx % 4 == 3 || region_idx == num_regions - 1) {
                    crate::safe_print!(96, "[FORK-DBG] lazy {}/{} copied={} scanned={}\n",
                        region_idx + 1, num_regions, lazy_pages_copied, lazy_pages_scanned);
                }
            }
            let lazy_elapsed_us = (runtime().uptime_us)() - lazy_start_us;
            if lifecycle_trace_on() {
                crate::safe_print!(96, "[FORK-DBG] lazy: {} pages copied, {} scanned in {}µs\n",
                    lazy_pages_copied, lazy_pages_scanned, lazy_elapsed_us);
            }
        }

        lifecycle_trace("[FORK-DBG] step4: lazy done\n");
    }
    Ok(())
}

/// Fork the current process (deep copy)
/// Returns the new PID to the parent.
///
/// **Locks:** `clone_deep_for_fork` and the region snapshot take
/// `SharedFdTable` / the leader's `Process::mmap_regions` only inside short
/// `with_irqs_disabled` windows. The long copies do **not** hold those locks,
/// so fork is not expected to deadlock the fd table or either process's
/// region list. A pathological
/// huge `brk` can still monopolize CPU for a long time (see `MAX_FORK_BRK_COPY_PAGES`).
pub fn fork_process(child_pid: u32, stack_ptr: UserAddr) -> Result<u32, &'static str> {
    fork_process_into(child_pid, stack_ptr, None)
}

/// [`fork_process`], with the child placed in `into` — `(box id, namespace)` — instead of inheriting the parent's.
/// The one caller is `clone(CLONE_NEWNS)`: the child starts life in the private namespace the clone made
/// (`docs/archive/BWRAP_ON_BOXES.md`).
pub fn fork_process_into(
    child_pid: u32,
    stack_ptr: UserAddr,
    into: Option<(u64, Arc<akuma_isolation::Namespace>)>,
) -> Result<u32, &'static str> {
    let stack_ptr = stack_ptr.get();
    // Serialize lifecycle against preemption under shared-kernel SMP. See
    // `process/lifecycle.rs`. The guard drops on every return path (including `?`
    // early-returns), so the lock is released exactly when the function exits.
    let _lifecycle = LifecycleGuard::acquire();
    lifecycle_trace("[FORK-DBG] fork_process ENTRY\n");
    if (runtime().is_memory_low)() {
        return Err("Kernel memory low, cannot fork");
    }
    // The child's table slot, before anything is built: see `ProcessSlot`.
    let slot = table::reserve_process_slot().ok_or(table::PROCESS_TABLE_FULL)?;
    let parent = current_process_shared().ok_or("No current process")?;
    let parent_pid = parent.pid;
    // (The thread-group id the lazy-region enumeration keys off now lives with
    // the code that uses it — `fork_share_parent_memory` reads it off `parent`.)

    if lifecycle_trace_on() {
        crate::safe_print!(128, "[FORK-DBG] parent_pid={} child_pid={} brk=0x{:x} code_end=0x{:x} mmap_regions={} lazy_regs={}\n",
            parent_pid, child_pid, parent.brk.load(Ordering::Relaxed), parent.memory.code_end.load(Ordering::Relaxed),
            parent.mmap_regions.lock().len(),
            lazy_region_count_for_pid(parent.tgid));
    }

    // 1. Create new address space
    let mut new_address_space = mmu::UserAddressSpace::new().ok_or("Failed to create address space")?;
    mmu::as_trace(format_args!("[AS-NEW] pid={} l0=0x{:x} asid=0x{:x} via=fork parent={}\n",
        child_pid, new_address_space.l0_phys(), new_address_space.asid(), parent_pid));

    // 2. Allocate the child's process info page — through the registered hook,
    // because *whether this kernel has one at all* is a per-target decision and
    // not a step every kernel must take. `0` means "no page"; see
    // `ExecRuntime::fork_alloc_process_info`, and note that step 5's re-map and
    // write below are gated on the same value.
    let process_info_phys = (runtime().alloc_process_info)(&mut new_address_space)?;

    // 3. Create Process struct (fallible allocation to avoid kernel panic on OOM)
    let mut new_proc = Process::inherit_from(parent, InheritOverrides {
        pid: child_pid,
        tgid: child_pid, // fork creates a new thread group
        address_space: new_address_space,
        process_info_phys,
        fds: Arc::new(parent.fds.clone_deep_for_fork()),
        // A COPY of the parent's dispositions, not a fresh table: POSIX says
        // fork inherits them. See `SharedSignalTable::clone_for_fork`.
        signal_actions: Arc::new(parent.signal_actions.clone_for_fork()),
        creds: Arc::new(SharedCreds::new(parent.creds.get())),
        clear_child_tid: 0,
    })?;
    if let Some((box_id, namespace)) = into {
        new_proc.box_id = box_id;
        new_proc.namespace = namespace;
    }

    // 4. Build the child's address space from the parent's — through the
    // registered hook, because this step and only this step is architecture
    // work. See `fork_share_parent_memory` for what it is and why it cannot be
    // shared code the way the rest of this function is.
    (runtime().fork_share_memory)(parent, &mut new_proc)?;

    lifecycle_trace("[FORK-DBG] step4: done, entering step5\n");

    // 5. Write ProcessInfo to child's process info page.
    //
    // CRITICAL: Re-map PROCESS_INFO_ADDR AFTER the CoW fork.  For Go ARM64
    // binaries, code_start = PAGE_SIZE = 0x1000 = PROCESS_INFO_ADDR.
    // cow_share_and_demote_range copies the parent's PTE for 0x1000 into the child,
    // overwriting the child's process info mapping.  Without this re-map,
    // the child reads the PARENT's PID from PROCESS_INFO_ADDR, causing
    // current_process_shared() / read_current_pid() to return the wrong PID.
    // This broke vfork_complete (wrong child PID → parent never unblocked)
    // and the CoW fault handler (resolved pages in the wrong address space).
    //
    // Skipped entirely when step 2's hook declined to allocate a page (`0`) —
    // a kernel that resolves identity through the process table alone has
    // nothing to re-map and nothing to write, and `write_phys(0, …)` would be
    // a store through a physical address the PMM does not own.
    if process_info_phys != 0 {
        lifecycle_trace("[FORK-DBG] step5a: re-mapping PROCESS_INFO_ADDR\n");
        let map_result = new_proc.address_space.get_mut().map_page(
            PROCESS_INFO_ADDR,
            new_proc.process_info_phys.load(core::sync::atomic::Ordering::Relaxed),
            mmu::user_flags::RO_NO_EXEC,
        );
        if map_result.is_err() {
            lifecycle_trace("[FORK-DBG] step5a: map_page FAILED\n");
        }
        lifecycle_trace("[FORK-DBG] step5b: writing ProcessInfo\n");
        let info = ProcessInfo::new(child_pid, parent_pid, new_proc.box_id);
        let wrote = mmu::write_phys(new_proc.process_info_phys.load(core::sync::atomic::Ordering::Relaxed), &info);
        debug_assert!(wrote, "fork: ProcessInfo frame not in PMM RAM");
    }

    lifecycle_trace("[FORK-DBG] step5: done, entering step6\n");

    // 6. Capture parent's user context and create child context
    let parent_tid = crate::threading::current_thread_id();
    lifecycle_trace("[FORK-DBG] step6a: getting context\n");
    let parent_ctx = crate::threading::get_saved_user_context(parent_tid).ok_or("No saved context")?;
    lifecycle_trace("[FORK-DBG] step6b: context captured\n");
    
    let mut child_ctx = parent_ctx;
    child_ctx.set_child_return_zero();
    child_ctx.set_unprivileged_entry();
    if stack_ptr != 0 {
        child_ctx.sp = stack_ptr;
    }
    // Override the (possibly stale) inherited ttbr0 with the child's *own* address
    // space ttbr0 — the same fix as clone_thread (line ~2146). parent_ctx was read
    // from `THREAD_CONTEXTS[parent_tid].ttbr0`, which is only refreshed when the SGI
    // context-switch code switches *away* from the parent. A parent that execve'd or
    // mmap'd since its last switch-out has a stale value there; loading it on the
    // child's first scheduling wedge the CPU (TLB flush → instruction fetch against a
    // garbage page table → ec=0x20 with IRQs masked → silent VM hang). The child
    // gets a fresh, independent address space from this fork, so its ttbr0 is
    // `new_proc.address_space.ttbr0()`, captured here before `new_proc` is consumed.
    child_ctx.set_address_space_root(new_proc.address_space.ttbr0());

    // 7./8. Spawn the child thread, publish the process, make it runnable — the
    // shared tail. Both fork arms above already gave `new_proc` the thread-group
    // leader's region list (lazy regions included) before registration.
    lifecycle_trace("[FORK-DBG] step7: spawning child thread\n");
    spawn_child_thread_and_publish(
        new_proc,
        slot,
        &child_ctx,
        parent_tid,
        ChildSigaltstack::Inherit,
        ChildReaping::Reapable,
        |_tid| {},
    )?;
    lifecycle_trace("[FORK-DBG] fork_process EXIT ok\n");

    Ok(child_pid)
}

/// vfork fast-path (docs/COW_OPTIMIZATIONS.md Fix B).
///
/// Creates a child that **shares** the parent's address space (same L0 page
/// tables, via `new_shared`) instead of replicating it.  This is sound only for
/// the `CLONE_VFORK` contract — the parent is suspended until the child execs or
/// `_exit`s, so they never run concurrently, and the child runs on a
/// caller-provided stack and must not disturb the parent's live memory.
///
/// Compared to `fork_process` this skips the entire CoW share, the RW→RO demote
/// of the parent, the parent TLB flush, and the later teardown.  Because the
/// parent is never demoted, it takes **zero CoW faults** when it resumes.  On
/// `exec`, `replace_image` installs a fresh address space and drops this shared
/// view (refcount--), leaving the parent's pages untouched.
///
/// Identity: the child shares the parent's `PROCESS_INFO` page, so it is
/// resolved via `THREAD_PID_MAP` (see `read_current_pid`, which prefers the map
/// → tgid when the fast-path is enabled).  We deliberately do **not** remap
/// `PROCESS_INFO_ADDR` (that would corrupt the parent's pid in the shared L0)
/// and do **not** clone lazy regions (the child shares the parent's already
/// mapped pages; faulting new memory before exec would violate the vfork
/// contract and mutate the shared L0 — a stray fault instead fails safely).
pub fn vfork_process(child_pid: u32, stack_ptr: UserAddr) -> Result<u32, &'static str> {
    let stack_ptr = stack_ptr.get();
    // Serialize lifecycle against preemption under shared-kernel SMP — see
    // `process/lifecycle.rs`. vfork's state mutations (shared-AS clone, parent
    // suspension, child registration) must not be exposed mid-flight.
    let _lifecycle = LifecycleGuard::acquire();
    if (runtime().is_memory_low)() {
        return Err("Kernel memory low, cannot vfork");
    }
    // The child's table slot, before anything is built: see `ProcessSlot`.
    let slot = table::reserve_process_slot().ok_or(table::PROCESS_TABLE_FULL)?;
    let parent = current_process_shared().ok_or("No current process")?;
    let parent_pid = parent.pid;

    // Share the parent's L0 page table (same mechanism as CLONE_THREAD).
    let parent_l0_phys = parent.address_space.l0_phys();
    let new_address_space = mmu::UserAddressSpace::new_shared(parent_l0_phys)
        .ok_or("Failed to create shared address space")?;
    mmu::as_trace(format_args!("[AS-NEW] pid={} l0=0x{:x} asid=0x{:x} via=vfork parent={}\n",
        child_pid, parent_l0_phys, new_address_space.asid(), parent_pid));

    let new_proc = Process::inherit_from(parent, InheritOverrides {
        pid: child_pid,
        tgid: child_pid, // a new process (own thread group), not a thread
        address_space: new_address_space,
        // Shares the parent's ProcessInfo page; identity comes from
        // THREAD_PID_MAP.  exec installs a fresh page.
        process_info_phys: parent.process_info_phys.load(core::sync::atomic::Ordering::Relaxed),
        fds: Arc::new(parent.fds.clone_deep_for_fork()),
        // Inherited, like fork's — see `SharedSignalTable::clone_for_fork`.
        signal_actions: Arc::new(parent.signal_actions.clone_for_fork()),
        creds: Arc::new(SharedCreds::new(parent.creds.get())),
        clear_child_tid: 0,
    })?;
    // `mmap_regions` is left empty by `inherit_from`: the child sees the parent's
    // mappings through the shared L0.

    // Child context: inherit the parent's, return 0, clean EL0t, optional new SP.
    let parent_tid = crate::threading::current_thread_id();
    let parent_ctx = crate::threading::get_saved_user_context(parent_tid).ok_or("No saved context")?;
    let mut child_ctx = parent_ctx;
    child_ctx.set_child_return_zero();
    child_ctx.set_unprivileged_entry();
    if stack_ptr != 0 {
        child_ctx.sp = stack_ptr;
    }
    // Same stale-ttbr0 bug as clone_thread/fork_process: parent_ctx.ttbr0 comes
    // from THREAD_CONTEXTS[parent_tid], only refreshed on context-switch-out, so
    // it can be stale if the parent execve'd/mmap'd since its last switch-out.
    // vfork's child shares the parent's L0 table under a *new* ASID (new_shared
    // above), so new_proc.address_space.ttbr0() is the live, canonical value —
    // use that instead of the possibly-stale inherited one.
    child_ctx.set_address_space_root(new_proc.address_space.ttbr0());

    // The shared publish tail. `THREAD_PID_MAP` in particular must be populated
    // before the child runs: the shared ProcessInfo page still shows the parent's
    // pid, so the map is the child's only identity.
    spawn_child_thread_and_publish(
        new_proc,
        slot,
        &child_ctx,
        parent_tid,
        ChildSigaltstack::Inherit,
        ChildReaping::Reapable,
        |_tid| {},
    )?;
    Ok(child_pid)
}

// ============================================================================
// CLONE_THREAD hand-off snapshot (thread-spawn SIGSEGV diagnostics)
// ============================================================================
//
// `docs/archive/THREAD_SPAWN_SEGV_INVESTIGATION.md`: a freshly cloned thread dies at
// `Thread::new::thread_start`'s first instruction pair — `ldr x20,[x0]` then an
// atomic fetch-add at `[x20]` — because `[x0]` is not a pointer. Every theory in
// that runbook turns on one question the fault dump cannot answer: **was the
// argument the child ran with the one its parent handed over?**
//
// musl's `__clone` stores the child's entry and argument at the top of the new
// stack (`stp x0,x3,[x1,#-16]!`) and the child pops them (`ldp x1,x0,[sp],#16`),
// so `stack` — the value the kernel is handed — *is* the address of that pair.
// Snapshot it in the parent's context here, re-read it at the fatal fault, and
// the three candidates separate cleanly:
//
//   - words changed between clone and fault  ⇒ the child's stack page is not the
//     page the parent wrote (aliasing / stale TLB / double-allocated demand page)
//   - words identical, `[arg]` is a string    ⇒ true use-after-free of the packet
//   - `ttbr0_live != ttbr0_proc` at the fault ⇒ wrong address space entirely
//
// Cost is three stores and one 16-byte user read per `pthread_create`; the read
// side runs only on the fatal-SIGSEGV path.
static CLONE_SNAP_STACK: [AtomicU64; crate::threading::MAX_THREADS] = {
    const INIT: AtomicU64 = AtomicU64::new(0);
    [INIT; crate::threading::MAX_THREADS]
};
static CLONE_SNAP_FN: [AtomicU64; crate::threading::MAX_THREADS] = {
    const INIT: AtomicU64 = AtomicU64::new(0);
    [INIT; crate::threading::MAX_THREADS]
};
static CLONE_SNAP_ARG: [AtomicU64; crate::threading::MAX_THREADS] = {
    const INIT: AtomicU64 = AtomicU64::new(0);
    [INIT; crate::threading::MAX_THREADS]
};
/// Packs the creating thread's identity: `(parent_pid as u64) << 32 | parent_tid`.
static CLONE_SNAP_PARENT: [AtomicU64; crate::threading::MAX_THREADS] = {
    const INIT: AtomicU64 = AtomicU64::new(0);
    [INIT; crate::threading::MAX_THREADS]
};
/// The TTBR0 the child was created to run under.
static CLONE_SNAP_TTBR0: [AtomicU64; crate::threading::MAX_THREADS] = {
    const INIT: AtomicU64 = AtomicU64::new(0);
    [INIT; crate::threading::MAX_THREADS]
};

/// What `clone_thread` recorded for thread slot `tid`; see [`clone_snapshot`].
#[derive(Clone, Copy, Debug)]
pub struct CloneSnapshot {
    /// The `stack` argument to `clone(2)` — also the address of musl's
    /// `[entry, arg]` pair, since `__clone` pushes them before the `svc`.
    pub stack: u64,
    /// `*(stack)` as the parent left it: musl's `start`/`start_c11`.
    pub entry: u64,
    /// `*(stack + 8)` as the parent left it: musl's `struct start_args *`,
    /// whose `start_arg` field is the Rust thread packet.
    pub arg: u64,
    pub parent_pid: Pid,
    pub parent_tid: u32,
    pub ttbr0: u64,
}

/// Record the hand-off for a slot that `clone_thread` has just claimed. Runs in
/// the *parent's* address space, which is the only context where the words the
/// parent wrote are guaranteed to be the ones under `stack`.
fn record_clone_snapshot(tid: usize, stack: u64, parent_pid: Pid, parent_tid: usize, ttbr0: u64) {
    if tid >= crate::threading::MAX_THREADS { return; }
    let mut words = [0u64; 2];
    // Fault-safe: `stack` is user-supplied and a bogus one must not take down
    // the kernel on a diagnostic read. `Prefault::No` because this runs on the clone
    // path — a diagnostic read must never allocate frames or take `as_lock` — and
    // because the raw copy it replaces never demand-paged either.
    let ok = crate::process::user_access::copy_from_user_with(
        crate::process::user_access::as_user_bytes_mut(&mut words),
        stack,
        crate::process::user_access::Prefault::No,
    )
    .is_ok();
    CLONE_SNAP_STACK[tid].store(stack, Ordering::Release);
    CLONE_SNAP_FN[tid].store(if ok { words[0] } else { u64::MAX }, Ordering::Release);
    CLONE_SNAP_ARG[tid].store(if ok { words[1] } else { u64::MAX }, Ordering::Release);
    CLONE_SNAP_PARENT[tid].store(((parent_pid as u64) << 32) | (parent_tid as u64 & 0xFFFF_FFFF), Ordering::Release);
    CLONE_SNAP_TTBR0[tid].store(ttbr0, Ordering::Release);
}

/// The `clone_thread` hand-off recorded for slot `tid`, or `None` if this slot's
/// current occupant did not arrive through `clone_thread`.
///
/// `clone_thread` is the only writer and it writes before the slot is marked
/// READY, so a value read here belongs to the slot's current occupant unless the
/// slot has since been recycled to a non-clone thread — which `stack == 0`
/// (scrubbed on FREE) does not catch. Treat it as diagnostic, not as an
/// invariant: cross-check `parent_pid` against the faulting process's `tgid`.
pub fn clone_snapshot(tid: usize) -> Option<CloneSnapshot> {
    if tid >= crate::threading::MAX_THREADS { return None; }
    let stack = CLONE_SNAP_STACK[tid].load(Ordering::Acquire);
    if stack == 0 { return None; }
    let parent = CLONE_SNAP_PARENT[tid].load(Ordering::Acquire);
    Some(CloneSnapshot {
        stack,
        entry: CLONE_SNAP_FN[tid].load(Ordering::Acquire),
        arg: CLONE_SNAP_ARG[tid].load(Ordering::Acquire),
        parent_pid: (parent >> 32) as Pid,
        parent_tid: (parent & 0xFFFF_FFFF) as u32,
        ttbr0: CLONE_SNAP_TTBR0[tid].load(Ordering::Acquire),
    })
}

/// Re-read the `[entry, arg]` pair a snapshot points at, in the *current*
/// address space. Returns `None` if the stack page is no longer readable.
pub fn reread_clone_handoff(snap: &CloneSnapshot) -> Option<(u64, u64)> {
    let mut words = [0u64; 2];
    // As `record_clone_snapshot`: a re-read at thread start, never a prefault.
    crate::process::user_access::copy_from_user_with(
        crate::process::user_access::as_user_bytes_mut(&mut words),
        snap.stack,
        crate::process::user_access::Prefault::No,
    )
    .ok()?;
    Some(words.into())
}

/// [`clone_thread`]'s refusal when the caller's group is exiting: no new thread may join
/// a group whose leader is draining it. Glue maps it to `EAGAIN`; the caller is about to
/// leave anyway.
pub const GROUP_EXITING: &str = "clone_thread: thread group is exiting";

/// Clone a thread within the same process (CLONE_THREAD | CLONE_VM).
/// The child shares the parent's address space and file descriptors.
///
/// Returns the child's **TID** (kernel thread slot) — the same namespace as
/// `gettid()`, `tkill`, and every per-thread array. Not the child's PID: the
/// thread's process-table entry has its own id, and callers that need it must
/// resolve it through `THREAD_PID_MAP`.
///
/// `flags` is the raw clone(2) flag word. It is load-bearing: `parent_tid_ptr`
/// and `child_tid_ptr` are only written when the caller asked for them
/// (`CLONE_PARENT_SETTID` / `CLONE_CHILD_SETTID`) — see the tid-publication
/// block below for why writing an unrequested `child_tid_ptr` corrupts musl.
pub fn clone_thread(stack: u64, tls: u64, parent_tid_ptr: UserAddr, child_tid_ptr: UserAddr, flags: u64) -> Result<u32, &'static str> {
    let parent_tid_ptr = parent_tid_ptr.get();
    let child_tid_ptr = child_tid_ptr.get();
    // Serialize lifecycle against preemption under shared-kernel SMP — see
    // `process/lifecycle.rs`. CLONE_THREAD creates a new thread + Process and
    // registers it; the half-built child must not be observable by a peer core's
    // EL1 code (e.g. a signal-delivery scan) between allocate and mark-ready.
    let _lifecycle = LifecycleGuard::acquire();
    const CLONE_PARENT_SETTID: u64 = 0x0010_0000;
    const CLONE_CHILD_CLEARTID: u64 = 0x0020_0000;
    const CLONE_CHILD_SETTID: u64 = 0x0100_0000;
    const CLONE_SETTLS: u64 = 0x0008_0000;
    // Reject stack=0: a thread with SP=0 will immediately crash at a near-zero
    // address (e.g. FAR=0x28) when it tries to access stack variables.  This
    // happens when Go's vfork child leaks -ENOSYS into clone flags, causing
    // clone_thread to be entered with garbage arguments.
    if stack == 0 {
        return Err("clone_thread: stack must be non-zero");
    }
    if (runtime().is_memory_low)() {
        return Err("Kernel memory low, cannot clone thread");
    }
    // The thread's table slot, before anything is built: see `ProcessSlot`.
    let slot = table::reserve_process_slot().ok_or(table::PROCESS_TABLE_FULL)?;
    let parent = current_process_shared().ok_or("No current process")?;
    let parent_pid = parent.pid;
    let child_pid = allocate_pid();

    let parent_l0_phys = parent.address_space.ttbr0() & 0x0000_FFFF_FFFF_F000;
    // The owner's ASID, not a fresh one: the child runs under the parent's
    // `ttbr0` verbatim (`shared_ttbr0` below), ASID included, so the view takes
    // that ASID rather than holding a second it never runs under.
    let shared_as = mmu::UserAddressSpace::new_thread_view(
        parent_l0_phys as usize,
        (parent.address_space.ttbr0() >> 48) as u16,
    );
    mmu::as_trace(format_args!("[AS-NEW] pid={} l0=0x{:x} asid=0x{:x} via=clone parent={}\n",
        child_pid, parent_l0_phys, shared_as.asid(), parent_pid));
    // CLONE_VM: the child shares the parent's address space, so its kernel
    // context ttbr0 MUST be the parent's *actual* top-of-page-table physical
    // base. `get_saved_user_context(parent)` below reads the stale
    // `THREAD_CONTEXTS[parent].ttbr0`, which for a thread that activated a new
    // address space (execve/mmap) since its last context-switch-out can hold a
    // bogus value — loading that on the child's first switch froze the kernel
    // (user space unmapped → fault on ERET → silent hang). Capture the real,
    // canonical ttbr0 here, straight off the still-live address space, before
    // `shared_as` is moved into the child Process.
    let shared_ttbr0 = parent.address_space.ttbr0();

    let parent_tgid = parent.tgid; // inherit thread group leader
    let new_proc = Process::inherit_from(parent, InheritOverrides {
        pid: child_pid,
        tgid: parent_tgid, // same thread group as parent
        address_space: shared_as,
        process_info_phys: parent.process_info_phys.load(core::sync::atomic::Ordering::Relaxed),
        fds: parent.fds.clone(), // Arc::clone — shared fd table (CLONE_FILES)
        signal_actions: parent.signal_actions.clone(), // Shared table (Arc clone)
        creds: parent.creds.clone(), // shared: credentials are per-process
        // Only a CLONE_CHILD_CLEARTID caller gets the zero-and-wake at exit.
        clear_child_tid: if flags & CLONE_CHILD_CLEARTID != 0 { child_tid_ptr } else { 0 },
    })?;

    let parent_tid = crate::threading::current_thread_id();
    let parent_ctx = crate::threading::get_saved_user_context(parent_tid).ok_or("No saved context")?;

    // **No thread joins a group that is exiting.** Its leader is draining the group's threads
    // (counted off this table, `table::for_each_live_group_thread`) before the address space
    // is freed; a thread registered after the drain's last count would run in a freed space.
    // The drain marks the group first and counts after, and this check sits under the same
    // serialization as the register below, so every thread either is refused here or is
    // counted. Linux refuses the same way (`copy_process` on a pending fatal signal).
    if parent.signal_actions.group_exiting() {
        return Err(GROUP_EXITING);
    }

    let mut child_ctx = parent_ctx;
    child_ctx.set_child_return_zero();
    child_ctx.sp = stack;
    // Without `CLONE_SETTLS` the thread keeps the parent's TLS base, as on Linux,
    // and `tls` is not an argument at all. Go's runtime passes no `CLONE_SETTLS`
    // and sets its TLS itself in the child
    // (`userspace/probes/forktest/c_stress/cloneflags.c`).
    if flags & CLONE_SETTLS != 0 {
        child_ctx.set_tls_base(tls);
    }
    child_ctx.set_unprivileged_entry();
    // Override the (possibly stale) inherited root with the live, canonical
    // shared address-space one — see the comment where `shared_ttbr0` is captured.
    child_ctx.set_address_space_root(shared_ttbr0);

    // The shared publish tail, with `clone_thread`'s two documented opt-outs
    // (`ForceDisabled` sigaltstack, `ThreadGroupMember` reaping — see those
    // variants' docs for the Go-M-thread and git-sideband regressions they encode)
    // and its three extra steps in `before_ready`, which runs after the process is
    // registered and before the child can execute an instruction.
    let tid = spawn_child_thread_and_publish(
        new_proc,
        slot,
        &child_ctx,
        parent_tid,
        ChildSigaltstack::ForceDisabled,
        ChildReaping::ThreadGroupMember,
        |tid| {
            // Snapshot musl's `[entry, arg]` pair while we are still in the parent's
            // address space — the thread-spawn SIGSEGV diagnostic; see
            // `record_clone_snapshot` and docs/archive/THREAD_SPAWN_SEGV_INVESTIGATION.md.
            record_clone_snapshot(tid, stack, parent_pid, parent_tid, shared_ttbr0);

            // Publish the child's TID — but ONLY where the caller asked for it.
            //
            // Linux keeps three tid flags strictly separate, and the difference is
            // load-bearing for musl:
            //   CLONE_PARENT_SETTID  write child tid to `parent_tid_ptr` at clone
            //   CLONE_CHILD_SETTID   write child tid to `child_tid_ptr`  at clone
            //   CLONE_CHILD_CLEARTID write *zero* to `child_tid_ptr` at **exit**, + futex wake
            //
            // Akuma used to write `child_tid_ptr` unconditionally, i.e. it treated
            // CLEARTID as if it also implied SETTID. musl's `pthread_create` passes
            // CLEARTID *without* SETTID, and the pointer it passes is
            // `&__thread_list_lock` — a global mutex word, not a tid slot. So every
            // thread spawn stamped the new thread's own tid into the thread-list lock.
            //
            // That is worse than garbage, because of musl's `__tl_lock`:
            //     int val = __thread_list_lock;
            //     if (val == tid) { tl_lock_count++; return; }   // "already mine"
            // The value we wrote is *exactly* the child's tid, so the child's very
            // first `__tl_lock()` — the one at the top of `__pthread_exit` — took the
            // recursive fast path and returned **without the lock**, while the parent
            // still held it and was mid-way through linking the child into the thread
            // list. The child then ran the unlink against `self->prev == NULL`:
            //     ldp x0, x1, [x19, #8]   ;  str x0, [x1, #8]
            // and died writing to address 0x8. Second-order damage: the bogus
            // `tl_lock_count++` is never undone, so the parent's `__tl_unlock` only
            // decrements the count and never releases — every later pthread operation
            // in that process blocks forever. Repro:
            // userspace/probes/forktest/c_stress/spawnalias.c;
            // diagnosis in docs/archive/THREAD_SPAWN_SEGV_INVESTIGATION.md.
            //
            // Go's `newosproc` passes 0 for both pointers, so it is unaffected either way.
            //
            // This MUST be the kernel thread slot `tid`, not `child_pid`. The slot is
            // Akuma's thread-id namespace: `gettid()` returns `current_thread_id()`, and
            // every per-thread array — pending signals, signal masks, sigaltstacks,
            // wakers — is indexed by it. `child_pid` is a *process-table* id from a
            // different counter, and the two only coincide by accident.
            //
            // Publishing `child_pid` here made musl cache the wrong value in
            // `pthread_self()->tid`, so every later `tkill(self->tid, …)` addressed an
            // unrelated slot: `abort()` on a spawned thread pended SIGABRT on some other
            // process's thread (observed landing on sshd, which then spun forever with a
            // stuck pending signal) while the aborting thread saw nothing and fell
            // through to musl's `a_crash()`. Repro: userspace/probes/forktest/c_stress/abortsig.c.
            //
            // `write_current_user_val` is a single aligned EL1 `str` behind an
            // AP-writable page check — deliberately NOT the fault-handler
            // `copy_to_user_safe`, whose byte-by-byte `strb` loop silently
            // returned EFAULT on some pages here, leaving `mp.procid=0` and
            // crashing the Go runtime. The bits-32+ guard in `sys_clone_pidfd`
            // already guarantees this is a legitimate CLONE_THREAD|CLONE_VM
            // request with writable pages; the check only downgrades a would-be
            // EL1 fault to a skipped write.
            // With `linux-tid` the published id is the child's pid instead (`user_tid`).
            let child_tid = user_tid::of(tid, child_pid);
            let mut set_tid = |ptr: u64, which: &str| {
                if ptr != 0 && !(runtime().write_user_tid)(ptr as usize, child_tid) {
                    crate::safe_print!(128,
                        "[clone_thread] {} set_tid write to {:#x} skipped — page not writable\n",
                        which, ptr);
                }
            };
            if flags & CLONE_PARENT_SETTID != 0 {
                set_tid(parent_tid_ptr, "CLONE_PARENT_SETTID");
            }
            if flags & CLONE_CHILD_SETTID != 0 {
                set_tid(child_tid_ptr, "CLONE_CHILD_SETTID");
            }
        },
    )?;

    if config().syscall_debug_info_enabled {
        log::debug!("[syscall] clone_thread: PID {} -> thread PID {} (tid {})", parent_pid, child_pid, tid);
    }

    // Linux returns the child's TID from clone(2), and it must agree with what
    // `gettid()` and CLONE_PARENT_SETTID report — see the TID note above.
    Ok(user_tid::of(tid, child_pid))
}

/// Allocate a new unique PID (uses the same global counter as Process::from_elf)
pub fn allocate_pid() -> Pid {
    NEXT_PID.fetch_add(1, Ordering::SeqCst)
}

/// Raise the pid counter so the next [`allocate_pid`] is at least `floor` —
/// for a kernel whose init process does **not** get its pid from this counter.
///
/// AArch64 does not call this: its init is allocated here like everything else,
/// so pid 1 is init's because it was the first allocation. amd64's init is pid
/// 1 by *convention* (`usermode::current_pid` answers 1 for the boot task,
/// which is registered without drawing from a counter), so an unreserved
/// counter starting at 1 hands the first real process init's own pid.
///
/// **That is not hypothetical and it is not a small bug.** Since 5b both
/// kernels register into one process table, and until 2026-09-11 amd64 minted
/// pids from a *second* counter of its own starting at 2 — so nothing collided
/// only because the shared counter was never used on that target. The first
/// call that used it (`clone_thread`'s internal `allocate_pid`) drew **1**,
/// `thread_pid_map_insert` pointed the new thread at init, and
/// `entry_point_trampoline` ran init's `Process`: the thread entered ring 3 at
/// init's `context.pc`, which is `0`. Loud, but only because `pc = 0` faults —
/// a collision with any *other* live pid would have run the wrong program
/// silently.
///
/// Idempotent and monotonic: it never lowers the counter, so calling it after
/// pids have been handed out cannot re-issue one.
pub fn reserve_pid_floor(floor: Pid) {
    let _ = NEXT_PID.try_update(Ordering::SeqCst, Ordering::SeqCst, |cur| {
        (cur < floor).then_some(floor)
    });
}

/// Trampoline for new process threads
/// Called by threading::spawn_user_thread
/// Which process owns thread slot `tid` — `THREAD_PID_MAP` first, table scan second.
///
/// The `p.thread_id == Some(tid)` scan is the historical path and is not safe on its
/// own. `thread_id` is a *recorded* slot number that several teardown paths
/// deliberately leave set (`kill_thread_group` PHASE 2 says so in as many words), and
/// [`table::find_process`] returns the **first ACTIVE slot** that matches — so a stale
/// process at a lower slot index wins. A thread that resolves to that process then
/// runs it: [`Process::run`] activates *its* address space and erets to *its*
/// `Process.context`, which `replace_image` left as `UserContext::new(entry, sp)`,
/// i.e. the image's entry point. For a dynamically linked stale process that entry
/// point is ld-musl's `_dlstart`, so the thread re-runs musl's RELR `*slot += base`
/// loop over an interpreter data page that address space already relocated — one
/// `+= base` per occurrence on one physical word, then an indirect branch through it.
/// That is the `N × INTERP_BASE + 0x6c964` class, and its live signature is exactly
/// this disagreement: `ttbr0_live` (the stale process's, because `run()` activated it)
/// != `ttbr0_proc` (`THREAD_PID_MAP`'s). See
/// `docs/archive/THREAD_SPAWN_SEGV_INVESTIGATION.md` §2h.
///
/// `THREAD_PID_MAP` is authoritative: `fork_process`, `vfork_process`, `clone_thread`
/// and both `spawn` paths publish it before the child can be scheduled, and
/// `current_process_shared` already trusts it. A *missing* entry is not evidence of
/// anything, so the scan stays as the fallback; a *disagreeing* entry is, and is
/// logged.
pub fn resolve_thread_process(tid: usize) -> Option<Pid> {
    let map_pid = table::pid_for_thread(tid);
    let scan_pid = table::find_process(|p| {
        if p.thread_id.get() == Some(tid) { Some(p.pid) } else { None }
    });
    if let (Some(m), Some(s)) = (map_pid, scan_pid)
        && m != s
    {
        // Bounded: the map is authoritative and the disagreement is benign (teardown leaves `thread_id`
        // set on purpose), but a big build produces one per thread start, and on a serial console that is
        // minutes of output. The first reports name the class; the tally is `TRAMP_MISMATCH_TOTAL`.
        let n = TRAMP_MISMATCH_TOTAL.fetch_add(1, Ordering::Relaxed);
        if n < TRAMP_MISMATCH_REPORTS {
            crate::safe_print!(128,
                "[TRAMP-MISMATCH] tid={} THREAD_PID_MAP={} but table scan found {} — using {}\n",
                tid, m, s, m);
            if n + 1 == TRAMP_MISMATCH_REPORTS {
                crate::safe_print!(96, "[TRAMP-MISMATCH] further reports suppressed (tally: TRAMP_MISMATCH_TOTAL)\n");
            }
        }
    }
    map_pid.or(scan_pid)
}

/// Disagreements between `THREAD_PID_MAP` and the table scan seen by [`resolve_thread_process`], and how
/// many are printed.
static TRAMP_MISMATCH_TOTAL: AtomicU64 = AtomicU64::new(0);
const TRAMP_MISMATCH_REPORTS: u64 = 16;

/// How many [`entry_point_trampoline`] bail-outs have been reported, and the
/// ceiling on reports. Bounded because the failure that produces one tends to
/// produce many, and a console storm is how a kernel loses the line that
/// mattered — the same discipline `[ORPHAN-KILL]` follows above.
static TRAMP_BAIL_REPORTS: AtomicU64 = AtomicU64::new(0);

/// Total bail-outs, by reason, for a caller that wants the tally after the
/// report ceiling has been reached.
static TRAMP_BAILS_TOTAL: AtomicU64 = AtomicU64::new(0);

/// Say that thread `tid` was spawned and abandoned before it ran, and why.
fn tramp_bail_report(tid: usize, why: &str) {
    TRAMP_BAILS_TOTAL.fetch_add(1, Ordering::Relaxed);
    if TRAMP_BAIL_REPORTS.fetch_add(1, Ordering::Relaxed) < 64 {
        crate::safe_print!(160,
            "[TRAMP-BAIL] tid={} reason={} pid={:?} — thread abandoned before its \
first instruction\n",
            tid, why, table::pid_for_thread(tid));
    }
}

/// How many threads [`entry_point_trampoline`] has abandoned before their first
/// user instruction. `0` is the healthy value; anything else is a spawn that
/// was paid for and thrown away, and for the `pre-terminated` reason it is also
/// a process left with no thread.
#[must_use]
pub fn trampoline_bail_count() -> u64 {
    TRAMP_BAILS_TOTAL.load(Ordering::Relaxed)
}

pub extern "C" fn entry_point_trampoline() -> ! {
    let tid = crate::threading::current_thread_id();
    if lifecycle_trace_on() {
        crate::safe_print!(64, "[FORK-DBG] trampoline ENTRY tid={}\n", tid);
    }
    // `active_process_ref` → a safe `&'static Process`. Same lifetime basis as
    // `lookup_process_shared` (akuma-slot-table's deferred-reclaim contract):
    // this is the trampoline's own just-spawned process, which cannot be freed
    // before its first run.
    let proc = resolve_thread_process(tid).and_then(table::active_process_ref);

    if proc.is_none() || crate::threading::is_thread_terminated(tid) {
        // Loud, and both reasons named. This branch abandons a thread that was
        // spawned and never ran a user instruction, and — for the
        // `is_thread_terminated` half — it leaves the *process* registered and
        // ACTIVE with no live thread: unschedulable, unable to exit, never
        // reaped, and its parent's `wait4` blocked on it forever. That is the
        // orphan shape three separate investigations have landed on
        // (`GRACE_EXPIRED_HARD_KILL_ORPHANS.md`,
        // `J4_TWO_FAILURES_BEHIND_ORPHANS.md`,
        // `AKUMA_AMD64_SELFHOST_BUILD_SLOWNESS.md` §12) and until now it was
        // reported by a `log::debug!` on one of the two paths and by nothing at
        // all on the other. A silent bail here reads downstream as "the
        // scheduler never picked it", which is a different bug.
        tramp_bail_report(tid, if proc.is_none() { "no-process" } else { "pre-terminated" });
        crate::threading::mark_current_terminated();
        loop { crate::threading::yield_now(); }
    }
    let proc = proc.unwrap();

    // SIGURG guard: Clear any pending SIGURG if sigaltstack isn't configured.
    // Go's runtime sends SIGURG to newly created M-threads for goroutine preemption,
    // but the thread hasn't finished mstart1 initialization yet (sigaltstack not set).
    // Unlike syscall return paths, this is the first entry to userspace for a new
    // thread, so we handle it here before calling run().
    let (alt_sp, _, _) = crate::threading::get_sigaltstack(tid);
    if lifecycle_trace_on() {
        crate::safe_print!(96, "[TRAMP] tid={} alt_sp={:#x}\n", tid, alt_sp);
    }
    if alt_sp == 0 {
        // Thread's sigaltstack not configured - it's not ready for signal handling.
        // Any SIGURG pended now would corrupt Go's M-thread state.
        // Clear SIGURG (signal 23) if pending - it will be re-sent by Go later.
        let pending = crate::threading::peek_pending_signal(tid);
        if pending == 23 {
            lifecycle_trace("[TRAMP] clearing pending SIGURG\n");
            crate::threading::clear_pending_signal(tid, 23);
        }
    }
    
    if proc.exited.load(Ordering::Relaxed) {
        // Benign compared with the two above — the process really is finished,
        // so nothing is waiting on this thread — but silent all the same, and a
        // spawn that lands here is still a spawn whose cost was paid for
        // nothing. Counted so its rate can be compared against the other two.
        tramp_bail_report(tid, "process-exited");
        crate::threading::mark_current_terminated();
        loop { crate::threading::yield_now(); }
    }
    proc.run()
}




#[cfg(test)]
mod fork_copy_math_tests {
    //! Host tests for [`fork_code_start`] and [`fork_page_count_for_len`] — the
    //! pure arithmetic behind `fork_process`'s copy range.
    //!
    //! These four `code_start` cases were **boot** tests in `crates/akuma-kernel-tests-aarch64/src/process_tests.rs`
    //! (`test_fork_code_start_*`, `test_fork_brk_len_no_underflow_go_binary`) that
    //! exercised a `fork_code_start` helper defined *in the test file* — a mirror
    //! of the production expression, so they could not fail when production
    //! drifted, and they cost a 60 s VM boot to check integer comparisons. Moved
    //! here against the real function: `docs/archive/TRIM_FAT_EMBARASSING_DUPLICATIONS.md` §5.11.
    use super::*;

    /// The Go AArch64 layout this floor exists for. `forktest_parent` has
    /// `code_end = brk = 0x229000`, and the pre-fix `0x400000` made
    /// `brk > code_start` false, so no code page was shared and the child
    /// SIGSEGV'd on its own text at `0xa4600`.
    const GO_CODE_END: usize = 0x229000;
    const GO_CRASH_VA: usize = 0xa4600;

    #[test]
    fn go_binary_scans_from_page_size_and_covers_the_crash_va() {
        let code_start = fork_code_start(GO_CODE_END);
        assert_eq!(code_start, mmu::PAGE_SIZE, "Go layout must scan from PAGE_SIZE");
        assert!(
            GO_CRASH_VA >= code_start && GO_CRASH_VA < GO_CODE_END,
            "the observed crash VA must fall inside the scanned range"
        );
        // Documents why the old 0x400000 floor skipped this binary entirely.
        const { assert!(GO_CODE_END <= 0x400000, "the regression only bites below 4 MB"); }
    }

    /// `fork_process` guards the code+brk share with `if parent.brk > code_start`,
    /// so the floor must leave that true for a Go binary or the share is skipped.
    #[test]
    fn go_binary_brk_exceeds_code_start_so_the_share_proceeds() {
        assert!(GO_CODE_END > fork_code_start(GO_CODE_END));
    }

    /// The resulting `brk_len` must be non-zero and must not underflow — the
    /// subtraction is `parent.brk - code_start`.
    #[test]
    fn go_binary_brk_len_is_nonzero_and_does_not_underflow() {
        let code_start = fork_code_start(GO_CODE_END);
        let brk_len = GO_CODE_END - code_start;
        assert_eq!(brk_len, 0x229000 - mmu::PAGE_SIZE);
        assert!(brk_len > 0);
        // The old floor would have underflowed this subtraction had it not been
        // guarded by `brk > code_start`.
        const { assert!(GO_CODE_END <= 0x400000); }
    }

    /// Ordinary musl/TCC static binaries and large PIE binaries must be
    /// unaffected by the Go floor.
    #[test]
    fn standard_and_large_binaries_keep_their_floors() {
        assert_eq!(fork_code_start(0x405000), 0x400000, "typical musl static");
        assert_eq!(fork_code_start(0x2000_0000), 0x1000_0000, "large PIE");
    }

    /// The three branches are selected on `code_end`, so pin the exact boundaries
    /// — an off-by-one either way silently changes which binaries share code.
    #[test]
    fn floor_boundaries_are_exact() {
        assert_eq!(fork_code_start(0x400000 - 1), mmu::PAGE_SIZE);
        assert_eq!(fork_code_start(0x400000), 0x400000);
        assert_eq!(fork_code_start(0x1000_0000 - 1), 0x400000);
        assert_eq!(fork_code_start(0x1000_0000), 0x1000_0000);
    }

    /// A zero `code_end` (no image recorded) must still yield a usable floor
    /// rather than 0 — scanning from VA 0 would walk the process-info page.
    #[test]
    fn zero_code_end_still_yields_a_nonzero_floor() {
        assert_eq!(fork_code_start(0), mmu::PAGE_SIZE);
    }

    /// `fork_page_count_for_len` rounds up, and must report `None` rather than
    /// wrapping — a wrapped count loops the copy forever.
    #[test]
    fn page_count_rounds_up_and_refuses_to_wrap() {
        assert_eq!(fork_page_count_for_len(0), Some(0));
        assert_eq!(fork_page_count_for_len(1), Some(1));
        assert_eq!(fork_page_count_for_len(mmu::PAGE_SIZE), Some(1));
        assert_eq!(fork_page_count_for_len(mmu::PAGE_SIZE + 1), Some(2));
        assert_eq!(fork_page_count_for_len(usize::MAX), None);
    }

    /// The brk cap is expressed in pages, so the page count for a 32 GiB span has
    /// to line up with `MAX_FORK_BRK_COPY_PAGES` — the ordering check the boot
    /// suite used to make.
    #[test]
    fn brk_cap_matches_a_32gib_span_in_pages() {
        const GIB: usize = 1024 * 1024 * 1024;
        let pages_32g = fork_page_count_for_len(32 * GIB);
        assert_eq!(pages_32g, Some(MAX_FORK_BRK_COPY_PAGES));
        assert_eq!(MAX_FORK_BRK_COPY_PAGES, 8 * 1024 * 1024);
        assert!(
            fork_page_count_for_len(32 * GIB + 1).is_some_and(|p| p > MAX_FORK_BRK_COPY_PAGES),
            "one byte past the cap must exceed it, so the cap can actually reject"
        );
    }
}

#[cfg(test)]
mod grace_kill_tests {
    //! Regression tests for the grace-expired hard kill in [`kill_thread_group`].
    //!
    //! The bug: when the 2 s grace expired, PHASE 1 terminated *every* recorded
    //! sibling tid unconditionally. Two thirds of those were not stragglers at all,
    //! and any whose slot had been recycled during the window killed an unrelated
    //! process's thread — leaving that process registered with no thread, so it could
    //! never exit and its parent's `wait4` never returned. Reproduced in-VM as
    //! `[TERM] ... pending_kill=false at=process/mod.rs` followed by a permanent
    //! `[PROC-ORPHAN]` in cargo's thread group.
    //!
    //! Both halves matter: the naive fix (never force anything) would reinstate the
    //! hang the grace path exists to break, so a real straggler on its own slot must
    //! still be terminated.
    use super::*;
    use crate::process::table::THREAD_PID_MAP;
    use crate::threading::{request_thread_kill, take_kill_request_via_tid};

    /// Slots well clear of the low ids the other host tests drive, so parallel
    /// `cargo test` execution can't have two tests arming the same flag.
    const OWN_TID: usize = 121;
    const STOLEN_TID: usize = 122;
    const QUIET_TID: usize = 123;

    fn map_insert(tid: usize, pid: Pid) {
        with_irqs_disabled(|| { THREAD_PID_MAP.lock().insert(tid, pid); });
    }
    fn map_remove(tid: usize) {
        with_irqs_disabled(|| { THREAD_PID_MAP.lock().remove(&tid); });
    }

    #[test]
    fn grace_kill_forces_a_real_straggler_but_spares_recycled_and_quiet_slots() {
        let sib_pid: Pid = 63_200;
        let unrelated_pid: Pid = 63_201;

        // 1. A genuine straggler: request still pending, slot still ours.
        map_insert(OWN_TID, sib_pid);
        request_thread_kill(OWN_TID);

        // 2. Recycled: the request is still armed on the slot, but THREAD_PID_MAP
        //    proves the slot now belongs to an unrelated process. This is the shape
        //    that killed an innocent thread and stranded its process.
        map_insert(STOLEN_TID, unrelated_pid);
        request_thread_kill(STOLEN_TID);

        // 3. Not a straggler: still ours, but the request was already consumed.
        map_insert(QUIET_TID, sib_pid);

        let forced = grace_kill_should_terminate(sib_pid, OWN_TID);
        let spared_recycled = !grace_kill_should_terminate(sib_pid, STOLEN_TID);
        // Still ours, request already consumed, still alive after the 2 s grace.
        // This must ALSO be forced — see below.
        let forced_quiet = grace_kill_should_terminate(sib_pid, QUIET_TID);

        // Cleanup before asserting, so a failure doesn't poison sibling tests.
        take_kill_request_via_tid(OWN_TID);
        take_kill_request_via_tid(STOLEN_TID);
        map_remove(OWN_TID);
        map_remove(STOLEN_TID);
        map_remove(QUIET_TID);

        assert!(forced,
            "a straggler that still owns its slot must be hard-terminated — without \
             this the grace path cannot break the hang it exists for");
        assert!(spared_recycled,
            "a slot recycled to an unrelated process must NOT be terminated: that kills \
             its thread and strands the process with no thread at all");
        // This assertion used to read the other way — "a sibling with no pending kill
        // request is not a straggler and must be left to self-terminate at its own
        // boundary". That rationale holds only if the thread will *reach* a boundary.
        // The request is consumed at the EL1→EL0 return, and a thread parked in an
        // untimed FUTEX_WAIT never gets there: it is woken, re-checks its futex, and
        // re-parks. After the 2 s grace, "still ours, still alive, flag gone" is not
        // evidence of an orderly exit in progress — it is the hang itself, observed as
        // a normal rustc exit whose sibling was still parked 557 s later.
        assert!(forced_quiet,
            "a sibling that still owns its slot must be terminated even with no pending \
             request: the flag is consumed at the EL0 boundary an untimed FUTEX_WAIT \
             never reaches, so sparing it leaves the thread parked forever and its \
             parent's wait4 blocked");
    }
}

/// A minimal [`Process`] for exercising process logic without loading an ELF.
///
/// Lives here, in the crate that owns `Process`, rather than in the boot suite
/// that grew it. It moved on 2026-09-01 for a structural reason: `src/syscall/`
/// reached `crate::process_tests::make_test_process` from four of its own
/// `cfg(kernel_tests)` blocks, and `crates/akuma-kernel-tests-aarch64/src/process_tests.rs` reaches 352 symbols
/// back into `src/syscall/` — a cycle that blocked `src/syscall/` from becoming
/// a crate (`docs/archive/SRC_SYSCALL_EXTRACTION.md`, Blocker 2). It was a
/// 43-line function with **zero** `crate::` references, so it simply belonged
/// one level down.
///
/// Unconditional rather than feature-gated: it is a `pub fn` in a library, so it
/// is not dead code in a `no-tests` build, and LTO drops it when nothing calls
/// it. Measured — `extreme-size` did not move.
/// The page-rounded tops of a requested and a current program break, or `None` if either rounding would wrap.
fn brk_tops(new_brk: usize, old: usize) -> Option<(usize, usize)> {
    Some((akuma_primitives::page_ceil(new_brk)?, akuma_primitives::page_ceil(old)?))
}

#[cfg(test)]
mod brk_tests {
    use super::brk_tops;

    #[test]
    fn a_break_near_the_top_of_the_space_is_refused_not_read_as_a_shrink() {
        assert_eq!(brk_tops(0x1000_0001, 0x1000_0000), Some((0x1000_1000, 0x1000_0000)));
        assert_eq!(brk_tops(usize::MAX - 5, 0x1000_0000), None);
        assert_eq!(brk_tops(usize::MAX, 0x1000_0000), None);
        assert_eq!(brk_tops(0x1000_0000, usize::MAX), None);
    }
}

pub fn make_test_process(pid: u32) -> alloc::boxed::Box<Process> {
    use {Process, ProcessMemory, SharedFdTable, SharedSignalTable, ProcessSyscallStats};
    use crate::mmu::UserAddressSpace;
    use spinning_top::Spinlock;
    use alloc::sync::Arc;
    use alloc::string::ToString;
    use alloc::vec::Vec;

    let addr_space = UserAddressSpace::new().unwrap();
    let mem = ProcessMemory::new(0x1000_0000, 0x80_0000_0000, 0x80_0010_0000, 0x2000_0000);
    
    alloc::boxed::Box::new(Process {
        pid, pgid: PidCell::new(pid), tgid: pid,
        state: AtomicProcessState::new(ProcessState::Ready),
        #[cfg(feature = "procfs-diag")]
        auxv: Spinlock::new(None),
        address_space: ProcAddressSpace::new(addr_space),
        image: Spinlock::new(ProcessImage {
            name: "test".to_string(),
            exe: "test".to_string(),
            text: akuma_primitives::TextPin::none(),
            args: Vec::new(),
            context: UserContext::new(0, 0),
        }),
        parent_pid: PidCell::new(0), brk: AtomicUsize::new(0x1000_0000), initial_brk: AtomicUsize::new(0x1000_0000),
        entry_point: AtomicUsize::new(0), memory: mem, process_info_phys: AtomicUsize::new(0),
        cwd: StrCell::new("/".to_string()),
        root: StrCell::new("/".to_string()),
        stdin: Arc::new(Spinlock::new(StdioBuffer::new())),
        stdout: Arc::new(Spinlock::new(StdioBuffer::new())),
        exited: AtomicBool::new(false), exit_code: AtomicI32::new(0),
        dynamic_page_tables: Vec::new(), mmap_regions: AssistedSpinlock::new(Vec::new()),
        fds: Arc::new(SharedFdTable::new()),
        fault_mutex: Spinlock::new(alloc::collections::BTreeMap::new()),
        thread_id: OptTidCell::new(None), spawner_pid: None, ctty: AtomicU32::new(0), pdeathsig: AtomicU32::new(0),
        terminal_state: Arc::new(Spinlock::new(akuma_tty::TerminalState::default())),
        box_id: 0, namespace: akuma_isolation::global_namespace(),
        creds: Arc::new(SharedCreds::new(Creds::ROOT)),
        seccomp: Seccomp::default(),
        channel: ChannelCell::new(None), delegate_pid: OptPidCell::new(None), grabbed_by: OptPidCell::new(None), clear_child_tid: AtomicU64::new(0),
        robust_list_head: U64Cell::new(0), robust_list_len: UsizeCell::new(0),
        signal_actions: Arc::new(SharedSignalTable::new()),
        signal_mask: 0,
        sigaltstack_sp: AtomicU64::new(0), sigaltstack_flags: AtomicI32::new(2), sigaltstack_size: AtomicU64::new(0),
        start_time_us: 0,
        current_syscall: core::sync::atomic::AtomicU64::new(!0),
        last_syscall: core::sync::atomic::AtomicU64::new(0),
        syscall_stats: ProcessSyscallStats::new(),
    })
}
