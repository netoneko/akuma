//! The **machine half** of the scheduler on amd64.
//!
//! Stage E built a whole scheduler here — task table, states, context switch,
//! picker, park/wake. As of 2026-09-07 it does not have one: `akuma-threading`
//! is the scheduler, on both architectures, and what is left in this file is
//! everything that scheduler is not allowed to know.
//!
//! # What moved, and why it is not a rewrite
//!
//! `docs/archive/AKUMA_SELF_HOSTING_AMD64.md` calls this A1, and it is the
//! trunk the rest of the amd64 self-hosting tree hangs off. The argument for it
//! is not tidiness — it is that this file had grown a **second, weaker copy** of
//! a state machine `akuma-threading` already had, hardened by two years of
//! AArch64 incidents:
//!
//! | this file had | the crate has | the difference |
//! |---|---|---|
//! | `State::Blocked` | `thread_state::WAITING` | — |
//! | `Task::wake_pending` | `WOKEN_STATES` | — |
//! | `Task::wake_at_us` | `WAKE_TIMES` | — |
//! | `wake(slot)` | [`ThreadWaker`]/[`WakeHandle`] | **slot generations**: a wake held across a slot's death is *refused*, not spent on the next occupant |
//! | `state = Runnable` on wake | a `WAITING → READY` **CAS** | a plain store overwrites a concurrent `TERMINATED`, resurrecting a killed thread onto freed page tables |
//!
//! The last two rows are the whole argument. Both are real, documented AArch64
//! failures (`ThreadWaker::wake`'s own comment; `docs/archive/THREAD_STATES_
//! CHECKSTORE_RACES.md`), both are silent, and this file's version had neither
//! defence. Keeping two implementations meant the target most likely to hit
//! them — the one aiming at `cargo -j4` — was running the version that had
//! never been debugged.
//!
//! # The seam
//!
//! The crate schedules; this file performs. Everything the scheduler cannot
//! know about is registered once as [`akuma_threading::ArchHooks`] and lives
//! in [`Machine`], a per-slot side table indexed by the crate's own thread id:
//!
//! - `CR3`, and the rule that a kernel thread runs in [`KERNEL_ROOT`];
//! - the ring-3 trap stack the TSS points at;
//! - `IA32_FS_BASE`/`IA32_GS_BASE`, userspace's TLS;
//! - the `fxsave` area, because the kernel is soft-float and a thread's SSE
//!   registers would otherwise follow whichever core it last ran on;
//! - the Big Kernel Lock's recursion depth, which is per-thread while the lock
//!   itself stays with the core across a switch;
//! - which slot each core is running, and which slot idles it.
//!
//! That list is the same shape as the seams table in
//! `docs/archive/AKUMA_SELF_HOSTING_AMD64.md` § "What stays different forever":
//! not work items, pinned differences.
//!
//! # What did **not** move
//!
//! Preemption. [`preempt_if_needed`] still runs from this target's own timer
//! vector. It switches ring 3 and the idle loop. With `ring0-preempt` it also
//! switches kernel code outside the BKL, under the shared `el1_preemptible`
//! gate. Without that feature ring 0 runs with `IF` clear (syscalls via
//! `IA32_FMASK`), so a tick never lands there
//! (`docs/archive/AMD64_RING0_PREEMPTION.md`).

#[cfg(not(feature = "no-tests"))]
use akuma_selftest::Suite;
use akuma_threading as threading;

// The scheduler itself does not touch the LAPIC — the timer is started and
// stopped around `smoke_test`/`block_smoke_test` by `boot::self_tests`, and
// only those two reach it from here.
#[cfg(not(feature = "no-tests"))]
use crate::lapic;
use crate::paging;
use crate::serial;
use crate::smp::{self, NO_CPU};
use crate::usermode::UserCtx;
// The shared ring-3 register file. `akuma-exec-core` rather than `akuma-exec`
// because that is where the type lives and this file needs nothing else from
// the bigger crate; the two paths name one struct.
use akuma_exec_core::process::UserContext;
use akuma_primitives::cell::BorrowCell;
use core::sync::atomic::{AtomicU32, AtomicU64, Ordering};

/// Per-thread kernel stack: a heap block with an unmapped page below it ([`guarded_stack`]).
pub const STACK_SIZE: usize = 32 * 1024;

/// Maximum threads, including the boot thread in slot 0.
///
/// **Not a constant of this file any more.** It is
/// `akuma_primitives::preempt::MAX_THREADS`, which carries an `x86_64` arm of
/// 512 for exactly this target's reason: on the bare-metal reference box a real
/// session runs dozens of commands, every command is a slot and `fork` takes a
/// second, so the old 96 was a few minutes of work before `spawn` returned
/// `None` and the shell reported `Out of memory` with 1.5 GB free.
///
/// Re-exported under the old name so the ~dozen call sites outside this module
/// did not move, and so the two can never disagree — they were independent
/// literals once, on the AArch64 side, and raising only one silently did
/// nothing.
pub const MAX_TASKS: usize = akuma_primitives::preempt::MAX_THREADS;

/// The FP state of one thread and the instructions that move it: `akuma-sched-amd64`'s.
pub use akuma_sched_amd64::{FxArea, fpu_reset_live, fpu_restore_live, fpu_save_live};

/// The per-slot machine record: `akuma-sched-amd64`'s, over this kernel's `UserCtx`.
type Machine = akuma_sched_amd64::Machine<UserCtx>;

/// The machine table, indexed by crate thread slot. Every writer is kernel code, kernel code holds
/// the BKL, and a switch keeps it held, so the table sees one core at a time.
/// Each slot's entry function at spawn, for naming a kernel thread in diagnostics.
static ENTRY_OF: [core::sync::atomic::AtomicUsize; MAX_TASKS] =
    [const { core::sync::atomic::AtomicUsize::new(0) }; MAX_TASKS];

/// Slot `slot`'s entry function address at spawn (0: unknown).
#[must_use]
pub fn entry_of(slot: usize) -> usize {
    ENTRY_OF.get(slot).map_or(0, |e| e.load(Ordering::Relaxed))
}

static MACHINE: [Machine; MAX_TASKS] = [const { Machine::new(UserCtx::new()) }; MAX_TASKS];

/// Page-frame bits of a page-table root, matching what `akuma-mmu` records in
/// its freed-L0 ring. `CR3`'s low 12 bits are flags (`PWT`/`PCD`) and the top
/// bits are reserved, so a root has to be reduced to the frame before it can be
/// compared against that ring.
const L0_BASE_MASK: u64 = 0x0000_FFFF_FFFF_F000;

/// The kernel's own page-table root, captured at [`init`].
///
/// A thread with `space_root == 0` runs in this. Recorded rather than re-read
/// from `CR3` at switch time, because by then `CR3` holds whatever the
/// *outgoing* thread was using.
static KERNEL_ROOT: AtomicU64 = AtomicU64::new(0);

/// The kernel's page-table root. What every core other than the one that built
/// it needs in order to leave its boot tables.
#[must_use]
pub fn kernel_root() -> u64 {
    KERNEL_ROOT.load(Ordering::Relaxed)
}

fn current() -> usize {
    smp::current_task()
}

/// Kernel stacks whose guard page could not be unmapped (0 is the expected value).
static UNGUARDED: AtomicU64 = AtomicU64::new(0);

/// Kernel stacks running without a guard page: only their canary would notice an overflow.
#[must_use]
pub fn unguarded_stacks() -> u64 {
    UNGUARDED.load(Ordering::Relaxed)
}

/// One zeroed kernel stack of `size` bytes that lives forever, with the page below it unmapped:
/// an overflow is a `#PF` on that page, which cannot push its own frame there, so a `#DF` on the
/// core's interrupt stack, which reports it (`idt::double_fault`).
#[must_use]
pub fn guarded_stack(size: usize) -> &'static [AtomicU64] {
    let (guard, stack) = akuma_sched_amd64::leak_guarded(size);
    if paging::guard_page(guard).is_err() {
        // The stack works without it, as every stack did before; the count says so.
        UNGUARDED.fetch_add(1, Ordering::Relaxed);
    }
    stack
}

/// Every kernel stack made so far has an unmapped page directly below it, and is itself mapped.
#[cfg(not(feature = "no-tests"))]
pub fn stack_guard_smoke_test(t: &mut Suite) {
    let stack = guarded_stack(STACK_SIZE);
    let base = stack.as_ptr() as usize;
    t.check("stack guard: the stack starts on a page", base.is_multiple_of(akuma_sched_amd64::GUARD_SIZE));
    t.check("stack guard: the page below a stack is not mapped", paging::translate(base - 1).is_none());
    t.check(
        "stack guard: the stack keeps its physmap translation",
        paging::translate(base) == Some(base as u64 - crate::phys::PHYSMAP_BASE)
            && paging::translate(base + STACK_SIZE - 1) == Some((base + STACK_SIZE - 1) as u64 - crate::phys::PHYSMAP_BASE),
    );
    let bare = MACHINE.iter().filter_map(Machine::active_stacks).any(|s| {
        paging::translate(s.kernel_base() - 1).is_some() || paging::translate(s.trap_base() - 1).is_some()
    });
    t.check("stack guard: every task's stacks are guarded", !bare);
    t.check("stack guard: no stack was left without one", unguarded_stacks() == 0);
}

/// This kernel, as `akuma-sched-amd64` sees it: the facts a switch needs (page tables, the TSS,
/// the per-CPU block) and the diagnostics this kernel wires to its own counters and console.
struct Amd64;

pub fn can_run_on(slot: usize, cpu: usize) -> bool {
    akuma_sched_amd64::can_run_on::<Amd64>(slot, cpu)
}

impl akuma_sched_amd64::Platform for Amd64 {
    type User = UserCtx;
    const STACK_SIZE: usize = STACK_SIZE;

    fn new_stack(size: usize) -> &'static [AtomicU64] {
        guarded_stack(size)
    }
    fn machines() -> &'static [Machine] {
        &MACHINE
    }
    fn new_user() -> UserCtx {
        UserCtx::new()
    }
    fn cpu_index() -> usize {
        smp::cpu_index()
    }
    fn current_task() -> usize {
        current()
    }
    fn kernel_root() -> u64 {
        KERNEL_ROOT.load(Ordering::Relaxed)
    }
    fn active_root() -> u64 {
        paging::active_root()
    }
    fn activate(root: u64) {
        // The trait method is safe: refuse what can be refused here (the shared checked `activate` in
        // `akuma-pagetable` also compares the kernel-half PML4 slots, which needs a `PhysMap` this kernel
        // does not name). Every root this kernel passes comes from `AddressSpace::root`, which aliases
        // the kernel half by construction.
        assert!(root != 0 && root.trailing_zeros() >= 12 && root >> 52 == 0, "activate: bad root {root:#x}");
        paging::activate(root);
    }
    fn set_kernel_stack(top: u64) {
        crate::gdt::set_kernel_stack(top);
    }
    fn set_current_uctx(user: *mut UserCtx) {
        smp::set_current_uctx(user);
    }
    fn user_bases(_slot: usize, user: &UserCtx) -> (u64, u64) {
        (user.fs_base, user.gs_base)
    }
    fn l0_recently_freed(l0: u64) -> bool {
        akuma_mmu::l0_recently_freed(l0)
    }
    fn lock_held() -> bool {
        smp::bkl_held()
    }

    fn switch_entry(_from: usize, to: usize) {
        // Switch-in bookkeeping: the one point every resume of every slot passes through, so a
        // slot with `SWITCH_INS == 0` provably never ran. See [`dump_slot_table`].
        if to < MAX_TASKS {
            SWITCH_INS[to].fetch_add(1, Ordering::Relaxed);
            crate::wakepath::switched_in(to);
            LAST_CORE[to].store(smp::cpu_index() as u32, Ordering::Relaxed);
        }
    }
    fn freed_root(root: u64, from: usize, to: usize) {
        let n = FREED_CR3_TRIPS.fetch_add(1, Ordering::Relaxed);
        if n < CANARY_REPORT_LIMIT {
            let mut w = akuma_primitives::console::StackWriter::<192>::new();
            let _ = core::fmt::write(
                &mut w,
                format_args!(
                    "[SWITCH FREED-CR3] root={:#x} from_slot={} to_slot={} core={} state={} demoted=kernel-root\n",
                    root,
                    from,
                    to,
                    smp::cpu_index(),
                    threading::get_thread_state(to),
                ),
            );
            w.flush();
        }
    }
    fn stale_fs_window() {
        STALE_FS_WINDOWS.fetch_add(1, Ordering::Relaxed);
    }
    fn switch_without_lock(from: usize, to: usize) {
        let n = SWITCH_WITHOUT_BKL.fetch_add(1, Ordering::Relaxed);
        if n < CANARY_REPORT_LIMIT {
            let mut w = akuma_primitives::console::StackWriter::<128>::new();
            let _ = core::fmt::write(
                &mut w,
                format_args!(
                    "[SWITCH NO-BKL] from={} to={} core={} via={}\n",
                    from,
                    to,
                    smp::cpu_index(),
                    yield_tag_name(YIELD_TAG[smp::cpu_index() % 8].load(Ordering::Relaxed))
                ),
            );
            w.flush();
        }
    }
    fn check_stacks(from: usize, to: usize) {
        check_canaries(from, "switch-out");
        check_canaries(to, "switch-in");
    }
    fn slot_prepared(slot: usize, stacks: &akuma_sched_amd64::Stacks) {
        paint_canary(stacks.kernel);
        paint_canary(stacks.trap);
        reset_slot_counters(slot);
    }
    fn set_current_task(slot: usize) {
        smp::set_current_task(slot);
    }
    fn idle_task() -> usize {
        smp::idle_task()
    }
    // `transfer_lock_depth`: the default no-op. Since 5b the BKL is `akuma_bkl`'s,
    // reentrant by owner core, so the lock stays with the core across a switch and
    // there is no per-thread depth to move.
    fn allow_tick() {
        allow_tick();
    }
    fn write_user_context(slot: usize, ctx: &UserContext) {
        write_user_context(slot, ctx);
    }
    fn read_user_context(slot: usize) -> Option<UserContext> {
        read_user_context(slot)
    }
}

/// Reserve the cores in `mask` (bit `c` = core `c`; bit 0 is ignored); 0 releases them all.
pub fn reserve_cores(mask: u64) {
    akuma_sched_amd64::reserve_cores(mask);
}

/// The affinity mask of task `slot` (0 = any core).
pub fn affinity_of(slot: usize) -> u64 {
    MACHINE.get(slot).map_or(0, |m| m.affinity.load(Ordering::Relaxed))
}

/// Set the affinity mask of task `slot` (already normalised by `akuma_affinity::effective`).
/// If `slot` is the running thread and stands on a core the mask excludes, it moves now (parks until
/// a picker on an allowed core hands it back); any other thread leaves at its next switch-out.
/// False if the running thread could not be moved.
pub fn set_affinity(slot: usize, mask: u64) -> bool {
    let Some(m) = MACHINE.get(slot) else { return false };
    m.affinity.store(mask, Ordering::Relaxed);
    if slot != current() || mask == 0 || mask & (1 << smp::cpu_index()) != 0 {
        return true;
    }
    for _ in 0..200 {
        block_until_deadline(crate::net::uptime_us() + 500);
        if mask & (1 << smp::cpu_index()) != 0 {
            return true;
        }
    }
    false
}

/// Let the running thread go to any core again (undo [`repin_current`]).
pub fn unpin_current() {
    MACHINE[current()].pinned.store(NO_CPU, Ordering::Relaxed);
}

/// Move the running thread to core `cpu` and keep it there; false if it did not get there.
///
/// Pins it, then parks until a picker on that core hands it back. For a task whose state
/// is per-core (a hypervisor run loop's `EFER.SVME` and host save area) and whose core is
/// only known when its work arrives.
pub fn repin_current(cpu: usize) -> bool {
    if smp::cpu_index() == cpu {
        MACHINE[current()].pinned.store(cpu as u32, Ordering::Relaxed);
        return true;
    }
    MACHINE[current()].pinned.store(cpu as u32, Ordering::Relaxed);
    for _ in 0..200 {
        block_until_deadline(crate::net::uptime_us() + 500);
        if smp::cpu_index() == cpu {
            return true;
        }
    }
    false
}

/// Which task slot, if any, is still carrying `l0_base` as the root its next
/// switch-in will install — the x86 half of the address-space free gate.
///
/// `Machine::space_root` is this target's saved `TTBR0`: an off-CPU slot holds
/// one, `akuma_sched_amd64::switch_to` writes it to `CR3` verbatim, and no per-core registry
/// can see it (`akuma_mmu::any_core_on_l0` only knows what a core is running
/// *now*). Freeing an L0 under such a reference is the ssh-wedge crash — the
/// frame comes back as something else, PML4 slot 511 stops naming the kernel's
/// PDPT, and the next kernel access after the `mov cr3` faults not-present from
/// ring 0, inside the context switch.
///
/// Root `0` never blocks: that is [`kernel_root`]'s spelling, not an address
/// space. INITIALIZING, READY, RUNNING and WAITING slots all block, as the
/// AArch64 scan documents — the cost of a wrong "no" is the machine, the cost
/// of a wrong "yes" is a short deferral.
///
/// # The one carve-out, and why it is a proof rather than a guess
///
/// A slot that is TERMINATED or FREE **and not `ON_CPU`** is skipped. That is
/// not trusting the state machine; it is the two facts that make the number in
/// its `space_root` unreachable:
///
/// * `akuma_threading::pick_next` picks only READY and RUNNING slots, and
///   skips any slot with `ON_CPU` set. So such a slot cannot be switched *in*.
/// * The only route out of TERMINATED/FREE is `claim_slot`, and every
///   caller of it writes `space_root` before publishing the slot —
///   [`prepare_task_slot`] zeroes it, then [`spawn_unpublished`],
///   [`set_task_space_root`] or [`register_idle_task`] supply the real one.
///
/// So the value cannot reach a `mov cr3` without being overwritten first. The
/// AArch64 twin gets this for free — its recycler zeroes the saved context on
/// the TERMINATED→FREE transition — and **this target has no such recycler**:
/// `claim_slot` takes a TERMINATED slot directly, so a dead slot keeps its
/// last `space_root` until some later spawn happens to pick it. Blocking on
/// that pinned a dead process's entire frame set (measured: 413 pages in one
/// boot-suite stage, `redirect: teardown leaks nothing`) for as long as no
/// spawn reused the slot — parked rather than lost, but on a 1 GiB box the
/// difference is academic.
///
/// Bounded, lock-free, no heap: it runs inside the free gate, which the idle
/// loop's reclaim reaches with the BKL held.
fn any_task_on_space_root(l0_base: u64) -> Option<(usize, u8)> {
    let l0 = l0_base & L0_BASE_MASK;
    if l0 == 0 {
        return None;
    }
    // Unsynchronised on purpose — a slot that acquires this root *after* the scan
    // cannot be a problem, because acquiring it requires a live
    // `UserAddressSpace`, whose existence is what forbids the drop running this
    // scan.
    (0..MAX_TASKS)
        .find(|&i| {
            let named = MACHINE[i].space_root.load(Ordering::Relaxed) & L0_BASE_MASK == l0;
            named && slot_can_install(i)
        })
        .map(|i| (i, threading::get_thread_state(i)))
}

