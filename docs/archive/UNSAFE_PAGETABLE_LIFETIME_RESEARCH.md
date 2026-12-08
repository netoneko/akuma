# Page-table frame lifetime: research for UNSAFE_BOUNDARIES item 2 (2026-12-05)

**Status:** research only; no code moved. Written by Codex (`gpt-6.1-sol`, read-only sandbox) at the request
of the user, against HEAD `a3c07a53`; no Linux source was read. Line numbers are as of that commit. The
proposal is the starting point for item 2 of [`UNSAFE_BOUNDARIES.md`](UNSAFE_BOUNDARIES.md), not a decided
design.

Recommendation: **migrate amd64 first, beginning with the full kernel’s `UserAddressSpace`, then the Tokio kernel.** Make ownership and synchronization prerequisites for obtaining a walk handle. A lifetime attached to an integer root would preserve the present hole.

This is a source review of HEAD `a3c07a537c739e361883b8641c279024e1688379`. I did not edit, build, install, test, commit, or push anything, and did not read or use Linux source. The working tree already contained a modification to `crates/akuma-kernel-tests-aarch64/src/tests.rs`.

### Policy and scope

The governing policy favors ownership capabilities over address wrappers, forbids widening `akuma_mmap::PhysFrame`, and keeps the shipped full amd64 kernel at zero unsafe sites. It also explicitly prohibits restoring public unsafe MMU map functions or adding undocumented no-lock fault paths. See [CLAUDE.md:58](../../CLAUDE.md:58), [CLAUDE.md:93](../../CLAUDE.md:93), and [CLAUDE.md:263](../../CLAUDE.md:263).

Recommendation 2 requires both **lifetime protection and exclusion through the copy**, including loader writes through RO mappings; it separately requires a pinned CoW source. [UNSAFE_BOUNDARIES.md:32](../../docs/archive/UNSAFE_BOUNDARIES.md:32)

The older design’s staged-frame work is partly implemented: `alloc_batch_zeroed`, `fill_with`, and consuming `publish` exist. `PinnedFrame` was **not found** in the requested source trees. The older proposal’s shared writable `PinnedFrame` should not double as the proposed immutable CoW source guard. [UNSAFE_OWNERSHIP_TYPES_DESIGN.md:35](../../docs/archive/UNSAFE_OWNERSHIP_TYPES_DESIGN.md:35), [akuma-phys/src/lib.rs:293](../../crates/akuma-phys/src/lib.rs:293), [akuma-phys/src/lib.rs:309](../../crates/akuma-phys/src/lib.rs:309), [akuma-phys/src/lib.rs:347](../../crates/akuma-phys/src/lib.rs:347)

### 1. Caller inventory

The inventory below covers every direct production caller of the integer-root functions in `akuma-pagetable/src/amd64.rs`, plus its internal callers and host fixtures. “Owner held” describes the surrounding protocol; **none of the present integer-root signatures carries that proof**. The crate itself documents this limitation. [akuma-pagetable/src/lib.rs:18](../../crates/akuma-pagetable/src/lib.rs:18)

**`leaf_slot`, `leaf_table_slot`, `lookup`, and translated copies**

| Caller, file:line | Protection during the operation | RO user-mapping write? |
|---|---|---|
| `akuma-mmu/src/lib.rs:3136`, `x86_leaf_slot_in` → `leaf_slot` | No lock acquired here; returns `Slot<'static>`. Its owner-method callers are enumerated below. | Helper itself does not write. |
| `akuma-tokio-kernel-amd64/src/lib.rs:265`, `leaf_entry` → `leaf_table_slot` | No lock acquired; root is an integer, result is aliased as `Slot<'static>`. Intended serialization is the Tokio kernel lock. | Its write adapter edits PTEs. |
| `akuma-mmu/src/lib.rs:4037`, `clear_lazy_records_in_range` → `leaf_table_slot` | Borrow of `UserAddressSpace`; private helper takes `&self`, relying on the enclosing owner/edit protocol. | Clears non-present software records, not page bytes. |
| `akuma-mmu/src/lib.rs:3076`, `x86_user_page_ok` → `lookup` | Integer root; no owner lock acquired. The range-check caller reads the current root. This checks permissions, not a pin spanning the subsequent user access. | No. |
| `akuma-mmu/src/lib.rs:3206`, `x86_walk_leaves` → `lookup` | Integer root plus borrowed ledger; no lock acquired here. Intended for owner methods under their existing exclusive access. Tables are deliberately retained during traversal. | PTE edits only. |
| `akuma-tokio-kernel-amd64/src/lib.rs:1317`, `TaskWalk::read_page` → `read_user` | `TaskWalk` stores only `root: u64`; task-record borrow has ended. Intended kernel-lock serialization; lazy fill occurs before copying. | No. |
| `akuma-tokio-kernel-amd64/src/lib.rs:1325`, `TaskWalk::write_page` → `write_user` | Same integer-only `TaskWalk`; fills first and calls `cow_prepare_write`, then copies and records the write. | **Potentially yes:** current policy permits kernel writes to an unshared RO page. This is not solely a loader API. |

