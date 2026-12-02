// Without `elf-loader` the loading half of this file compiles out; its imports stay.
#![cfg_attr(not(feature = "elf-loader"), allow(unused_imports))]

use alloc::string::String;
use alloc::sync::Arc;
use alloc::vec::Vec;
use alloc::format;
use core::sync::atomic::Ordering;

use akuma_tty as terminal;
use spinning_top::Spinlock;

#[cfg(feature = "elf-loader")]
use crate::elf_loader::{self, ElfError, LoadedWithStack};
#[cfg(feature = "elf-loader")]
pub use crate::elf_loader::DeferredLazySegment;
/// Without the loader nothing defers a segment: the type cannot be constructed,
/// so [`ImageInstall::deferred_segments`] is always `&[]`.
#[cfg(not(feature = "elf-loader"))]
pub struct DeferredLazySegment {
    _never: core::convert::Infallible,
}
use crate::mmu;
use crate::runtime::{runtime, config, track_frame, FrameSource, PhysFrame};
use crate::process::types::{MmapRegion, ProcessMemory, LazySource, SignalHandler, SignalAction, PROCESS_INFO_ADDR, ProcessInfo, Pid};
use crate::process::lifecycle::LifecycleGuard;
use super::{NEXT_PID, Process, SharedFdTable};

#[cfg(feature = "elf-loader")]
/// True if some OTHER process shares `tgid` — a live CLONE_THREAD sibling of `pid`.
fn has_thread_group_siblings(pid: Pid, tgid: Pid) -> bool {
    let mut found = false;
    crate::process::table::for_each_process(|p| {
        found |= p.pid != pid && p.tgid == tgid;
    });
    found
}

#[cfg(feature = "elf-loader")]
/// POSIX execve destroys every other thread in the calling process's thread group
/// before the image is replaced. Without this, a CLONE_THREAD sibling (e.g. a
/// still-parked rayon/thread-pool worker) keeps running under the address space
/// `self.address_space` is about to be overwritten with — and dropping the old
/// `UserAddressSpace` frees (and PMM-poisons) its page-table frames while a peer
/// core's `TTBR0_EL1` can still be resident on them. See
/// docs/archive/PAGE_TABLE_UAF_BKL_STORM.md. Called after the new image has
/// loaded successfully (the point of no return for exec) and before the
/// destructive swap, matching the point close-on-exec fds are handled at.
fn kill_exec_siblings(pid: Pid, tgid: Pid) {
    if has_thread_group_siblings(pid, tgid) {
        super::kill_thread_group(pid, 0, 0);
    }
}

/// Maximum virtual address range registered for demand-paged stack growth.
/// Physical pages are only allocated on fault, so this costs nothing unless used.
/// 32 MB is enough for even the heaviest runtimes (Bun/JSC uses ~600KB–2MB).
pub(crate) const LAZY_STACK_MAX: usize = 32 * 1024 * 1024;

/// Set by a kernel whose page-fault handler does not serve lazy regions
/// (amd64): a path load then maps every segment up front instead of deferring.
/// Without it the first instruction fetch of any binary over `HEAP_SLURP_MAX`
/// is a not-present fault nothing resolves, and `box run` of a 1 MiB busybox
/// took the whole kernel down (`AKUMA_AMD64_BOX_SPAWN_EXT.md`, "the wall").
static EAGER_PATH_LOADS: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

/// Make path loads eager. Boot-time, once; AArch64 never calls it.
pub fn set_eager_path_loads() {
    EAGER_PATH_LOADS.store(true, core::sync::atomic::Ordering::Relaxed);
}

/// Where an image being executed comes from.
///
/// These are the two combinations `execve` picks between by file size
/// (`HEAP_SLURP_MAX`, `process/spawn.rs`): a small binary is slurped into the
/// kernel heap and mapped eagerly, a large one stays on disk and is demand-paged.
/// Passing the choice as a value is what lets one implementation serve both
/// `Process` constructors and both image replacers — each of the four used to be
/// copy-pasted per source.
#[cfg(feature = "elf-loader")]
enum ImageSource<'a> {
    /// An image already resident in the kernel heap.
    Bytes(&'a [u8]),
    /// An image left on disk, read a piece at a time. `file_size` is only ever
    /// reported in the loader's debug log; the read length comes from the phdrs.
    Path { path: &'a str, file_size: usize },
}

#[cfg(feature = "elf-loader")]
impl ImageSource<'_> {
    /// Load the image and build its initial user stack.
    fn load<S: AsRef<[u8]>>(
        &self,
        args: &[S],
        env: &[S],
        interp_prefix: Option<&str>,
    ) -> Result<LoadedWithStack<akuma_mmu::UserAddressSpace>, ElfError> {
        let stack_size = config().user_stack_size;
        match *self {
            Self::Bytes(data) => {
                elf_loader::load_elf_with_stack(data, args, env, stack_size, interp_prefix)
            }
            Self::Path { path, .. } if EAGER_PATH_LOADS.load(core::sync::atomic::Ordering::Relaxed) => {
                elf_loader::load_elf_with_stack_eager_from_path(path, args, env, stack_size, interp_prefix)
            }
            Self::Path { path, file_size } => elf_loader::load_elf_with_stack_from_path(
                path, file_size, args, env, stack_size, interp_prefix,
            ),
        }
    }
}