/// Can slot `i` still install its `space_root` in `CR3`? See
/// [`any_task_on_space_root`], which is the only caller and carries the
/// argument. Read state *before* `ON_CPU`: a slot that goes TERMINATED between
/// the two reads is still reported as installable, which is the safe direction.
fn slot_can_install(i: usize) -> bool {
    use akuma_exec_core::thread::thread_state;
    let state = threading::get_thread_state(i);
    if state != thread_state::TERMINATED && state != thread_state::FREE {
        return true;
    }
    threading::on_cpu_flag(i)
}

/// Register this target's machine effects with the scheduler. Called once, from
/// [`init`], before any thread but the boot thread exists.
fn register_hooks() {
    // The free gate's saved-context arm, which answered a hardcoded `None` on
    // this target until 2026-09-12 — see `akuma_threading::any_saved_ctx_on_l0`
    // for what that cost. Registered first, before any hook that can start a
    // thread: the gate has to be correct from the first address space, not from
    // the first one that dies.
    threading::register_saved_root_probe(any_task_on_space_root);
    // …and the layer that *asks* it. `akuma-mmu`'s free gate does not call
    // `akuma_threading::any_saved_ctx_on_l0` directly — it reads a `SchedHooks`
    // table registered by `akuma_exec::init`, and **this target never calls
    // that function**: `exec_runtime::init` registers the runtime table, the
    // process counters and the ELF hooks and stops there, "each further hook
    // explicitly when a step starts depending on it". This is that step, and it
    // was missed when the saved-root probe landed on 2026-09-12: the probe was
    // registered one crate down and nothing above it ever asked, so
    // `akuma_mmu::any_saved_ctx_on_l0` kept answering `None` from its
    // unregistered cell and the gate's second arm stayed exactly as dead as the
    // hardcoded `None` it replaced — on **both** the free path
    // (`free_or_defer_as_frames`) and the drain (`take_one_ready_ttbr_free`),
    // which is the pair the AArch64 fix needed. That is the hole `[SWITCH
    // FREED-CR3]` fell through on 2026-09-18
    // (`proposals/AMD64_SWITCH_FREED_CR3_UAF.md`): a process dies while a
    // sibling thread is parked off-CPU with its root still in `space_root`,
    // `any_core_on_l0` sees no *live* CR3 on it, nobody asks about the saved
    // one, and the L0 goes back to the PMM under a slot that will install it.
    //
    // Registered here, beside the probe it makes reachable, rather than in
    // `exec_runtime::init`: the gate has to be correct from the first address
    // space, and `sched::init` is the earliest point where all three
    // implementations exist.
    //
    // The third field is not a freebie either. `current_thread_is_terminated`
    // unregistered reads as "no thread is terminal", which lets a *dying*
    // thread run a multi-thousand-page drain it can be reaped out of mid-loop,
    // orphaning the entry it had already removed from the list — the self-host
    // heap leak (`docs/archive/SELFHOST_KERNEL_HEAP_LEAK.md`). The collectors
    // that keep the parked list short without it are the ones AArch64 uses and
    // this target already has: the idle loop's reclaim, and every address-space
    // drop that is not itself on a terminal thread.
    akuma_mmu::register_sched_hooks(akuma_mmu::SchedHooks {
        any_saved_ctx_on_l0: threading::any_saved_ctx_on_l0,
        note_current_expected_l0: threading::note_current_expected_l0,
        current_thread_is_terminated: threading::current_thread_is_terminated,
    });
    // The whole table is `akuma_sched_amd64::hooks`: the switch, `can_run` and
    // `prepare_task_slot` are the crate's, the rest [`Amd64`]'s `Platform` methods.
    threading::register_arch_hooks(akuma_sched_amd64::hooks::<Amd64>());

    // Default wake protocol. When SMP discovery installs placement,
    // the ranked hook handles the slot directly instead of the two IPIs.
    threading::register(
        threading::ThreadRuntime {
            uptime_us: crate::net::uptime_us,
            // The wake IPI (2026-10-09): a `WAITING -> READY` CAS ends here,
            // so a halted core is told now rather than at its next tick.
            trigger_sgi: |_| smp::kick_halted_core(),
            // The woken thread's own core: a pinned thread can run nowhere else, and the
            // `trigger_sgi` kick above lands on whichever halted core comes first.
            wake_core: |core| smp::kick_if_halted(usize::from(core)),
            wake_remote_idle: || false,
            end_of_interrupt: |_| {},
            print_str: |s| crate::serial::puts(s),
        },
        threading::ThreadConfig {
            reserved_threads: 0,
            kernel_stack_size: STACK_SIZE,
            system_thread_stack_size: STACK_SIZE,
            user_thread_stack_size: STACK_SIZE,
            boot_stack_base: 0,
            boot_stack_top: 0,
            enable_stack_canaries: false,
            stack_canary: 0,
            canary_words: 0,
            deferred_thread_cleanup: false,
            thread_cleanup_cooldown_us: 0,
            syscall_debug_info_enabled: false,
            enable_sgi_debug_prints: false,
        },
    );

    // The scheduler's eight questions for the process layer, answered by
    // `akuma-exec` — **the same table the AArch64 kernel registers**, from the
    // same function, so the two cannot drift.
    //
    // This was a hand-written literal until 2026-09-11, five of whose eight rows
    // were `|_| false` / `|_| None` under two reasons that had both expired:
    // "this target has no signal delivery at all" (it has since
    // `AKUMA_AMD64_SIGNAL_DELIVERY.md`) and "`akuma-exec`'s process table is not
    // built here" (it has been since 5b slice 1). Two of the five were doing
    // real damage while they read as deliberate:
    //
    // * `is_current_interrupted` is **the one hook the x86 park loop reads**
    //   (`akuma_threading`'s `schedule_blocking`). Answering `false` meant a
    //   thread parked in this target's scheduler was never interrupted out of
    //   its wait, which is the shape of "`^C` is raised and the sleeping job
    //   does not die".
    // * `clear_draining` / `drain_in_flight` guard
    //   `akuma_exec::process::reclaim::drain_retired`, which this target calls
    //   from seven places. As no-ops the reaper could free a stack out from
    //   under a live sweep, and a thread killed mid-sweep left the
    //   re-entrancy flag set forever on a slot its next occupant inherits.
    //
    // The other three are diagnostics: `find_pid_by_thread` gates the `[kill]`
    // cross-thread-kill tracer (which therefore printed nothing here),
    // `pid_for_thread` the `[TERM]` lifecycle trace, and `proc_dump_info` /
    // `dump_orphan_processes` feed `dump_thread_resume_points`, which is a stub
    // on x86_64 — those last two have no reader on this target and are wired for
    // uniformity, not effect. `docs/archive/AKUMA_AMD64_STALE_FALSE_HOOKS.md`.
    akuma_exec::register_process_hooks();
}

// ---------------------------------------------------------------------------
// Preemption — this target's own timer vector, deliberately not the crate's
// ---------------------------------------------------------------------------

/// Called from the timer interrupt: switch threads if the tick asked for it and
/// the interrupted code may be switched away from.
///
/// Runs **inside an interrupt handler**, which is what makes this preemption
/// rather than a cooperative yield. The suspended thread is left sitting on its
/// own trap stack with its interrupt frame intact; when it is scheduled again it
/// returns from here, the handler returns, and `iretq` resumes whatever it was
/// doing.
///
/// Ring 3 (`from_user`) and the idle loop are switched away from here. Kernel
/// code is too with `ring0-preempt`, when [`ring0_preemptible`] says so;
/// otherwise a kernel thread keeps running and consumes the flag at its next
/// `yield_now`.
pub fn preempt_if_needed(from_user: bool) {
    if !smp::need_resched() {
        return;
    }
    // The BKL is not needed to read a slot this core itself is running.
    let idle = MACHINE[current()].idle.load(Ordering::Relaxed);
    if idle {
        // **Not on an idle task.** Kernel code runs with interrupts masked, so a tick
        // reaches an idle task only inside its `sti; hlt` (`akuma_cpu::park::wfi` and
        // the `mwait`/C-state forms), and `idle_loop` goes from there straight back to
        // its own BKL-held `try_yield`. Yielding here as well took the BKL twice per
        // tick per idle core; with the cores' ticks aligned that made a convoy every
        // tick, and the yoga7's twelve cores spent ~2.8e9 waiter spins per 30 s behind
        // `HOLD_TAG_IRQ` holders on an idle box — 68 ms of BKL wait in one
        // single-threaded llama model load (`docs/archive/IDLE_TICK_BKL_CONVOY.md`).
        return;
    }
    if from_user {
        // Ring 3 does not hold the BKL; the switch needs it.
        smp::bkl_enter();
        PREEMPTIONS.fetch_add(1, Ordering::Relaxed);
        yield_now();
        smp::bkl_leave();
    } else if ring0_preemptible() {
        PREEMPTIONS.fetch_add(1, Ordering::Relaxed);
        RING0_PREEMPTIONS.fetch_add(1, Ordering::Relaxed);
        // `yield_now` takes the BKL for the switch and gives it back on resume, so the
        // interrupted code resumes as unlocked as it was.
        yield_now();
    }
}

/// May the tick switch away from the kernel code it interrupted?
///
/// The shared gate ([`threading::el1_preemptible`]: preemption not disabled, the
/// scheduler pool not locked, the thread `RUNNING` rather than half-way into a park)
/// plus one of this target's own: **this core does not hold the BKL**. The lock
/// belongs to the core, so a thread preempted inside a BKL section would leave the
/// next thread on this core running inside it too, and this target's kernel code was
/// written for a ring 0 that never switches involuntarily. The shared crates'
/// dropped-BKL windows (`no-bkl-*`) are already preempted on AArch64.
#[cfg(feature = "ring0-preempt")]
fn ring0_preemptible() -> bool {
    !smp::bkl_held() && threading::el1_preemptible()
}

#[cfg(not(feature = "ring0-preempt"))]
fn ring0_preemptible() -> bool {
    false
}

/// Switches the tick made from kernel code (`ring0-preempt`); a subset of
/// [`PREEMPTIONS`].
static RING0_PREEMPTIONS: AtomicU64 = AtomicU64::new(0);

/// How many times the tick took a thread off the CPU in ring 0.
#[must_use]
pub fn ring0_preemptions() -> u64 {
    RING0_PREEMPTIONS.load(Ordering::Relaxed)
}

/// A **tick-sampled profile**: how many timer ticks found each task slot on the
/// CPU, plus one bucket for "the core was idle".
///
/// A hundred samples a second is a profiler, and this target had none. It was
/// added on 2026-09-13 to answer a question nothing else could: the Firecracker
/// guest burned 100% of a host vCPU while `ps` showed one sleeping process, and
/// two separate poll loops were "obviously" the cause — both were parked, and
/// the CPU stayed pegged. Guessing which thread is runnable does not converge;
/// asking the tick does, in one boot.
///
/// Read it with `netprobe`, which prints the busiest slots on its status line.
static TICK_SAMPLES: [AtomicU64; MAX_TASKS] = [const { AtomicU64::new(0) }; MAX_TASKS];

/// Ticks that landed on the idle thread — the CPU had nothing to do.
static TICK_SAMPLES_IDLE: AtomicU64 = AtomicU64::new(0);

/// Record which slot this tick interrupted. Called from the timer vector, so it
/// must do nothing but arithmetic: no lock, no allocation, no print.
pub fn note_tick_sample() {
    let cur = current();
    // This core's own slot, as `preempt_if_needed` reads it, for the same reason.
    let idle = MACHINE[cur].idle.load(Ordering::Relaxed);
    if idle {
        TICK_SAMPLES_IDLE.fetch_add(1, Ordering::Relaxed);
    } else if let Some(c) = TICK_SAMPLES.get(cur) {
        c.fetch_add(1, Ordering::Relaxed);
    }
}

/// `(idle_samples, [(slot, samples); n])` for the busiest `n` non-idle slots.
#[must_use]
pub fn tick_profile<const N: usize>() -> (u64, [(usize, u64); N]) {
    let mut top = [(0usize, 0u64); N];
    for (slot, c) in TICK_SAMPLES.iter().enumerate() {
        let v = c.load(Ordering::Relaxed);
        if v == 0 {
            continue;
        }
        // Insertion into a tiny fixed array: N is 3, so a sort would cost more
        // than it saves and would need a scratch buffer this cannot allocate.
        if let Some(pos) = top.iter().position(|&(_, have)| v > have) {
            let mut i = N - 1;
            while i > pos {
                top[i] = top[i - 1];
                i -= 1;
            }
            top[pos] = (slot, v);
        }
    }
    (TICK_SAMPLES_IDLE.load(Ordering::Relaxed), top)
}

/// Switches performed from the timer interrupt rather than from a `yield_now`.
static PREEMPTIONS: AtomicU64 = AtomicU64::new(0);

/// How many times the timer has taken a thread off the CPU.
#[must_use]
pub fn preemptions() -> u64 {
    PREEMPTIONS.load(Ordering::Relaxed)
}

/// Yields that found the tick's reschedule request set — the kernel-thread
/// counterpart of a preemption: the timer asked, the thread obliged.
static TICK_YIELDS: AtomicU64 = AtomicU64::new(0);

/// Have all threads except the boot thread and any daemons finished?
///
/// Daemon slots (the netpoll loop, the idle threads) are alive for the whole run
/// by design, so they are skipped — otherwise `run_init`'s drive loop would
/// never see the shell exit.
///
/// Asked as "is this slot **alive**" rather than "is it not runnable". The two
/// are the same question only while a parked state does not exist; it does, and
/// a thread parked on a pipe read is as live as one spinning on it.
#[must_use]
pub fn all_user_tasks_finished() -> bool {
    (1..MAX_TASKS).all(|s| MACHINE[s].daemon.load(Ordering::Relaxed) || !threading::slot_is_live(s))
}

// ---------------------------------------------------------------------------
// Blocking — thin wrappers over the crate's park/wake
// ---------------------------------------------------------------------------

/// How long a park with no deadline of its own waits before the scheduler makes
/// it runnable anyway.
///
/// **This is a tripwire, not a design.** A correct wait has a wake path: the
/// pipe that gains a byte, the futex that is signalled, the child that exits. If
/// that path is missing, a park with no deadline is an unrecoverable hang with
/// no output — the failure mode `thread::drain`'s own comment calls the one that
/// costs the most to diagnose and says the least. With a backstop the same bug
/// degrades to what this kernel did before parking existed: a poll, at 1 Hz
/// instead of at scheduler frequency. The machine stays usable and
/// [`backstop_wakes`] says how often it happened.
///
/// It is a **per-target policy** and only this target sets it. AArch64 parks
/// untimed all the time and has an interrupt-driven scheduler to recover; this
/// target reaches its scheduler only by being called, so a lost wake is
/// terminal here in a way it is not there.
///
/// # It lives in the crate now (4b batch 3a)
///
/// The number is still this file's; the *mechanism* is
/// [`akuma_threading::park_indefinitely`], registered at boot through
/// [`install_untimed_park_backstop`]. It had to move for the `read`/`write`
/// fold: an untimed park spelled here could only cover the four waits this
/// kernel wrote itself, and every blocking arm in `akuma-syscalls-glue` — 22 of
/// them, including the pipe read and write this batch folded — parked
/// `u64::MAX`. Folding onto those arms while the backstop was local would have
/// traded a 1 Hz degradation for a silent, unrecoverable hang, on the exact
/// paths a shell pipeline runs through.
const BACKSTOP_US: u64 = 1_000_000;

/// Threads parked by [`block_current`]/[`block_until_deadline`].
static BLOCKS: AtomicU64 = AtomicU64::new(0);
/// Parked threads released by [`wake`].
static WAKES: AtomicU64 = AtomicU64::new(0);
/// Install [`BACKSTOP_US`] as the deadline every untimed park in the tree gets.
///
/// Called from `boot::install_shared_sinks`, i.e. on **both** boot protocols —
/// the drift that C1 step 3's first arm found the hard way.
pub fn install_untimed_park_backstop() {
    threading::set_untimed_park_backstop_us(BACKSTOP_US);
    // Registered here because this is the one initialiser both boot protocols
    // reach, and a hook installed on only one of them is the drift C1 step 3
    // found the hard way.
    //
    // **What it fixes.** `crate::thread::teardown` purges the futex table of a
    // thread's tid, and until 2026-09-18 that was the only purge on this
    // target — so it covered exactly the threads that leave ring 3 normally. A
    // thread killed by a fault, by a group-fatal signal, or by a deferred kill
    // that never reached a boundary stayed queued on its futex key after death,
    // and `claim_slot` handed its slot to a new thread that inherited the
    // entry. `FUTEX_WAKE(uaddr, 1)` then spends itself on the corpse and the
    // live waiter sleeps on. See `AKUMA_AMD64_SELFHOST_BUILD_SLOWNESS.md` §13.
    threading::set_slot_purge_callback(akuma_syscalls_glue::futex_purge_tid);
}

/// How many times a thread has parked.
#[must_use]
pub fn blocks() -> u64 {
    BLOCKS.load(Ordering::Relaxed)
}

/// How many parked threads a [`wake`] has released.
#[must_use]
pub fn wakes() -> u64 {
    WAKES.load(Ordering::Relaxed)
}