Sources: [akuma-mmu/src/lib.rs:3135](../../crates/akuma-mmu/src/lib.rs:3135), [akuma-tokio-kernel-amd64/src/lib.rs:262](../../crates/akuma-tokio-kernel-amd64/src/lib.rs:262), [akuma-mmu/src/lib.rs:4033](../../crates/akuma-mmu/src/lib.rs:4033), [akuma-mmu/src/lib.rs:3073](../../crates/akuma-mmu/src/lib.rs:3073), [akuma-mmu/src/lib.rs:3085](../../crates/akuma-mmu/src/lib.rs:3085), [akuma-mmu/src/lib.rs:3178](../../crates/akuma-mmu/src/lib.rs:3178), [akuma-tokio-kernel-amd64/src/lib.rs:1307](../../crates/akuma-tokio-kernel-amd64/src/lib.rs:1307), [akuma-tokio-kernel-core/src/cow.rs:115](../../crates/akuma-tokio-kernel-core/src/cow.rs:115).

The six callers of `x86_leaf_slot_in` are:

| `akuma-mmu/src/lib.rs` line | Operation | Existing protection |
|---|---|---|
| 3670 | Demote writable user leaves to RO + CoW | Public method takes `&mut self`. |
| 3724 | Update permissions | Private `&self` helper, IRQ guard; public wrappers take `&mut self`. |
| 3759 | Unmap and remove ledger reference | `&mut self` plus IRQ guard. |
| 3779 | Unmap without flush/free | `&mut self` plus IRQ guard. |
| 3799 | Evict RO page | `&mut self` plus IRQ guard. |
| 3831 | Read leaf entry | `&self` plus IRQ guard; live-owner borrow, but no independent mapping pin. |

Sources: [akuma-mmu/src/lib.rs:3666](../../crates/akuma-mmu/src/lib.rs:3666), [akuma-mmu/src/lib.rs:3692](../../crates/akuma-mmu/src/lib.rs:3692), [akuma-mmu/src/lib.rs:3720](../../crates/akuma-mmu/src/lib.rs:3720), [akuma-mmu/src/lib.rs:3756](../../crates/akuma-mmu/src/lib.rs:3756), [akuma-mmu/src/lib.rs:3776](../../crates/akuma-mmu/src/lib.rs:3776), [akuma-mmu/src/lib.rs:3796](../../crates/akuma-mmu/src/lib.rs:3796), [akuma-mmu/src/lib.rs:3828](../../crates/akuma-mmu/src/lib.rs:3828).

Tokio’s leaf adapter is consumed by `UserPages::leaf` and `write_leaf` at `lazy.rs:46,50`, and by the accessibility check at `lib.rs:1345`. The adapters themselves acquire no ownership guard. [akuma-tokio-kernel-amd64/src/lazy.rs:45](../../crates/akuma-tokio-kernel-amd64/src/lazy.rs:45), [akuma-tokio-kernel-amd64/src/lib.rs:1340](../../crates/akuma-tokio-kernel-amd64/src/lib.rs:1340)

**Other integer-root siblings**

| Direct caller | Callee | Lifetime/exclusion currently supplied |
|---|---|---|
| `akuma-boot-amd64/src/paging.rs:178,200` | `map_leaf` | Bare-root wrappers; no lock. Their documented kernel-table use is permanent mappings. Tokio also uses these wrappers for task trees. |
| `akuma-boot-amd64/src/paging.rs:215` | `unmap` | Bare-root wrapper; no lock. |
| `akuma-boot-amd64/src/paging.rs:230` | `translate` | Bare-root wrapper; no lock. |
| `akuma-boot-amd64/src/paging.rs:243` | `clear_root_slot` | Boot identity-map retirement; current boot root. |
| `akuma-mmu/src/lib.rs:3029` | `map_leaf` | Owner’s root and ledger passed by MMU methods; wrapper itself does not lock. Allocated table frames enter the ledger before publication. |
| `akuma-mmu/src/lib.rs:3044,3051` | `unmap`, `translate` | Integer-only private helpers; protection comes from their caller. |
| `akuma-mmu/src/lib.rs:3337` | `init_root` | Newly allocated root owned by constructor; kernel root supplies permanent shared slots. |
| `akuma-mmu/src/lib.rs:4096` | `activate` | Borrowed `UserAddressSpace`; kernel-sharing invariant. |
| `akuma-kernel-amd64/src/paging.rs:46` | `activate` | IRQ-masked transition published through `publish_l0_begin/end`; integer argument is not independently pinned. |
| `akuma-kernel-amd64/src/paging.rs:61` | `activate` | AP bootstrap exception, before per-CPU access is available. |
| `akuma-tokio-kernel-amd64/src/sched.rs:83` | `activate` | Scheduler/task-root protocol; no owner borrow in this signature. |
| `akuma-tokio-kernel-amd64/src/exec_twin.rs:476` | `activate` | Entry crossing while kernel lock is still held; releases lock immediately afterward. |
| `akuma-mmu-raw/src/lib.rs:230` | `load_cr3` | Caller’s mapping contract; no lifetime guard. |

