#![allow(clippy::missing_safety_doc)]

/// Single-shot, lock-free cell for boot-registered `Copy` values.
///
/// Re-exported from `akuma-primitives`, where it now lives so that crates
/// wanting it (`akuma-ext2`'s thread hooks) don't have to depend on the whole
/// execution crate to get it. Kept as a re-export so existing
/// `akuma_exec::runtime::OnceCopy` imports keep working.
pub use akuma_primitives::OnceCopy;

use akuma_primitives::Registered;

/// Physical page frame (mirrors kernel `pmm::PhysFrame`).
///
/// Moved to `akuma-mmap` so `MmapRegion` — whose `frames` field is a
/// `Vec<PhysFrame>` — could move below this crate. It is a `Copy` newtype over a
/// `usize` with no `Drop`, so hosting it costs that crate no allocator and no PMM.
/// Re-exported here so existing `akuma_exec::runtime::PhysFrame` imports (45 of them
/// in `mmu/mod.rs` alone) keep working unchanged.
pub use akuma_mmap::PhysFrame;

/// Allocation source for debug frame tracking.
///
/// Re-exported from `akuma-pmm`, which owns the tracker this feeds. It was a
/// third byte-identical copy of that enum until 2026-09-01, with a five-arm
/// `match` converting to the real one at every boundary — in this file, in
/// `akuma-mmu`, and in `pmm.rs` next door. The stated reason ("the crate sits
/// below `akuma-exec` and cannot name this one") was backwards: `akuma-pmm`
/// cannot name *ours*, but we have always depended on it and could always name
/// *theirs*. Nothing was gained by the copies except three places to add a
/// variant.
pub use akuma_pmm::FrameSource;

/// Direct call into `akuma_pmm::track_frame`, unwrapping [`PhysFrame`] to the
/// raw `usize` that crate's API takes. No longer converts the source: it is the
/// same type now (see [`FrameSource`]).
pub fn track_frame(frame: PhysFrame, source: FrameSource) {
    akuma_pmm::track_frame(frame.addr, source);
}

/// Kernel-provided callbacks for the exec crate.
///
/// Registered once during init. All function pointers must remain valid
/// for the lifetime of the kernel (they are plain `fn` pointers, not closures).
///
/// **The 12 PMM fields this used to carry are gone** (`docs/archive/PMM_EXTRACT.md`
/// §7 Step 5, 2026-08-14): `akuma-pmm` is a crate now, this crate depends on it
/// directly, and every call site that used to read one of these fields off
/// `runtime()` calls `akuma_pmm::*` directly instead, converting `PhysFrame` at
/// the boundary the same way `src/pmm.rs` does for `src/`'s own call sites.
///
/// `is_memory_low` is the one PMM-shaped field the plan's inventory counted as
/// a 13th but that could not move with the rest: its implementation
/// (`allocator::is_memory_low`) lives in `src/`, not in `akuma_pmm` — it checks
/// `pmm::free_count()` once the PMM is up, but falls back to the kernel heap's
/// own byte accounting before that (`is_pmm_ready()`), which is `src/allocator.rs`
/// state this crate has no way to reach. Turning it into a direct call would mean
/// dropping that pre-init fallback, a real behaviour change this
/// behaviour-preserving step must not make. It stays a hook, correctly — this is
/// the ordinary direction for `ExecRuntime`, a hook down into `src/`, not the
/// leftover-from-when-PMM-lived-in-`src/` indirection the other 12 were.
#[derive(Clone, Copy)]
pub struct ExecRuntime {
    // Timer
    pub uptime_us: fn() -> u64,

    // IRQ control
    pub disable_irqs: fn(),
    pub enable_irqs: fn(),

    // GIC
    pub end_of_interrupt: fn(u32),
    pub trigger_sgi: fn(u32),
    // Real shared-kernel SMP: nudge one idle peer core to reschedule so a just-woken
    // thread runs there promptly instead of waiting for that core's next timer tick.
    // No-op on single-core / non-SMP builds.
    /// Ring one idle peer core's scheduler SGI so it can pick up READY work.
    /// Returns `true` if an idle peer was found and rung, `false` if every peer
    /// is busy (callers use this to decide whether displacing the current
    /// thread is the only way to run queued work). Off shared-SMP: always
    /// `false`.
    pub wake_remote_idle: fn() -> bool,
    // Real shared-kernel SMP: send a scheduler SGI to a specific core (the woken
    // thread's last-known core) so its scheduler picks up the just-READY thread
    // without waiting for the ~10 ms timer tick. No-op on single-core / non-SMP.
    pub wake_core: fn(u8),