/// How many untimed parks the [`BACKSTOP_US`] tripwire has released. Nonzero
/// means a wait somewhere is not being woken; see that constant.
///
/// Counted by the crate since 4b batch 3a, so this number now covers every
/// untimed park in the tree — `akuma-syscalls-glue`'s 22 included — and not
/// just the ones spelled in this file.
#[must_use]
pub fn backstop_wakes() -> u64 {
    threading::untimed_park_backstop_wakes()
}

/// Park the running thread until [`wake`] names it.
///
/// Returns when the thread is runnable again, which is **not** a promise that
/// the condition it waited for holds: a caller must re-test in a loop. A wake
/// can be spurious (the pipe table wakes every registered waiter on every event,
/// each to re-test its own condition), and [`BACKSTOP_US`] can release the park
/// with nothing having happened at all.
///
/// # There is no `prepare_block`
///
/// There was, before the fold, and it was this file's own answer to the
/// lost-wakeup window between registering as a waiter and parking. The crate
/// closes that window without the caller's help: a waker's first act is a sticky
/// `WOKEN_STATES` flag, which [`akuma_threading::schedule_blocking`] tests on
/// entry **and again atomically with publishing `WAITING`**
/// (`publish_waiting_and_take_pending_wake`). So the correct shape here is
/// simply
///
/// ```text
///   if !pipe::check_set_reader(id) {   // test AND register, in one step
///       sched::block_current();        // park
///   }
/// ```
///
/// and there is no third step to forget.
///
/// # Rules for callers
///
/// - **Hold the BKL and nothing else.** This switches away, and the thread that
///   runs next may want any lock this one is holding. The pipe shim releases
///   `PIPES` before it parks, which is why `akuma_pipes` returns its wakes
///   rather than firing them.
/// - **Not from an interrupt handler, and not from an idle thread.** An idle
///   thread is the fallback the switch itself uses; parking one has nowhere to
///   go.
pub fn block_current() {
    note_yield(2);
    BLOCKS.fetch_add(1, Ordering::Relaxed);
    // The deadline arithmetic and the "was it the backstop" accounting are the
    // crate's since 4b batch 3a — see [`BACKSTOP_US`] for why they had to be.
    // This function keeps only [`BLOCKS`], which counts *this kernel's own*
    // parks and is what `sched: threads parked` reports.
    //
    // 2026-09-20, REVERTED: releasing the BKL across the park wedged the box
    // at the netpoll daemon's first parks (`[SWITCH NO-BKL] from=4 …
    // via=block_until_deadline` then silence, reproducible twice). The park
    // machinery (`publish_waiting_and_take_pending_wake`, `wake_pass`,
    // the POOL accounting in the switch) was built with the parker holding
    // the lock; the prev-handoff made the *switch* safe lockless but the
    // publish/wake protocol around it was not audited. The prev-handoff and
    // the pick-claim CAS stay; this release comes back only after that audit
    // (`AKUMA_AMD64_BKL_NETWORKING.md` 2026-09-20 night § fix step 2).
    threading::park_indefinitely();
}

/// Park the running thread until [`wake`] names it or `deadline_us` passes.
///
/// `deadline_us` is absolute, on the same clock as `net::uptime_us` — which is
/// the clock `akuma_threading`'s own wake-pass compares against, so the two
/// cannot drift. A halted core wakes for it through a one-shot timer
/// (`lapic::arm_deadline`, 2026-10-09); a core busy in ring 3 serves it at its
/// next tick (10 ms) at worst.
pub fn block_until_deadline(deadline_us: u64) {
    note_yield(3);
    BLOCKS.fetch_add(1, Ordering::Relaxed);
    // Park-release reverted — see [`block_current`] (2026-09-20).
    threading::schedule_blocking(deadline_us);
}

/// Make thread `slot` runnable if it is parked. Returns whether it was.
///
/// Safe to call for a thread that is not parked, and that case is **not** a
/// no-op: it records the crate's sticky wake flag, which is what stops a wake
/// being lost to a thread that has registered as a waiter but not yet parked.
///
/// Goes through a [`akuma_threading::WakeHandle`], so a wake naming a slot whose
/// thread has since exited and been recycled is *refused* rather than spent on
/// the new occupant — the protection this file's own `wake` did not have.
pub fn wake(slot: usize) -> bool {
    let was_parked = threading::slot_is_waiting(slot);
    threading::wake_by_handle(threading::wake_handle_for_thread(slot));
    if was_parked {
        WAKES.fetch_add(1, Ordering::Relaxed);
    }
    was_parked
}

/// Is thread `slot` parked? For the self-tests and for diagnostics.
#[must_use]
pub fn is_blocked(slot: usize) -> bool {
    threading::slot_is_waiting(slot)
}

// ---------------------------------------------------------------------------
// Identity and per-thread state
// ---------------------------------------------------------------------------

/// The running thread's slot on this core.
#[must_use]
pub fn current_task() -> usize {
    current()
}

/// A raw pointer to slot `slot`'s `UserCtx`, for `smp` to seed a core's
/// `current_uctx` with before that core runs.
#[must_use]
pub fn uctx_ptr(slot: usize) -> *mut UserCtx {
    MACHINE[slot].uctx.as_ptr()
}

/// Called from the LAPIC timer handler, on the core whose timer fired.
pub fn set_need_resched() {
    smp::set_need_resched();
}

/// Register the currently-executing thread as slot 0, pinned to the boot core.
pub fn init() {
    KERNEL_ROOT.store(paging::active_root(), Ordering::Relaxed);
    register_hooks();
    // Route deadline wakes too (last core by default).
    threading::set_deadline_wake_kicks(true);
    // Under the BKL, before any switch.
    MACHINE[0].pinned.store(0, Ordering::Relaxed);
    // The boot thread needs a live user context too: it is what the very first
    // `enter_user_mode` publishes its kernel stack into.
    smp::set_current_uctx(MACHINE[0].uctx.as_ptr());
    smp::set_current_task(0);
    threading::adopt_running_thread(0);
}

// **This target registers no `akuma_bkl` yield hook, and that is deliberate.**
//
// `akuma_bkl::sync::lock_bounded` backs a contended spinlock off by calling the
// registered hook — a *voluntary* handoff — and it does so **holding nothing**,
// which is the point of `lock_bounded`. `akuma_exec::init` registers
// `threading::yield_now` there, which on this target is a context switch, and a
// context switch here is only safe under the BKL: `try_yield` clears
// `ON_CPU` for the outgoing thread *before* the stack moves and relies on no
// peer observing that until this core releases the kernel lock. With no lock
// held there is nothing to release, and a peer takes the outgoing slot while
// this core is still standing on its stack.
//
// `amd64` never calls `akuma_exec::init` (`exec_runtime::init` registers the
// runtime table and the ELF hooks and stops there), so the hook is unregistered
// and `akuma_bkl::yield_now` degrades to a spin hint — which is why that path
// has never bitten here. If this target ever wants one, it must be a wrapper
// that takes the BKL around the switch and puts it back, registered **before**
// anything else claims the cell (`Registered` is first-wins). Until then
// [`switches_without_bkl`] is the guard, and the boot suite asserts it is zero.

/// Allocate the idle thread for core `cpu` — the context that core is already/// Allocate the idle thread for core `cpu` — the context that core is already
/// executing when it arrives in `ap_entry64`, so the slot gets an empty context
/// that the first switch away from it fills in.
///
/// Pinned to its core, a daemon (so it does not hold the boot up), running from
/// the start (its core is about to be executing it), and `idle` so the picker
/// leaves it alone. Called by the boot core, under the BKL, before the core is
/// started.
pub fn register_idle_task(cpu: usize) -> Option<usize> {
    // This path does not go through `prepare_task_slot`, so it clears the
    // per-occupant counters itself. Low slots have usually been through the
    // boot self-tests by the time SMP bring-up runs. Under the BKL; the slot is
    // INITIALIZING, so nothing can schedule it. Adopted rather than published
    // (the crate's `register_idle`): it is a context that already exists.
    let slot = threading::claim_slot()?;
    reset_slot_counters(slot);
    akuma_sched_amd64::mark_idle(&MACHINE[slot], cpu);
    threading::adopt_running_thread(slot);
    Some(slot)
}

// ============================================================================
// The idle wake budget (`idlesleep`)
// ============================================================================

/// Whether the idle loop may take a long one-shot instead of waking every
/// tick. **Off by default**: the behaviour it changes is the clock's own
/// cadence, and the metal A/B that decides the default has not run yet
/// (`proposals/RYZEN_POWERSAVE_DEMON.md`). Opt in with `idlesleep` on the
/// command line.
static IDLE_SLEEP: AtomicU32 = AtomicU32::new(0);
/// The budget's ceiling in ticks, `idlesleep=<ticks>`, clamped to
/// [`crate::lapic::MAX_IDLE_SHOT_TICKS`]. Meaningful only while [`IDLE_SLEEP`].
static IDLE_MAX_TICKS: AtomicU32 = AtomicU32::new(crate::lapic::MAX_IDLE_SHOT_TICKS);
/// Per core: consecutive idle laps that came back with nothing to do — the
/// governor's signal (`akuma-kacho::WakeBudget`). The idle thread is its
/// core's only writer, so a plain atomic per core needs no lock.
static IDLE_QUIET_LAPS: [AtomicU32; crate::smp::MAX_CPUS] =
    [const { AtomicU32::new(0) }; crate::smp::MAX_CPUS];
/// `idlemwait`: idle in `mwait` on the core's own `smp::HALTED` cell instead of
/// `sti; hlt; cli`, so the waker's CAS of that cell is the wake and no IPI is
/// sent (`smp::wait_halted`). Off unless the CPUID MONITOR bit is set.
static IDLE_MWAIT: AtomicU32 = AtomicU32::new(0);

/// Does this CPU have MONITOR/MWAIT (CPUID leaf 1, ECX bit 3)? Without it the
/// instruction is `#UD`, and an idle loop that faults on its first halt is a
/// box that never runs anything again.
fn cpu_has_mwait() -> bool {
    core::arch::x86_64::__cpuid(1).ecx & (1 << 3) != 0
}

/// The idle wake budget's ceiling in ticks, 0 when the long idle sleep is off —
/// what `/proc/power`'s `idlesleep=` reports.
#[must_use]
pub fn idle_sleep_ticks() -> u8 {
    if IDLE_SLEEP.load(Ordering::Relaxed) == 0 {
        return 0;
    }
    IDLE_MAX_TICKS.load(Ordering::Relaxed).min(u32::from(u8::MAX)) as u8
}

/// `/dev/power`'s `idlesleep=<ticks>`: the same switch as the `idlesleep=`
/// command-line knob, at runtime. 0 turns the long sleep off. The next idle
/// lap reads it; a shot already armed runs out (it is credited either way).
pub fn set_idle_sleep_ticks(ticks: u8) {
    let max = u32::from(ticks).min(crate::lapic::MAX_IDLE_SHOT_TICKS);
    if max == 0 {
        IDLE_SLEEP.store(0, Ordering::Relaxed);
    } else {
        IDLE_MAX_TICKS.store(max, Ordering::Relaxed);
        IDLE_SLEEP.store(1, Ordering::Relaxed);
    }
}

/// `idleio`: 0 = the idle bracket is a plain `hlt`; `n` = read C-state entry
/// port `n - 1` first (`power::cstate_io`), then `hlt`. Set only through
/// `/dev/power`, which refuses it where the CPU has no usable ports.
static IDLE_IO: AtomicU32 = AtomicU32::new(0);

/// `/proc/power`'s `idleio=`.
#[must_use]
pub fn idle_io() -> u8 {
    IDLE_IO.load(Ordering::Relaxed) as u8
}

/// `/dev/power`'s `idleio=<0..=3>` (checked by the caller).
pub fn set_idle_io(n: u8) {
    IDLE_IO.store(u32::from(n.min(3)), Ordering::Relaxed);
}

/// Is the idle bracket waiting in `mwait`?
#[must_use]
pub fn idle_mwait() -> bool {
    IDLE_MWAIT.load(Ordering::Relaxed) != 0
}

/// `/dev/power`'s `idlemwait=0|1`. `false` (refused, nothing changed) when
/// asked for `mwait` on a CPU without it.
#[must_use]
pub fn set_idle_mwait(on: bool) -> bool {
    if on && !cpu_has_mwait() {
        return false;
    }
    IDLE_MWAIT.store(u32::from(on), Ordering::Relaxed);
    true
}

/// Parse the idle-policy knobs off the command line. Both boot paths call
/// this (`lib.rs` and `multiboot2.rs`), the way `smp::set_cpu_cap_from_
/// cmdline` is called from both.
pub fn set_idle_policy_from_cmdline(cmdline: &str) {
    let mut sleep = false;
    let mut max = crate::lapic::MAX_IDLE_SHOT_TICKS;
    for t in cmdline.split_ascii_whitespace() {
        match t {
            "idlesleep" => sleep = true,
            "idlemwait" => {
                // MONITOR is CPUID leaf 1, ECX bit 3. Without it the
                // instruction is #UD, and an idle loop that faults on its
                // first halt is a boot that never reaches userspace.
                if cpu_has_mwait() {
                    IDLE_MWAIT.store(1, Ordering::Relaxed);
                } else {
                    serial::puts("  [idle] idlemwait ignored: CPUID has no MONITOR\n");
                }
            }
            _ => {
                if let Some(v) = t.strip_prefix("idlesleep=") {
                    sleep = true;
                    if let Ok(n) = v.parse::<u32>() {
                        max = n.clamp(1, crate::lapic::MAX_IDLE_SHOT_TICKS);
                    }
                }
            }
        }
    }
    IDLE_SLEEP.store(u32::from(sleep), Ordering::Relaxed);
    IDLE_MAX_TICKS.store(max, Ordering::Relaxed);
    if sleep {
        serial::puts("  [idle] wake budget on, up to ");
        serial::put_dec(u64::from(max));
        serial::puts(" ticks per idle sleep\n");
    }
}

/// Ticks the next idle sleep may take, from `quiet_before` — the count of
/// consecutive quiet laps *before* the lap that is about to halt. 0 means "no
/// long shot": the halt arms only `lapic::arm_deadline`, which is today's
/// behaviour and what the first idle lap after any work gets.
fn idle_budget_ticks(quiet_before: u32) -> u32 {
    if IDLE_SLEEP.load(Ordering::Relaxed) == 0 {
        return 0;
    }
    akuma_kacho::WakeBudget::budget(
        quiet_before,
        1,
        u64::from(IDLE_MAX_TICKS.load(Ordering::Relaxed)),
        10,
    ) as u32
}

