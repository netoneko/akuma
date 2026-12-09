# Unnecessary-locking audit (2026-12-09)

*Read-only code audit by Codex (gpt-6.1-sol), commissioned from the `sound-yoga` session; not a measurement. Findings are candidates: each needs the verification listed in § 5 before a change lands.*

The strongest opportunities are **private ELF construction under the BKL, amd64’s unconditional syscall-entry BKL acquisition, ext2 cache writeback under a global spinlock, and blocking HDA operations under the device spinlock**. PI futex CAS loops also deserve prompt attention: userspace can keep them retrying while the queue lock masks IRQs.

This is a code audit, not a performance measurement. Severity below describes potential serialization or correctness impact; it does not establish which change will improve a workload most.

Scope: working tree based on `d6964620da320457c97635918f4cdc8d34073524`, including pre-existing uncommitted ELF/inode-read changes. No files were changed, builds/tests/installations run, or commits/pushes made. No Linux kernel source was read or quoted.

A lexical inventory of `src/` and `crates/*/src` found **1,019 `.lock()` matches across 47 components**, including tests and comments. This is a discovery count, not a count of production acquisitions. The findings below come from tracing selected scopes and their callers. `docs/reference/subsystems/smp.md` is absent; several other SMP documents retain historical scheduler descriptions, so current code takes precedence.

## 1. Summary

| Subsystem | Suspect | Severity | Confidence | Suggested change |
|---|---|---:|---:|---|
| amd64 syscall entry | Always takes BKL; ignores shared opt-out policy | High | High | Port the latched excursion protocol, initially for a tiny audited set |
| Exec/ELF | Private allocation, zeroing, mapping, copying and stack construction remain BKL-held between reads | High | High | Drop BKL around private preparation; restore before publication/install |
| Exec metadata | Symlink resolution, permission checks, text pinning and some stat paths precede read windows | Medium | High | Add narrowly scoped windows around audited filesystem work |
| AArch64 path loader | Runtime path/inode reads lack amd64’s hook-level windows | High on fallback/path loads | High | Give loader reads consistent, ledger-aware coverage |
| amd64 faults | File-fault reads bypass exec’s wrapped inode-read hook | High | High | Split fill/install with region revalidation before dropping BKL |
| AArch64 faults | Batch frame allocation/zeroing precedes the file-I/O window | Medium | High | Extend preparation window after verifying lifetime guarantees |
| CoW accounting | Global lock for single-count reads; chunk allocation under it | Medium | High | Stage chunks outside lock; measure before sharding |
| Ext2 block cache | Eviction/writeback calls device while cache spinlock is held | High | High | Stage and pin dirty blocks; write outside cache lock |
| Ext2 mount state | Mount-wide state holds span allocation and device I/O with IRQ masking | High | High | Separate metadata coordination from stable read/I/O state |
| FD table | Deep descriptor clones under IRQ masking; three locks for single-flag reads | Medium–High | High | Lightweight snapshots; fewer acquisitions with coherent reuse semantics |
| Futex | PI CAS retry loops under IRQ-masked global queue lock | High | High | Bound each hold, then release/retry and revalidate |
| Futex | Queue allocation and diagnostic printing under table hold | Medium; diagnostics can be long | High | Preallocate/detach effects; snapshot diagnostics |
| Epoll | Heap snapshot under global lock; repeated global acquisitions per fd | Medium | High | Per-instance locking and allocation outside holds |
| Networking | TCP/UDP buffer allocation under `NETWORK` | Medium | High | Prepare buffers before taking stack lock |
| Scheduler | Lazy stack allocation/zeroing under global `POOL`; redundant IRQ mask | Medium, conditional | High | Allocate privately, publish briefly; remove duplicate mask |
| TTY/console | UART transmission/full framebuffer work under serialization | Medium–High under output load | High | Bounded buffering and presentation work; retain ordering locks |
| HDA | Device spinlock spans yielding playback/drain waits | High | High | Serialize operation ownership separately from short state locking |
| NVMe/xHCI | Whole request, bounce copies and completion waits under controller lock | High under slow I/O | High | Start with bounded transactions; later per-request DMA/completions |
| Procfs | Allocation and whole page-table walk under process/address-space protection | Medium–High for large processes | High | Preallocate snapshots; retain table-lifetime protection |
| Signals | `rt_sigaction` holds action lock across user copy-out | Low–Medium | High | Snapshot action, unlock, marshal/copy |
| Initialization state | `Spinlock<bool>` for filesystem readiness | Low | High | `AtomicBool` with explicit publication ordering |

## 2. Per-subsystem findings

### Scheduler/threading

**S1 — Lazy stack preparation holds the global scheduler pool.**