    // Allocator
    pub heap_stats: fn() -> (usize, usize),
    pub is_memory_low: fn() -> bool,

    /// Whether the shared-kernel SMP execve/ELF-load BKL-drop is enabled (mirrors
    /// `smp_shared::exec_bkl_drop_enabled`). The ELF loader (in this crate) consults it to
    /// decide whether to drop the BKL around the dynamic-interpreter whole-file read; always
    /// `false` off `smp-shared`, where the `bkl` calls are no-ops anyway.
    pub exec_bkl_drop_enabled: fn() -> bool,

    // VFS (for elf_loader)
    pub read_file: fn(&str) -> Result<alloc::vec::Vec<u8>, i32>,
    pub read_at: fn(&str, usize, &mut [u8]) -> Result<usize, i32>,
    /// Resolve a path to `(mount id, inode)` — the pair that actually names a
    /// file. The mount id comes from the kernel's mount table
    /// (`akuma_vfs::ResolvedMount::id`); an inode number on its own is
    /// ambiguous across two mounted filesystems, which is what makes it unsafe
    /// as a page-cache key (F-1, `docs/archive/EXT2_WRITEBACK_DESIGN.md`).
    pub resolve_file_id: fn(&str) -> Result<(u32, u32), i32>,
    /// Read a file named by `(mount id, inode)`, the pair a lazy file region
    /// records. The mount id selects the filesystem (an inode alone does not
    /// name a file), so no path is needed, and a file unlinked since it was
    /// mapped still reads. The demand-fault and prefault fills call this for
    /// every lazy file page; a stub registration turns those pages into silent
    /// zeros (`[FILL-SHORT/prefault]`, the self-host ICE).
    pub read_at_by_inode: fn(u32, u32, usize, &mut [u8]) -> Result<usize, i32>,

    /// Mark the file at `path` as being executed (`akuma_primitives::text_busy`, `ETXTBSY`), to be taken **before** its bytes are read and
    /// moved into the new process with `Process::set_text`. An inert pin for a path with no trackable identity.
    /// `Err(())`: the table of executing files is full; refuse the spawn.
    #[allow(clippy::type_complexity, clippy::result_unit_err)]
    pub text_pin: fn(&str) -> Result<akuma_primitives::TextPin, ()>,

    // Process exit hook (e.g. socket cleanup)
    pub on_process_exit: fn(u32),

    // Socket cleanup (per-FD)
    pub remove_socket: fn(usize),

    // Socket fd-reference bump (fork's fd-table deep copy). Mirrors
    // `pipe_clone_ref`: without it the first close of a fork-inherited socket fd
    // destroys the socket under the other holders.
    pub socket_clone_ref: fn(usize),
    /// Take one reference on a `stack=rump` box's socket, keyed `(box_id, rump_fd)`.
    /// The rump counterpart of `socket_clone_ref`: `fork` duplicates the descriptor,
    /// so the rump-side socket must outlive the first `close` of the two.
    pub rump_socket_clone_ref: fn(u64, i32),