/// A program loaded for `execve` and not yet installed on any process: the
/// address space with its segments and initial stack. Dropping it frees them.
#[cfg(feature = "elf-loader")]
pub struct LoadedExec(LoadedWithStack<akuma_mmu::UserAddressSpace>);

#[cfg(feature = "elf-loader")]
fn load_exec<S: AsRef<[u8]>>(source: &ImageSource<'_>, args: &[S], env: &[S]) -> Result<LoadedExec, String> {
    crate::process::lifecycle_trace("[FORK-DBG] replace_image: loading ELF\n");
    source.load(args, env, None).map(LoadedExec).map_err(|e| format!("Failed to load ELF: {}", e))
}

/// Load an image already in the kernel heap, for [`Process::install_loaded`].
#[cfg(feature = "elf-loader")]
pub fn load_exec_bytes<S: AsRef<[u8]>>(elf_data: &[u8], args: &[S], env: &[S]) -> Result<LoadedExec, String> {
    load_exec(&ImageSource::Bytes(elf_data), args, env)
}

/// Load an image off disk (demand-paged, or eagerly on a kernel that set
/// [`set_eager_path_loads`]), for [`Process::install_loaded`].
#[cfg(feature = "elf-loader")]
pub fn load_exec_path<S: AsRef<[u8]>>(path: &str, file_size: usize, args: &[S], env: &[S]) -> Result<LoadedExec, String> {
    load_exec(&ImageSource::Path { path, file_size }, args, env)
}

/// Register the loader's demand-paged segments as lazy regions.
///
/// `segments` is empty for an eagerly-mapped image (`LoadedWithStack::
/// deferred_segments` is a property of the mapping strategy, not of the caller),
/// so this is a no-op on that path rather than a branch either caller has to make.
#[cfg(not(feature = "elf-loader"))]
const fn push_deferred_regions(_regions: &mut Vec<MmapRegion>, _segments: &[DeferredLazySegment]) {}

#[cfg(feature = "elf-loader")]
fn push_deferred_regions(regions: &mut Vec<MmapRegion>, segments: &[DeferredLazySegment]) {
    for seg in segments {
        let source = match &seg.file_source {
            Some(fs) => LazySource::file(
                fs.mount_id,
                fs.inode,
                fs.file_offset,
                fs.filesz,
                fs.segment_va,
            ),
            None => LazySource::Zero,
        };
        push_image_region(regions, seg.start_va, seg.size, seg.page_flags, &source);
    }
}

/// Add one lazy region to an image's starting list. Every inode it names is
/// pinned in the image's address space by [`pin_deferred_inodes`]; a region a
/// later one replaces names the same file.
fn push_image_region(regions: &mut Vec<MmapRegion>, start_va: usize, size: usize, flags: u64, source: &LazySource) {
    let _ = super::insert_lazy_region(regions, super::lazy_mmap_region(start_va, size, flags, source));
}

/// Pin, in the image's own address space, the inode of every file-backed
/// segment [`push_deferred_regions`] registers. Kept apart from that function so
/// a caller holding the region lock never takes the address-space lock inside it.
#[cfg(not(feature = "elf-loader"))]
const fn pin_deferred_inodes(_aspace: &mut mmu::UserAddressSpace, _segments: &[DeferredLazySegment]) {}

#[cfg(feature = "elf-loader")]
fn pin_deferred_inodes(aspace: &mut mmu::UserAddressSpace, segments: &[DeferredLazySegment]) {
    for seg in segments {
        if let Some(fs) = &seg.file_source {
            aspace.pin_mapped_inode(fs.inode);
        }
    }
}