At [threading/lib.rs:1555](../../crates/akuma-threading/src/lib.rs), `ensure_slot_stack` takes both an outer `IrqGuard` and `POOL.lock()`. `POOL` is already an `IrqSpinlock`. It calls `allocate_stack_for_slot`, which performs contiguous PMM allocation, zeroing, canary initialization and optional sentinel painting at [line 3666](../../crates/akuma-threading/src/lib.rs).

The pool protects slot/stack publication. Most preparation concerns an unpublished stack; PMM supplies its own exclusion. A claimed-slot token could permit preparation outside `POOL`, followed by a short install.

- **Impact:** delays scheduler/pool users when lazy allocation occurs. Boot preallocation makes this conditional, so it should not be presented as a normal per-spawn cost.
- **Risk:** medium; preserve slot reservation, cancellation and exception-stack publication.
- **Confidence:** high on scope; medium on workload importance.
- **Small immediate change:** use the existing IRQ proof mechanism or remove the redundant outer mask after checking its full scope.

I found no basis for deleting the scheduler pool lock itself. Scheduler state and BKL lifecycle protection are different responsibilities. Per-CPU queues would be an architectural experiment requiring placement, stealing and wakeup measurements.

### Exec/ELF load

**E1 — The new image is private, but substantial construction still runs BKL-held.**

The common runner invokes `arch.load` before stopping siblings or installing the image: [execve.rs:185](../../crates/akuma-syscalls-glue/src/execve.rs). The loader creates a new address space, builds mapping bookkeeping, allocates pages and copies segment bytes: [load.rs:173](../../crates/akuma-elf/src/load.rs), [load.rs:416](../../crates/akuma-elf/src/load.rs). Initial stack construction is also private preparation.

amd64 drops the BKL inside individual read hooks, then reacquires it for this CPU/memory work. AArch64’s whole-file read similarly returns to a held excursion before loading from bytes.

The new address space has exclusive ownership; PMM and heap have their own locks. This is a strong candidate for a larger **preparation-only** dropped window, ending before sibling coordination, image installation, process publication or destructive teardown.

- **Impact:** Chromium eager loads/re-execs, interpreter loads, spawn storms and build-tool exec chains. On amd64, held segments also prevent ring-0 preemption.
- **Risk:** medium–high. Audit loader callbacks, reclaim hooks, process-reference lifetimes and failure cleanup before widening the window.
- **Confidence:** high that private work is covered unnecessarily; medium that the complete load call can be converted without further changes.

**E2 — Filesystem work outside the ELF-read window remains suspect.**

Before `arch.read`, the common runner resolves symlinks, checks execution permission and pins the executable. amd64’s `file_size` and `resolve_symlinks` runtime hooks are also unwrapped: [exec_runtime.rs:235](../../crates/akuma-kernel-amd64/src/exec_runtime.rs).

These can perform directory/inode reads through independently protected VFS/ext2 state.

- **Change:** cover these filesystem phases separately, retaining the text-pin ordering that prevents rewriting an executable during loading.
- **Impact:** cold-cache startup and deep/large directories, especially slow USB storage.
- **Risk:** medium; namespace selection and executable identity must remain consistent.
- **Confidence:** high on missing coverage; benefit requires measurement.

**E3 — The reported amd64 `|| false` is real, but does not mean all exec I/O remains BKL-held.**

The stale field/comment remains at [exec_runtime.rs:269](../../crates/akuma-kernel-amd64/src/exec_runtime.rs). However:

- `read_file` already uses `bkl_free_io`.
- `read_at`, `resolve_file_id` and `read_at_by_inode` also use it: [line 441](../../crates/akuma-kernel-amd64/src/exec_runtime.rs).
- `bkl_free_io` consults the live shared policy and uses ledger-aware `ToggledGuard`: [line 128](../../crates/akuma-kernel-amd64/src/exec_runtime.rs).

Thus, simply replacing `false` is **not** the demonstrated performance fix.

There is also a protocol inconsistency: the shared interpreter loader uses raw `leave_kernel`/`enter_kernel` around its read, at [interp.rs:68](../../crates/akuma-elf/src/interp.rs). AArch64 enables that path; amd64 obtains coverage through its wrapped read hook.

**Recommendation:** consolidate responsibility into one ledger-aware mechanism, test nesting, then align the runtime field and comment. Avoid enabling two independent mechanisms without checking their acquisition semantics.

### MM, faults, CoW and mmap

**M1 — amd64 file faults still perform direct BKL-held filesystem reads.**

The page-fault handler acquires BKL for servicing: [idt.rs:615](../../crates/akuma-kernel-amd64/src/idt.rs). `fill_file_pages` reads a readahead window through `fd::file_bytes_by_inode`: [mm.rs:818](../../crates/akuma-kernel-amd64/src/mm.rs). That helper directly calls the filesystem, without the exec runtime wrapper: [fd.rs:850](../../crates/akuma-kernel-amd64/src/fd.rs). The per-page fallback has the same shape.