/// What a secondary core runs forever: hand the core to any runnable thread, and
/// sleep until the next tick when there is none.
///
/// Entered holding the BKL at depth 1. The lock is released across `hlt` — that
/// is the whole point of the idle loop under a BKL: a core that has nothing to
/// do must not hold the one lock everyone else needs — and taken back before the
/// loop looks at the thread table again. `sti; hlt` is atomic with respect to
/// the tick: `sti` takes effect after the following instruction, so a tick
/// cannot slip between them and leave the core asleep past it.
pub fn idle_loop() -> ! {
    loop {
        crate::wakepath::mark(1);
        // **The lockless lap.** Most wakes find nothing to do: a tick, or a kick for a
        // thread a peer already took. Taking the BKL for each of them — on every idle
        // core, ~1.3k times a second each on the yoga7 — made the idle cores the BKL's
        // busiest users, and a fault on the one busy core queued behind them (~1 us a
        // fault; `docs/archive/IDLE_TICK_BKL_CONVOY.md`). So when this core's
        // housekeeping is not due, look for work without the lock and halt again if
        // there is none. The recheck after `set_halted(true)` is the same lost-wakeup
        // protocol the locked lap below uses: a waker that readies a thread after it
        // sees the flag and kicks, and the kick stays pending until `sti; hlt`.
        //
        // Sleepers whose deadline passed are readied first, the job `yield_switch`'s
        // `wake_pass` does on the locked lap; it is atomics only (the boot core already
        // runs it unlocked after its halt), and without it a `nanosleep` would wait for
        // the next housekeeping lap.
        let cpu = smp::cpu_index();
        if !idle_housekeeping_due(cpu) {
            let _ = threading::ready_due_deadlines();
            smp::set_halted(true);
            if !threading::runnable_exists() {
                idle_halt(cpu);
                continue;
            }
            smp::set_halted(false);
        }
        IDLE_HOUSEKEEPING_US[cpu].store(crate::net::uptime_us(), Ordering::Relaxed);
        crate::wakepath::mark(2);
        // BKL-hold attribution: the idle thread never passes a syscall entry,
        // so without this its (dropped-window, reclaim) holds read `tag=511`.
        akuma_bkl::sync::set_holder_tag(
            crate::smp::cpu_index_u32(),
            akuma_bkl::sync::HOLD_TAG_IDLE,
        );
        // **The idle thread no longer holds the BKL while idling** (2026-09-20).
        // It used to run the whole loop at its born-holding depth and only
        // release across the `hlt` — and the wake-side `bkl_enter` re-ticketed
        // it at the back of the queue every tick, where the on-CPU local CAS
        // spin beat every remote waiter: idle threads kept re-winning
        // ownership they were not using, and once won, only the next halt
        // ever released it. The frozen-`serving` storm in
        // `docs/archive/AKUMA_AMD64_BKL_NETWORKING.md` (2026-09-20) is that
        // shape with three secondary idle threads queueing behind a BSP hold.
        // Now the lock is taken only around the protected work below, and the
        // halt runs bare — `try_yield`'s switch path takes the BKL itself for
        // lockless callers (the SSH-wedge fix), and nothing here touches
        // BKL-protected state outside the bracket.
        smp::bkl_enter();
        crate::wakepath::mark(3);
        // 5b slice 1: the idle loop is reclaim site 2 (`process::reclaim`'s
        // vetted list). Every exit's terminal drain (`run_process`) and the
        // boot drive loop's `yield_now` keep the RETIRED set near-empty while
        // processes die; this is the collector that runs when nothing else
        // does — the regime where the cooldown has always elapsed.
        akuma_exec::process::reclaim::drain_retired_if_requested();
        // The thread-slot half of the same idea, and it landed much later: until
        // the reaper this target performed no `TERMINATED → FREE` transition at
        // all, so the two hooks that have to fire while a tid is dead — the BKL
        // dropped-window reset and the orphaned-lock reap — had no caller
        // (`docs/archive/AKUMA_AMD64_NO_SLOT_RECYCLER.md`).
        //
        // **This is the timeliness half only.** An idle-loop collector does not
        // run while the system is busy, which is exactly when dead slots pile
        // up, so it is deliberately not the thing correctness rests on:
        // `claim_slot` performs the same releases itself before handing a
        // slot to its next occupant, and `fs::install_reap_hooks` registers a
        // waiter-side backstop for the mount case. What this adds is that a box
        // which goes quiet does not sit on a dead thread's ext2 write lock until
        // something happens to want its slot.
        threading::reap_terminated_slots();
        // `[PSTATS]` sweep, aarch64 parity — `kernel-glue`'s `kernel_main` runs
        // the same 30 s block; this target's idle loop is the equivalent
        // nothing-else-is-running point. Each `hlt` below wakes on ~one tick,
        // so this runs at most once per wake and the uptime check keeps it to
        // one print per 30 s. The dump itself is allocation-free (`FmtBuf`).
        {
            static LAST_PSTATS_US: core::sync::atomic::AtomicU64 =
                core::sync::atomic::AtomicU64::new(0);
            // Both OFF since 2026-09-20. `[FUTEX]` and `[PIPES]` were added
            // for the `-j4` wedge and that is root-caused and fixed; what they
            // cost now is console. On this target the console IS the debugger —
            // it is the only channel left when the network is down, which is
            // exactly the state worth reading — and these two push the lines
            // that matter off the top. `[rtl]`'s stall dump is nineteen lines
            // and has to survive beside them.
            //
            // `const` rather than `#[allow(dead_code)]` on four items: the
            // calls stay type-checked and count as uses, so `dump_waiters`,
            // `DUMP_KEY_LIMIT`, `report` and `Waiter`'s timestamp field do not
            // rot, and the optimiser deletes the branch outright. Flip either
            // to `true` to get it back.
            const DUMP_FUTEX_WAITERS: bool = false;
            const DUMP_PIPE_TABLE: bool = false;
            // OFF since 2026-09-25, for the same reason plus a worse one: this
            // block runs in the idle loop **with the BKL held**, and on
            // Firecracker every serial byte is a VM exit. The `[SLOT]` table
            // is ~20 lines, so each 30 s sweep made the other core spin on the
            // lock for tens of ms — three `[bkls>]` lines (1M/2M/4M spins) per
            // interval, 4394 of them in one 12 h boot, which read as a stall.
            // [PSTATS] stays: it is the one of these that is read routinely.
            const DUMP_ORPHANS: bool = false;
            const DUMP_SLOT_TABLE: bool = false;
            const PSTATS_INTERVAL_US: u64 = 30_000_000;
            let now_us = crate::net::uptime_us();
            let last = LAST_PSTATS_US.load(Ordering::Relaxed);
            if now_us.saturating_sub(last) >= PSTATS_INTERVAL_US
                && LAST_PSTATS_US
                    .compare_exchange(last, now_us, Ordering::Relaxed, Ordering::Relaxed)
                    .is_ok()
            {
                // The package energy counter is 32 bits: sample it here too,
                // so a box nobody reads `/proc/power` on never misses a wrap.
                crate::power::rapl_sample();
                akuma_exec::process::dump_running_process_stats();
                #[cfg(feature = "leak-instr")]
                {
                    akuma_alloc::dump_live_histogram();
                    akuma_alloc::dump_pc_attribution();
                }
                {
                    // Per-fault means, in ns, from the TSC totals `idt` keeps.
                    let n = crate::idt::FAULT_STATS[0].load(Ordering::Relaxed);
                    let hz = crate::lapic::tsc_hz();
                    if n > 0 && hz > 0 {
                        let ns = |c: u64| (u128::from(c) * 1_000_000_000 / u128::from(hz) / u128::from(n)) as u64;
                        akuma_primitives::safe_print!(96,
                            "[FAULTSTAT] n={} bkl_wait={}ns service={}ns\n",
                            n,
                            ns(crate::idt::FAULT_STATS[1].load(Ordering::Relaxed)),
                            ns(crate::idt::FAULT_STATS[2].load(Ordering::Relaxed)));
                        // The window's worst fault, then the since-boot service histogram (bucket i: under 2^i us).
                        let us = |c: u64| c / (hz / 1_000_000).max(1);
                        let h = |i: usize| crate::idt::FAULT_SERVICE_HIST[i].load(Ordering::Relaxed);
                        akuma_primitives::safe_print!(256,
                            "[FAULTSTAT] max_wait={}us max_service={}us hist <1us:{} <2:{} <4:{} <8:{} <16:{} <32:{} <64:{} <128:{} <256:{} <512:{} <1ms:{} <2ms:{} <4ms:{} <8ms:{} <16ms:{} more:{}\n",
                            us(crate::idt::FAULT_MAX[0].swap(0, Ordering::Relaxed)),
                            us(crate::idt::FAULT_MAX[1].swap(0, Ordering::Relaxed)),
                            h(0), h(1), h(2), h(3), h(4), h(5), h(6), h(7), h(8), h(9), h(10), h(11), h(12), h(13), h(14), h(15));
                        akuma_primitives::safe_print!(200,
                            "[FAULTSTAT] anonfault={} filefault={} filebatch={} anon_unlocked={} file_unlocked={} file_batch_pages={} willneed_skipped_pages={}\n",
                            u8::from(akuma_bkl::policy::anon_fault_bkl_drop_enabled()),
                            u8::from(akuma_bkl::policy::file_fault_bkl_drop_enabled()),
                            u8::from(crate::mm::file_batch_enabled()),
                            crate::idt::PRIVATE_FAULTS.load(Ordering::Relaxed),
                            crate::mm::FILE_UNLOCKED.load(Ordering::Relaxed),
                            crate::mm::FILE_BATCH_PAGES.load(Ordering::Relaxed),
                            akuma_syscalls_glue::mem::WILLNEED_SKIPPED_PAGES.load(Ordering::Relaxed));
                        let m = |i: usize| akuma_syscalls_glue::mem::MUNMAP_STATS[i].load(Ordering::Relaxed);
                        akuma_primitives::safe_print!(160,
                            "[MUNMAPSTAT] n={} releases={} detach_us={} walk_us={} free_us={}\n",
                            m(0), m(1), us(m(2)), us(m(3)), us(m(4)));
                        use akuma_bkl::sync::{HOLD_TAG_FAULT, HOLD_TAG_IDLE, HOLD_TAG_IRQ, wait_by_holder};
                        akuma_primitives::safe_print!(128,
                            "[BKLHOLD] spins fault={} irq={} idle={}\n",
                            wait_by_holder(HOLD_TAG_FAULT as usize), wait_by_holder(HOLD_TAG_IRQ as usize),
                            wait_by_holder(HOLD_TAG_IDLE as usize));
                        let nf = crate::mm::FILE_DEMAND_FAULTS.load(Ordering::Relaxed);
                        if nf > 0 {
                            let fc = crate::mm::FILE_FAULT_CYCLES.load(Ordering::Relaxed);
                            akuma_primitives::safe_print!(96,
                                "[FAULTSTAT] file_faults={} pages={} shared={} file_service={}ns\n",
                                nf,
                                crate::mm::FILE_PAGES_FILLED.load(Ordering::Relaxed),
                                crate::mm::FILE_PAGES_SHARED.load(Ordering::Relaxed),
                                (u128::from(fc) * 1_000_000_000 / u128::from(hz) / u128::from(nf)) as u64);
                        }
                    }
                }
                {
                    // Idle-wake accounting, beside `[PSTATS]`: halts against
                    // long shots and the ticks the shots credited back — the
                    // numbers the `idlesleep` A/B reads, one line per 30 s
                    // dump. An off box reads shots=0, which is the "today's
                    // behaviour" answer, not a missing line.
                    akuma_primitives::safe_print!(128,
                        "[IDLESTAT] halts={} shots={} shot_ticks_credited={}\n",
                        IDLE_HALTS.load(Ordering::Relaxed),
                        crate::lapic::IDLE_SHOTS.load(Ordering::Relaxed),
                        crate::lapic::IDLE_SHOT_TICKS_CREDITED.load(Ordering::Relaxed));
                }
                // TEMPORARY (2026-09-18): is the `-j4` wedge an orphaned process —
                // registered and ACTIVE with no live thread, so unschedulable,
                // unable to exit and never reaped, with its parent's `wait4`
                // blocked forever? That state is what `table.rs`'s
                // "Terminating a recycled slot" note describes, and the wedge
                // matches it exactly: two `rustc` at 0:00 CPU, an idle vCPU and
                // no crash line. The hook is registered on this target already
                // and had no reader here, so this is the whole cost of asking.
                if DUMP_ORPHANS {
                    akuma_exec::process::dump_orphan_processes();
                }
                // TEMPORARY (2026-09-18), §12 lever 1: the "created and never
                // scheduled" shape needs the picker's own view, not `ps`'s.
                if DUMP_SLOT_TABLE {
                    dump_slot_table();
                }
                // §13: and once the slot table says "WAITING in futex", the
                // next question is *which* futex — that is this.
                //
                if DUMP_FUTEX_WAITERS {
                    akuma_syscalls_glue::futex_dump();
                }
                if DUMP_SLOT_TABLE {
                    akuma_primitives::safe_print!(96,
                        "[SLOT] stale-fs windows closed: {}\n", stale_fs_windows());
                }
                // `MAX_PIPES` is machine-wide and small on purpose; this is
                // the reading that says whether a workload is near it. A
                // `-j8` self-host build refuses at it (`ENFILE`, which `std`
                // reports as "Too many open files in system" from a *spawn*).
                if DUMP_PIPE_TABLE {
                    crate::pipe::report();
                }
            }
        }
        crate::wakepath::mark(4);
        if !threading::try_yield() {
            // Announce the halt, then look once more without switching: a wake
            // that landed after the pick above either shows up here or sees the
            // flag and kicks this core (`smp::kick_halted_core`).
            smp::set_halted(true);
            if threading::runnable_exists() {
                smp::set_halted(false);
                crate::wakepath::lap_end();
                smp::bkl_leave();
                IDLE_QUIET_LAPS[smp::cpu_index()].store(0, Ordering::Relaxed);
                continue;
            }
            crate::wakepath::lap_end();
            smp::bkl_leave();
            idle_halt(smp::cpu_index());
        } else {
            smp::bkl_leave();
            IDLE_QUIET_LAPS[smp::cpu_index()].store(0, Ordering::Relaxed);
        }
    }
}

/// Per core: when its idle loop last ran the BKL-held housekeeping (reclaim drain,
/// dead-slot reap, the `[PSTATS]` sweep), `crate::net::uptime_us`.
static IDLE_HOUSEKEEPING_US: [AtomicU64; crate::smp::MAX_CPUS] =
    [const { AtomicU64::new(0) }; crate::smp::MAX_CPUS];
/// How often an idle core takes the BKL for housekeeping when nothing asks sooner.
/// Reaping is the timeliness half only (`claim_slot` releases dead slots itself), and
/// a reclaim request is answered at once (`idle_housekeeping_due`).
const IDLE_HOUSEKEEPING_PERIOD_US: u64 = 10_000;

/// Does this core's idle loop need the BKL-held pass this lap?
fn idle_housekeeping_due(cpu: usize) -> bool {
    akuma_exec::process::reclaim::reclaim_requested()
        || crate::net::uptime_us().saturating_sub(IDLE_HOUSEKEEPING_US[cpu].load(Ordering::Relaxed))
            >= IDLE_HOUSEKEEPING_PERIOD_US
}

/// Halt this core until the next interrupt: the idle wake budget, the CPPC request,
/// the wait instruction, and the accounting around it. Entered with `smp::set_halted(true)`
/// already published and the runnable recheck done, **without** the BKL.
fn idle_halt(cpu: usize) {
    crate::wakepath::halt_begin();
    IDLE_HALTS.fetch_add(1, Ordering::Relaxed);
    // The halt is not CPU time: without crediting it back this thread
    // is billed for every second it sleeps and `/proc/stat` shows no
    // idle at all (`threading::credit_halted_time`).
    let halt_started_us = akuma_primitives::clock::uptime_us();
    // **The wake budget** (`idlesleep`): this lap came back with
    // nothing to do, so the sleep about to start may be longer than
    // one tick — ramping with the consecutive quiet laps before it,
    // and floored again by the first wake that finds work. The count
    // feeding the budget is the value from *before* this lap, so the
    // first idle halt ever is a plain one-tick halt.
    let quiet_before = IDLE_QUIET_LAPS[cpu].fetch_add(1, Ordering::Relaxed);
    let budget = idle_budget_ticks(quiet_before);
    // Wake at the earliest parked deadline, not the next tick
    // (`lapic::arm_deadline`); `idlesleep` then stretches the halt
    // past it, up to the budget.
    crate::lapic::arm_deadline();
    if budget > 1 {
        crate::lapic::arm_idle_shot(budget);
    }
    // Interrupts on for exactly the `hlt`, then off again. The timer
    // vector is installed and its handler takes the BKL itself.
    // `idlemwait` swaps the same bracket's wait instruction; the CPUID
    // gate ran at `set_idle_policy_from_cmdline`.
    // A pending `epp=` lands on this core before it sleeps (the
    // writer kicked it out of its last halt for exactly this).
    crate::power::cppc_apply_local();
    let halt_tsc = begin_halt();
    let io = IDLE_IO.load(Ordering::Relaxed);
    if io != 0
        && let Some(ports) = crate::power::cstate_io()
    {
        // The entry read with interrupts still masked: it returns
        // when one is pending (IF does not matter to a C-state
        // exit), and the `hlt` bracket after it takes that interrupt
        // at once. A read the core does not honour returns at once
        // and the `hlt` is an ordinary idle, so this never spins.
        ports.enter((io - 1) as u8);
        akuma_cpu::park::wfi();
    } else if IDLE_MWAIT.load(Ordering::Relaxed) != 0 {
        // `mwait` on this core's own `HALTED` cell: a waker's CAS ends it
        // without an IPI (`IDLE_MWAIT` is set only when CPUID advertises
        // MONITOR/MWAIT).
        smp::wait_halted();
    } else {
        akuma_cpu::park::wfi();
    }
    note_halted(halt_tsc);
    crate::lapic::restore_periodic();
    // The shot (if any) was cancelled by a non-timer wake: credit the
    // ticks it skipped, before `credit_halted_time` reads the clock.
    crate::lapic::settle_idle_shot();
    smp::set_halted(false);
    threading::credit_halted_time(threading::current_thread_id(), halt_started_us);
    // `deadline_bsp`: this core alone woke for the parked deadlines, so
    // it readies the sleepers here, and when there is more than one it
    // can run, a halted core takes the rest rather than waiting out
    // its idle budget.
    if cpu == 0 && crate::lapic::deadline_bsp_only()
        && threading::ready_due_deadlines() > 1 && !smp::ranked()
    {
        smp::kick_halted_core();
    }
}

/// Create a thread that runs in a page table of its own, left **unpublished**
/// so the caller can finish initialising it before anything can schedule it.
/// Finish with [`publish_task`].
///
/// `space_root` is installed in `CR3` whenever this thread is scheduled. The
/// address space must share the kernel's mappings — see
/// `akuma_mmu::UserAddressSpace::SHARED_PML4_SLOTS` — or the switch faults on the
/// instruction after `mov cr3`.
///
/// **There is no publish-immediately variant, on purpose.** There was one until
/// 2026-09-06, and the gap it leaves has bitten this target twice for the same
/// reason — a thread became schedulable before the caller had finished
/// describing it:
///
/// - `space_root` was once written *after* the spawn, and a LAPIC tick landing
///   between the two scheduled the thread with `space_root` still 0 — kernel
///   `CR3` — so `run_init`'s `sysret` into ring 3 fetched sshd's entry point
///   unmapped. Measured 2026-09-04, intermittent by timer phase: one boot served
///   ssh, the next died on the first user instruction.
/// - Every process thread needs its `Process` registered before it runs,
///   because `usermode::proc_entry` refuses to enter ring 3 without one.
///
/// With a second core the window is not a tick away but zero instructions away.
pub fn spawn_in_space_unpublished(entry: extern "C" fn() -> !, space_root: u64) -> Option<usize> {
    spawn_unpublished(entry, space_root, false, false)
}

/// Make a [`spawn_in_space_unpublished`] slot schedulable.
pub fn publish_task(task_slot: usize) {
    threading::publish_slot(task_slot);
}

/// Repoint the **running** thread's address space, and install it in `CR3` now.
///
/// `execve` rebuilds a spawned child's process in a fresh address space without
/// a `fork`; the thread keeps running but must switch page tables. The switch is
/// done here rather than left to the next `yield_now` because the caller
/// (`usermode::run_process`) re-enters ring 3 at a VA that only the new space
/// maps — a stale `CR3` would `#PF` on the first user instruction.
///
/// Safe to switch mid-flight: every space shares the kernel's upper-half
/// mappings, so the kernel stack this runs on stays mapped across `mov cr3`.
pub fn set_current_space_root(space_root: u64) {
    MACHINE[current()].space_root.store(space_root, Ordering::Relaxed);
    let want = if space_root == 0 {
        KERNEL_ROOT.load(Ordering::Relaxed)
    } else {
        space_root
    };
    if want != paging::active_root() {
        // `want` is either a live `UserAddressSpace` root (from `execve`'s
        // freshly-loaded image) or the kernel's own; both share the upper-half
        // mappings, which is what `activate`'s check confirms.
        paging::activate(want);
    }
}