/// Everything [`Process::install_image`] needs to know about a freshly loaded
/// program, and nothing about **how** it was loaded.
///
/// The two kernels load differently and legitimately so: AArch64 goes through
/// `ImageSource::load` (`akuma-elf`'s `load_elf_with_stack`, which may defer
/// segments), amd64 through `amd64::loader::load` + its own `build_stack`
/// (`akuma-elf`'s `load_elf` underneath, mapped eagerly — C1 step 6 kept the
/// stack builder deliberately). What they agree on is the *result*, which is
/// this struct, and what happens to the `Process` afterwards, which is
/// `install_image`.
///
/// Drawing the seam here rather than at `replace_image` is what lets amd64
/// adopt the install half — where `execve`'s POSIX obligations live — without
/// also adopting a demand-paging model it does not have.
pub struct ImageInstall<'a> {
    /// The new address space, moved in. The old one is dropped by the install.
    pub address_space: mmu::UserAddressSpace,
    /// Where ring 3 starts, and on what stack.
    pub entry_point: usize,
    pub sp: usize,
    /// The new arena: heap base, stack extent, and where `mmap` may place.
    pub brk: usize,
    pub stack_bottom: usize,
    pub stack_top: usize,
    pub mmap_floor: usize,
    /// Where the loader put the dynamic linker, or 0 for an image without one.
    pub interp_base: usize,
    /// The new `argv`, for `/proc/<pid>/cmdline`.
    pub args: &'a [String],
    /// Segments the loader chose not to map, to be demand-paged from lazy
    /// regions in `mmap_regions`. Empty for a kernel that maps eagerly.
    pub deferred_segments: &'a [DeferredLazySegment],
}

impl Process {
    #[cfg(feature = "elf-loader")]
    /// Replace current process image with a new ELF binary (execve core)
    pub fn replace_image(&self, elf_data: &[u8], args: &[String], env: &[String]) -> Result<(), String> {
        self.replace_image_from(ImageSource::Bytes(elf_data), args, env)
    }

    #[cfg(feature = "elf-loader")]
    /// Replace current process image using on-demand loading from a file path.
    pub fn replace_image_from_path(&self, path: &str, file_size: usize, args: &[String], env: &[String]) -> Result<(), String> {
        self.replace_image_from(ImageSource::Path { path, file_size }, args, env)
    }

    #[cfg(feature = "elf-loader")]
    /// The execve core, shared by both public replacers.
    ///
    /// `&self`, not `&mut self` (`AKUMA_EXEC_AUDIT.md` §6.E group 2b): the
    /// mutated fields are now atomics (`entry_point`, `initial_brk`, `brk`,
    /// `process_info_phys`, `clear_child_tid`, `sigaltstack_*`), interior-locked
    /// (`memory`, `mmap_regions`, `address_space`,
    /// `signal_actions`), or behind [`Process::image`] (`args`, `context`). The
    /// `LifecycleGuard` + the caller's BKL are what keep a peer from observing
    /// the half-swapped state, exactly as before — this change only removes the
    /// `&mut *ptr` that `table::with_process_exclusive` had to synthesise.
    ///
    /// The `[FORK-DBG]` lifecycle traces below existed only on the in-memory path
    /// until these two were merged, so whichever half of exec a binary's size
    /// selected was invisible to lifecycle tracing. They now cover both sources.
    fn replace_image_from(&self, source: ImageSource<'_>, args: &[String], env: &[String]) -> Result<(), String> {
        let loaded = load_exec(&source, args, env)?;
        self.kill_exec_siblings();
        self.install_loaded(loaded, args)
    }

    #[cfg(feature = "elf-loader")]
    /// POSIX: `execve` destroys every other thread of the caller's group. Called
    /// once the new image has loaded (the point of no return) and before the
    /// destructive swap; see [`kill_exec_siblings`].
    pub fn kill_exec_siblings(&self) {
        kill_exec_siblings(self.pid, self.tgid);
    }