This is a genuine asymmetry with AArch64’s explicit file-fault window.

**It cannot safely be fixed by inserting a drop alone.** [mm.rs:588](../../crates/akuma-kernel-amd64/src/mm.rs) explicitly relies on BKL to close the gap between region lookup and installation. Dropping it permits concurrent unmap/protection changes. Shootdown assumptions also require review.

- **Change:** pin/snapshot the backing identity, fill outside BKL/address-space holds, then revalidate region identity, bounds, permissions and existing PTE under protection before installation.
- **Impact:** cold library faults, Chromium startup and concurrent compiler processes.
- **Risk:** high; stale mappings, use-after-free and shootdown deadlocks.
- **Confidence:** high on the hold; conversion needs a concurrency proof.

**M2 — AArch64 file-fault preparation precedes the dropped window.**

Batch frame allocation/zeroing occurs around [exceptions/lib.rs:710](../../crates/akuma-exceptions/src/lib.rs); the file-I/O window opens at [line 747](../../crates/akuma-exceptions/src/lib.rs).

The frames are private until installed. PMM already releases its own lock before zeroing—see [pmm/lib.rs:2486](../../crates/akuma-pmm/src/lib.rs). The remaining over-wide protection is the surrounding BKL excursion.

- **Change:** consider moving allocation/zeroing into preparation coverage, while preserving fault-slot ownership and revalidation.
- **Impact:** cold faults and larger readahead batches.
- **Risk:** medium–high because allocation can invoke reclaim.
- **Confidence:** high on scope, unmeasured importance.

**M3 — Global CoW-count protection remains a potential contention point.**

`cow_ref_get` takes `COW_REFCOUNTS` to read one count: [pmm/lib.rs:1422](../../crates/akuma-pmm/src/lib.rs). First sharing within a chunk allocates an 8 KiB count chunk under that same lock: [cow_table.rs:97](../../crates/akuma-pmm/src/cow_table.rs).

- **Change:** stage missing chunks outside the hold, recheck/publish under it, and dispose of a losing allocation outside. Consider sharding only after measuring count-table wait time.
- **Impact:** concurrent fork/CoW activity during self-host builds.
- **Risk:** medium for staged allocation; high for lock-free reads because chunks are reclaimed.
- **Confidence:** high on scope; medium that sharding is worthwhile.

**Keep the source-frame lifetime lock.** AArch64’s CoW copy deliberately runs under the address-space lock at [exceptions/lib.rs:1163](../../crates/akuma-exceptions/src/lib.rs). The lock prevents a peer from freeing the old frame during copying. Removing it requires an independent frame pin.

Normal mmap-family operations already have `MmBklGuard` coverage. Custom amd64 paths such as framebuffer mapping and `remap_user_to_phys` remain candidates for chunking: [mm.rs:251](../../crates/akuma-kernel-amd64/src/mm.rs), [mm.rs:1469](../../crates/akuma-kernel-amd64/src/mm.rs). Their page-table protection is necessary; a whole-range hold is what needs measurement.

### VFS, ext2 and block cache

**V1 — The ext2 cache lock covers device writes.**

On cache insertion, eviction can invoke a device-flush callback while `block_cache` is locked: [ext2.rs:1828](../../crates/akuma-ext2/src/ext2.rs). Explicit dirty flushing holds it for the whole pass: [line 2075](../../crates/akuma-ext2/src/ext2.rs). The cache’s flush loop invokes the callback per dirty slot.

The cache lock protects tags, slot contents, dirty state and replacement bookkeeping. Device/queue locks protect command submission. They protect different state, but cache metadata need not remain locked during physical completion if a slot is pinned and its writeback version tracked.

- **Change:** select/pin a bounded batch, snapshot dirty versions, unlock, write, then reconcile completion. Preserve failed writes as dirty and preserve metadata ordering.
- **Impact:** concurrent reads versus fsync/writeback, self-host builds and slow storage.
- **Risk:** high; dirty-data loss, reused-slot corruption and ordering regressions.
- **Confidence:** high.

**V2 — Mount-wide state protection spans I/O and allocation, with IRQ masking.**

`read_file` retains `read_state` through pathname lookup and whole-file reading: [ext2.rs:4173](../../crates/akuma-ext2/src/ext2.rs). `sync` retains a write guard through cache flushing and the device media barrier: [line 4759](../../crates/akuma-ext2/src/ext2.rs). State guards carry `PreemptGuard`, which masks IRQs in shared-SMP builds: [line 1220](../../crates/akuma-ext2/src/ext2.rs).

A shared read lock allows other readers, but still excludes metadata writers and masks the executing core through the operation.

- **Change:** separate immutable geometry, inode/block-map stability and mutable allocation metadata. Use stable references or versions for I/O outside broad state holds.
- **Impact:** read/write interference and scheduling latency under filesystem load.
- **Risk:** high; truncate, unlink, allocation and journal ordering make blind guard removal unsafe.
- **Confidence:** high on breadth; medium on the best replacement.