/// Seed a not-yet-running `fork`/`vfork`/`clone(CLONE_VM)` child with the
/// ring-3 register file it must resume on, so it comes back as a true copy of
/// the parent's context (see `usermode::enter_user_mode_forked`). The child
/// inherits `%fs` because musl's post-fork fixups are `%fs`-relative, and the
/// register set because a C compiler assumes r12-r15/rbx survive the `syscall`.
///
/// `forked` is set in the same call rather than by a separate one, and that is
/// the point of it being here: the flag says "use the values above", so a path
/// that seeded the registers and forgot the flag — or set the flag with no
/// registers behind it — cannot be written. Before 5b slice 4 the flag was a
/// field on this target's own `Process`, one table away from the registers it
/// refers to.
///
/// # This is `akuma_threading::update_thread_context`'s x86_64 arm
///
/// It took a `(fs_base, gs_base, &[u64; 12])` triple until 2026-09-10 and was
/// called `seed_forked_task`. It takes the shared [`UserContext`] instead
/// because that type **is** this triple — `akuma-exec-core`'s x86_64 arm is
/// exactly what `syscall_entry` saves — and because the shared child-spawn
/// path (`akuma_exec::process::spawn_child_thread_and_publish`) describes a
/// child that way. One writer, reached from two spellings, is what stops the
/// tree's `fork` and this target's own from seeding a child differently;
/// registered as [`threading::ArchHooks::write_user_context`] and called
/// directly by `usermode::sys_fork` until that folds (slice 3).
///
/// # `pc`/`sp` are deliberately not copied here
///
/// A `UserContext` carries them and this writes neither. `UserCtx::user_rip` /
/// `user_rsp` are the *syscall entry* capture — written by the assembly on
/// every `syscall`, read by `sys_fork` to find where its own caller resumes —
/// and the authority for where a task (re-)enters ring 3 is
/// `ProcessImage::context`, which `usermode::enter_ring3` is handed and reads.
/// Writing them here would put a second copy of that in a second structure,
/// which is the staleness bug `UserContext::set_address_space_root`'s doc
/// describes, one field along.
pub fn write_user_context(task_slot: usize, ctx: &UserContext) {
    // `rax` has no home in `UserCtx`: both ring-3 entry points hard-code the
    // value ring 3 resumes with (`enter_user_mode_forked` does `xor eax, eax`,
    // `enter_user_mode` takes `entry_rax` and every caller passes 0), which
    // matches every context shared code builds — `set_child_return_zero` is
    // the only writer of the field. Say so if that ever stops being true,
    // rather than dropping a value silently.
    if ctx.rax != 0 {
        crate::serial::puts("  [sched] write_user_context: non-zero rax dropped\n");
    }
    // Under the BKL, and the slot is unpublished so no core can be running it.
    if let Some(m) = MACHINE.get(task_slot) {
        m.uctx.with_mut(|u| {
            u.fs_base = ctx.fs_base;
            u.gs_base = ctx.gs_base;
            u.saved_regs = ctx.regs;
            u.forked = 1;
        });
    }
}

/// Read a task slot's ring-3 register file back out as the shared
/// [`UserContext`] — **`akuma_threading::get_saved_user_context`'s x86_64
/// arm**, and the exact mirror of [`write_user_context`] above.
///
/// `None` for a slot that has never trapped in from ring 3. `user_rip == 0` is
/// what says so: the `syscall_entry` assembly writes it on every `syscall`, so
/// a zero there means the assembly has never run for this task — a kernel
/// thread, or a process task that was published moments ago and has not
/// reached its first instruction. A child built from that slot would resume at
/// address 0 with a zero stack, which is exactly the silent birth the AArch64
/// side refuses when it finds no live EL0 trap frame. `usermode::sys_fork`
/// made the same check by hand, one field at a time, before this existed.
///
/// `user_rsp` is checked too and for the same reason, and both are checked
/// rather than one: `enter_user_mode_forked` consumes the pair, and a child
/// with a good `rip` and a zero `rsp` faults on its first `push` instead of
/// its first fetch — a different-looking crash with the same cause.
///
/// `rax` is `0` and cannot be anything else: the assembly does not save it (it
/// carries the syscall number in and the return value out), so there is no
/// parent value to read. That is also the value a `fork` child wants, which
/// callers state for themselves with `UserContext::set_child_return_zero`
/// rather than lean on here.
pub fn read_user_context(task_slot: usize) -> Option<UserContext> {
    // Under the BKL. Reading the *running* slot is sound and is the common case
    // — `fork` reads its own caller's capture, which the entry assembly wrote
    // before this Rust ran and which nothing rewrites until the `sysret`.
    let uctx = MACHINE.get(task_slot)?.uctx.get();
    if uctx.user_rip == 0 || uctx.user_rsp == 0 {
        return None;
    }
    Some(UserContext {
        regs: uctx.saved_regs,
        sp: uctx.user_rsp,
        pc: uctx.user_rip,
        fs_base: uctx.fs_base,
        gs_base: uctx.gs_base,
        rax: 0,
    })
}

/// Give a freshly claimed slot its two stacks and its default machine state,
/// and answer the top of its kernel stack — **the stack half of a spawn**,
/// registered as [`threading::ArchHooks::prepare_task_slot`].
///
/// It is a hook because stacks are this target's on this architecture: a slot
/// leaks its pair on first use and a recycled slot reuses the pair it already
/// owns, where AArch64 takes stacks from `akuma-threading`'s own PMM-backed
/// pool. So the crate can claim a slot and seed a context into it, but it
/// cannot make one somewhere to stand.
///
/// [`spawn_unpublished`] is the other caller and calls it for the same reason,
/// which is the point of the split: this target's own spawn path and the
/// shared `spawn_user_closure_initializing` give a slot **one** initial
/// machine state, so a field reset in one and forgotten in the other cannot
/// exist.
///
/// Every field the picker or the switch reads is written here, not just the
/// two stacks — `space_root`, `pinned`, `daemon`, `idle`, the saved `UserCtx`
/// and the FPU area. A recycled slot must not inherit the previous occupant's:
/// a stale `space_root` puts the new task in a freed address space, a stale
/// `pinned` strands it on a core, and a stale `uctx` hands it a dead process's
/// `proc_slot`. The caller overrides `space_root`/`daemon` afterwards, while
/// the slot is still INITIALIZING.
/// Written at the **bottom** of every kernel and trap stack, and checked on
/// every context switch.
///
/// # Why this target needs its own
///
/// `akuma-threading` has canary machinery, and it does not cover these stacks:
/// it paints the ones *it* allocates from the PMM, and amd64 supplies its own
/// ([`guarded_stack`], two per task). The guard page stops a stack running off its
/// end; the canary, above it, also catches a **neighbour's** wild write, and an
/// overflow on a stack whose guard could not be made ([`unguarded_stacks`]).
///
/// That is the shape of the ssh/apk wedge: an off-CPU thread's saved `rflags`
/// comes back with bits nothing in this kernel sets, or an `iretq` frame comes
/// back with a `CS` whose upper half is a small integer — a word rewritten
/// while its owner was not looking
/// (`docs/archive/AKUMA_AMD64_SSH_WEDGE_CONTEXT_SWITCH_PF.md`). A canary does not
/// fix that; it says **which stack** and **which direction**, which no capture
/// so far has.
const STACK_CANARY: u64 = 0xC0FF_EE15_DEAD_BEEF;

/// Words of canary at each stack's base. Four, not one: a `memcpy`-shaped
/// overrun can step over a single word, and 32 bytes out of 32 KiB is free.
const CANARY_WORDS: usize = 4;

fn paint_canary(stack: &[AtomicU64]) {
    for w in &stack[..CANARY_WORDS] {
        w.store(STACK_CANARY, Ordering::Relaxed);
    }
}

fn canary_intact(stack: &[AtomicU64]) -> bool {
    stack[..CANARY_WORDS].iter().all(|w| w.load(Ordering::Relaxed) == STACK_CANARY)
}

/// Canary failures seen this boot. Non-zero means some thread wrote past the
/// bottom of a kernel stack.
static CANARY_FAILURES: AtomicU64 = AtomicU64::new(0);

/// How many canary failures to describe before going quiet — the same reason
/// the ring-0 `#DB` report is capped: a corrupted stack keeps being corrupt,
/// and a repeating line pushes the interesting part of the log out of the ring.
const CANARY_REPORT_LIMIT: u64 = 8;

/// Which of this file's four entries into the scheduler this core passed
/// through last, so a `[SWITCH NO-BKL]` report names the *path* rather than
/// only the slot numbers. One relaxed store per yield; read only by the report.
///
/// Stack walking was tried first and does not work here: a release build has no
/// frame pointers, the frame at the switch is two deep, and everything above it
/// is stale data from when the stack was used more deeply — three plausible-
/// looking symbols (`parse_directory`, `socket_egress`, `RawVecInner::
/// finish_grow`) that belonged to no live frame.
#[allow(clippy::declare_interior_mutable_const)]
const YIELD_TAG_ZERO: AtomicU32 = AtomicU32::new(0);
static YIELD_TAG: [AtomicU32; 8] = [YIELD_TAG_ZERO; 8];

fn note_yield(tag: u32) {
    if let Some(slot) = YIELD_TAG.get(smp::cpu_index()) {
        slot.store(tag, Ordering::Relaxed);
    }
}

fn yield_tag_name(tag: u32) -> &'static str {
    match tag {
        1 => "yield_now",
        2 => "block_current",
        3 => "block_until_deadline",
        4 => "finish",
        _ => "unknown",
    }
}

/// Context switches taken without the BKL — the invariant `try_yield`'s
/// `ON_CPU` argument rests on. `0` is the expected value.
/// How many times each slot has been switched **in**, and by which core last.
///
/// Written in `akuma_sched_amd64::switch_to`, the single point every resume passes through
/// — a kernel thread's first entry, a ring-3 thread's, and every one after. A
/// slot with `SWITCH_INS == 0` has therefore never executed a single
/// instruction, which is the distinction `ps` cannot draw: its `TIME` column is
/// `m:ss`, so a process that ran for 40 ms and one that was never given the CPU
/// both read `0:00`, and the `-j4` wedge hangs on telling those apart
/// (`docs/archive/AKUMA_AMD64_SELFHOST_BUILD_SLOWNESS.md` §12).
///
/// `LAST_CORE` is `NO_CPU` until the first switch-in, so it doubles as the
/// never-ran flag's witness rather than reading as core 0.
static SWITCH_INS: [AtomicU64; MAX_TASKS] = [const { AtomicU64::new(0) }; MAX_TASKS];

/// See [`SWITCH_INS`].
static LAST_CORE: [AtomicU32; MAX_TASKS] = [const { AtomicU32::new(NO_CPU) }; MAX_TASKS];

/// The last syscall number each slot *entered*, and how many it has entered in
/// all. `u32::MAX` = none yet.
///
/// Entry, not exit, and that is the point: a slot in `thread_state::WAITING` is
/// parked *inside* the call recorded here, so the pair `(state, LAST_SYSCALL)`
/// names where a thread is stuck without a stack walk. `SYSCALL_ENTRIES` is the
/// control — `0` means the thread never reached ring 3's syscall entry at all,
/// which together with `SWITCH_INS == 0` is the difference between "never
/// scheduled" and "scheduled once and died in userspace".
///
/// Recorded by [`note_syscall_entry`], from `usermode::syscall_handler`.
static LAST_SYSCALL: [AtomicU32; MAX_TASKS] = [const { AtomicU32::new(u32::MAX) }; MAX_TASKS];

/// See [`LAST_SYSCALL`].
static SYSCALL_ENTRIES: [AtomicU64; MAX_TASKS] = [const { AtomicU64::new(0) }; MAX_TASKS];

/// Zero every per-slot forensic counter for `slot`.
///
/// Called wherever a slot changes occupant. These counters are per *thread*,
/// not per slot index, and the whole question they answer — "was this one ever
/// scheduled, did it ever reach a syscall?" — is answered with the previous
/// occupant's numbers if they are not cleared. Measured on the instrument's
/// first boot: the three idle threads reported 11 syscalls each, ending in
/// `exit_group`, left behind by the boot self-tests' tasks in the same low
/// slots. `akuma_threading::claim_slot` clears the picker's own tallies for
/// the same reason.
fn reset_slot_counters(slot: usize) {
    if slot < MAX_TASKS {
        SWITCH_INS[slot].store(0, Ordering::Relaxed);
        LAST_CORE[slot].store(NO_CPU, Ordering::Relaxed);
        LAST_SYSCALL[slot].store(u32::MAX, Ordering::Relaxed);
        SYSCALL_ENTRIES[slot].store(0, Ordering::Relaxed);
        akuma_exec::threading::note_syscall_exit(slot);
    }
}

/// Record that the running slot has entered syscall `nr`. Two relaxed stores on
/// the syscall entry path; see [`LAST_SYSCALL`] for why this is worth them.
pub fn note_syscall_entry(nr: u64, args: [u64; 6]) {
    let slot = smp::current_task();
    if slot < MAX_TASKS {
        LAST_SYSCALL[slot].store(nr as u32, Ordering::Relaxed);
        SYSCALL_ENTRIES[slot].fetch_add(1, Ordering::Relaxed);
        // `/proc/<pid>/syscall`: which call a parked thread is in, readable from ring 3 without a reboot into a
        // tracing kernel. Seven relaxed stores.
        akuma_exec::threading::note_syscall_entry(slot, nr, args);
    }
}

/// The running slot is leaving its syscall (see [`note_syscall_entry`]).
pub fn note_syscall_exit() {
    akuma_exec::threading::note_syscall_exit(smp::current_task());
}

/// Every live slot, with the four facts that separate the ways a task can fail
/// to run. Allocation-free, bounded, BKL-held callers only.
///
/// # How to read a line
///
/// ```text
/// [SLOT] 64 st=1 gate=0 ins=0 core=- pick=0/1720043/0 wake=0 woken=0 gen=3 \
///        root=0x23862000 flags=--- pin=- pid=64
/// ```
///
/// - `st` is `akuma_exec_core::thread::thread_state` (0 FREE, 1 READY,
///   2 RUNNING, 3 TERMINATED, 4 INITIALIZING, 5 WAITING).
/// - `gate` is `ON_CPU`: non-zero means some core claims to be standing on that
///   stack. `gate=1` on a slot that no core is running is a **leaked gate**, and
///   `pick_next` will skip it forever.
/// - `ins` is [`SWITCH_INS`]. `ins=0` is "never scheduled, ever".
/// - `pick` is `hits/skipped-for-gate/skipped-for-pinning` from the picker
///   itself. `0/large/0` with `gate=1` is the leaked-gate hypothesis proven;
///   `0/0/0` means the picker never even considered the slot, so the fault is
///   in `st` — upstream of the scheduler.
/// - `wake`/`woken` are the deadline and waker flag for a `WAITING` slot:
///   `st=5 wake=0` is a thread that only a waker can release, i.e. the shape a
///   lost `futex`/pipe wakeup leaves behind.
///
/// The four rows to look for, in the order they answer the question: a slot
/// with `ins=0 pick=0/N/0` (leaked gate), `ins=0 pick=0/0/0 st=4` (published
/// late or never), `ins=0 pick=0/0/0 st=5` (parked before it ever ran — which
/// cannot happen, and would mean the state machine is the bug), and
/// `ins>0 st=5 wake=0` (ran, parked, lost its wakeup).
pub fn dump_slot_table() {
    use akuma_primitives::safe_print;
    // Census first, so the one-line answer survives even if the per-slot lines
    // are torn by a peer core's console writes.
    let mut by_state = [0u32; 6];
    let mut gated = 0u32;
    let mut gated_dead = 0u32;
    for slot in 0..MAX_TASKS {
        let (state, gate) = akuma_threading::slot_debug(slot);
        by_state[usize::from(state).min(5)] += 1;
        if gate != 0 {
            gated += 1;
            // A gate on a slot no core can be running: FREE or TERMINATED. This
            // is the leak, counted on its own because one of these is enough to
            // matter and it would otherwise hide among the running cores'.
            if state == 0 || state == 3 {
                gated_dead += 1;
            }
        }
    }
    safe_print!(192,
        "[SLOT] census core={} free={} ready={} running={} term={} init={} wait={} \
gated={} gated_dead={}\n",
        smp::cpu_index(), by_state[0], by_state[1], by_state[2], by_state[3],
        by_state[4], by_state[5], gated, gated_dead);
    for slot in 0..MAX_TASKS {
        let (state, gate) = akuma_threading::slot_debug(slot);
        let ins = SWITCH_INS[slot].load(Ordering::Relaxed);
        // Print what can still be the bug.
        //
        // A FREE slot with no gate is finished business — after a build most of
        // the table is exactly that, and without this filter the handful of
        // lines that matter arrive buried in 500 that do not. A *gated* dead
        // slot is the opposite: it is a leaked gate, the thing this dump was
        // built to find.
        //
        // **TERMINATED is never filtered when a pid still names the slot.** A
        // dead thread that some process still claims is the `pthread_join`
        // corpse: the joiner is parked on `clear_child_tid` and the thread it
        // is waiting for has already died, so the only thing that could have
        // woken it — `thread::teardown`'s write-and-wake — either never ran or
        // ran against the wrong key. That state is invisible from `ps`, which
        // lists processes, and it is what the second `-j4` wedge of 2026-09-18
        // turned out to contain: six TERMINATED slots and one live thread.
        let claimed = akuma_exec::process::pid_for_thread(slot).is_some();
        if state == 0 && gate == 0 {
            continue;
        }
        if state == 3 && gate == 0 && !claimed {
            continue;
        }
        let (hits, skip_gate, skip_pin) = akuma_threading::slot_pick_counts(slot);
        let (wake, woken, slot_gen) = akuma_threading::slot_wait_debug(slot);
        let core = LAST_CORE[slot].load(Ordering::Relaxed);
        // Under the BKL, the same discipline `akuma_sched_amd64::can_run` uses; `slot` is in
        // range by the loop bound.
        let (root, daemon, idle, pinned) = {
            let m = &MACHINE[slot];
            (
                m.space_root.load(Ordering::Relaxed),
                m.daemon.load(Ordering::Relaxed),
                m.idle.load(Ordering::Relaxed),
                m.pinned.load(Ordering::Relaxed),
            )
        };
        let pid = akuma_exec::process::pid_for_thread(slot);
        debug_assert_eq!(claimed, pid.is_some());
        let sc = LAST_SYSCALL[slot].load(Ordering::Relaxed);
        // `-1`, not `4294967295`: the sentinel has to read as "never called one"
        // at a glance, next to a column of small syscall numbers.
        let sc_show: i64 = if sc == u32::MAX { -1 } else { i64::from(sc) };
        let sc_n = SYSCALL_ENTRIES[slot].load(Ordering::Relaxed);
        // Where it parked — `akuma-threading`'s `#[track_caller]` record. The
        // file is trimmed to its basename: the full path is up to 60 characters
        // of `crates/akuma-…/src/`, and the line is already unambiguous.
        let (park_file, park_line) = akuma_threading::park_site(slot)
            .map_or(("-", 0), |(f, l)| (f.rsplit('/').next().unwrap_or(f), l));
        safe_print!(288,
            "[SLOT] {} st={} gate={} ins={} core={} pick={}/{}/{} wake={} woken={} \
sc={} scn={} gen={} root=0x{:x} daemon={} idle={} pin={} park={}:{} pid={:?}\n",
            slot, state, gate, ins, core, hits, skip_gate, skip_pin, wake, woken,
            sc_show, sc_n, slot_gen, root, u8::from(daemon), u8::from(idle), pinned,
            park_file, park_line, pid);
    }
    safe_print!(96, "[SLOT] --- end ---\n");
}