    #[cfg(feature = "elf-loader")]
    /// Install a program [`load_exec_bytes`]/[`load_exec_path`] loaded.
    ///
    /// `args` is the `/proc/<pid>/cmdline` the install records; a caller that
    /// sets it itself afterwards (`akuma-syscalls-glue`'s `execve::commit`)
    /// passes `&[]`.
    ///
    /// The install serializes the destructive window against preemption
    /// (`LifecycleGuard`), which is why the load is a separate step: it
    /// allocates for milliseconds and, from a path, does block I/O, and holding
    /// the guard across such waits wedges the box (`process/lifecycle.rs`).
    pub fn install_loaded(&self, loaded: LoadedExec, args: &[String]) -> Result<(), String> {
        let loaded = loaded.0;
        crate::process::lifecycle_trace("[FORK-DBG] replace_image: ELF loaded, deactivating old AS\n");
        self.install_image(ImageInstall {
            address_space: loaded.address_space,
            entry_point: loaded.entry_point,
            sp: loaded.sp,
            brk: loaded.brk,
            stack_bottom: loaded.stack_bottom,
            stack_top: loaded.stack_top,
            mmap_floor: loaded.mmap_floor,
            interp_base: loaded.interp_base,
            args,
            deferred_segments: &loaded.deferred_segments,
        })
    }