**Do not report ordinary VFS mount lookup as holding the mount table across I/O.** Current `resolve_mount` returns an owned `Arc`, and `with_fs` calls the filesystem after lookup protection ends: [vfs-glue/lib.rs:700](../../crates/akuma-vfs-glue/src/lib.rs). The earlier claim survives in comments, but does not describe this current path.

### FD table

**F1 — Descriptor cloning can allocate heavily while IRQs are masked.**

`Process::get_fd` clones the full descriptor under `fds.table`: [fd.rs:323](../../crates/akuma-exec/src/process/fd.rs). The preceding `with_fd` documentation identifies directory-cache cloning as potentially large.

- **Change:** introduce operation-specific snapshots containing only identity, shared position and flags; use `with_fd` for genuinely bounded inspection. Arbitrary closures under `with_fd` also need auditing.
- **Impact:** directory enumeration, FD-heavy startup and polling.
- **Risk:** medium; preserve object lifetime, close races and reference effects.
- **Confidence:** high; remaining caller frequency needs an inventory.

**F2 — A single-flag query takes all three table locks.**

`is_nonblock` and `is_cloexec` build `fd_view!`, acquiring names, cloexec and nonblock together: [fd.rs:386](../../crates/akuma-exec/src/process/fd.rs). The underlying methods inspect only one set: [fdtable/lib.rs:421](../../crates/akuma-fdtable/src/lib.rs).

- **Change:** expose coherent lightweight queries through the state-machine API, or unify names/flags behind one state lock. Preserve atomic clearing of stale flags before FD reuse.
- **Impact:** hot nonblocking/readiness paths.
- **Risk:** medium; direct field users and reuse races prevent a casual rewrite.
- **Confidence:** high.

Retain `AssistedSpinlock`’s shootdown assistance. Replacing it with a plain spinning lock would undo an existing liveness guarantee.

### Futex, poll and epoll waits

**W1 — PI operations retry indefinitely under `PI_WAITERS`.**

`pi_lock_or_queue` holds the IRQ-masked global queue lock across a CAS retry loop: [sync.rs:981](../../crates/akuma-syscalls-glue/src/sync.rs). Unlock has another loop: [line 1074](../../crates/akuma-syscalls-glue/src/sync.rs). Another userspace thread can keep changing the word.

- **Change:** bound retries per hold; release and retry with full revalidation before any queue/word transition commits.
- **Impact:** all PI futex users and local interrupt latency; adversarial contention can extend holds without a code-level bound.
- **Risk:** high; preserve ownership transfer, waiters-bit agreement and lost-wakeup prevention.
- **Confidence:** high.

**W2 — Ordinary waiter operations allocate under the global lock.**

Enqueue grows a map/vector; wake constructs a result vector and removes vector elements: [table.rs:114](../../crates/akuma-syscalls-sync/src/table.rs). Callers execute these under `FUTEX_WAITERS`.

- **Change:** reserve waiter storage before locking, use bounded/intrusive queues, and return detached wake batches without in-hold growth.
- **Impact:** runtime thread pools and self-host builds.
- **Risk:** medium–high; queue order and requeue semantics are load-bearing.
- **Confidence:** high.

The user-word recheck inside check-and-enqueue is **necessary** for atomicity against wake. Its `Prefault::No` is intentional: [sync.rs:366](../../crates/akuma-syscalls-glue/src/sync.rs). Wakes already execute after unlocking.

**W3 — Diagnostic printing holds `FUTEX_WAITERS`.**

`futex_dump` prints keys/waiters and builds a vector under the IRQ-masked lock: [sync.rs:443](../../crates/akuma-syscalls-glue/src/sync.rs).

- **Change:** copy a bounded snapshot, unlock, then print.
- **Impact:** diagnostic mode only, but particularly undesirable during a suspected stall.
- **Risk:** low; accept snapshot staleness.
- **Confidence:** high.

**W4 — Epoll has global-lock traffic and an in-hold heap fallback.**

Above 128 interests, `epoll_pwait` allocates its FD snapshot while holding `EPOLL_TABLE`: [poll.rs:1013](../../crates/akuma-syscalls-glue/src/poll.rs). It subsequently reacquires that global lock for entry lookup and edge-state updates.

- **Change:** use a global registry only to obtain a per-instance object; reserve snapshot capacity outside its hold, then recheck size/version.
- **Impact:** Chromium and event-driven servers with many interests or epoll instances.
- **Risk:** medium–high; preserve the atomic edge-state update against concurrent drain/rearm.
- **Confidence:** high.

Readiness probes already run outside `EPOLL_TABLE`, and poll-family drain windows already exist. Those are successful patterns to retain.

### Networking

**N1 — Socket buffers are allocated under the global stack lock.**