/// Switches into a non-idle task with no TLS base of its own, from one that had
/// one — the window the unconditional `%fs` restore in `akuma_sched_amd64::switch_to`
/// closes. Diagnostics only; reported by the boot suite.
static STALE_FS_WINDOWS: AtomicU64 = AtomicU64::new(0);

/// How many times a switch handed a task a `%fs` it did not own. See
/// [`STALE_FS_WINDOWS`].
#[must_use]
pub fn stale_fs_windows() -> u64 {
    STALE_FS_WINDOWS.load(Ordering::Relaxed)
}

static SWITCH_WITHOUT_BKL: AtomicU64 = AtomicU64::new(0);

/// Switches taken without the kernel lock held (`0` is the expected value).
#[must_use]
pub fn switches_without_bkl() -> u64 {
    SWITCH_WITHOUT_BKL.load(Ordering::Relaxed)
}

/// Switch-ins whose slot named a page-table root the PMM already has back — the
/// F8 tripwire in `akuma_sched_amd64::switch_to`. `0` is the expected value.
///
/// A non-zero count means the address-space free gate let an L0 go while a task
/// slot was still carrying it, and the switch **demoted** the slot to the kernel
/// root instead of installing it. The process concerned is dead either way; the
/// difference is that the machine is not.
static FREED_CR3_TRIPS: AtomicU64 = AtomicU64::new(0);

/// How many switch-ins hit the freed-root tripwire. See [`FREED_CR3_TRIPS`].
#[must_use]
pub fn freed_cr3_trips() -> u64 {
    FREED_CR3_TRIPS.load(Ordering::Relaxed)
}

/// Kernel-stack canary failures seen this boot (`0` is the expected value).
#[must_use]
pub fn stack_canary_failures() -> u64 {
    CANARY_FAILURES.load(Ordering::Relaxed)
}

/// Check both of a slot's stacks, reporting the first few failures.
///
/// Called for the outgoing and the incoming thread of every switch: the
/// outgoing one names a thread that has just overflowed, the incoming one names
/// a victim *before* it resumes onto a frame somebody else rewrote.
fn check_canaries(slot: usize, when: &str) {
    let Some(stacks) = MACHINE[slot].active_stacks() else {
        return; // never given stacks: nothing to check
    };
    for (stack, which) in [(stacks.kernel, "kernel"), (stacks.trap, "trap")] {
        let base = stack.as_ptr() as usize;
        if canary_intact(stack) {
            continue;
        }
        let n = CANARY_FAILURES.fetch_add(1, Ordering::Relaxed);
        if n < CANARY_REPORT_LIMIT {
            serial::puts("[STACK CANARY] slot=");
            serial::put_dec(slot as u64);
            serial::puts(" ");
            serial::puts(which);
            serial::puts(" base=0x");
            serial::put_hex(base as u64);
            serial::puts(" at=");
            serial::puts(when);
            serial::puts(" core=");
            serial::put_dec(smp::cpu_index() as u64);
            serial::puts(" w0=0x");
            serial::put_hex(stack[0].load(Ordering::Relaxed));
            serial::puts("\n");
        }
        // Repaint, so the next check reports a *new* overflow rather than this
        // one again on every switch for the rest of the boot.
        paint_canary(stack);
    }
}

/// The running task's `UserCtx` slot, if this core has published one.
fn current_uctx_cell() -> Option<&'static BorrowCell<UserCtx>> {
    // Null before the first switch on a core (and for nothing else): the pointer
    // is always `MACHINE[slot].uctx.as_ptr()` (`akuma_sched_amd64::switch_to`, `init`), so the
    // slot's own cell *is* the thing it names — reached by index, not dereferenced.
    if smp::current_uctx().is_null() {
        return None;
    }
    let cell = &MACHINE.get(smp::current_task())?.uctx;
    debug_assert_eq!(cell.as_ptr(), smp::current_uctx(), "current_uctx is not this task's cell");
    Some(cell)
}

/// Run `f` on the running task's `UserCtx`, or `None` when this core has none
/// (the boot task before its first switch).
///
/// Replaces `unsafe { let u = smp::current_uctx(); if !u.is_null() { (*u).… } }`,
/// which appeared at nine sites. The `BorrowCell` is the discipline those blocks
/// stated in a comment ("only this task writes these fields"): it panics rather
/// than hand out a second `&mut` if that is ever false. The assembly that reads
/// the record by offset is outside what a cell can see, but it only runs while no
/// Rust borrow of the task's own record is open (syscall entry/exit). Keep `f`
/// trivial: a closure that re-enters this function panics.
pub fn with_current_uctx<R>(f: impl FnOnce(&mut UserCtx) -> R) -> Option<R> {
    current_uctx_cell().map(|c| c.with_mut(f))
}

/// Run `f` on the running task's signal-frame FP image (`Machine::sig_fx`), or `None`
/// when this core has no task.
pub fn with_current_sig_fx<R>(f: impl FnOnce(&mut FxArea) -> R) -> Option<R> {
    current_uctx_cell()?;
    MACHINE.get(smp::current_task()).map(|m| m.sig_fx.with_mut(f))
}

/// As [`with_current_uctx`], shared: any number of readers may overlap.
pub fn read_current_uctx<R>(f: impl FnOnce(&UserCtx) -> R) -> Option<R> {
    current_uctx_cell().map(|c| c.with(f))
}

pub fn prepare_task_slot(slot: usize) -> Option<usize> {
    akuma_sched_amd64::prepare_task_slot::<Amd64>(slot)
}

/// Point an **unpublished** slot's page-table root at `root`.
///
/// The slot-indexed counterpart of [`set_current_space_root`], and deliberately
/// without its `mov cr3`: this task is not running, so the switch that picks it
/// up installs the root from here. Writing `CR3` on its behalf would install a
/// foreign address space on the core doing the spawning.
///
/// A task the shared child-spawn path created arrives with `space_root` 0 —
/// kernel `CR3` — because [`prepare_task_slot`] has no `Process` to read one
/// from. This is what supplies it, and forgetting it is not subtle: the first
/// switch into the child runs ring-3 code with the kernel's page tables.
pub fn set_task_space_root(task_slot: usize, root: u64) {
    // Under the BKL; the slot is unpublished, so no core can be running it.
    if let Some(m) = MACHINE.get(task_slot) {
        m.space_root.store(root, Ordering::Relaxed);
    }
}

/// The page-table root a task slot will be given on its next switch-in — the
/// value `akuma_sched_amd64::switch_to` writes to `CR3`, `0` meaning [`kernel_root`].
///
/// A **diagnostic** reader, for the fatal-exception dump and the freed-root
/// tripwire: a `CR3` that names a torn-down address space is invisible in the
/// register file (it is just a number), and the only thing that can say where
/// it came from is the slot that carries it.
#[must_use]
pub fn task_space_root(task_slot: usize) -> u64 {
    // Unsynchronised on purpose — the callers are a crashing core and a switch
    // that already holds the slot — and out-of-range slots answer 0 rather than
    // indexing.
    MACHINE.get(task_slot).map_or(0, |m| m.space_root.load(Ordering::Relaxed))
}

/// Release a [`spawn_in_space_unpublished`] slot that will never be published.
///
/// The crate marks it `TERMINATED` rather than `FREE`, which is the same
/// distinction this file used to draw with `Finished`: the slot owns two leaked
/// 32 KiB stacks and the next occupant reuses them, so handing it back as
/// pristine would leak the pair.
pub fn abandon_unpublished(task_slot: usize) {
    // Under the BKL; never published, so no core can be running it.
    if let Some(m) = MACHINE.get(task_slot) {
        m.space_root.store(0, Ordering::Relaxed);
        m.uctx.set(UserCtx::new());
    }
    threading::abandon_slot(task_slot);
}

/// Create a daemon thread: one that runs for the life of the kernel and is not
/// counted by [`all_user_tasks_finished`]. The netpoll loop is the only caller.
///
/// The `daemon` flag is written before publication, not after: the flag's whole
/// job is to keep this thread out of that tally, and a tick landing between the
/// spawn and the flag write would publish a not-yet-daemon thread — the boot
/// drive loop would then wait for a death a never-exiting daemon never reaches.
pub fn spawn_daemon(entry: extern "C" fn() -> !) -> Option<usize> {
    spawn_ready(entry, 0, true)
}

/// [`spawn_daemon`] pinned to core `cpu`: it never runs anywhere else.
///
/// For a thread whose
/// state lives in one core's registers — the SVM hypervisor's run loop (`kvm/linux.rs`),
/// whose `EFER.SVME` and host save area are per core.
pub fn spawn_daemon_on(entry: extern "C" fn() -> !, cpu: usize) -> Option<usize> {
    spawn_pinned(entry, cpu, false)
}

/// [`spawn_daemon_on`] on a large stack (`LARGE_STACK_SIZE`, 128 KiB, kernel and trap each).
///
/// For a daemon whose call chains need more than [`STACK_SIZE`] — the KVM VM task
/// and its vCPU workers (`docs/archive/KERNEL_STACK_FRAMES.md`). A stack has no guard
/// page, so an overflow corrupts the heap instead of faulting: measure before choosing
/// (`scripts/check_stack_frames.py --chains`).
pub fn spawn_daemon_on_large(entry: extern "C" fn() -> !, cpu: usize) -> Option<usize> {
    spawn_pinned(entry, cpu, true)
}

/// [`spawn_daemon`] on a large stack; see [`spawn_daemon_on_large`].
pub fn spawn_daemon_large(entry: extern "C" fn() -> !) -> Option<usize> {
    let slot = spawn_unpublished(entry, 0, true, true)?;
    publish_task(slot);
    Some(slot)
}

fn spawn_pinned(entry: extern "C" fn() -> !, cpu: usize, large: bool) -> Option<usize> {
    let slot = spawn_unpublished(entry, 0, true, large)?;
    // Before publication, like every other field the picker reads.
    MACHINE[slot].pinned.store(cpu as u32, Ordering::Relaxed);
    publish_task(slot);
    Some(slot)
}

/// [`spawn`] with the space root and daemon flag set before the slot becomes
/// schedulable. Every field the scheduler or the picker reads is in place before
/// publication — that ordering is the whole point; see
/// [`spawn_in_space_unpublished`].
fn spawn_ready(entry: extern "C" fn() -> !, space_root: u64, daemon: bool) -> Option<usize> {
    let slot = spawn_unpublished(entry, space_root, daemon, false)?;
    publish_task(slot);
    Some(slot)
}

/// Create a thread in the kernel's own address space (`space_root` 0).
pub fn spawn(entry: extern "C" fn() -> !) -> Option<usize> {
    spawn_ready(entry, 0, false)
}

/// Claim a slot, give it stacks, seed its entry context and fill in its machine
/// state — everything but publication.
///
/// Slot **recycling** is the crate's now (`claim_slot` takes a `TERMINATED`
/// slot no core is executing), but the stacks are still this file's: a recycled
/// slot reuses the pair it already owns, so the leak is bounded by
/// [`MAX_TASKS`] rather than by how many processes ever ran.
///
/// Before recycling existed, nothing ever released a slot: the table was a
/// ceiling on **total processes for the life of the boot**, and a shell hit it
/// at ~500 `fork`s with 1.5 GB free and the process table almost empty. `sh`
/// reported `can't fork: Out of memory`, naming the one resource that was not
/// exhausted.
fn spawn_unpublished(
    entry: extern "C" fn() -> !,
    space_root: u64,
    daemon: bool,
    large: bool,
) -> Option<usize> {
    let slot = threading::claim_slot()?;
    ENTRY_OF[slot].store(entry as usize, Ordering::Relaxed);

    // The stacks and every default the picker reads — shared with the crate's
    // own `spawn_user_closure_initializing`, so this target's spawn path and
    // the tree's cannot describe a fresh slot two different ways.
    let prepared = if large {
        akuma_sched_amd64::prepare_task_slot_large::<Amd64>(slot)
    } else {
        prepare_task_slot(slot)
    };
    let Some(stack_top) = prepared else {
        threading::abandon_slot(slot);
        return None;
    };

    threading::seed_entry(slot, stack_top, entry);

    // The two `prepare_task_slot` cannot know: the caller's address space and
    // whether this thread counts towards the boot's live-task tally. Written
    // while the slot is still INITIALIZING, which is the whole reason there is
    // no publish-immediately variant.
    // Under the BKL; the slot is INITIALIZING, so nothing runs on it.
    let m = &MACHINE[slot];
    m.space_root.store(space_root, Ordering::Relaxed);
    m.daemon.store(daemon, Ordering::Relaxed);
    Some(slot)
}

/// Mark the running thread finished and switch away for good.
///
/// The thread's address space is somebody else's to free from here on — the
/// parent's `waitpid`, a self-test's teardown — and they may do so the moment
/// the switch drops the BKL, which is before this core has moved. So this core
/// leaves the space *first*: with `CR3` on the kernel root, a freed and reused
/// PML4 frame is nothing this core will ever walk again. Measured 2026-09-05
/// (`SMP=4`): without this, a reaped root frame came back as the next spawn's
/// root, the same `CR3` value skipped the flush, and the new process ran on the
/// dead one's TLB entries — `hello` read a garbage `argc`, busybox `#GP`'d
/// walking `argv`.
pub fn finish() -> ! {
    note_yield(4);
    // Under the BKL.
    MACHINE[current()].space_root.store(0, Ordering::Relaxed);
    // The kernel root maps this stack and everything below.
    paging::activate(KERNEL_ROOT.load(Ordering::Relaxed));
    threading::finish_current()
}

/// Let a pending timer tick be delivered, then mask again.
///
/// # The bug this exists for
///
/// `net::uptime_us()` is the LAPIC tick counter, and it only advances when the
/// timer vector runs. A syscall runs with `IF` clear (`IA32_FMASK`), and the
/// **only** place the scheduler re-enables it is [`idle_loop`]'s `sti; hlt; cli`
/// — which the picker reaches only when nothing else is runnable. So a
/// kernel-side drive loop that spins while *any* other thread is also spinning
/// in the kernel sees a **frozen clock**: two threads bounce off each other
/// through `yield_now` forever, the idle thread is never picked, and every
/// deadline computed against `uptime_us` is unreachable.
///
/// Measured 2026-09-06 by `scripts/futex_suite.py`'s `futexops`: a `FUTEX_WAIT`
/// with a 400 ms timeout never returned, because the only other runnable thread
/// was in `nanosleep` — which on this target is `yield_now`. The probe reported
/// it as a requeue bug; the requeue was fine and the clock was stopped.
///
/// # Why this is safe with the BKL held
///
/// `timer_dispatch` takes **no lock**: `lapic::on_tick` is two atomic increments,
/// and [`preempt_if_needed`] returns immediately unless the tick landed in ring
/// 3 or in the idle loop — neither of which is true of a caller here. So the tick
/// advances the clock and switches nothing. Interrupt gates mask `IF` for the
/// handler's duration, so it cannot nest, and every thread has its own trap
/// stack.
///
/// Deliberately **not** folded into [`yield_now`]: that is also called from
/// inside the timer handler ([`preempt_if_needed`]), where opening an interrupt
/// window would let the vector nest, which the gate type exists to prevent.
///
/// `sti` takes effect only after the following instruction, so the `nop` is the
/// window and a pending tick is recognised at the boundary before `cli`.
pub fn allow_tick() {
    // The bracket below is written for `IF` clear: it drops the BKL and arms the
    // one-shot before the halt, and a tick switching the caller out in between would
    // halt it later on a stale deadline. A `ring0-preempt` syscall calls this with `IF`
    // set, so mask for the bracket and give the caller its flag back after: the x86
    // `wfi`/`irq_window` end in `cli`, and a caller left masked would run the rest of
    // its syscall unpreemptible behind its back.
    let saved = akuma_cpu::daif::save_and_mask_irq();
    allow_tick_masked();
    akuma_cpu::daif::restore(saved);
}