    // Syscall helpers
    pub futex_wake: fn(u32, usize, i32),
    /// ITIMER_REAL / alarm() expiry check + SIGALRM delivery, riding the tick
    /// ISR (called from `alarms::on_timer_interrupt`). A hook because itimer
    /// state lives in the bin crate's syscall layer.
    pub check_itimers: fn(),
    pub pipe_close_write: fn(u32),
    pub pipe_close_read: fn(u32),
    pub pipe_clone_ref: fn(u32, bool),
    /// Write into a pipe by id, **without** raising `SIGPIPE` — the
    /// `pipe_write_no_sigpipe` spelling, because the caller here is never the
    /// process whose pipe it is.
    ///
    /// A hook for the same reason the three above are: the pipe table lives in
    /// `akuma-syscalls-glue`, which depends on this crate and cannot be
    /// depended on back. Its one caller is [`crate::process::write_to_process_stdin`],
    /// which has to reach a target whose real stdin is a pipe rather than a
    /// `ProcessChannel` — the amd64 kernel's spawned children, whose fd 0 is a
    /// `PipeRead` from `fd::bind_stdio`. Non-blocking: a full pipe answers
    /// `Ok(0)` and the caller reports a short write, which is what lets `sshd`'s
    /// bridge carry the child's backpressure to the client.
    pub pipe_write: fn(u32, &[u8]) -> Result<usize, i32>,
    pub eventfd_close: fn(u32),
    pub eventfd_clone_ref: fn(u32),
    /// Release one reference to an AF_UNIX table entry
    /// (`FileDescriptor::UnixSocket`'s `sock` field), tearing it down at zero.
    ///
    /// Needed as a callback for the same reason `pipe_close_read` is: the fd
    /// table lives here and the socket table lives in `akuma-net`, and this
    /// crate cannot call into it directly. Skipping it would leak a table
    /// entry — and, for a listener, every server-side endpoint still queued in
    /// its backlog — on every close. A `sock` of 0 is the "no entry" sentinel
    /// and the implementation ignores it.
    pub unix_sock_close: fn(u32),
    /// Take one reference to an AF_UNIX table entry. `dup`, `dup2`, `F_DUPFD`
    /// and `fork` each produce a real second reference; without this the first
    /// close destroys the entry underneath the other fd, exactly as it would
    /// for a pipe or a socket.
    pub unix_sock_clone_ref: fn(u32),
    pub epoll_destroy: fn(u32),
    pub pidfd_close: fn(u32),
    /// A `/dev/dsp` descriptor was released — by `close`, or by the process
    /// dying without one. Stops the sound device: an audio ring is cyclic and
    /// free-running, so a player killed mid-song otherwise leaves the hardware
    /// replaying its last few hundred milliseconds until the next open. The
    /// argument is `DevDsp::capture`: a recording open gives the microphone up.
    pub dsp_close: fn(bool),
    /// Take one more reference on pseudo-terminal pair `N`'s master (`true`)
    /// or slave (`false`) side — `fork`'s table copy and every `dup`.
    ///
    /// A hook for the pipe hooks' reason: the pty table lives in
    /// `akuma-syscalls-glue`, which depends on this crate.
    pub pty_clone_ref: fn(u32, bool),
    /// Drop one reference on pair `N`'s master (`true`) or slave (`false`)
    /// side. The last master reference is the terminal's hangup (`SIGHUP` to
    /// its session); the last reference on both frees the pair.
    pub pty_close: fn(u32, bool),
    /// Release whatever `flock(2)` lock `(holder, fd)` — the `usize` is the
    /// calling process's `SharedFdTable` `Arc` pointer, see `src/syscall/flock.rs`
    /// — holds on `path`, if any. A no-op if it holds none.
    pub flock_release: fn(&str, usize, u32),

    // VFS helpers
    pub resolve_symlinks: fn(&str) -> alloc::string::String,
    pub file_size: fn(&str) -> Result<u64, &'static str>,

    // Namespace lookup (for container spawn)
    pub get_box_namespace: fn(u64) -> Option<alloc::sync::Arc<akuma_isolation::Namespace>>,
    pub set_spawn_namespace: fn(alloc::sync::Arc<akuma_isolation::Namespace>),
    pub clear_spawn_namespace: fn(),

    // Console fallback
    pub print_str: fn(&str),