TCP creation enters `with_network`, then allocates RX/TX buffers: [sockets.rs:129](../../crates/akuma-net/src/smoltcp_net/sockets.rs). UDP does the same for four vectors: [udp_api.rs:16](../../crates/akuma-net/src/smoltcp_net/udp_api.rs). `with_network` holds both `NETWORK` and `PreemptGuard`: [poll.rs:379](../../crates/akuma-net/src/smoltcp_net/poll.rs).

- **Change:** allocate buffers before taking `NETWORK`, then recheck capacity and insert. Drop rejected preparations outside the lock.
- **Impact:** connection churn, accept replenishment and DNS socket creation.
- **Risk:** low–medium; ensure cap accounting remains atomic.
- **Confidence:** high.

The global smoltcp lock also serializes stack polling and socket operations. Its state ownership makes it necessary today. Splitting it requires stronger evidence than the existence of per-socket table locks; those tables and smoltcp’s mutable socket set protect different things.

AArch64’s background network drain already drops BKL and caps its loop at 64 polls: [kernel-glue/lib.rs:1526](../../crates/akuma-kernel-glue/src/lib.rs). It is not an outstanding unbounded BKL-held drain.

### TTY/console

**T1 — Console serialization covers physical output latency.**

AArch64 `emit` masks IRQs across history capture, lock acquisition and the UART byte loop: [console.rs:180](../../crates/akuma-kernel-core/src/console.rs).

- **What it protects:** message ordering and shared UART access.
- **Concern:** a long message or slow UART creates a long masked interval; nested callers may already hold subsystem locks.
- **Change:** normal-output buffering with a bounded drain, retaining a direct crash path and explicit overflow policy.
- **Impact:** compiler diagnostics, tracing and log-heavy faults.
- **Risk:** medium; ordering, crash visibility and single-core reentrancy matter.
- **Confidence:** high.

A plain spinlock substitution is not justified: output is reachable from exception/IRQ contexts.

The amd64 terminal’s outer `CHANNEL`/`TERM` registry locks are possible once-initialized-state candidates at [console.rs:87](../../crates/akuma-kernel-amd64/src/console.rs). Confidence is medium until lifecycle/reinitialization callers are exhaustively checked. The mutable line-discipline lock must remain.

### Drivers: NVMe, xHCI, HDA and framebuffer

**D1 — HDA holds a spinlock across yielding/blocking playback.**

`dsp_write` takes `HDA` and calls `h.write`; `dsp_stop` and parameter changes call `drain` under it: [hda.rs:1135](../../crates/akuma-drivers-amd64/src/hda.rs). A full playback ring calls `idle`, which may yield: [line 486](../../crates/akuma-drivers-amd64/src/hda.rs).

The lock protects controller/ring/configuration state. It also serializes an entire operation’s waiting time.

- **Change:** separate sleepable operation ownership from a short state lock; release state protection before waiting and recheck progress after wake.
- **Impact:** audio writers, drain/configuration calls and scheduler progress. A competing caller can spin while the holder is descheduled; exact deadlock reachability depends on scheduling/caller context.
- **Risk:** high; ring reservation, reset and parameter transitions must remain coherent.
- **Confidence:** high on the blocking hold.

**D2 — NVMe serializes complete requests, including copies and completion waits.**

`read_bytes`/`write_bytes` hold `NVME` through `read_in`/`write_in`: [nvme.rs:596](../../crates/akuma-drivers-amd64/src/nvme.rs). These loop over bounce-buffer chunks; `submit` polls completion and prints error diagnostics under the same ownership: [line 178](../../crates/akuma-drivers-amd64/src/nvme.rs).

- **Change:** first bound lock ownership to a complete hardware transaction where safe; later use request-owned DMA, command IDs and completion records.
- **Impact:** concurrent host/guest/auxiliary filesystem I/O and large requests.
- **Risk:** high; queue indices, the single bounce buffer, partial-block read/modify/write and timeout DMA ownership require serialization today.
- **Confidence:** high on over-wide request scope; medium on incremental splitting benefits.

**D3 — xHCI similarly holds controller ownership across disk requests and recovery.**

`read_bytes`/`write_bytes` retain `lock_xhci` across chunk loops, BOT commands and copies: [xhci.rs:1850](../../crates/akuma-drivers-amd64/src/xhci.rs). Slow-transfer and recovery budgets make these potentially long holds, though individual waits have timeouts.

- **Change:** introduce explicit transfer/BOT ownership and completion routing; move unrelated work outside short controller-state holds.
- **Impact:** USB-root builds/startup and competing controller users.
- **Risk:** high; event routing, endpoint recovery and shared DMA buffers prohibit simply unlocking around waits.
- **Confidence:** high.

Keyboard polling already uses `try_lock` and a bounded event pass at [line 2393](../../crates/akuma-drivers-amd64/src/xhci.rs). Preserve shootdown assistance in long masked waits.