Sources: [boot paging.rs:167](../../crates/akuma-boot-amd64/src/paging.rs:167), [boot paging.rs:198](../../crates/akuma-boot-amd64/src/paging.rs:198), [boot paging.rs:214](../../crates/akuma-boot-amd64/src/paging.rs:214), [boot paging.rs:229](../../crates/akuma-boot-amd64/src/paging.rs:229), [boot paging.rs:241](../../crates/akuma-boot-amd64/src/paging.rs:241), [akuma-mmu/src/lib.rs:3014](../../crates/akuma-mmu/src/lib.rs:3014), [akuma-mmu/src/lib.rs:3043](../../crates/akuma-mmu/src/lib.rs:3043), [akuma-mmu/src/lib.rs:3327](../../crates/akuma-mmu/src/lib.rs:3327), [akuma-mmu/src/lib.rs:4091](../../crates/akuma-mmu/src/lib.rs:4091), [kernel paging.rs:36](../../crates/akuma-kernel-amd64/src/paging.rs:36), [kernel paging.rs:52](../../crates/akuma-kernel-amd64/src/paging.rs:52), [Tokio sched.rs:82](../../crates/akuma-tokio-kernel-amd64/src/sched.rs:82), [exec_twin.rs:471](../../crates/akuma-tokio-kernel-amd64/src/exec_twin.rs:471), [akuma-mmu-raw/src/lib.rs:230](../../crates/akuma-mmu-raw/src/lib.rs:230).

These are **22 direct production call sites outside `amd64.rs`**. None of these additional sibling calls copies bytes through an RO mapping.

Inside `amd64.rs`, `translate`, `leaf_slot`, `read_user`, `write_user`, and `unmap` call `lookup` at lines **85,103,129,147,161**; `activate` calls `load_cr3` at **265**. They inherit the same root promise. `write_user` explicitly bypasses leaf writability. [amd64.rs:84](../../crates/akuma-pagetable/src/amd64.rs:84), [amd64.rs:118](../../crates/akuma-pagetable/src/amd64.rs:118), [amd64.rs:139](../../crates/akuma-pagetable/src/amd64.rs:139), [amd64.rs:160](../../crates/akuma-pagetable/src/amd64.rs:160), [amd64.rs:265](../../crates/akuma-pagetable/src/amd64.rs:265).

The single amd64 host fixture owns a static arena and exercises sibling calls at lines **328–334,340,345–346,350,352–355,358–359,363–364,368,370,380–383,385–386**. Specifically, its two `leaf_slot` calls are **350,352**; calls to `read_user`/`write_user` were **not found** in that fixture. It maps synthetic frame addresses but does not copy their bytes. [amd64.rs:297](../../crates/akuma-pagetable/src/amd64.rs:297), [amd64.rs:320](../../crates/akuma-pagetable/src/amd64.rs:320).

**Every `FreshFrame::copy_from_frame` caller**

| Caller | Protection and source provenance | RO write? |
|---|---|---|
| `akuma-kernel-amd64/src/idt.rs:875` | Usually holds canonical owner’s `address_space.lock()` across lookup, copy, replacement, and bookkeeping. Explicit `None` owner fallback proceeds unlocked. Source is intended to be CoW RO; destination remains fresh. | No: destination is unpublished. |
| `akuma-exceptions/src/lib.rs:1120` | Helper called under `as_lock`. `TakingAsLock` revalidates the old PA and refcount inside the hold; `CallerHoldsAsLock` uses the existing hold. | No. |
| `akuma-tokio-kernel-amd64/src/lazy.rs:35` | `FreshPage::copy_from` adapter itself holds no guard; forwards an integer PA. | No. |
| `akuma-tokio-kernel-aarch64/src/mm.rs:81` | Same adapter on AArch64. | No. |

Sources: [idt.rs:783](../../crates/akuma-kernel-amd64/src/idt.rs:783), [idt.rs:869](../../crates/akuma-kernel-amd64/src/idt.rs:869), [exceptions lib.rs:1117](../../crates/akuma-exceptions/src/lib.rs:1117), [exceptions lib.rs:1162](../../crates/akuma-exceptions/src/lib.rs:1162), [exceptions lib.rs:1203](../../crates/akuma-exceptions/src/lib.rs:1203), [Tokio lazy.rs:34](../../crates/akuma-tokio-kernel-amd64/src/lazy.rs:34), [AArch64 mm.rs:80](../../crates/akuma-tokio-kernel-aarch64/src/mm.rs:80).

Important reachability qualification: the core’s only `.copy_from(...)` call is `tree.rs:151`, in `ClonePlan::CopyLeaf`. That walk passes `SharedSpans::ShareWritable`; the decision function produces `CopyLeaf` only for `SharedSpans::Copy`. Thus **this adapter branch is presently unreachable through that walk**, rather than an active CoW-break copy. [tree.rs:133](../../crates/akuma-tokio-kernel-core/src/tree.rs:133), [tree.rs:146](../../crates/akuma-tokio-kernel-core/src/tree.rs:146), [akuma-user-tree/src/lib.rs:190](../../crates/akuma-user-tree/src/lib.rs:190).

Tokio’s **active** CoW copy instead calls `akuma_mmu::copy_from_phys` at `cow.rs:97`. It must migrate too, or strengthening `copy_from_frame` leaves the live path unchanged. [cow.rs:92](../../crates/akuma-tokio-kernel-core/src/cow.rs:92)