    /// **Enter ring 3 with this process's first context, and do not come back.**
    ///
    /// The architecture seam of [`crate::process::Process::run`], and the one
    /// hook in this table whose two implementations do not merely differ in
    /// *how* they work but in *who owns the exit path*:
    ///
    /// - On AArch64 it is `akuma_el0_entry::enter_user_mode_checked` — an
    ///   `eret`, which cannot return. The process's exit is somebody else's
    ///   business entirely: `exit_group` marks the thread terminated from
    ///   inside the syscall path and the thread never comes back here.
    /// - On x86_64 `sysret` **does** return — `syscall_entry`'s
    ///   `.Lexit_to_kernel` walks back onto the kernel stack this call is
    ///   standing on and hands it an exit status. So the registered function is
    ///   the whole ring-3 *lifecycle* of a process on that target: an
    ///   entry/`execve` loop, then the teardown (close the fd table, drain the
    ///   process's threads, publish the exit status, retire the slot), and only
    ///   then does it stop being a thread.
    ///
    /// That is why the signature is `-> !` and not `-> u64`: `!` is the only
    /// return type both can honour, and it forces the target whose entry
    /// returns to say what it does afterwards *inside its own arm* rather than
    /// handing a status back to shared code that has no idea what to do with
    /// one. `proposals/NEXT_AGENT_AMD64_RING3_ENTRY_SEAM.md` §4 lays out the
    /// three options and why this one — keep both lifecycles, state the
    /// difference in one function pointer — was taken first.
    ///
    /// **The BKL hand-off belongs inside the arm, not at the call site.** Both
    /// implementations release the kernel lock immediately before the
    /// privilege drop (`akuma_bkl::bkl::leave_kernel` on one,
    /// `crate::smp::bkl_leave` on the other) because ring 3 must not hold it.
    /// Shared code must not know that a lock is being dropped here.
    pub enter_user: fn(&crate::process::UserContext) -> !,

    /// **Build a fork child's address space from its parent's** — the one step
    /// of `fork_process` that is genuinely architecture work.
    ///
    /// AArch64 registers [`crate::process::fork_share_parent_memory`], which is
    /// that step verbatim. amd64 registers its own, because the shared one is
    /// an **AArch64 page-table walker wearing neutral clothes**: it reaches
    /// every page through `akuma-mmu`'s raw-root family
    /// (`translate_user_va`, `collect_mapped_pages_with_flags_into`,
    /// `for_each_mapped_user_pte`, `demote_range_to_ro`), which reads ARM
    /// descriptor bits and is not `#[cfg]`-gated — so it compiles for x86_64
    /// and would walk a PML4 by ARM rules. ARM's `VALID` is x86's `Present`
    /// and ARM's `TABLE` is x86's `R/W`, so it would descend according to
    /// whether pages happen to be writable and produce a garbage address space
    /// **without erroring anywhere**.
    ///
    /// A hook rather than a `cfg`, for the reason [`Self::enter_user`] is one:
    /// the other kernel does not want a variant of this function, it has a
    /// correct implementation of the same job already and the two should not be
    /// merged into a single function pretending to be portable.
    ///
    /// The child is unpublished and not yet in the process table, so the
    /// implementation has it exclusively; the parent is shared and every access
    /// to its page tables must go through its own address-space lock.
    pub fork_share_memory: fn(
        parent: &crate::process::Process,
        child: &mut crate::process::Process,
    ) -> Result<(), &'static str>,

    /// **Give an address space its `ProcessInfo` page, if this target has one**
    /// — `fork_process`'s step 2 and `install_image`'s re-map. Returns the
    /// page's physical address, or `0` to say this kernel does not use one.
    ///
    /// AArch64 allocates a zeroed frame, tracks it, maps it read-only at
    /// `PROCESS_INFO_ADDR` and hands it to the space's user-frame ledger.
    /// That page is how a thread on that kernel answers "which process am I?"
    /// when `THREAD_PID_MAP` cannot (`read_current_pid`'s fallback), and
    /// `fork_process` re-maps it *after* the share pass because the pass covers
    /// `PROCESS_INFO_ADDR` and would otherwise leave the child reading its
    /// parent's copy.
    ///
    /// **amd64 returns `0`, and that is a stated decision rather than a gap.**
    /// Identity on that target resolves through the process table and
    /// `THREAD_PID_MAP` alone; nothing there ever reads the page, and mapping
    /// one would leak 4 KiB per process past the frame ledger. `0` is what its
    /// `register_exec_process` has always written into `process_info_phys`, so
    /// this hook is that same decision moved to where `fork` can see it — and
    /// step 5's re-map and `ProcessInfo` write are skipped on the same `0`,
    /// which is why there is one hook and not two.
    ///
    /// The child's address space is unpublished and exclusively the caller's,
    /// hence `&mut`.
    pub alloc_process_info:
        fn(space: &mut crate::mmu::UserAddressSpace) -> Result<usize, &'static str>,