**D4 — Framebuffer repaint/presentation remains inside `CONSOLE`.**

Full repaint and flush occur under the console lock at [fbcon.rs:457](../../crates/akuma-drivers-amd64/src/fbcon.rs); byte parsing/drawing also takes it at [line 623](../../crates/akuma-drivers-amd64/src/fbcon.rs).

- **Change:** measure dirty-region presentation and bounded output batching; consider presenter ownership separate from parser/grid mutation.
- **Impact:** scrolling, full-screen redraws, high-resolution console output.
- **Risk:** medium–high; coordinate mute/unmute, framebuffer owners and crash output.
- **Confidence:** high on scope; improvement unmeasured.

Double-buffer allocation already happens outside `CONSOLE` at [line 592](../../crates/akuma-drivers-amd64/src/fbcon.rs). That previous deadlock is not still present.

### Procfs

**P1 — Mapping snapshots allocate under region/address-space protection.**

`mmap_region_rows` collects a vector while holding `mmap_regions`. `pid_map_rows` holds the owner address-space lock while walking leaves and growing another vector: [maps_rows.rs:31](../../crates/akuma-exec/src/process/maps_rows.rs).

- **Change:** reserve output outside holds, retry on insufficient capacity, or maintain loader mapping records so `/proc/maps` need not rediscover them through a whole page-table walk.
- **Impact:** Chromium/profilers/crash tooling inspecting large address spaces; contention with faults and mmap changes.
- **Risk:** medium–high. The owner lock and root recheck prevent walking freed tables and must remain unless replaced by an explicit lifetime pin.
- **Confidence:** high.

On AArch64, `collect_leaf_runs` is an empty implementation, yet the shared caller still obtains the address-space lock for that phase. Architecture-specific omission is a small additional candidate; preserve any required identity validation.

### Signals

**G1 — `rt_sigaction` copies to userspace while holding the action table.**

At [signal.rs:25](../../crates/akuma-syscalls-glue/src/signal.rs), the guard survives construction and copy-out of the old action.

- **Change:** copy the action value under lock, release, then marshal and write.
- **Impact:** small normal hold; avoids expanding the action-table dependency surface through user-copy paths.
- **Risk:** low; the result is a snapshot either way.
- **Confidence:** high.

The action table is mutable and shared; its lock is necessary. After shortening copy-out, `rt_sigaction` is a candidate for a separate whole-excursion audit, not an automatic opt-out.

### amd64-specific glue and initialization

**A1 — amd64 does not consume the syscall opt-out bitmap.**

[usermode.rs:508](../../crates/akuma-kernel-amd64/src/usermode.rs) unconditionally enters BKL. AArch64 latches `syscall_bkl_optout` and manages the excursion ledger at [exceptions/lib.rs:3229](../../crates/akuma-exceptions/src/lib.rs).

This imposes acquisition even where an inner guard immediately drops it, and for trivial/private operations.

- **Change:** port the excursion protocol, using canonical syscall decoding after legacy folding. Audit amd64’s prologue, signal epilogue and all non-return paths independently.
- **Impact:** syscall-heavy networking, futex/thread pools and frequent short calls.
- **Risk:** high for the mechanism; start with a trivial supported operation before blocking calls.
- **Confidence:** high.

`clock_gettime` and `getpid` are additional candidates absent from the shared seed. Their bodies use clock/per-thread identity and user-copy facilities: [time/lib.rs:279](../../crates/akuma-syscalls-time/src/lib.rs), [proc.rs:1419](../../crates/akuma-syscalls-glue/src/proc.rs). Wrapper/debug/error paths still need auditing.

amd64’s [sched.rs:560](../../crates/akuma-kernel-amd64/src/sched.rs) only permits ring-0 preemption when `ring0-preempt` is enabled **and BKL is not held**. Without the feature, dropping BKL permits peer-core progress but does not itself make CPU-bound kernel work preemptible.

**A2 — Readiness is a locked boolean.**

`FS_INITIALIZED` is written during initialization and read through `is_initialized`: [fs.rs:34](../../crates/akuma-vfs-glue/src/fs.rs), [line 165](../../crates/akuma-vfs-glue/src/fs.rs).

Use `AtomicBool`, with release/acquire if readiness publishes preceding initialization. Low risk and low expected impact.

Other registry locks require individual treatment: HDA backend registration explicitly permits replacement, so converting that API to `Once` would change its contract. amd64 driver-class tables already use `Registered`.

## 3. Cross-architecture asymmetries