Direct occurrences of the requested calls in `src/`, `taoxichuan/`, `shanghai/`, and `denver/`: **not found**. Their relevant implementations are in the shared crates. Taoxichuan and Shanghai depend on `akuma-tokio-kernel`; Denver depends on `akuma-jvm-kernel`, which forwards to it. [taoxichuan/Cargo.toml:29](../../taoxichuan/Cargo.toml:29), [shanghai/Cargo.toml:25](../../shanghai/Cargo.toml:25), [denver/Cargo.toml:11](../../denver/Cargo.toml:11), [akuma-jvm-kernel/Cargo.toml:65](../../crates/akuma-jvm-kernel/Cargo.toml:65).

**The actual full-kernel loader bypass**

The full amd64 loader does **not** call pagetable `write_user`. `akuma-elf` calls `UserAddressSpace::write_page_bytes`; amd64 translates then calls `akuma_mmu_raw::write_resolved`, while AArch64 translates then calls `copy_to_phys`. These methods do not require user writability. The receiver is the loader’s mutable address space. [akuma-elf/src/load.rs:445](../../crates/akuma-elf/src/load.rs:445), [akuma-elf/src/load.rs:468](../../crates/akuma-elf/src/load.rs:468), [akuma-mmu/src/lib.rs:3637](../../crates/akuma-mmu/src/lib.rs:3637), [akuma-mmu/src/lib.rs:2078](../../crates/akuma-mmu/src/lib.rs:2078).

Relocations and stack construction also use that owner method. [akuma-elf/src/load.rs:551](../../crates/akuma-elf/src/load.rs:551), [akuma-elf/src/stack.rs:71](../../crates/akuma-elf/src/stack.rs:71).

Tokio’s eager segment loader already fills a fresh frame before mapping/publishing it; this route needs fresh-frame ownership, not permission to overwrite an existing RO mapping. [Tokio loader.rs:230](../../crates/akuma-tokio-kernel-core/src/loader.rs:230)

### 2. Present ownership and synchronization

| Component | Current owner and synchronization |
|---|---|
| Full amd64 kernel | `akuma_mmu::UserAddressSpace` contains root, frame ledger, and inode pins. A process contains `ProcAddressSpace`, whose spinlock contains the actual address-space value. `lock()` supplies the mutable guard; unpublished construction uses `get_mut()`. [MMU lib.rs:3285](../../crates/akuma-mmu/src/lib.rs:3285), [address_space.rs:55](../../crates/akuma-exec/src/process/address_space.rs:55), [address_space.rs:130](../../crates/akuma-exec/src/process/address_space.rs:130), [address_space.rs:147](../../crates/akuma-exec/src/process/address_space.rs:147). |
| Full-kernel region bookkeeping | The former separate `vm_lock` arrangement has been replaced by lock-containing data: `mmap_regions: AssistedSpinlock<Vec<MmapRegion>>`. It is distinct from the page-table owner lock. [process/mod.rs:805](../../crates/akuma-exec/src/process/mod.rs:805). |
| Owner lock versus BKL | The address-space lock is required even where the BKL exists: fork’s share pass deliberately runs with BKL dropped. Waiting for the owner lock services pending shootdowns to avoid an IRQ-masked deadlock. [idt.rs:783](../../crates/akuma-kernel-amd64/src/idt.rs:783), [address_space.rs:102](../../crates/akuma-exec/src/process/address_space.rs:102). |
| Full amd64 shared views | `new_shared` and `new_thread_view` store a raw existing root and an empty shared ledger. They do **not** acquire a shared-root ownership reference. Shared-view `Drop` returns without freeing. The comment claiming this target has no `Drop` is stale: an owner destructor exists below. [MMU lib.rs:3350](../../crates/akuma-mmu/src/lib.rs:3350), [MMU lib.rs:3365](../../crates/akuma-mmu/src/lib.rs:3365), [MMU lib.rs:3379](../../crates/akuma-mmu/src/lib.rs:3379), [MMU lib.rs:4155](../../crates/akuma-mmu/src/lib.rs:4155). |
| Tokio amd64 / Taoxichuan family | `Task` records `root_pa`; `Tasks` uses `BorrowCell`, whose short record borrow deliberately ends before walkers/user copies. The kernel-wide reentrant BKL supplies serialization, not the record borrow. Tree destruction and the process core’s owned/pending/zombie-root bookkeeping manage release explicitly. [task.rs:60](../../crates/akuma-tokio-kernel-core/src/task.rs:60), [task.rs:96](../../crates/akuma-tokio-kernel-core/src/task.rs:96), [bkl.rs:4](../../crates/akuma-tokio-kernel-core/src/bkl.rs:4), [proc.rs:746](../../crates/akuma-tokio-kernel-core/src/proc.rs:746), [proc.rs:819](../../crates/akuma-tokio-kernel-core/src/proc.rs:819). |
| Tokio’s registered `Process` | It is not necessarily the tree owner. `disown_space` replaces its space with a shared view and deliberately forgets the former owner because the tree was populated outside that ledger. [proc.rs:759](../../crates/akuma-tokio-kernel-core/src/proc.rs:759). |
| `akuma-user-space` | `FrameLedger` owns bookkeeping/free obligations, **not page tables or a root-lifetime lock**. Separate IRQ-protected locks cover user-frame counts and table-frame lists. Global CoW counts count spaces; the ledger counts VAs within one space. [lib.rs:29](../../crates/akuma-user-space/src/lib.rs:29), [lib.rs:74](../../crates/akuma-user-space/src/lib.rs:74). |
| AArch64 `UserAddressSpace` | Owns L0 frame, ledger, ASID ownership, and inode pins. Shared-L0 registry/deferred ownership handles surviving views; owner destruction also passes through active-root and saved-context free gates. [MMU lib.rs:1810](../../crates/akuma-mmu/src/lib.rs:1810), [MMU lib.rs:2732](../../crates/akuma-mmu/src/lib.rs:2732), [MMU lib.rs:1551](../../crates/akuma-mmu/src/lib.rs:1551). |