    /// **Install a loaded program onto this `Process`** — the half of `execve`
    /// that is about the process rather than about the ELF, and the half both
    /// kernels share.
    ///
    /// Split out of [`Self::replace_image_from`] so amd64 can reach it: that
    /// function begins by loading the ELF *its* way, and the two targets' load
    /// halves differ for reasons C1 step 6 settled (see [`ImageInstall`]).
    /// Everything below the load is the same job on both, and three of its
    /// steps are POSIX obligations amd64's hand-rolled `sys_execve` did not
    /// perform at all:
    ///
    /// * **`clear_child_tid` is reset.** A `CLONE_CHILD_CLEARTID` address from
    ///   the *previous* image would otherwise be zeroed-and-woken at this
    ///   process's exit — a write to whatever the new program has at that VA.
    /// * **Custom signal handlers are reset to `SIG_DFL`,** `SIG_IGN`
    ///   preserved, which is what `execve(2)` specifies. A handler address from
    ///   the old image is a pointer into a program that no longer exists.
    /// * **The alternate signal stack is disabled,** for the same reason: it
    ///   pointed into the old address space.
    ///
    /// # Ordering
    ///
    /// `deactivate()` moves the hardware off the old tables *before* the swap
    /// drops them, which is what makes dropping an address space this core was
    /// running on safe at all. A caller that needs the new space in the MMU
    /// afterwards installs it itself — on AArch64 the `eret` path does it, on
    /// amd64 `sched::set_current_space_root` does, and neither belongs here.
    ///
    /// Between the `deactivate` and that re-install there is **no user memory
    /// access**: the `ProcessInfo` write goes through the physmap and the page
    /// tables are reached the same way.
    pub fn install_image(&self, inst: ImageInstall<'_>) -> Result<(), String> {
        let _lifecycle = LifecycleGuard::acquire();

        crate::process::lifecycle_trace("[FORK-DBG] replace_image: deactivating\n");
        mmu::as_trace(format_args!(
            "[AS-EXEC] pid={} old_l0=0x{:x} old_asid=0x{:x} new_l0=0x{:x} new_asid=0x{:x} core={}\n",
            self.pid, self.address_space.l0_phys(), self.address_space.asid(),
            inst.address_space.l0_phys(), inst.address_space.asid(), crate::bkl::current_core_id()));
        mmu::UserAddressSpace::deactivate();
        crate::process::lifecycle_trace("[FORK-DBG] replace_image: swapping AS\n");
        // `replace` swaps the inner address space and refreshes the lock-free
        // scalar mirror (`ttbr0`/`shared`) in one step; the returned old address
        // space drops here, freeing its page-table frames.
        let mut new_space = inst.address_space;
        pin_deferred_inodes(&mut new_space, inst.deferred_segments);
        drop(self.address_space.replace(new_space));
        crate::process::lifecycle_trace("[FORK-DBG] replace_image: AS swapped\n");
        self.entry_point.store(inst.entry_point, Ordering::Relaxed);
        self.brk.store(inst.brk, Ordering::Relaxed);
        self.initial_brk.store(inst.brk, Ordering::Relaxed);
        self.memory.reset(inst.brk, inst.stack_bottom, inst.stack_top, inst.mmap_floor);
        self.memory.set_interp_base(inst.interp_base);
        // `dynamic_page_tables` is always empty in this tree (nothing pushes to
        // it), so there is nothing to clear — and `&self` could not anyway.
        self.clear_child_tid.store(0, Ordering::Relaxed);
        // `execve` clears PR_SET_KEEPCAPS and the capabilities a non-root
        // process kept across its uid drop (`akuma_isolation::creds`).
        self.creds.update(super::Creds::on_exec);

        // Written through the owned field rather than the pid-keyed
        // `push_lazy_region`: that would resolve `self.pid` back to this very
        // `Process` through a *shared* table lookup, re-entering the caller.
        let lazy_stack_start = inst.stack_top.saturating_sub(LAZY_STACK_MAX);
        {
            // Built aside and swapped in: the old list drops after the lock is
            // released. Demand-paged segments first, then the stack (the `brk` heap is
            // mapped by `set_brk` and is in no region) — the
            // order the on-demand path has always used.
            let mut regions = Vec::new();
            push_deferred_regions(&mut regions, inst.deferred_segments);
            push_image_region(&mut regions, lazy_stack_start, LAZY_STACK_MAX, crate::mmu::user_flags::RW_NO_EXEC, &LazySource::Zero);
            let old = core::mem::replace(&mut *self.mmap_regions.lock(), regions);
            drop(old);
        }

        if config().syscall_debug_info_enabled {
            let how = if inst.deferred_segments.is_empty() { "" } else { " (on-demand)" };
            log::debug!("[Process] PID {} replaced{}: entry=0x{:x}, brk=0x{:x}, stack=0x{:x}-0x{:x}, sp=0x{:x}",
                self.pid, how, inst.entry_point, inst.brk, inst.stack_bottom, inst.stack_top, inst.sp);
        }

        // The new argv and the first-run `eret` target — the two `Process::image`
        // fields `execve` replaces (`name` is set by the syscall glue after this
        // returns). One lock hold, no reader between here and it.
        {
            let mut img = self.image.lock();
            img.args = inst.args.to_vec();
            img.context = crate::process::UserContext::new(inst.entry_point, inst.sp);
        }

        // Re-write the process info page in the NEW address space — through the
        // registered hook, because **whether this kernel has one at all** is a
        // per-target answer and not a step every kernel must take. `0` means
        // "no page"; amd64 returns it, for the reason
        // `ExecRuntime::alloc_process_info` gives, and the write below is
        // skipped on the same value.
        //
        // The page is per-*address space*, so a fresh one is mandatory here and
        // not merely tidy: the old one went with the address space this
        // function just dropped.
        let process_info_phys = {
            let mut asg = self.address_space.lock();
            (runtime().alloc_process_info)(&mut asg)?
        };
        self.process_info_phys.store(process_info_phys, Ordering::Relaxed);

        if process_info_phys != 0 {
            let info = ProcessInfo::new(self.pid, self.parent_pid.get(), self.box_id);
            let wrote = mmu::write_phys(process_info_phys, &info);
            debug_assert!(wrote, "exec: ProcessInfo frame not in PMM RAM");
        }

        // Reset I/O state (but keep FDs and Channel!)
        self.reset_io();

        // POSIX: on exec, custom signal handlers are reset to SIG_DFL; SIG_IGN is preserved.
        // Also disable the alternate signal stack — it pointed into the old address space.
        {
            let mut actions = self.signal_actions.actions.lock();
            for action in actions.iter_mut() {
                if matches!(action.handler, SignalHandler::UserFn(_)) {
                    *action = SignalAction::default();
                }
            }
        }
        self.sigaltstack_sp.store(0, Ordering::Relaxed);
        self.sigaltstack_size.store(0, Ordering::Relaxed);
        self.sigaltstack_flags.store(2, Ordering::Relaxed); // SS_DISABLE
        // **And the copy delivery actually reads** (2026-10-09). Signal frames
        // are placed from the per-*thread-slot* altstack
        // (`threading::get_sigaltstack`, set by `sigaltstack(2)` and inherited
        // by `fork`), not from the three fields above, and an exec keeps its
        // slot. So a forked child that exec'd still had its parent's altstack:
        // an address in the *old* image that, in the new one, is whatever got
        // mapped there. Chromium gives every thread an altstack, so every
        // exec'd helper (zygote, utility processes) inherited one. The likely
        // match on the ryzen: a browser child's CHECK `int3` was
        // `[signal] sig 5 declined: frame write to 0x100002e38 failed`, the
        // frame aimed at a read-only file mapping, so the handler never ran
        // and the process died of the signal it meant to handle
        // (`forktest/c_stress/altstackexec.c` reproduces the shape).
        // Both exec paths (`replace_image_from`, amd64's `sys_execve`) call this
        // on the exec'ing thread, so the current slot is the one to clear.
        crate::threading::set_sigaltstack(crate::threading::current_thread_id(), 0, 0, 2);

        Ok(())
    }