    /// **Bind a freshly spawned child thread to per-process state this crate
    /// has no concept of**, in the window between the slot being claimed
    /// (`INITIALIZING`) and the process being registered.
    ///
    /// AArch64 has nothing to do here and registers a no-op. amd64 does two
    /// things it cannot do anywhere else, because both are keyed on the *task
    /// slot* and the slot does not exist until the spawn returns:
    ///
    /// * the task's `space_root`, which the scheduler writes to `CR3` on every
    ///   switch. A child arrives with `0` — kernel `CR3` — because the spawn
    ///   path has no `Process` to read a root from, and the first switch into
    ///   an unbound child would run ring-3 code against the kernel's tables.
    /// * its `SPAWN` row and the `UserCtx::proc_slot` naming it. That index is
    ///   what `run_process` uses for `thread::drain`,
    ///   i.e. how the target tears a process down at all.
    ///
    /// **Fallible, and the row table is why**: `SPAWN` is a fixed array and a
    /// full one has to reach the user as an error, not as a child with no exit
    /// path. On `Err` the caller releases the thread slot
    /// (`threading::release_initializing_thread`) and unwinds the whole
    /// `fork` — which is the only reason that function exists.
    ///
    /// Runs **before** `THREAD_PID_MAP` is written, so a failure has nothing to
    /// undo but the slot itself.
    ///
    /// `kind` says which primitive is being served, because on amd64 the answer
    /// is a *different table*: a `fork`/`vfork` child gets a `SPAWN` row, a
    /// `clone` child gets a `THREADS` row and a `UserCtx::thread_slot`. Giving
    /// a thread a `SPAWN` row would make its exit look like its whole process
    /// exiting; giving a process no `THREADS` row is correct, and is what
    /// `NO_THREAD` means. It is the same distinction
    /// [`crate::process::ChildReaping`] already draws for `CHILD_CHANNELS`,
    /// derived from it rather than passed separately — a caller that disagreed
    /// with the reaping mode about what it was building is a class of bug worth
    /// not having.
    pub bind_child_task: fn(
        tid: usize,
        child: &crate::process::Process,
        kind: crate::process::ChildKind,
    ) -> Result<(), &'static str>,

    /// **Store a tid into the current address space's user memory** — the
    /// `CLONE_PARENT_SETTID` / `CLONE_CHILD_SETTID` write, and nothing else.
    /// `false` means the page was not writable and the store did not happen.
    ///
    /// A hook because the two kernels need *different* stores here and each
    /// refuses the other's:
    ///
    /// * **AArch64** uses `mmu::write_current_user_val` — a single aligned EL1
    ///   `str` behind an AP-writable check — and deliberately **not**
    ///   `akuma_user_access::copy_to_user`, whose byte-by-byte `strb` loop
    ///   returned a spurious `EFAULT` mid-page for exactly these musl/Go stores
    ///   (see `clone_thread`'s comment, and `mmap`'s `mp.procid=0` crash).
    /// * **x86_64 cannot use that at all.** It runs with **SMAP** enabled
    ///   (`amd64::uaccess::init_smap`), so a ring-0 store to a user page
    ///   without `stac` is a fault — `write_current_user_val`'s plain
    ///   `write_unaligned` would take down the kernel on every
    ///   `pthread_create` that asks for a tid. Its store goes through
    ///   `amd64::uaccess::write_val`, which brackets the copy with
    ///   `stac`/`clac` and has a `#PF` fixup registered in the IDT.
    ///
    /// So this is not a portability wrapper over one operation; it is two
    /// operations that happen to have the same signature, and the reason each
    /// exists is written above so neither is "simplified" into the other.
    pub write_user_tid: fn(va: usize, tid: u32) -> bool,
}