/// [`allow_tick`]'s body, entered with `IF` clear.
fn allow_tick_masked() {
    // **`hlt`, not `nop`, when the tick is what we are waiting for.**
    //
    // This was `sti; nop; cli`: open a one-instruction window, let a pending
    // tick land, mask again. Correct, and it is also why this target burned a
    // whole host core doing nothing. `akuma_threading::schedule_blocking`'s x86
    // arm ends with
    //
    // ```text
    // if !try_yield() { (arch().allow_tick)(); }   // and loop
    // ```
    //
    // — so the *last* thread to park spins through this window at full speed
    // until its deadline, instead of sleeping until the tick that will serve
    // it. Measured 2026-09-13 on the Firecracker rig: an idle guest with
    // nothing but `sshd` running held its vCPU thread at **102% of a host
    // core**, and `sched::tick_profile` showed `idle=0` — the idle loop, which
    // does halt, was never reached, because someone was always runnable.
    //
    // `hlt` waits for the same interrupt the `nop` was hoping to catch, and
    // wakes on anything else that matters too. The safety argument is
    // unchanged: `sti` opens the window, the timer vector takes no lock and
    // does not switch away from kernel code, and `cli` restores the mask the
    // caller had.
    //
    // **Unless the timer is not running.** `lib.rs` arms it only when there is
    // a network, and a `hlt` with no timer and no device interrupt is a core
    // that never comes back. That boot keeps the old spin, which is the
    // behaviour it has always had.
    if crate::lapic::timer_running() {
        // The boot task is also the BSP's idle context. Its park reaches
        // this halt instead of idle_loop. Give ranked wakes the same
        // announce/recheck handshake here, only for that context.
        let boot_idle = smp::ranked() && current() == 0 && threading::slot_is_waiting(0);
        if boot_idle {
            smp::set_halted(true);
            if threading::runnable_exists() || !threading::slot_is_waiting(0) {
                smp::set_halted(false);
                // The preferred picker may be queued behind us. Match
                // idle_loop's lock release before retrying the scan.
                smp::bkl_drop_window();
                return;
            }
        }
        ALLOW_TICK_HALTS.fetch_add(1, Ordering::Relaxed);
        // A core whose only idle is this halt (the BSP, whose boot task parks here rather than
        // in `idle_loop`) must still pick up an `epp=` request: `set_epp` kicks every core and
        // each applies the request for itself before halting. Without it the BSP kept the
        // firmware's P-state whenever the `epp=` write ran on another core (`cppc_cores=11`).
        crate::power::cppc_apply_local();
        // Release the BKL across the halt. Every caller sits in a loop that
        // re-checks its own exit condition after this returns (the futex
        // wait's membership test, `schedule_blocking`'s deadline/wake
        // re-read), so a peer that took the lock meanwhile and woke us is
        // handled by the re-check — that re-check is the contract, the same
        // one `idle_loop`'s release-around-`hlt` uses. Holding the lock
        // through the halt is what turned an SMP>1 boot into a `[BKL] stuck`
        // storm: the netpoll daemon parked BKL-held between laps and the
        // three peer cores spun on `bkl_enter` until sshd never answered
        // (measured 2026-09-17, Firecracker `vcpu_count=4`).
        let held = crate::smp::bkl_held();
        if held {
            crate::smp::bkl_leave();
        }
        // The parked caller's own deadline is in `WAKE_TIMES`; halt until it,
        // not until the next tick (`lapic::arm_deadline`).
        crate::lapic::arm_deadline();
        // Interrupts on for exactly the `hlt`, then off again — the same
        // bracket `idle_loop` uses.
        let halt_tsc = begin_halt();
        let halt_started_us = akuma_primitives::clock::uptime_us();
        akuma_cpu::park::wfi();
        if boot_idle {
            smp::set_halted(false);
        }
        note_halted(halt_tsc);
        crate::lapic::restore_periodic();
        // A halt is not CPU time: credit it back to the caller exactly as `idle_loop` does for
        // the idle thread, or a task whose only wait is this one (the VM task, the netpoll
        // daemon) is billed for every second it sleeps and `/proc/stat` reads its core as
        // 100% busy against a TSC-measured 12% (`docs/archive/KVM_CPU_ACCOUNTING.md`).
        threading::credit_halted_time(threading::current_thread_id(), halt_started_us);
        if held {
            crate::smp::bkl_enter();
        }
    } else {
        ALLOW_TICK_SPINS.fetch_add(1, Ordering::Relaxed);
        // Interrupts on for exactly one instruction.
        akuma_cpu::park::irq_window();
    }
}

/// Per core: TSC cycles spent inside a halt (`idle_loop`'s and [`allow_tick`]'s), the one
/// measure of "this core slept" that does not depend on which task was current. The tick
/// accounting bills an `allow_tick` halt to the task that called it, so a core whose only task
/// halts that way reads 100% busy in `/proc/stat` while it is asleep.
static HALT_TSC: [AtomicU64; crate::smp::MAX_CPUS] = [const { AtomicU64::new(0) }; crate::smp::MAX_CPUS];

/// Cycles `core` has spent halted since boot (see [`HALT_TSC`]).
#[must_use]
pub fn halted_tsc(core: usize) -> u64 {
    HALT_TSC.get(core).map_or(0, |c| c.load(Ordering::Relaxed))
}

/// Per core: the TSC at which the halt now in progress began, 0 when the core
/// is awake. Lets a reader count a halt before it ends, so `/proc/stat`'s busy
/// time does not grow through a long sleep and then drop when it is credited.
static HALT_SINCE: [AtomicU64; crate::smp::MAX_CPUS] = [const { AtomicU64::new(0) }; crate::smp::MAX_CPUS];
/// Cores inside a halt right now (`power-stats`).
#[cfg(feature = "power-stats")]
static HALTING: AtomicU32 = AtomicU32::new(0);
/// TSC when the last core joined an all-cores halt (valid while `HALTING`
/// equals the online count).
#[cfg(feature = "power-stats")]
static ALL_IDLE_SINCE: AtomicU64 = AtomicU64::new(0);
/// Cycles every online core spent halted at once, and how many such spells.
/// The package can reach its deepest idle only inside them.
#[cfg(feature = "power-stats")]
static ALL_IDLE_TSC: AtomicU64 = AtomicU64::new(0);
#[cfg(feature = "power-stats")]
static ALL_IDLE_SPELLS: AtomicU64 = AtomicU64::new(0);

/// Mark this core as entering a halt; returns the start TSC for [`note_halted`].
#[inline]
fn begin_halt() -> u64 {
    let now = akuma_cpu::tsc::rdtsc();
    HALT_SINCE[smp::cpu_index()].store(now, Ordering::Release);
    #[cfg(feature = "power-stats")]
    if HALTING.fetch_add(1, Ordering::AcqRel) + 1 >= smp::online_cpus() as u32 {
        ALL_IDLE_SINCE.store(now, Ordering::Release);
        ALL_IDLE_SPELLS.fetch_add(1, Ordering::Relaxed);
    }
    now
}

/// Add the cycles since `since` to this core's halted total.
///
/// The in-progress mark is cleared **before** the total grows: a reader
/// ([`halted_tsc_now`]) that sees the mark set and the total unchanged counts
/// the halt once, and one that sees the total change retries.
#[inline]
fn note_halted(since: u64) {
    crate::wakepath::halt_exit();
    let now = akuma_cpu::tsc::rdtsc();
    let spent = now.wrapping_sub(since);
    #[cfg(feature = "power-stats")]
    if HALTING.fetch_sub(1, Ordering::AcqRel) >= smp::online_cpus() as u32 {
        let start = ALL_IDLE_SINCE.load(Ordering::Acquire);
        ALL_IDLE_TSC.fetch_add(now.saturating_sub(start), Ordering::Relaxed);
    }
    let cpu = smp::cpu_index();
    HALT_SINCE[cpu].store(0, Ordering::Release);
    HALT_TSC[cpu].fetch_add(spent, Ordering::Release);
}

/// [`halted_tsc`] plus the halt `core` is in right now, if any.
#[must_use]
pub fn halted_tsc_now(core: usize) -> u64 {
    let (Some(total), Some(since)) = (HALT_TSC.get(core), HALT_SINCE.get(core)) else { return 0 };
    loop {
        let t1 = total.load(Ordering::Acquire);
        let s = since.load(Ordering::Acquire);
        let t2 = total.load(Ordering::Acquire);
        if t1 == t2 {
            return if s == 0 { t1 } else { t1 + akuma_cpu::tsc::rdtsc().saturating_sub(s) };
        }
    }
}

/// Cycles all online cores spent halted at once (including a spell in
/// progress), and the number of such spells; `None` without `power-stats`.
#[must_use]
// `None` is the answer of a build without `power-stats`; the lint sees one build.
#[allow(clippy::unnecessary_wraps)]
pub fn all_idle_tsc() -> Option<(u64, u64)> {
    #[cfg(feature = "power-stats")]
    {
        let mut t = ALL_IDLE_TSC.load(Ordering::Relaxed);
        if HALTING.load(Ordering::Acquire) >= smp::online_cpus() as u32 {
            t += akuma_cpu::tsc::rdtsc().saturating_sub(ALL_IDLE_SINCE.load(Ordering::Acquire));
        }
        Some((t, ALL_IDLE_SPELLS.load(Ordering::Relaxed)))
    }
    #[cfg(not(feature = "power-stats"))]
    None
}

/// Times task slot `tid` was switched in (`/proc/<pid>/status`'s `switch_ins:`).
#[must_use]
pub fn switch_ins(tid: usize) -> Option<u64> {
    SWITCH_INS.get(tid).map(|c| c.load(Ordering::Relaxed))
}

/// Times [`idle_loop`] put the core to sleep.
///
/// The other half of "did the core sleep": a park either switches to the idle
/// thread (which halts here) or, when the parking thread is the only one left,
/// halts inside [`allow_tick`]. A check that counts one and not the other reads
/// a sleeping kernel as a spinning one — which is exactly what the first two
/// versions of the boot check did.
static IDLE_HALTS: AtomicU64 = AtomicU64::new(0);

/// [`allow_tick`] calls that slept until the next interrupt.
static ALLOW_TICK_HALTS: AtomicU64 = AtomicU64::new(0);
/// [`allow_tick`] calls that opened a one-instruction window and returned — the
/// no-timer fallback.
static ALLOW_TICK_SPINS: AtomicU64 = AtomicU64::new(0);

/// `(halts, spins)` — how the kernel spends a wait: halts counts both
/// [`allow_tick`]'s sleep and [`idle_loop`]'s.
///
/// The pair is the regression check on the 2026-09-13 fix: a wait that halts
/// calls this once per tick, and one that spins calls it as fast as the CPU
/// can loop. Counting both separates "it slept" from "it could not".
#[must_use]
pub fn allow_tick_counts() -> (u64, u64) {
    (
        ALLOW_TICK_HALTS.load(Ordering::Relaxed) + IDLE_HALTS.load(Ordering::Relaxed),
        ALLOW_TICK_SPINS.load(Ordering::Relaxed),
    )
}

/// Switch to the next runnable thread, round-robin.
///
/// A no-op when nothing else is runnable — deliberately, so a lone thread
/// calling this in a loop makes progress rather than deadlocking against itself.
///
/// **Every yield lets the other cores in first.** The lock is dropped and
/// retaken before the thread table is even looked at — and the ticket lock is
/// FIFO, so a core already spinning for it gets it now, not after this core's
/// next idea. The first version dropped it only when there was nothing to switch
/// to, and that was a livelock, measured 2026-09-05 with `SMP=4 STRACE=1`: a
/// shell and the boot thread took turns on the boot core, each yield finding the
/// other runnable, while the shell's forked child sat on core 2 spinning in
/// `syscall_handler`'s `bkl_enter` for the `execve` it never got to make. Two
/// threads on one core is enough to keep a lock that is only released "when
/// idle" held forever.
///
/// The drop window is here rather than inside the crate's switch because it is
/// this target's lock: `akuma-threading` has no idea the BKL exists beyond the
/// depth it is handed.
pub fn yield_now() {
    note_yield(1);
    // **A yield is where a polling kernel thread hears a shootdown.** Ring 0
    // runs with `IF` clear, so a kernel loop that polls by yielding — the boot
    // suite's `run_sh_capture` driving `sys_read` + `sys_waitpid` — takes no
    // IPI unless its core goes idle, and while it holds the BKL it never sits
    // in the ticket wait whose assist would ack instead. A `fork` on the other
    // core (its share pass broadcasts BKL-free) then spun in `wait_for_acks`
    // for as long as the poller polled: `[TLB] stuck … missing=<poller's core>`
    // and a timed-out child, 2 of 4 `SMP=2` boots under host load
    // (`docs/archive/AMD64_YIELD_POLLER_SHOOTDOWN_DEAF.md`). Servicing here is
    // the IPI landing at this instruction; nothing pending costs one load.
    crate::shootdown::masked_wait_assist();
    smp::bkl_drop_window();
    if smp::take_need_resched() {
        TICK_YIELDS.fetch_add(1, Ordering::Relaxed);
    }
    // **The switch requires the BKL, and `bkl_drop_window` above does not
    // supply it** — it is a no-op for a caller that did not hold the lock in
    // the first place, and several of this file's ~20 callers are exactly that
    // (kernel wait loops: `net.rs`'s `blocking_relax`, `console.rs`,
    // `fd.rs`, the `smp.rs` drive loops).
    //
    // `try_yield`'s cross-core safety argument is that `ON_CPU` is cleared
    // for the outgoing thread *before* the stack moves, and that no peer can
    // observe the clear until this core releases the kernel lock. With no lock
    // held there is nothing to release: the clear is visible at once, a peer's
    // `pick_next` takes the outgoing slot while this core is still standing
    // on its stack, loads its stale saved `rsp` and runs there. Two cores, one
    // stack — which is the ssh/apk wedge, arriving as a `popfq` that restores
    // impossible `rflags`, an `iretq` frame with a small integer in the high
    // half of `CS`, and frame words that change between two reads
    // (`docs/archive/AKUMA_AMD64_SSH_WEDGE_CONTEXT_SWITCH_PF.md`).
    //
    // Measured before the fix: `[SWITCH NO-BKL] … via=yield_now`, four times in
    // one `apk update` boot, always on a secondary core.
    //
    // Take it, switch, and put it back exactly as found. Holding the lock
    // across a switch is this kernel's normal state, not a new idea — the BKL
    // belongs to the *core*, every kernel task is born holding it, and
    // `idle_loop` is entered with it at depth 1. **Not** "skip the switch when
    // unlocked": these are wait loops with no other way to make progress, and a
    // kernel thread spinning in ring 0 is only *asked* to reschedule by the
    // tick, never forced — so refusing to switch would livelock them.
    //
    // **No exception for a thread inside a dropped-BKL window** (a blocking
    // network recv/send under `no-bkl-network`), REMOVED 2026-09-26. Letting
    // such a thread switch lockless was the same lockless switch
    // [`block_current`] reverted on 2026-09-20, reached through this door
    // instead: the thread it resumes was switched out holding the core's lock
    // and carries on believing it still does. Two metal hangs ended exactly
    // like the reverted experiment's — `[SWITCH NO-BKL] from=4 to=2 core=2
    // via=yield_now`, then silence (the netpoll probe stopped mid-cadence).
    // The window's owner is unaffected: `bkl_leave` below puts the lock back
    // after the switch, so it resumes as unlocked as it asked to be. The
    // starvation that exception was added for (a hung `chat_once` read
    // holding `[BKL] stuck: owner=N` for 27+ s, 2026-09-20) needs a fix that
    // does not switch without the lock.
    let held = smp::bkl_held();
    if !held {
        YIELDS_THAT_TOOK_BKL.fetch_add(1, Ordering::Relaxed);
        smp::bkl_enter();
    }
    threading::yield_now();
    if !held {
        // The lock belongs to the core and travels with it across the switch,
        // so this core holds it again now whoever resumed us handed it over.
        smp::bkl_leave();
    }
}

/// Yields that arrived without the BKL and had to take it for the switch.
///
/// Not asserted zero — a non-zero count is [`yield_now`]'s guard *working*, and
/// the kernel wait loops that reach it unlocked are legitimate. The assertion
/// is [`switches_without_bkl`], which must stay at zero: that one counts
/// switches that actually happened with no lock.
static YIELDS_THAT_TOOK_BKL: AtomicU64 = AtomicU64::new(0);

/// How many yields had to take the BKL for their switch.
#[must_use]
pub fn yields_that_took_bkl() -> u64 {
    YIELDS_THAT_TOOK_BKL.load(Ordering::Relaxed)
}

// ---------------------------------------------------------------------------
// Smoke test
// ---------------------------------------------------------------------------

const ROUNDS: u64 = 4;
const WORKERS: usize = 3;

/// Per-worker round counters.
static COUNTERS: [AtomicU64; WORKERS] = [const { AtomicU64::new(0) }; WORKERS];
/// Per-worker checksums, accumulated in a *local* across yields.
static CHECKSUMS: [AtomicU64; WORKERS] = [const { AtomicU64::new(0) }; WORKERS];

/// Body shared by the three workers.
///
/// The accumulator is a **local**. It is read and written across a `yield_now`,
/// so if the switch failed to preserve this task's stack or its callee-saved
/// registers, the checksum comes out wrong — which is the property that
/// distinguishes a real context switch from a function call that happens to
/// return.
///
/// Each round yields explicitly. An earlier version *waited* for the timer to
/// request a reschedule before yielding, which stopped working the moment
/// preemption existed: the flag was consumed inside the interrupt handler, so a
/// worker polling for it in ring 0 could never observe it and spun out its
/// whole budget. That the tick drives scheduling is now measured by
/// `TICK_YIELDS` instead — yields that found the request set — which counts the
/// thing directly rather than inferring it from a flag two parties race for.
fn worker_body(id: usize) -> ! {
    let mut acc: u64 = 0;
    for round in 0..ROUNDS {
        acc = acc.wrapping_mul(31).wrapping_add(round + id as u64);

        COUNTERS[id].fetch_add(1, Ordering::Relaxed);

        yield_now();
    }
    CHECKSUMS[id].store(acc, Ordering::Relaxed);
    finish();
}

extern "C" fn worker0() -> ! {
    worker_body(0);
}
extern "C" fn worker1() -> ! {
    worker_body(1);
}
extern "C" fn worker2() -> ! {
    worker_body(2);
}

/// What `worker_body` should produce for `id`, computed independently.
fn expected_checksum(id: u64) -> u64 {
    let mut acc: u64 = 0;
    for round in 0..ROUNDS {
        acc = acc.wrapping_mul(31).wrapping_add(round + id);
    }
    acc
}

#[cfg(not(feature = "no-tests"))]
/// Spawn three tasks, run them to completion, verify.
pub fn smoke_test(t: &mut Suite) {
    // `init()` is **not** called here any more — `kmain` does it, once, long
    // before this runs. Registration with `akuma-threading` is once-only, and
    // the network bring-up yields before the self-tests start.
    let spawned = [worker0 as extern "C" fn() -> !, worker1, worker2]
        .into_iter()
        .filter(|&f| spawn(f).is_some())
        .count();

    if !t.check_eq("sched: tasks spawned", spawned as u64, WORKERS as u64) {
        return;
    }

    // Enable interrupts so the tick runs while the workers do, then drive the
    // round-robin from the boot task until every worker has finished.
    // IDT loaded, PICs masked, timer vector installed.
    akuma_cpu::interrupts::on();

    let tick_yields_before = TICK_YIELDS.load(Ordering::Relaxed);
    let mut switches = 0u64;
    loop {
        let done = (1..=WORKERS).all(|s| !threading::slot_is_live(s));
        if done || switches > 10_000 {
            break;
        }
        switches += 1;
        yield_now();
    }

    // Masking interrupts is always the conservative direction.
    akuma_cpu::interrupts::off();

    // The workers have finished; the BKL hand-offs order their stores before these loads.
    let counters: [u64; WORKERS] = core::array::from_fn(|i| COUNTERS[i].load(Ordering::Relaxed));
    let checksums: [u64; WORKERS] = core::array::from_fn(|i| CHECKSUMS[i].load(Ordering::Relaxed));

    t.check(
        "sched: every worker ran every round",
        counters.iter().all(|&c| c == ROUNDS),
    );
    // The property that distinguishes a real context switch from a call that
    // returns: the accumulator is a local, read and written across a yield.
    for (i, &sum) in checksums.iter().enumerate() {
        t.check_eq("sched: locals survive the switch", sum, expected_checksum(i as u64));
    }
    t.note("sched: switches", switches);
    t.note("sched: ticks", lapic::ticks());
    // Kernel tasks are not preempted (module header), so what the tick can be
    // seen to do here is *request*: a yield that found the flag set is the tick
    // driving the schedule.
    t.check(
        "sched: the tick requested a reschedule at least once",
        TICK_YIELDS.load(Ordering::Relaxed) > tick_yields_before,
    );
    t.note("sched: tick-driven yields", TICK_YIELDS.load(Ordering::Relaxed) - tick_yields_before);
    t.note("sched: preemptions", preemptions());
    t.note("sched: placement migrations", threading::placement_migrations());
}