A scalar mirror, saved CR3, or `PhysFrame` is therefore insufficient evidence for issuing the new borrow. `ProcAddressSpace` intentionally exposes lock-free identity mirrors for fault paths; they are identities, not guards. [address_space.rs:23](../../crates/akuma-exec/src/process/address_space.rs:23)

### 3. Proposed API and ownership boundary

The following are proposed signatures, not existing code.

**Separate three permissions**

1. **Live root:** keeps the entire traversed table path valid and prevents removal/reuse during the borrow.
2. **Exclusive edit:** authorizes mapping/PTE changes, with retirement delayed until shootdown completes.
3. **Page access:** pins a particular backing frame and states whether concurrent writes are permitted.

A root’s continued existence alone does not establish the latter two.

**Crate placement**

Keep vocabulary and traversal in `akuma-pagetable`; physical backing ownership and page-access guards in `akuma-phys`; architectural policy in `akuma-mmu`; process locking in `akuma-exec`. Keep `akuma-user-space` as the ledger.

This respects the existing direction:

```text
akuma-phys → akuma-pagetable
akuma-mmu → akuma-mmu-raw → akuma-phys
akuma-mmu → akuma-user-space
akuma-exec → akuma-mmu
```

`pagetable` currently depends only on PTE format, primitives, and CPU; `phys` already depends on pagetable. Adding the reverse dependency would form a cycle. `user-space` has no dependency on phys, MMU, or exec. [pagetable/Cargo.toml:10](../../crates/akuma-pagetable/Cargo.toml:10), [phys/Cargo.toml:10](../../crates/akuma-phys/Cargo.toml:10), [user-space/Cargo.toml:14](../../crates/akuma-user-space/Cargo.toml:14), [mmu/Cargo.toml:60](../../crates/akuma-mmu/Cargo.toml:60), [exec/Cargo.toml:72](../../crates/akuma-exec/Cargo.toml:72).

**Borrowed traversal interface — `akuma-pagetable`**

```rust
pub struct LiveRoot<'a, M> { /* private authority borrow */ }
pub struct EditRoot<'a, M> { /* private exclusive authority borrow */ }

pub struct ReadSlot<'a> { /* private */ }
pub struct EditSlot<'a> { /* private; !Copy, !Clone */ }

impl ReadSlot<'_> {
    pub fn get(&self) -> u64;
}

pub fn lookup<'a, M>(
    root: &'a LiveRoot<'_, M>,
    va: VirtAddr,
) -> Lookup<'a>;

pub fn leaf_slot<'a, M>(
    root: &'a LiveRoot<'_, M>,
    va: VirtAddr,
) -> Option<ReadSlot<'a>>;

pub fn leaf_table_slot_mut<'a, M>(
    root: &'a mut EditRoot<'_, M>,
    va: VirtAddr,
) -> Option<EditSlot<'a>>;

pub fn translate<M>(
    root: &LiveRoot<'_, M>,
    va: VirtAddr,
) -> Option<PhysAddr>;
```

The returned PA remains an observation; it conveys no dereference permission.

Do not expose unrestricted safe `EditSlot::set(u64)` as the final public API. An exclusive root borrow does not make an arbitrary PA a valid backing frame. Owner-facing edits should accept validated leaf descriptions and owned/shared frame tokens. Intermediate-table publication must consume a table-frame ownership token. Existing raw setters can remain private traversal machinery during migration.

This closes the present escape hatches: `Slot::set` is available through a shared, copyable slot, and generic `descend`/`follow` can also manufacture unbounded slot lifetimes. Merely changing amd64 `leaf_slot` leaves those routes open. [pagetable lib.rs:148](../../crates/akuma-pagetable/src/lib.rs:148), [pagetable lib.rs:173](../../crates/akuma-pagetable/src/lib.rs:173), [walk.rs:52](../../crates/akuma-pagetable/src/walk.rs:52), [walk.rs:65](../../crates/akuma-pagetable/src/walk.rs:65).

**Issuing authority**

Introduce an opaque physical backing owner, `RootMemory`, in `akuma-phys`. It retains ownership of the root and subordinate frame tokens; it is not constructible from a safe integer constructor. Fresh construction consumes fresh frames. Shared views reference the same canonical backing owner and edit synchronization.