    #[cfg(feature = "elf-loader")]
    /// Create a new process from ELF data
    pub fn from_elf(name: &str, args: &[String], env: &[String], elf_data: &[u8], interp_prefix: Option<&str>) -> Result<Self, ElfError> {
        Self::from_image(name, ImageSource::Bytes(elf_data), args, env, interp_prefix)
    }

    #[cfg(feature = "elf-loader")]
    /// Create a process from a large ELF file on disk, loading segments on demand.
    pub fn from_elf_path(name: &str, path: &str, file_size: usize, args: &[String], env: &[String], interp_prefix: Option<&str>) -> Result<Self, ElfError> {
        Self::from_image(name, ImageSource::Path { path, file_size }, args, env, interp_prefix)
    }

    #[cfg(feature = "elf-loader")]
    /// The constructor both public entry points run.
    fn from_image(name: &str, source: ImageSource<'_>, args: &[String], env: &[String], interp_prefix: Option<&str>) -> Result<Self, ElfError> {
        {
            // Reported for both sources, not just the on-demand one: the eager
            // source is the one that has already slurped the whole file into this
            // heap, so it is the more interesting of the two to see a figure for.
            let (allocated, heap_size) = (runtime().heap_stats)();
            log::debug!("[Process] heap before ELF load: {}MB / {}MB ({}%)",
                allocated / 1024 / 1024, heap_size / 1024 / 1024,
                (allocated * 100).checked_div(heap_size).unwrap_or(0));
        }
        let mut loaded = source.load(args, env, interp_prefix)?;

        let pid = NEXT_PID.fetch_add(1, Ordering::Relaxed);

        // Register demand-paged regions: the image's own lazy segments (empty
        // unless it was loaded on demand), then heap and stack growth.
        //
        // Built as a local and moved into the struct below. The pid-keyed
        // `push_lazy_region` cannot be used here: it resolves `pid` through the
        // process table, and this `Process` does not exist yet — let alone is
        // registered — so every region would be silently dropped and the first
        // heap or deep-stack touch would SIGSEGV.
        let mut mmap_regions = Vec::new();
        push_deferred_regions(&mut mmap_regions, &loaded.deferred_segments);
        pin_deferred_inodes(&mut loaded.address_space, &loaded.deferred_segments);

        let process_info_frame = akuma_pmm::alloc_page_zeroed().map(PhysFrame::new).ok_or(ElfError::OutOfMemory)?;
        track_frame(process_info_frame, FrameSource::UserData);

        loaded.address_space
            .map_page(
                PROCESS_INFO_ADDR,
                process_info_frame.addr,
                crate::mmu::user_flags::RO_NO_EXEC,
            )
            .map_err(|_| ElfError::MappingFailed("process info page"))?;

        loaded.address_space.track_user_frame(process_info_frame);

        let memory = ProcessMemory::new(loaded.brk, loaded.stack_bottom, loaded.stack_top, loaded.mmap_floor);
        memory.set_interp_base(loaded.interp_base);

        log::debug!("[Process] PID {} memory: code_end=0x{:x}, stack=0x{:x}-0x{:x}, mmap=0x{:x}-0x{:x}",
            pid, loaded.brk, loaded.stack_bottom, loaded.stack_top, memory.next_mmap.load(Ordering::Relaxed), memory.mmap_limit.load(Ordering::Relaxed));

        let lazy_stack_start = loaded.stack_top.saturating_sub(LAZY_STACK_MAX);
        push_image_region(&mut mmap_regions, lazy_stack_start, LAZY_STACK_MAX, crate::mmu::user_flags::RW_NO_EXEC, &LazySource::Zero);

        Ok(Self::fresh(crate::process::FreshProcess {
            pid,
            parent_pid: 0,
            name: String::from(name),
            args: Vec::new(),
            address_space: loaded.address_space,
            entry: loaded.entry_point,
            sp: loaded.sp,
            brk: loaded.brk,
            memory,
            process_info_phys: process_info_frame.addr,
            mmap_regions,
            fds: Arc::new(SharedFdTable::with_stdio()),
            thread_id: None,
            terminal_state: Arc::new(Spinlock::new(terminal::TerminalState::default())),
            // Root until something lowers it. `spawn` overwrites this with the
            // caller's credentials; only the very first process keeps it as is.
            creds: crate::process::Creds::ROOT,
            channel: None,
        }))
    }
}
