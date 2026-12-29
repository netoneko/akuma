//! The seam between the shared hook bodies and one kernel.

use core::sync::atomic::{AtomicU64, Ordering};

use akuma_exec_core::process::UserContext;
use crate::{FxArea, Machine, Stacks, XSAVE_ON, xcr0};

/// "Any core": a `pinned` word with no pin.
pub const NO_CPU: u32 = u32::MAX;

/// The low bits of a page-table root are flags and the top bits reserved; a root is reduced
/// to its frame before it is compared with the freed-root ring.
const L0_BASE_MASK: u64 = 0x0000_FFFF_FFFF_F000;

static RESERVED_CORES: AtomicU64 = AtomicU64::new(0);

/// Cores kept free of unmasked, unpinned threads (a VM's cores). The boot core never is.
pub fn reserve_cores(mask: u64) {
    RESERVED_CORES.store(mask & !1, Ordering::Relaxed);
}

/// The reserved-core mask.
#[must_use]
pub fn reserved_cores() -> u64 {
    RESERVED_CORES.load(Ordering::Relaxed)
}

/// Everything a switch needs from the kernel it runs in.
///
/// Required methods are facts about the machine; the provided ones are diagnostics a kernel
/// may wire to its own counters and console (the metal kernel does; the defaults are no-ops).
pub trait Platform: 'static {
    /// The kernel's per-thread user-context record (`UserCtx`).
    type User: 'static;
    /// Bytes in each kernel / trap stack.
    const STACK_SIZE: usize;
    /// Bytes in each stack of a large task (`prepare_task_slot_large`): one whose call
    /// chains are known to need more than `STACK_SIZE` (the KVM VM task, docs/archive/
    /// KERNEL_STACK_FRAMES.md). Only the slots that ever run one pay for it.
    const LARGE_STACK_SIZE: usize = 128 * 1024;
    /// Make one zeroed stack of `size` bytes that lives forever. A kernel that can unmap a guard page
    /// below it (`leak_guarded`) overrides this.
    #[must_use]
    fn new_stack(size: usize) -> &'static [AtomicU64] {
        crate::leak_stack(size)
    }
    /// Reload `CR3` even when the incoming root equals the active one. A kernel that can prove a root
    /// frame was not freed and reissued (the metal kernel's freed-L0 ring) skips the write; one that
    /// cannot must keep it, because it doubles as the flush a recycled root frame needs.
    const RELOAD_SAME_ROOT: bool = false;

    /// The machine table, indexed by `akuma-threading` thread slot.
    fn machines() -> &'static [Machine<Self::User>];
    /// A fresh user-context record.
    fn new_user() -> Self::User;

    /// This core's index.
    fn cpu_index() -> usize;
    /// The slot this core runs now.
    fn current_task() -> usize;

    /// The kernel's own page-table root: what a thread with `space_root == 0` runs in. Recorded
    /// at init, not re-read at switch time (by then `CR3` holds the *outgoing* thread's).
    fn kernel_root() -> u64;
    /// The root this core has installed now.
    fn active_root() -> u64;
    /// Make `root` this core's page-table root. Implementations must refuse (panic) a root that does not map
    /// the kernel half (every address space does) - see `akuma_pagetable::amd64::activate`.
    fn activate(root: u64);

    /// Point the TSS `rsp0` at `top`: where a ring-3 trap on this core lands.
    fn set_kernel_stack(top: u64);
    /// Publish `user` as the record the syscall path addresses on this core.
    fn set_current_uctx(user: *mut Self::User);
    /// `(IA32_FS_BASE, user GS base)` for a thread (`slot` is the thread, `user` its record).
    fn user_bases(slot: usize, user: &Self::User) -> (u64, u64);

    /// The page-table root `slot` runs in, given the one its machine record holds (`0` =
    /// the kernel's). A kernel that derives the root from its own task record (so an `exec`
    /// that swaps it needs no second write) overrides this.
    #[must_use]
    fn space_root_of(_slot: usize, recorded: u64) -> u64 {
        recorded
    }
    /// Where a ring-3 trap on this core lands while `slot` runs, given the machine record's.
    #[must_use]
    fn trap_top_of(_slot: usize, recorded: u64) -> u64 {
        recorded
    }
    /// Per-kernel machine state the shared body cannot know (a syscall band, a dispatcher's
    /// task record), installed after the common state and before the FP switch.
    fn after_install(_from: usize, _to: usize) {}

    /// Was the page-table root with this frame recently freed? (`akuma-mmu`'s freed-L0 ring.)
    /// A switch refuses to install one.
    #[must_use]
    fn l0_recently_freed(_l0: u64) -> bool {
        false
    }
    /// Does this core hold the kernel lock? (Diagnostic.)
    #[must_use]
    fn lock_held() -> bool {
        true
    }

    /// Diagnostic: a switch from `from` to `to` begins.
    fn switch_entry(_from: usize, _to: usize) {}
    /// Diagnostic: the incoming root was freed and was demoted to the kernel root.
    fn freed_root(_root: u64, _from: usize, _to: usize) {}
    /// Diagnostic: `to` has no FS base while `from` had one, and `to` is not idle.
    fn stale_fs_window() {}
    /// Diagnostic: the switch ran without the kernel lock.
    fn switch_without_lock(_from: usize, _to: usize) {}
    /// Diagnostic: canary checks on both stacks, after the machine state is installed.
    fn check_stacks(_from: usize, _to: usize) {}
    /// A slot just got its stacks (first use or recycle): paint canaries, reset counters.
    fn slot_prepared(_slot: usize, _stacks: &Stacks) {}

    // ── the rest of `akuma_threading::ArchHooks` ([`hooks`]) ──────────────────────

    /// Record the slot this core runs now (the per-core block that [`Self::current_task`]
    /// reads).
    fn set_current_task(slot: usize);
    /// This core's idle thread: where a core goes when the running thread cannot continue
    /// and nothing else can run.
    fn idle_task() -> usize;
    /// Hand the kernel lock's recursion depth from `from` to `to`; the lock stays with the
    /// core. Nothing to move for a kernel whose lock depth is per core.
    fn transfer_lock_depth(_from: usize, _to: usize) {}
    /// Open a one-instruction interrupt window, then mask again (the frozen-clock escape).
    fn allow_tick();
    /// Store a ring-3 register capture into `slot`'s user context. `slot` is not running.
    /// The kernel's own format: its syscall entry decides what [`Self::User`] holds.
    fn write_user_context(slot: usize, ctx: &UserContext);
    /// `slot`'s ring-3 register capture, or `None` when the slot has never had one.
    fn read_user_context(slot: usize) -> Option<UserContext>;
}