A private `RootAuthority` field connects this owner to pagetable handles. The one cross-crate trusted constructor belongs in pagetable; its unsafe invocation belongs in phys, where backing ownership is actually established. Boot-static roots need a separate, narrowly scoped adoption site. MMU and kernel consumers remain safe.

```rust
// akuma-phys
impl RootMemory {
    pub fn live(&self) -> LiveRoot<'_, Physmap>;
    pub fn edit(&mut self) -> EditRoot<'_, Physmap>;
}

// akuma-mmu
impl UserAddressSpace {
    pub fn live_root(&self) -> LiveRoot<'_, Physmap>;
    pub fn edit_root(&mut self) -> EditRoot<'_, Physmap>;
}

// akuma-exec: existing AddressSpaceGuard dereferences to the owner.
```

These methods are sound only after:

- raw shared views become references to canonical backing ownership;
- all PTE/frame retirement uses that same authority;
- `RootMemory` cannot be detached from its backing frames;
- no public integer-root accessor remains a safe route to byte access.

Do **not** implement this as `unsafe { LiveRoot::new(pa, PhantomData::from(&guard)) }` in every kernel. That repeats the old assertion and violates the desired consumer boundary.

**Page copies — `akuma-phys`**

```rust
pub struct MappedPage<'a> { /* backing pin; no Rust slice exposed */ }
pub struct PrivatePageEdit<'a> { /* exclusive backing access */ }
pub struct PinnedRead<'a> { /* stable, immutable CoW source */ }

impl MappedPage<'_> {
    pub fn read_into(&self, offset: usize, out: &mut [u8])
        -> Result<(), CopyError>;
}

impl PrivatePageEdit<'_> {
    pub fn write_from(&mut self, offset: usize, src: &[u8])
        -> Result<(), CopyError>;
}

impl FreshFrame {
    pub fn copy_from_frame(&mut self, source: &PinnedRead<'_>);
}
```

`PinnedRead` must prove **both** retention and absence of writers, including writable aliases, in-place CoW promotion, and physmap writers. A refcount increment proves retention only.

The CoW owner should derive it from the validated mapping while holding its edit guard:

```rust
impl UserAddressSpace {
    pub fn pin_cow_source(
        &mut self,
        va: VirtAddr,
    ) -> Result<PinnedRead<'_>, CowError>;
}
```

Use:

```rust
let mut destination = FreshFrame::alloc().ok_or(CowError::NoMemory)?;
// Revalidate under canonical owner lock.
{
    let source = owner.pin_cow_source(va)?;
    destination.copy_from_frame(&source);
}
// Source borrow ends; replacement and retirement may now proceed.
```

Allocate outside the owner-lock hold, then revalidate. The existing lock contract prohibits allocation, I/O, or yielding under the hold, although the amd64 CoW arm currently allocates inside it. [address_space.rs:122](../../crates/akuma-exec/src/process/address_space.rs:122), [idt.rs:811](../../crates/akuma-kernel-amd64/src/idt.rs:811), [idt.rs:869](../../crates/akuma-kernel-amd64/src/idt.rs:869).

**Loader’s exclusive RO override**

Use a distinct unpublished builder capability:

```rust
// akuma-mmu
pub struct ImageSpaceBuilder { /* owns unpublished UserAddressSpace */ }
pub struct ImageEdit<'a> { /* exclusive builder borrow */ }

impl ImageSpaceBuilder {
    pub fn edit(&mut self) -> ImageEdit<'_>;
    pub fn finish(self) -> Result<UserAddressSpace, ImageError>;
}

impl ImageEdit<'_> {
    pub fn write_image_bytes(
        &mut self,
        va: VirtAddr,
        bytes: &[u8],
    ) -> Result<(), CopyError>;
}
```

`write_image_bytes` may bypass the eventual user RW permission because its page is privately owned and unpublished. Publication consumes the builder capability.

Ordinary live-space writes should instead obtain `PrivatePageEdit` after the owner checks the intended permission policy and breaks CoW. If preserving Tokio’s existing “unshared RO kernel write allowed” behavior is required, give that policy a separately named owner operation; do not accidentally remove it while changing signatures.

**Unsafe accounting**

Counts below are **explicit unsafe blocks**, not a claimed repository-wide budget result:

| Existing block | Planned fate |
|---|---|
| Pagetable amd64 `read_user:135`, `write_user:153` | **2 disappear**, reusing bounded physical-copy implementations. |
| Phys CoW source reference at `lib.rs:340` | **1 relocates** into the private `PinnedRead` construction/access boundary. |
| Pagetable `Table::at:94`, `walk::frame_table:44` | **2 stay**: physical table dereference remains intrinsically unsafe, now bounded by authority. |
| Pagetable `entry:205`, `set_entry:215` | **2 stay during the architecture pilot**; other architecture/tree users still need migration. Do not claim their deletion early. |
| Pagetable CR3 instruction `amd64.rs:222`, checked invocation `:265` | **2 stay**; lifetime work does not remove the hardware switch obligation. |
| Full-kernel test-only loader copy `loader.rs:205` | **1 test block disappears**, replaced by the owner read interface. |