/// Compile-time kernel configuration, passed once at init.
///
/// **`pmm_uaf_quarantine` is gone** (`docs/archive/PMM_EXTRACT.md` §7 Step 6):
/// its only reader was `memmath::poison_word_frame`'s gate, and that function
/// moved to `src/pmm.rs` and gates on `akuma_pmm::config().pmm_uaf_quarantine`
/// instead — the crate's own copy of the same kernel constant
/// (`config::PMM_UAF_QUARANTINE` feeds both; `src/main.rs` only sets one now).
#[derive(Clone, Copy)]
pub struct ExecConfig {
    pub max_threads: usize,
    pub reserved_threads: usize,
    pub kernel_stack_size: usize,
    /// Boot (thread 0) stack bounds, supplied by the kernel because they are
    /// profile-dependent (see boot.rs / build.rs / linker.ld). `boot_stack_base`
    /// is the lowest address (where the stack canary is written); `boot_stack_top`
    /// is the highest. Hardcoding these in the crate caused the canary to be
    /// stamped into the kernel heap once the boot stack was relocated — see
    /// docs/LOW_MEMORY_ENVIRONMENT.md "Known bug".
    pub boot_stack_base: usize,
    pub boot_stack_top: usize,
    pub default_thread_stack_size: usize,
    pub system_thread_stack_size: usize,
    pub user_thread_stack_size: usize,
    pub user_stack_size: usize,
    pub enable_stack_canaries: bool,
    pub stack_canary: u64,
    pub canary_words: usize,
    pub deferred_thread_cleanup: bool,
    pub thread_cleanup_cooldown_us: u64,
    /// Cooldown before `process::reclaim_retired_processes` actually frees a
    /// retired (reaped) process's memory. See its doc comment.
    pub process_reclaim_cooldown_us: u64,
    pub syscall_debug_info_enabled: bool,
    /// Print a line to serial every N pages while copying brk during fork (slow on large heaps).
    pub fork_brk_serial_progress: bool,
    pub enable_sgi_debug_prints: bool,
    pub proc_stdin_max_size: usize,
    pub proc_stdout_max_size: usize,
    pub cow_fork_enabled: bool,
    /// Enable the vfork fast-path (shared-AS child for CLONE_VFORK). No single
    /// global default (removed, config flag sweep 2026-11-11): each kernel sets
    /// this field itself — `true` in `akuma-kernel-glue` (AArch64 root), `false`
    /// in amd64's `exec_runtime.rs` and both tokio kernels.
    pub vfork_fastpath_enabled: bool,

    /// Let a `tkill`/`tgkill` (`pthread_kill`) signal interrupt a blocking
    /// syscall with `EINTR`. See `config::PTHREAD_KILL_EINTR_ENABLED`.
    pub pthread_kill_eintr_enabled: bool,

    /// Share physical frames between read-only file-backed mappings. Gates
    /// [`crate::memmath::is_shareable_mapping`]. No single global default
    /// (removed, config flag sweep 2026-11-11): each kernel sets this field
    /// itself — `true` in `akuma-kernel-glue` (AArch64 root), `false` in
    /// amd64's `exec_runtime.rs` and both tokio kernels.
    pub shared_file_pages_enabled: bool,
}

// Lock-free single-shot cells: must be safe to read from IRQ context.
// A spinlock here causes a self-deadlock if any IRQ handler (e.g. the
// preemption watchdog) reads while EL1 code is mid-critical-section.
// `Registered` is the shared form of that; see `akuma_primitives::once`.
static RUNTIME: Registered<ExecRuntime> =
    Registered::new("akuma-exec: ExecRuntime not registered — call akuma_exec::init() first");
static CONFIG: Registered<ExecConfig> =
    Registered::new("akuma-exec: ExecConfig not registered — call akuma_exec::init() first");

/// Register the kernel runtime callbacks. Must be called exactly once,
/// before any other crate function (including from IRQ handlers).
pub fn register(rt: ExecRuntime, cfg: ExecConfig) {
    RUNTIME.register(rt);
    CONFIG.register(cfg);
    // Point the shared `safe_print!` at the same sink `runtime()` hands out, so
    // every crate's heap-free console output lights up at exactly this moment —
    // which is when it lit up before, back when each crate's own writer called
    // `(runtime().print_str)(…)` directly. Before this call those macros are
    // silent rather than panicking; see `akuma_primitives::console`.
    akuma_primitives::console::set_print_hook(rt.print_str);
    // Same for the uptime clock. `akuma-primitives`' preemption bookkeeping wants
    // it for one diagnostic timestamp, and it degrades to 0 before this point —
    // which is exactly what `disable_preemption` already did behind an
    // `is_registered()` check. See `akuma_primitives::clock`.
    akuma_primitives::clock::set_clock_hook(rt.uptime_us);
}