/// The whole `ArchHooks` table for platform `P`: the switch, `can_run` and
/// `prepare_task_slot` are this crate's, the rest `P`'s. A kernel registers it in one line
/// (`akuma_threading::register_arch_hooks(akuma_sched_amd64::hooks::<P>())`), so the
/// table cannot be assembled differently by two kernels.
#[must_use]
pub fn hooks<P: Platform>() -> akuma_threading::ArchHooks {
    akuma_threading::ArchHooks {
        switch_to: switch_to::<P>,
        current_slot: P::current_task,
        set_current_slot: P::set_current_task,
        idle_slot: P::idle_task,
        can_run: can_run::<P>,
        transfer_lock_depth: P::transfer_lock_depth,
        allow_tick: P::allow_tick,
        write_user_context: P::write_user_context,
        read_user_context: P::read_user_context,
        prepare_task_slot: prepare_task_slot::<P>,
    }
}

/// `ArchHooks::switch_to`: install `to`'s machine state on this core, with `from` still
/// current and before the stack moves.
///
/// The order inside is the contract, and every line of it was a bug once:
///
/// - `CR3` **before** the switch - every address space shares the kernel's upper-half
///   mappings, so the stack and the code stay mapped across the write. Written only when the
///   root actually changes. A root recently freed is refused (demoted to the kernel root).
/// - `FS` restored on every switch (`IA32_FS_BASE` is one per-core register); `GS` too,
///   because the kernel's own `%gs` is the other half of the pair and a stale user value
///   would follow a thread that never set one onto another core.
/// - the FP state of `from` saved before `to`'s is restored.
pub fn switch_to<P: Platform>(from: usize, to: usize) {
    P::switch_entry(from, to);
    let table = P::machines();
    let (from_m, to_m) = (&table[from], &table[to]);

    let mut want = match P::space_root_of(to, to_m.space_root.load(Ordering::Relaxed)) {
        0 => P::kernel_root(),
        root => root,
    };
    if P::l0_recently_freed(want & L0_BASE_MASK) {
        P::freed_root(want, from, to);
        to_m.space_root.store(0, Ordering::Relaxed);
        want = P::kernel_root();
    }
    if P::RELOAD_SAME_ROOT || want != P::active_root() {
        // SAFETY: `want` is the kernel root or a thread's recorded root, both live PML4s
        // sharing the kernel half; a freed root was refused above.
        P::activate(want);
    }

    P::set_kernel_stack(P::trap_top_of(to, to_m.trap_stack_top.load(Ordering::Relaxed)));
    P::set_current_uctx(to_m.uctx.as_ptr());

    let (fs, gs) = to_m.uctx.with(|u| P::user_bases(to, u));
    if fs == 0
        && from_m.uctx.with(|u| P::user_bases(from, u).0) != 0
        && !to_m.idle.load(Ordering::Relaxed)
    {
        P::stale_fs_window();
    }
    let _ = akuma_cpu::msr::set_fs_base(fs);
    let _ = akuma_cpu::msr::set_user_gs_base(gs);

    if !P::lock_held() {
        P::switch_without_lock(from, to);
    }
    P::check_stacks(from, to);
    P::after_install(from, to);

    let fx_out = from_m.fx.as_ptr();
    let fx_in = to_m.fx.as_ptr().cast_const();
    // SAFETY: both areas are 64-byte aligned and sized for the widest format; `to`'s holds
    // `initial` or a prior save; the kernel lock keeps the table single-writer.
    unsafe {
        if XSAVE_ON.load(Ordering::Relaxed) {
            core::arch::asm!(
                "xsave64 [{out}]",
                "xrstor64 [{inp}]",
                out = in(reg) fx_out,
                inp = in(reg) fx_in,
                in("eax") xcr0() as u32,
                in("edx") (xcr0() >> 32) as u32,
                options(nostack, preserves_flags)
            );
        } else {
            core::arch::asm!(
                "fxsave64 [{out}]",
                "fxrstor64 [{inp}]",
                out = in(reg) fx_out,
                inp = in(reg) fx_in,
                options(nostack, preserves_flags)
            );
        }
    }
}