| Area | AArch64 | amd64 | Conclusion |
|---|---|---|---|
| Syscall opt-out | Entry consumes shared bitmap | Entry always acquires BKL | Confirmed missing coverage |
| Interpreter read | Enabled runtime predicate; raw leave/enter in loader | Predicate false; read hook opens ledger window | Conflicting ownership of the mechanism; false alone does not prove held I/O |
| ELF path/inode reads | Runtime hooks directly call VFS | Runtime hooks wrap reads in `bkl_free_io` | AArch64 path/fallback loads need equivalent coverage |
| File-fault I/O | Explicit `fault_bkl_drop_enabled` window | Direct `file_bytes_by_inode` path under fault BKL | Confirmed gap, with region/shootdown prerequisites |
| ELF loading strategy | Can defer large path-loaded segments | Main path loader eagerly maps segments | amd64 has more private CPU/memory work between read windows |
| mmap family | Shared `MmBklGuard` | Normal syscall family forwards through shared glue | Do not assume all amd64 mmap coverage is missing |
| Kernel preemption | Different EL1 scheduling rules | Feature-gated, and BKL-held ring 0 excluded | A BKL optimization and a preemption optimization are separate experiments |
| `/proc/maps` | Region rows; leaf collector empty | Whole leaf walk under owner AS lock | Different hold costs despite a shared API |

The shared policy tests validate toggle state. They cannot detect an architecture ignoring a toggle, a hook returning a constant, or a call path bypassing the wrapped hook.

## 4. Expanding coverage automatically

All paths below are proposed additions, not files created during this audit.

| Mechanism and location | What it catches | False-positive/coverage limits | Cost |
|---|---|---|---|
| `scripts/check_lock_scopes.py`; baseline in `docs/reference/lock-scopes-baseline.json` | Acquisitions, lock types, suspicious calls/loops within lexical holds | Macros, aliases, callbacks, temporaries and cfg require explicit handling | Low initial cost |
| Rust AST/MIR checker under `userspace/devtools/` | Actual guard lifetime through branches, early returns, `drop`, helper calls and closures | Indirect effects need summaries; target-specific compilation matters | Medium–high |
| Lock annotations beside declarations; checked by the script | Missing protection contracts, prohibited effects, unexplained IRQ masks | Checks declared contracts, not their truth | Low |
| Runtime lock-site histograms in lock-owning crates | Actual wait/hold tails and hot sites | Instrumentation perturbs timing; identifies cost, not redundancy | Medium |
| BKL episode timing in `akuma-bkl`, joined to PSTATS/FAULTSTAT | Held time per syscall/fault, including uncontended long holds | Must separate held, dropped, parked and preempted intervals | Medium |
| Behavioral policy-parity checker/tests | Constant-false hooks, bypassed windows, absent opt-out consumers | Some differences are intentional and need documented exemptions | Low–medium |
| Host models beside existing pure state machines | Lost wakes, stale installs, dirty-slot reuse, queue handoff errors | Cannot prove trap/preemption/MMIO behavior | Medium |
| Explicit jobs in `scripts/gate.py` | New suspicious sites and failed protocol regressions | Performance gates need controlled workloads | Low integration cost |

### Static inventory and ratchet

Start with the style of `check_addr_params.py`, but use a **site inventory**, not merely a per-crate total. Record:

- Lock declaration, protected type, acquisition site and enclosing function.
- `.lock()`, `.try_lock()`, `lock_masked`, assisted locks and callback-based holds.
- BKL entry/exit, dropped windows, pauses and non-return exits.
- Architecture/cfg availability and known effect calls.

Flag holds spanning allocation, user copies, filesystem/block operations, printing, scheduler wakes, yields, parks, waits, and loops without an apparent bound. Report call chains such as:

`dsp_write → HDA guard → Hda::write → idle → yield_now`

The first script should advertise lexical uncertainty. Add fixtures for `if let`/`match` scrutinee temporary lifetimes, shadowing, explicit drop and closure-held guards; these materially affect this repository.

Reject **new unreviewed sites**, not every existing issue. Exemptions should carry a reason and invariant, for example “futex recheck must be atomic with enqueue; `Prefault::No`.”

### Typed effect checking and annotations

A useful lock convention would specify:

```text
protects: cache tags, bytes, dirty versions, replacement state
contexts: task; BKL may be held or dropped
irq_reason: nested IRQ/BKL inversion prevention
order: ext2 state -> cache -> device
allowed: bounded inspection/copy
forbidden: allocation, user fault, device wait, print, wake, park
```

A Dylint/custom compiler lint can recognize guard types and propagate effect summaries. Begin with high-certainty prohibitions—park/yield and printing under `IrqSpinlock`—then add allocation and blocking-I/O warnings.

Use normal Clippy where applicable, but `await_holding_lock` alone will miss the synchronous `yield_now`/`blocking_relax` patterns here. An IRQ-mask downgrade should require a context proof, not merely “no direct IRQ caller found.”

### Runtime attribution

Extend the existing instrumentation rather than interpreting `[BKL] stuck` counts as durations.