Thus the bounded production set is **9 existing blocks: 2 deleted, 1 relocated, 6 retained**. Plan for **two new authority-establishment call blocks**, fresh ownership and boot adoption: no net production block reduction in this bounded milestone. An unsafe constructor declaration is an additional unsafe surface and must be counted separately by the repository’s lexer/budget review. Further net reductions depend on actually removing the legacy integer APIs, not merely adding new ones.

Sources: [amd64.rs:135](../../crates/akuma-pagetable/src/amd64.rs:135), [amd64.rs:153](../../crates/akuma-pagetable/src/amd64.rs:153), [phys lib.rs:340](../../crates/akuma-phys/src/lib.rs:340), [pagetable lib.rs:94](../../crates/akuma-pagetable/src/lib.rs:94), [walk.rs:44](../../crates/akuma-pagetable/src/walk.rs:44), [pagetable lib.rs:202](../../crates/akuma-pagetable/src/lib.rs:202), [amd64.rs:219](../../crates/akuma-pagetable/src/amd64.rs:219), [loader.rs:193](../../crates/akuma-kernel-amd64/src/loader.rs:193).

### 4. Independently landable migration

**1. Add ownership tests and the backing-owner substrate.** Keep existing call sites initially. Add host tests in phys/pagetable:

- `live_root_cannot_outlive_owner` — compile-fail.
- `slot_cannot_outlive_root_borrow` — compile-fail.
- `edit_rejected_while_read_slot_is_live` — compile-fail.
- `shared_view_keeps_root_and_tables_alive` — allocator-backed host test.
- `teardown_waits_for_last_mapping_pin` — host test with observable retirement.

Use owned host arenas, not only permanent static fixtures. The existing amd64 fixture checks walking, permission accumulation, large pages, allocation failure, and unmapping; its permanent arena cannot establish teardown safety. [amd64.rs:320](../../crates/akuma-pagetable/src/amd64.rs:320)

**2. Canonicalize full amd64 ownership and shared views.** Replace raw-root sharing with a retained canonical owner. Preserve the active-root/saved-context retirement gates. Keep policy wrappers compatible while changing their internals.

Existing `drop_returns_frames_test` checks exact frame conservation for a never-activated space; `live_l0_registry_test` exercises the registry. Neither substitutes for “shared view outlives owner” coverage. [uas_tests.rs:408](../../crates/akuma-kernel-tests-amd64/src/uas_tests.rs:408), [uas_tests.rs:735](../../crates/akuma-kernel-tests-amd64/src/uas_tests.rs:735)

**3. Convert full amd64 traversal and loader.** Replace the six leaf helper callers, range walker, permission probes, loader writes, and test-only loader read. Add:

- Host `page_copy_exact_end_and_crossing_rejected`: offsets 0 and 4095; empty, one-byte, exact-page, and crossing requests; checked length arithmetic.
- Host `image_edit_writes_ro_private_page`.
- Compile-fail `image_edit_unavailable_after_publish`.
- amd64 boot `uas_shared_view_survives_owner_drop`.
- amd64 boot `loader_ro_segment_contents_and_permissions`.

Existing user-walk `copies_cross_page_boundaries_and_stop_at_a_hole` checks chunking and partial progress using a fake memory implementation. Retain it, but add real backing-frame tests. [user-walk tests.rs:51](../../crates/akuma-user-walk/src/tests.rs:51)

Existing rejected-ELF and image teardown checks cover loader failure cleanup and frame conservation. [usermode_tests.rs:2497](../../crates/akuma-kernel-tests-amd64/src/usermode_tests.rs:2497), [usermode_tests.rs:2735](../../crates/akuma-kernel-tests-amd64/src/usermode_tests.rs:2735)

**4. Convert full amd64 CoW to `PinnedRead`.** Allocate before locking; revalidate mapping and permissions; pin/copy; replace; shoot down; release old backing. Add:

- Host `cow_pin_blocks_last_reference_release`.
- Host `cow_pin_blocks_in_place_write_promotion`.
- Host `cow_revalidation_rejects_replaced_source`.
- amd64 SMP boot `cow_source_unmap_race`.
- amd64 SMP boot `cow_replacement_waits_for_peer_tlb_ack`.

Existing `isolation_except_cow_test` checks shared pages are RO, marked, and counted. The `write_protect_check` boot probe checks real write protection and CoW through user copies. They do not establish pin lifetime during concurrent teardown. [uas_tests.rs:614](../../crates/akuma-kernel-tests-amd64/src/uas_tests.rs:614), [uaccess.rs:369](../../crates/akuma-kernel-amd64/src/uaccess.rs:369), [uaccess.rs:385](../../crates/akuma-kernel-amd64/src/uaccess.rs:385)

**5. Convert Tokio amd64.** Move ownership out of integer task records into retained backing-owner references. Issue short walk/edit borrows while the BKL remains held; never hold the task `BorrowCell` borrow through calls that re-enter it. Update the core `UserPages`/`FreshPage` interface so neither the live CoW path nor the dormant clone-copy adapter accepts an unguarded PA.