/// `ArchHooks::can_run`: may this core run `slot`? An idle thread is never chosen by the
/// picker (a core goes idle through `idle_slot`); everything else is the pin / affinity /
/// reserved-core decision (`akuma_affinity::can_run`).
#[must_use]
pub fn can_run<P: Platform>(slot: usize) -> bool {
    can_run_on::<P>(slot, P::cpu_index())
}

/// The same hard constraints for a prospective wake target.
pub fn can_run_on<P: Platform>(slot: usize, cpu: usize) -> bool {
    let m = &P::machines()[slot];
    if m.idle.load(Ordering::Relaxed) {
        return false;
    }
    let pinned = m.pinned.load(Ordering::Relaxed);
    akuma_affinity::can_run(
        (pinned != NO_CPU).then_some(pinned),
        m.affinity.load(Ordering::Relaxed),
        RESERVED_CORES.load(Ordering::Relaxed),
        cpu as u32,
    )
}

/// `ArchHooks::prepare_task_slot`: give a freshly claimed slot its kernel and trap stacks
/// and its default machine state, and answer the top of the kernel stack.
///
/// A recycled slot reuses the stacks it already owns. Every field the picker or the switch
/// reads is reset here, so a slot cannot inherit the previous occupant's `space_root`, `pinned`
/// core or user context; `affinity` is inherited from the *creating* thread, as on Linux.
#[must_use]
pub fn prepare_task_slot<P: Platform>(slot: usize) -> Option<usize> {
    prepare_slot::<P>(slot, false)
}

/// [`prepare_task_slot`] for a large task: the slot runs on its large pair
/// (`Platform::LARGE_STACK_SIZE`), allocated the first time and reused after.
#[must_use]
pub fn prepare_task_slot_large<P: Platform>(slot: usize) -> Option<usize> {
    prepare_slot::<P>(slot, true)
}

fn prepare_slot<P: Platform>(slot: usize, large: bool) -> Option<usize> {
    let table = P::machines();
    let m = table.get(slot)?;
    let (cell, size) = if large { (&m.large, P::LARGE_STACK_SIZE) } else { (&m.stacks, P::STACK_SIZE) };
    let stacks = if let Some(stacks) = cell.get() {
        stacks
    } else {
        cell.set(Stacks::leak_with(size, P::new_stack));
        cell.get()?
    };
    m.large_active.store(large, Ordering::Release);
    let stack_top = stacks.kernel_base() + stacks.size();
    let trap_top = (stacks.trap_base() + stacks.size()) & !0xf;
    P::slot_prepared(slot, &stacks);

    m.trap_stack_top.store(trap_top as u64, Ordering::Relaxed);
    m.space_root.store(0, Ordering::Relaxed);
    m.daemon.store(false, Ordering::Relaxed);
    m.idle.store(false, Ordering::Relaxed);
    m.pinned.store(NO_CPU, Ordering::Relaxed);
    let inherited = table.get(P::current_task()).map_or(0, |c| c.affinity.load(Ordering::Relaxed));
    m.affinity.store(inherited, Ordering::Relaxed);
    m.uctx.set(P::new_user());
    m.fx.with_mut(FxArea::reset);
    Some(stack_top)
}

/// Mark `m` as core `cpu`'s idle thread: a daemon the boot need not wait for,
/// never picked by a scan (`idle`), pinned to its core, with no address space
/// and no trap stack of its own (it runs kernel code on the kernel root).
pub fn mark_idle<U>(m: &Machine<U>, cpu: usize) {
    m.daemon.store(true, Ordering::Relaxed);
    m.idle.store(true, Ordering::Relaxed);
    m.pinned.store(cpu as u32, Ordering::Relaxed);
    m.space_root.store(0, Ordering::Relaxed);
    m.trap_stack_top.store(0, Ordering::Relaxed);
}