/// Access the registered runtime. Panics if not yet registered.
/// Safe to call from IRQ context — never blocks.
#[must_use]
pub fn runtime() -> ExecRuntime {
    RUNTIME.require()
}

/// Whether the runtime + config have been registered (non-panicking probe). Lets code
/// that might run before `init()` (e.g. an early BKL-stuck log or timestamp) degrade
/// gracefully instead of panicking.
#[must_use]
pub fn is_registered() -> bool {
    RUNTIME.is_registered() && CONFIG.is_registered()
}

/// Access the registered config. Panics if not yet registered.
/// Safe to call from IRQ context — never blocks.
#[must_use]
pub fn config() -> ExecConfig {
    CONFIG.require()
}

/// Register **only** the config half, for host unit tests.
///
/// Host tests cannot call [`crate::init`]: that also wants an [`ExecRuntime`],
/// which is 27 kernel function pointers with no meaningful stub. But plenty of
/// this crate's pure logic reads `config()` and nothing else, and it should not
/// have to grow a production-side "is anything registered?" branch just to be
/// reachable from a test — inject the dependency instead of teaching the code
/// to live without it.
///
/// `OnceCopy::set` is idempotent (a second `set` is a silent no-op), so every
/// test can call this unconditionally even though `cargo test` runs them in
/// parallel threads of one process. First writer wins; they all write
/// [`ExecConfig::for_test`], so there is nothing to race over.
#[cfg(test)]
pub(crate) fn register_config_for_test() {
    CONFIG.register(ExecConfig::for_test());
}

#[cfg(test)]
impl ExecConfig {
    /// Plausible host-test config. Deliberately a full struct literal with no
    /// `..Default::default()`: adding a field to `ExecConfig` should break this
    /// and make someone choose a test value, rather than silently defaulting to
    /// zero for something a test then depends on.
    ///
    /// `syscall_debug_info_enabled` is **on** so the tracing paths are actually
    /// executed rather than skipped by their own gate. On the host
    /// `safe_print!` writes to an unregistered console hook, which discards.
    pub(crate) fn for_test() -> Self {
        Self {
            max_threads: 256,
            reserved_threads: 8,
            kernel_stack_size: 64 * 1024,
            boot_stack_base: 0,
            boot_stack_top: 0,
            default_thread_stack_size: 64 * 1024,
            system_thread_stack_size: 96 * 1024,
            user_thread_stack_size: 64 * 1024,
            user_stack_size: 1024 * 1024,
            enable_stack_canaries: false,
            stack_canary: 0xDEAD_BEEF_CAFE_BABE,
            canary_words: 2,
            deferred_thread_cleanup: false,
            thread_cleanup_cooldown_us: 0,
            process_reclaim_cooldown_us: 0,
            syscall_debug_info_enabled: true,
            fork_brk_serial_progress: false,
            enable_sgi_debug_prints: false,
            proc_stdin_max_size: 64 * 1024,
            proc_stdout_max_size: 64 * 1024,
            cow_fork_enabled: true,
            vfork_fastpath_enabled: true,
            pthread_kill_eintr_enabled: true,
            // **On**, for the same reason as `syscall_debug_info_enabled` above:
            // a gate left off makes every test of the gated path skip the one
            // branch it exists to cover. `memmath`'s tests rely on this.
            shared_file_pages_enabled: true,
        }
    }
}

/// Local-IRQ masking, re-exported from `akuma_primitives::irq`.
///
/// This crate carried its own `IrqGuard` — one of two under that name, the other
/// in the bin crate at `src/irq.rs:12`, plus a third barrier-less DAIF
/// implementation in this crate's `sync.rs`. All three are now one; see
/// `akuma_primitives::irq` for the census and for why the `isb` difference
/// between the guard and `irq_save_mask` is preserved rather than resolved.
///
/// Kept as re-exports so `akuma_exec::runtime::{IrqGuard, with_irqs_disabled}`
/// keeps resolving for the ~34 call sites across this crate and the bin crate.
pub use akuma_primitives::irq::{IrqGuard, with_irqs_disabled};

// `OnceCopy`'s unit tests moved with it to `akuma-primitives::once`.