For each lock site, collect acquisition count, contended count, wait histogram, hold histogram, maximum and an allocation-free caller identifier. Separately record IRQ-masked elapsed time.

For BKL:

- Time ownership episodes, including uncontended ones.
- Attribute to canonical syscall number plus fault/scheduler tags.
- End/restart timing across drops, parks, switches and reacquisitions.
- Avoid double counting reentrant acquisition.
- Preserve the distinction between `owner=0` ticket-accounting stalls and genuine held episodes.
- Emit reports after unlocking; use preallocated records and offline symbolization for callers.

Current BKL profiling attributes contender spin to holder tags; PSTATS measures syscall elapsed service, and FAULTSTAT measures fault wait/service. None alone is a per-site hold-time histogram.

### Model tests and gate

Extend the existing [`bkl_model.rs`](../../crates/akuma-bkl/src/bkl_model.rs) approach with small models for:

- Latched opt-out entry/exit, nested windows, kill paths and runtime toggle flips.
- Fault fill racing unmap/protection change/exec.
- PI CAS retries with word mutation between attempts.
- Cache writeback racing modification, eviction and failure.
- HDA reservation/drain/reset handoff.
- Epoll snapshot/close/drain/rearm.

These establish replacement-protocol safety, not that a lock is unnecessary.

Add explicit static jobs to [gate.py:289](../../scripts/gate.py); its ratchet list is enumerated. Boot tests should assert balanced windows, no stale-depth heals, no genuine lost-ticket recoveries, peer progress and correct payloads. Keep performance results separate from correctness verdicts.

## 5. Prioritized implementation plan

The order favors bounded, reviewable changes before major lock redesigns. Reorder expensive items after attribution.

| Priority | Change | Verification |
|---:|---|---|
| 1 | Add lock-scope inventory, effect exemptions and behavioral BKL-policy checks | Checker fixtures covering findings above; explicit gate job; no baseline silently absorbs new sites |
| 2 | Move `rt_sigaction` copy-out and futex diagnostic printing outside holds | Signal probe suite; invalid-pointer cases; forced waiter dump during wake/requeue traffic |
| 3 | Allocate TCP/UDP buffers before `NETWORK` | Concurrent create/close/cap exhaustion; `bench_redis.py`, `redis_conc_sweep.py`, bulk traffic; compare stack-lock tails |
| 4 | Bound PI CAS work per queue-lock episode | Model adversarial CAS failures; PI ownership-transfer/timeout probes; `futex_suite.py`, `futex_ab_run.sh`; assert peer/timer progress |
| 5 | Consolidate exec read-window ownership and fix hook parity | Runtime-hook probes observe ledger/BKL state; dynamic/static/path/interpreter loads and failures; toggle A/B/A; check window balance |
| 6 | Drop BKL around private ELF preparation | Temporary runtime kill switch; Chromium startup, large ELF/re-exec, exec storms and `selfhost_probe_ab.sh`; validate executable contents and ENOMEM cleanup |
| 7 | Port amd64 opt-out entry protocol; then audit short-call additions | Start with a trivial supported call; canonical-number/legacy-fold tests; signals, deferred kill and non-return paths; short-syscall latency and BKL episode counts |
| 8 | Replace heavy FD clones and reduce flag-query acquisitions | Existing fdtable wrapper tests plus concurrent close/dup/reuse; large-directory `getdents64`; read/poll benchmarks |
| 9 | Split amd64 file-fault fill from validated install | Add fault-policy coverage; race fault/unmap/mprotect/exec; short-read checks; `amd64_fault_cost.py`, `mem_ab_run.sh`, cold/warm multi-process startup |
| 10 | Redesign cache writeback and blocking HDA ownership; then revisit controller request scope | Cache failure/coherence/durability tests, checksums and offline filesystem checks; audio write/drain/reset concurrency; slow-device injection and host/guest I/O fairness |

For each behavioral change, run applicable host/model tests and both architectures’ boot suites at SMP 1/2/4, then the repository boot/build gates. Shared exec/glue changes also require the dependent-kernel coverage described in `CLAUDE.md`.

Use existing toggles for same-binary A/B/A where they actually govern the path. Add a temporary toggle for new coverage; latch it once per excursion. For amd64, test `ring0-preempt` on and off separately.

Measure workload elapsed time, throughput, syscall/fault counts, BKL held/wait distributions, inner-lock tails, IRQ-off tails and correctness outputs. Include cold and warm caches, Chromium startup, self-host builds and network traffic. A lower lock counter is insufficient if the changed path skips work, returns errors or corrupts data.

## Background

- [SOUND_YOGA7_ALSA_AND_PI_FUTEXES](SOUND_YOGA7_ALSA_AND_PI_FUTEXES.md) — the exec slowness that prompted it
- [BKL_FINE_GRAINED_LOCKING_PLAN](BKL_FINE_GRAINED_LOCKING_PLAN.md)