// ---------------------------------------------------------------------------
// Blocking smoke test
// ---------------------------------------------------------------------------

/// The park worker reached its `block_current`.
static BLOCK_ARMED: AtomicU64 = AtomicU64::new(0);
/// The park worker ran again after being woken.
static BLOCK_RESUMED: AtomicU64 = AtomicU64::new(0);
/// The timeout worker reached its `block_until_deadline`.
static TIMEOUT_ARMED: AtomicU64 = AtomicU64::new(0);
/// The timeout worker's deadline released it.
static TIMEOUT_DONE: AtomicU64 = AtomicU64::new(0);

/// How long the timeout worker asks to wait. Five LAPIC ticks: long enough that
/// it cannot be satisfied by the tick already in flight, short enough that the
/// boot pays 50 ms for the check.
const TEST_TIMEOUT_US: u64 = 50_000;

/// How many drive-loop laps a step gets before the test calls it a failure.
///
/// Bounded, like every other drive loop here. An unbounded wait would turn a
/// missing wake into a boot that hangs with no output; a bounded one leaves a
/// named `[FAIL]` and the rest of the suite still runs.
const DRIVE_LAPS: u64 = 2_000_000;

extern "C" fn park_worker() -> ! {
    // Publish that we are about to park, then park. No arming step: the
    // crate's sticky `WOKEN_STATES` flag is tested on entry to
    // `schedule_blocking` and again atomically with publishing `WAITING`, so a
    // wake landing in this window is recorded, not lost. See `block_current`.
    BLOCK_ARMED.store(1, Ordering::Release);
    block_current();
    BLOCK_RESUMED.store(1, Ordering::Release);
    finish();
}

extern "C" fn timeout_worker() -> ! {
    let deadline = crate::net::uptime_us().saturating_add(TEST_TIMEOUT_US);
    TIMEOUT_ARMED.store(1, Ordering::Release);
    block_until_deadline(deadline);
    TIMEOUT_DONE.store(1, Ordering::Release);
    finish();
}

/// Set by [`ring0_setter`]; the spinner waits for it without ever yielding.
#[cfg(all(feature = "ring0-preempt", not(feature = "no-tests")))]
static R0_FLAG: AtomicU64 = AtomicU64::new(0);
/// [`ring0_spinner`]'s verdict: 1 it saw the flag, 2 it gave up at its deadline.
#[cfg(all(feature = "ring0-preempt", not(feature = "no-tests")))]
static R0_DONE: AtomicU64 = AtomicU64::new(0);

/// How long [`ring0_spinner`] spins before it gives up: long enough for many ticks,
/// short enough that a kernel without ring-0 preemption fails the check rather than
/// hanging the boot.
#[cfg(all(feature = "ring0-preempt", not(feature = "no-tests")))]
const R0_SPIN_US: u64 = 500_000;

/// Spin in ring 0, BKL dropped and `IF` set, until [`R0_FLAG`] — with no yield. On one
/// core only the tick switching it out lets the setter run.
#[cfg(all(feature = "ring0-preempt", not(feature = "no-tests")))]
extern "C" fn ring0_spinner() -> ! {
    smp::bkl_leave();
    akuma_cpu::interrupts::on();
    let deadline = crate::net::uptime_us().saturating_add(R0_SPIN_US);
    let verdict = loop {
        if R0_FLAG.load(Ordering::Acquire) != 0 {
            break 1;
        }
        if crate::net::uptime_us() >= deadline {
            break 2;
        }
        core::hint::spin_loop();
    };
    akuma_cpu::interrupts::off();
    smp::bkl_enter();
    R0_DONE.store(verdict, Ordering::Release);
    finish();
}

#[cfg(all(feature = "ring0-preempt", not(feature = "no-tests")))]
extern "C" fn ring0_setter() -> ! {
    R0_FLAG.store(1, Ordering::Release);
    finish();
}

#[cfg(all(feature = "ring0-preempt", not(feature = "no-tests")))]
/// `ring0-preempt`: the tick switches a thread out of kernel code that does not hold
/// the BKL.
///
/// A spinner that never yields waits for a flag only a second thread sets; on
/// one core it can see the flag only if the tick took it off the CPU.
pub fn ring0_preempt_smoke_test(t: &mut Suite) {
    let before = ring0_preemptions();
    if spawn(ring0_spinner).is_none() || spawn(ring0_setter).is_none() {
        t.check("ring0: workers spawned", false);
        return;
    }
    akuma_cpu::interrupts::on();
    let finished = drive_until(&R0_DONE);
    akuma_cpu::interrupts::off();
    t.check(
        "ring0: a spinning kernel thread is preempted and the flag reaches it",
        finished && R0_DONE.load(Ordering::Acquire) == 1,
    );
    t.note("ring0: preemptions", ring0_preemptions() - before);
    if smp::online_cpus() == 1 {
        t.check("ring0: the tick switched ring 0 at least once", ring0_preemptions() > before);
    }
}

/// Drive the round-robin until `done`, or until [`DRIVE_LAPS`] laps.
///
/// `allow_tick` on every lap because the deadline half of this test needs the
/// clock to move: a syscall — and this drive loop — runs with `IF` clear, and
/// the only other place the scheduler re-enables it is the idle loop, which is
/// never reached while a worker is runnable. That is the measurement
/// `allow_tick`'s own comment records.
fn drive_until(done: &AtomicU64) -> bool {
    let mut laps = 0;
    while done.load(Ordering::Acquire) == 0 && laps < DRIVE_LAPS {
        laps += 1;
        yield_now();
        allow_tick();
    }
    done.load(Ordering::Acquire) != 0
}

#[cfg(not(feature = "no-tests"))]
/// Prove a task can actually **park** — not spin — and that both ways out of a
/// park work.
///
/// This is the property the whole blocking change exists for, and it is not
/// observable from any of the tests above: before it, `State` was
/// `Unused | Reserved | Runnable | Finished`, so a waiter was always runnable
/// and every wait in this kernel was a poll. What is checked:
///
/// 1. A parked task is **invisible to the picker**. Two hundred yields go by
///    and it does not run. That is the difference between a park and a yield.
/// 2. It still counts as live to [`all_user_tasks_finished`], or the boot's own
///    drive loop would declare a waiting shell finished.
/// 3. [`wake`] releases it, exactly once.
/// 4. A deadline releases it with **no** wake at all — the path every timed
///    `futex` wait and every `poll` timeout takes.
pub fn block_smoke_test(t: &mut Suite) {
    let Some(worker) = spawn(park_worker) else {
        t.check("block: park worker spawned", false);
        return;
    };

    // IDT loaded, timer vector installed — the same window `smoke_test`
    // opens, and for the same reason.
    akuma_cpu::interrupts::on();

    if !t.check("block: the worker reached its park", drive_until(&BLOCK_ARMED)) {
        // Masking is the conservative direction.
        akuma_cpu::interrupts::off();
        return;
    }
    // The worker stores `BLOCK_ARMED` and parks under one BKL hold, so by the
    // time this core runs again the park has happened. No race to wait out.
    t.check("block: the worker is parked", is_blocked(worker));
    t.check("block: a parked task is still live to the drive loop", !all_user_tasks_finished());

    // The property that distinguishes a park from a yield: the picker never
    // chooses it, however long the round-robin runs.
    for _ in 0..200 {
        yield_now();
    }
    t.check(
        "block: a parked task is never picked",
        BLOCK_RESUMED.load(Ordering::Acquire) == 0 && is_blocked(worker),
    );

    let wakes_before = wakes();
    t.check("block: wake reports it released a parked task", wake(worker));
    t.check("block: waking a task that is not parked reports false", !wake(0));
    t.check("block: the woken task ran again", drive_until(&BLOCK_RESUMED));
    t.check_eq("block: exactly one park was released", wakes() - wakes_before, 1);

    // The other way out: a deadline, with nothing ever calling `wake`.
    let wakes_before = wakes();
    if let Some(_tw) = spawn(timeout_worker) {
        t.check("block: the timeout worker reached its park", drive_until(&TIMEOUT_ARMED));
        t.check("block: a deadline releases a park", drive_until(&TIMEOUT_DONE));
        t.check_eq("block: and no wake was fired for it", wakes() - wakes_before, 0);
    } else {
        t.check("block: timeout worker spawned", false);
    }

    // **A park must let the core sleep, not spin it.**
    //
    // Everything above passes whether the wait halts or burns the CPU — a
    // deadline arrives either way — and for the life of this target it burned
    // it. `akuma_threading::schedule_blocking`'s x86 arm ends in
    // [`allow_tick`] when nothing else can take the core, and that was
    // `sti; nop; cli`: the last thread to park spun at full speed until its
    // deadline. Measured 2026-09-13 on the Firecracker rig, an idle guest held
    // a host core at **102%**; with `allow_tick` halting it is 3%.
    //
    // The tick-sampled profile is what makes it checkable from inside: park
    // this thread with nothing else runnable, and the ticks that pass must land
    // on the **idle** thread. If they land anywhere else, something is spinning
    // through the wait — which is the regression this check exists for.
    //
    // The counter, not the profile: when the caller is the *only* runnable
    // thread the halt happens on its own stack, so the ticks land on it rather
    // than on the idle thread — the first version of this check asserted the
    // opposite and failed against a kernel that was sleeping correctly.
    //
    // A 50 ms park at a 10 ms tick sleeps ~5 times. A spinning one calls
    // `allow_tick` as fast as the CPU can loop, so the bound is what
    // discriminates: anything under a tick's worth of calls is a sleep, and
    // thousands is the bug.
    //
    // **Park twice.** `schedule_blocking` returns immediately when the sticky
    // `WOKEN_STATES` flag is set, and this test set it two steps ago: its
    // `wake(0)` — the "waking a task that is not parked reports false" check —
    // names slot 0, which is this thread. The first park spends that flag; the
    // second is the one worth measuring. A park that returns instantly counts
    // no halts and no spins, which is how the first version of this check
    // reported a sleeping kernel as neither.
    let deadline = crate::net::uptime_us().saturating_add(TEST_TIMEOUT_US);
    block_until_deadline(deadline);

    let (halts_before, spins_before) = allow_tick_counts();
    let started = crate::net::uptime_us();
    block_until_deadline(started.saturating_add(TEST_TIMEOUT_US));
    let elapsed = crate::net::uptime_us().saturating_sub(started);
    let (halts, spins) = allow_tick_counts();
    let (halted, spun) = (halts - halts_before, spins - spins_before);
    t.note("block: microseconds the 50 ms park actually took", elapsed);
    t.note("block: halts during it", halted);
    t.note("block: allow_tick spins during it", spun);
    // Both halves, because either alone can pass on a broken kernel: a park
    // that returns instantly halts zero times *and* spins zero times, and a
    // park that spins for the full 50 ms also "waited".
    t.check(
        "block: the park actually waited its deadline",
        elapsed >= TEST_TIMEOUT_US,
    );
    t.check(
        "block: and it slept rather than spinning (allow_tick/idle halt)",
        halted > 0 && spun == 0,
    );

    // Masking interrupts is the conservative direction.
    akuma_cpu::interrupts::off();

    t.note("block: parks", blocks());
    t.note("block: wakes", wakes());
    t.note("block: backstop releases", backstop_wakes());
}

/// [`write_user_context`] does what `akuma-threading` asks of it, on a real
/// slot, through the shared entry point.
///
/// # Why this is worth a boot test and the rest of the seam is not
///
/// The other half of the ring-3 entry seam —
/// `usermode::enter_ring3` — is exercised by every ring-3 self-test that
/// follows and by every process the kernel ever starts, so a mistake in it is
/// impossible to miss. This half is the opposite: `update_thread_context` is
/// called by the **shared** `spawn_child_thread_and_publish`, which this
/// target does not reach until `sys_fork` folds (slice 3). Wired but
/// unreachable is exactly the shape that rots — and the failure it would rot
/// into is a child resuming on a register file that is subtly not its
/// parent's, which reads as a userspace bug a long way from here.
///
/// So it is called the way the shared code will call it: by thread id, through
/// `akuma_threading::update_thread_context`, with a `UserContext` whose every
/// field is distinguishable. The last check is the one that pins a *decision*
/// rather than a mapping — `pc`/`sp` are deliberately not copied into
/// `UserCtx`, because `ProcessImage::context` is the authority for where a
/// task enters ring 3 and a second copy of it here is a staleness bug waiting
/// to happen.
#[cfg(not(feature = "no-tests"))]
pub fn user_context_smoke_test(t: &mut Suite) {
    /// Never runs: the slot is abandoned before it is published.
    extern "C" fn unreachable_entry() -> ! {
        finish();
    }

    let Some(slot) = spawn_in_space_unpublished(unreachable_entry, 0) else {
        t.check("uctx: unpublished slot claimed", false);
        return;
    };

    // Every field distinct, and none of them zero: a writer that copied the
    // wrong field, or none, cannot pass by accident.
    let ctx = UserContext {
        regs: [0xa0, 0xa1, 0xa2, 0xa3, 0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xab],
        sp: 0x7fff_0000,
        pc: 0x40_1000,
        fs_base: 0x7f00_0000,
        gs_base: 0x7e00_0000,
        rax: 0,
    };
    threading::update_thread_context(slot, &ctx);

    // Under the BKL; the slot is unpublished, so nothing else can be touching it.
    let (regs, fs_base, gs_base, forked, user_rip, user_rsp) = MACHINE[slot]
        .uctx
        .with(|u| (u.saved_regs, u.fs_base, u.gs_base, u.forked, u.user_rip, u.user_rsp));
    t.check("uctx: the register snapshot is the parent's", regs == ctx.regs);
    t.check_eq("uctx: fs_base (the TLS musl fixes up)", fs_base, ctx.fs_base);
    t.check_eq("uctx: gs_base", gs_base, ctx.gs_base);
    t.check_eq("uctx: the forked flag says to use them", forked, 1);
    t.check(
        "uctx: pc/sp stay with the process image, not the slot",
        user_rip == 0 && user_rsp == 0,
    );

    abandon_unpublished(slot);
}

/// The slot reaper: a dead slot is released and carried to `FREE`, a live one
/// is not.
///
/// # What this is actually testing
///
/// Not "does the sweep run" — that a pass returns a number proves nothing. The
/// two things that were missing on this target and are silent when wrong
/// (`docs/archive/AKUMA_AMD64_NO_SLOT_RECYCLER.md`):
///
/// - **The BKL dropped-window depth is cleared.** A thread killed between a
///   `dropped_window_open` and its close leaves the depth standing, and because
///   the ledger is tid-indexed the next occupant of the slot inherits it —
///   running its kernel excursions BKL-free while believing it holds the lock.
///   The staging opens a window on a *foreign* tid (the ledger's own
///   test hook), which is the shape a thread killed mid-window leaves.
/// - **Only dead slots are touched.** The control slot stays `INITIALIZING`
///   with a window of its own open, and the assertion that its depth survives
///   is what keeps the first assertion from being vacuous: if the staging never
///   set a depth at all, "the dead one reads 0" would pass for the wrong reason.
///
/// Needs no tick and runs no task — both slots are claimed unpublished, so
/// nothing can be executing on either.
#[cfg(not(feature = "no-tests"))]
pub fn reaper_smoke_test(t: &mut Suite) {
    /// Never runs: neither slot is ever published.
    extern "C" fn unreachable_entry() -> ! {
        finish();
    }

    let (Some(dead), Some(live)) = (
        spawn_in_space_unpublished(unreachable_entry, 0),
        spawn_in_space_unpublished(unreachable_entry, 0),
    ) else {
        t.check("reaper: two unpublished slots claimed", false);
        return;
    };

    // `dead` reaches the state a killed thread leaves behind; `live` stays
    // INITIALIZING, i.e. claimed and about to be used by somebody.
    abandon_unpublished(dead);
    {
        akuma_bkl::bkl::dropped_window_open_for_tid_test(dead);
        akuma_bkl::bkl::dropped_window_open_for_tid_test(live);
    }

    let before = threading::reaps();
    let moved = threading::reap_terminated_slots();
    t.check("reaper: the sweep moved at least the abandoned slot", moved >= 1);
    t.check_eq(
        "reaper: the counter advanced by what the sweep reported",
        threading::reaps() - before,
        moved as u64,
    );
    t.check_eq(
        "reaper: a reaped slot is FREE",
        u64::from(threading::get_thread_state(dead)),
        u64::from(akuma_exec_core::thread::thread_state::FREE),
    );
    t.check_eq(
        "reaper: a claimed slot is left alone",
        u64::from(threading::get_thread_state(live)),
        u64::from(akuma_exec_core::thread::thread_state::INITIALIZING),
    );

    {
        // `reset` returns the prior depth, so a second clear reads what the
        // reap left. Zero means the reap did it; the control says the staging
        // was real.
        t.check_eq(
            "reaper: the dead slot's BKL dropped-window depth was cleared",
            u64::from(akuma_bkl::bkl::clear_dropped_windows_for_dead_thread(dead)),
            0,
        );
        t.check_eq(
            "reaper: ... and the claimed slot's was not",
            u64::from(akuma_bkl::bkl::clear_dropped_windows_for_dead_thread(live)),
            1,
        );
    }

    // `FREE` is what makes the sweep idempotent: without it every pass would
    // re-run the hooks over every dead slot until something reused it. A second
    // sweep must leave this one alone. (Its *count* is not assertable — another
    // core's thread may legitimately have died in between.)
    let _ = threading::reap_terminated_slots();
    t.check_eq(
        "reaper: a second sweep leaves a reaped slot alone",
        u64::from(threading::get_thread_state(dead)),
        u64::from(akuma_exec_core::thread::thread_state::FREE),
    );

    abandon_unpublished(live);
}