Run the same boot regressions through Taoxichuan and the Shanghai/Denver feature configurations. Add `task_root_reap_waits_for_walk_pin` and `lazy_fill_revalidates_after_bkl_release`.

**6. Convert AArch64 after the amd64 teardown/CoW/page-edge gates pass.** Reuse the owner interfaces, retaining ASIDs, shared-L0 deferral, cache cleaning, and I-cache synchronization. Existing concrete AArch64 regression tests include:

- `test_munmap_teardown_conserves_pmm`
- `test_cow_break_declines_stale_old_pa`
- `test_cow_break_dec_only_on_last_va`
- `test_fork_cow_share_incs_once_per_frame`

[process_tests.rs:6080](../../crates/akuma-kernel-tests-aarch64/src/process_tests.rs:6080), [process_tests.rs:6290](../../crates/akuma-kernel-tests-aarch64/src/process_tests.rs:6290), [process_tests.rs:6908](../../crates/akuma-kernel-tests-aarch64/src/process_tests.rs:6908), [process_tests.rs:6974](../../crates/akuma-kernel-tests-aarch64/src/process_tests.rs:6974).

Finally remove legacy integer-root dereference routes and ratchet budgets. Each intermediate commit may retain an explicitly marked compatibility path; it must not claim the ownership migration complete while that path remains.

### 5. Risks and required treatment

**Borrowing a view is not borrowing its owner.** The current amd64 shared-view constructors make this distinction concrete. Resolve to retained canonical backing ownership before issuing handles; do not attach a lifetime to the throwaway view. [MMU lib.rs:3365](../../crates/akuma-mmu/src/lib.rs:3365), [idt.rs:750](../../crates/akuma-kernel-amd64/src/idt.rs:750)

**IRQ masking is not cross-CPU exclusion.** Preserve the assisted owner-lock wait and the shootdown-before-free ordering. Tokio’s shootdown handler intentionally takes no lock and its BKL wait services pending generations; introducing a guard that waits for that same lock would deadlock. [address_space.rs:102](../../crates/akuma-exec/src/process/address_space.rs:102), [Tokio smp.rs:120](../../crates/akuma-tokio-kernel-amd64/src/smp.rs:120), [idt.rs:881](../../crates/akuma-kernel-amd64/src/idt.rs:881)

**Hardware residency outlives a Rust borrow.** Keep active/previous root publication, saved-context checks, and deferred frees. An edit borrow may end before a peer discards its translation. Represent removed mappings as retired backing, releasable only after acknowledged invalidation and outstanding software pins. [MMU lib.rs:1221](../../crates/akuma-mmu/src/lib.rs:1221), [MMU lib.rs:1558](../../crates/akuma-mmu/src/lib.rs:1558)

**No-owner fault paths cannot receive fabricated guards.** Full amd64 explicitly has an unlocked fallback; AArch64 documents three no-lock classes: no-owner, sigreturn trampoline, and STP-misrouting workaround. Give genuinely permanent/bootstrap spaces a dedicated owner, or introduce a narrow current-root residency guard whose construction is owned by trap/scheduler code. Otherwise use allocation-free try-lock/retry/defer behavior. Preserve and document each exception individually. [idt.rs:806](../../crates/akuma-kernel-amd64/src/idt.rs:806), [MMU lib.rs:4251](../../crates/akuma-mmu/src/lib.rs:4251)

**RO is not automatically immutable.** The current amd64 permission updater explicitly preserves CoW while permitting writable reprotection; its comment acknowledges writable-and-marked sharing. A sound `PinnedRead` requires fixing or excluding this transition, including all writable aliases, before constructing a Rust shared byte reference. [MMU lib.rs:3711](../../crates/akuma-mmu/src/lib.rs:3711)

**Demand fill and BKL release invalidate snapshots.** Split “prepare, possibly allocate/block” from “lock, revalidate, borrow, copy.” Do not retain a slot across preparation. Tokio currently fills before the translated copy, and the full loader explicitly drops BKL around file I/O. [Tokio lib.rs:1314](../../crates/akuma-tokio-kernel-amd64/src/lib.rs:1314), [kernel loader.rs:100](../../crates/akuma-kernel-amd64/src/loader.rs:100)

**Do not leave lower-level bypasses as the migration’s endpoint.** `table_at` currently returns a static table reference from an integer; `write_resolved` and physical copies also accept integers with documented caller obligations. These need capability-taking internal counterparts, then restricted legacy visibility. Moving call sites onto a new handle while leaving equivalent safe raw entry points public does not establish the requested boundary. [mmu-raw lib.rs:27](../../crates/akuma-mmu-raw/src/lib.rs:27), [mmu-raw lib.rs:149](../../crates/akuma-mmu-raw/src/lib.rs:149), [mmu-raw lib.rs:183](../../crates/akuma-mmu-raw/src/lib.rs:183)
## Background

- [`UNSAFE_BOUNDARIES.md`](UNSAFE_BOUNDARIES.md) item 2: the recommendation this answers.
- [`UNSAFE_OWNERSHIP_TYPES_DESIGN.md`](UNSAFE_OWNERSHIP_TYPES_DESIGN.md): the earlier `FreshFrame` / `PinnedFrame` design.
