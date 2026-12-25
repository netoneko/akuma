//! The EL0 memory boundary: the user-pointer range check, the copy asm, and the
//! `copy_from/to_user` helpers built on them.
//!
//! # The one obligation
//!
//! Everything `unsafe` here — the `global_asm!` copy loop, its `extern` decls,
//! and the raw slice reconstructions in the helpers — serves one contract:
//!
//! > **An unmapped or non-EL0-accessible user address cannot panic the kernel.**
//! > A load or store in [`copy_from_user_safe`]'s loop that faults lands in
//! > `__arch_copy_user_fault`, which returns `EFAULT`. The asm is **leaf and
//! > stackless** so that recovery `ret`s back to the Rust caller — the three
//! > invariants are stated on `__arch_copy_user_memory` itself.
//!
//! How the fault *reaches* the trampoline is per-architecture, and the two
//! mechanisms differ on purpose:
//!
//! * **AArch64** arms the trampoline address as this thread's handler in
//!   `akuma_primitives::preempt` around each copy; `akuma-exceptions`'s EL1 sync
//!   handler reads it and rewrites `ELR_EL1`.
//! * **x86_64** arms nothing. `current_tid()` is a constant 0 there, so a
//!   per-thread slot would be one kernel-wide word. `crates/akuma-kernel-amd64/src/idt.rs`'s
//!   page-fault path asks [`user_copy_fixup`] whether the faulting `rip` is
//!   inside the copy loop and rewrites the saved `rip` only then — a one-entry
//!   exception table (`docs/archive/AKUMA_USER_ACCESS_X86_FIXUP.md`).
//!
//! Extracted from `akuma-exec/src/process/user_access.rs` on 2026-09-02
//! (`AKUMA_EXEC_AUDIT.md` §6 item A) so `akuma-exec` proper sheds ~15 `unsafe`
//! sites. It is re-exported as `akuma_exec::process::user_access`, so every
//! `akuma_exec::process::user_access::…` call site resolves unchanged.
//!
//! # The two halves, and why they used to be two
//!
//! Until 2026-08-14 this held only the *copy*
//! ([`copy_from_user_safe`]/[`copy_to_user_safe`]): the asm loop plus the
//! recovery trampoline. The copy checked nothing. The *check* lived in the bin
//! crate as `syscall::validate_user_ptr` and was opt-in — 126 call sites against
//! 167 copies — so a mapped **kernel** VA passed as a destination was written
//! with no fault and no diagnostic, and a `len` larger than the kernel buffer
//! was an ordinary mapped over-read/write. So the two are folded:
//! [`copy_to_user`], [`copy_from_user`], [`write_user_val`] and
//! [`read_user_into`] validate, prefault and copy, take slices (so `len` cannot
//! disagree with the buffer) and are **safe `fn`s**.
//! `docs/archive/UNSAFE_AUDIT.md` §4 P0.
//!
//! # Prefaulting is a parameter, not a default
//!
//! Validation's second job is to make the range *present*, by demand-paging lazy
//! pages ([`prefault_user_range`]) so the copy cannot fault at all. That needs a
//! `Process`, the address-space lock and lazy regions, so its body lives in
//! `akuma-exec` and is reached through [`set_prefault_hook`]. Syscall arms want
//! [`Prefault::Yes`]; fault-time and non-user-memory callers pass
//! [`Prefault::No`] and say why.

#![no_std]
// Inherited from `akuma-exec`, where this code lived until 2026-09-02 — the same
// allows its `lib.rs` carries for the copy helpers.
#![allow(
    clippy::missing_safety_doc,
    clippy::ref_as_ptr,
    clippy::borrow_as_ptr,
    clippy::ptr_as_ptr,
    clippy::too_long_first_doc_paragraph,
)]

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
extern crate alloc;

use alloc::vec::Vec;
use core::arch::global_asm;
#[cfg(kernel_tests)]
use core::sync::atomic::{AtomicBool, Ordering};
#[cfg(target_arch = "aarch64")]
use akuma_primitives::preempt::set_user_copy_fault_handler;

/// The bound on every typed user copy; re-exported so callers admit their wire
/// structs with `akuma_user_access::pod!` without naming `akuma-pod` themselves.
pub use akuma_pod::{Pod, pod};

#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
unsafe extern "C" {
    fn __arch_copy_user_memory(dst: *mut u8, src: *const u8, len: usize) -> u64;
    fn __arch_copy_user_memory_bytes(dst: *mut u8, src: *const u8, len: usize) -> u64;
    fn __arch_copy_user_fault();
    fn __arch_user_cmpxchg32(uaddr: *mut u32, expected: u32, new: u32, seen: *mut u32) -> u64;
}

// The x86_64 copy loop's instruction range, `[start, end)`, as two zero-sized
// labels the asm block below defines. `user_copy_fixup` compares a faulting
// `rip` against them; nothing reads through these.
#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    static __arch_copy_user_region_start: u8;
    static __arch_copy_user_region_end: u8;
}

// The SMAP flag the x86_64 copy loop tests, defined by the asm block below.
#[cfg(target_arch = "x86_64")]
unsafe extern "C" {
    static __akuma_user_access_smap_active: core::sync::atomic::AtomicU8;
}

/// Tell this crate whether `CR4.SMAP` is set, so the user-copy loop brackets
/// itself with `stac`/`clac`.
///
/// Must be called once, from the kernel that turned SMAP on and **after** it set
/// the CR4 bit. Before it, the loop runs unbracketed — which is correct on a CPU
/// or VMM without SMAP, and is why this is a runtime flag rather than a
/// compile-time one: `stac`/`clac` are `#UD` where SMAP is absent.
///
/// Not calling it on a machine that *does* have SMAP set is not a silent wrong
/// answer — every copy to a user page faults, is caught by the fixup, and comes
/// back `EFAULT`. Loud, but wrong; hence this function.
#[cfg(target_arch = "x86_64")]
pub fn set_smap_active(on: bool) {
    // SAFETY: the symbol is one byte in this crate's own `.data`, defined by the
    // `global_asm!` block below and touched only through this atomic.
    unsafe { &__akuma_user_access_smap_active }
        .store(u8::from(on), core::sync::atomic::Ordering::Release);
}

#[cfg(target_arch = "aarch64")]
global_asm!(
    r#"
.text
.global __arch_copy_user_memory
.global __arch_copy_user_fault

// x0 = dst, x1 = src, x2 = len
// Returns 0 on success, non-zero (EFAULT) on error
//
// Widest-first: 64, then 16, then 8, then the byte tail. This used to be a
// single byte-at-a-time loop, which cost ~16x an in-kernel memcpy per byte and
// was the dominant term in a warm read(2) — measurements and the reasoning are
// in docs/archive/USER_COPY_BYTE_LOOP.md.
//
// THREE INVARIANTS, all load-bearing:
//
//   1. LEAF AND STACKLESS. `__arch_copy_user_fault` returns through x30, which
//      only works because nothing here writes x30 or sp. On a fault the
//      exception handler rewrites ELR_EL1 to that trampoline, and its `ret`
//      must land back in the Rust caller. Give this function a prologue and a
//      mid-copy fault returns to garbage. Do not add one.
//   2. CALLER-SAVED REGISTERS ONLY (x3-x10 here), because the trampoline restores
//      nothing before returning EFAULT. Note what this does NOT license: AAPCS64
//      says x0-x17 are the *caller's* to lose, but an exception is not a call, and
//      invariant 3 is the half that bites.
//   3. THE EXCEPTION MUST NOT EAT x3-x10. A store here can fault (the first
//      touch of a lazy destination page), and `try_resolve_el1_user_copy_lazy_fault`
//      resolves it and ERETs back to RE-EXECUTE that store — so every register
//      the store reads has to survive `sync_el1_handler`. That vector saved
//      x0-x3/x29/x30 only, which was invisible while this was a byte loop living
//      in x3 and became silent read(2) corruption the moment it widened into
//      x3-x10 (docs/archive/BUSYBOX_HASH_MISCOMPUTE.md). Widening this loop
//      further, or moving it to other registers, is safe only as long as the
//      vector saves them: `test_el1_sync_exception_preserves_gprs` is the guard.
//   4. UNALIGNED IS ALLOWED. SCTLR_EL1.A is 0 (src/boot.rs forces SA/SA0 off
//      and leaves A at its reset value, which is clear on both QEMU virt and
//      Firecracker/KVM), so unaligned ldp/stp to Normal memory is fine. Device
//      memory would fault on multi-register access regardless of A; no user VA
//      is Device-mapped.
//
// A fault mid-chunk can leave the destination partly written. That was already
// true byte-wise, and the contract is a bare EFAULT rather than Linux's
// bytes-not-copied, so the granularity is not observable.
__arch_copy_user_memory:
    cbz     x2, 9f

    cmp     x2, #64
    b.lo    2f
1:  // 64 bytes per iteration
    ldp     x3, x4, [x1, #0]
    ldp     x5, x6, [x1, #16]
    ldp     x7, x8, [x1, #32]
    ldp     x9, x10, [x1, #48]
    stp     x3, x4, [x0, #0]
    stp     x5, x6, [x0, #16]
    stp     x7, x8, [x0, #32]
    stp     x9, x10, [x0, #48]
    add     x1, x1, #64
    add     x0, x0, #64
    sub     x2, x2, #64
    cmp     x2, #64
    b.hs    1b

2:  cmp     x2, #16
    b.lo    4f
3:  // 16 bytes per iteration
    ldp     x3, x4, [x1], #16
    stp     x3, x4, [x0], #16
    sub     x2, x2, #16
    cmp     x2, #16
    b.hs    3b

4:  cmp     x2, #8
    b.lo    6f
    // one 8-byte chunk; x2 < 16 here, so this cannot loop
    ldr     x3, [x1], #8
    str     x3, [x0], #8
    sub     x2, x2, #8

6:  cbz     x2, 9f
7:  // byte tail, at most 7
    ldrb    w3, [x1], #1
    strb    w3, [x0], #1
    subs    x2, x2, #1
    b.ne    7b

9:  mov     x0, #0
    ret

// Byte-at-a-time variant: the pre-2026-08-27 loop, kept as the reference oracle
// for `copy_loop_differential_sweep` — the widened loop above is only trustworthy
// against an implementation too simple to be wrong. Same invariants as above,
// leaf and stackless, because the same fault trampoline returns through x30 for
// both. Not reachable from any copy path.
.global __arch_copy_user_memory_bytes
__arch_copy_user_memory_bytes:
    cbz     x2, 19f
18: ldrb    w3, [x1], #1
    strb    w3, [x0], #1
    subs    x2, x2, #1
    b.ne    18b
19: mov     x0, #0
    ret

// x0 = user word, w1 = expected, w2 = new, x3 = kernel out-pointer for the
// value seen. Returns 0, or EFAULT through the trampoline.
//
// The futex PI ops change a lock word that other cores change with their own
// user-mode exclusives, so this is a load/store-exclusive loop rather than a
// read and a write. Same invariants as the copy: leaf, stackless, caller-saved
// registers only (x0-x5, all saved by the EL1 vector). A fault on either
// access is a lazy or CoW page the EL1 handler resolves and retries; the
// exception clears the monitor, so a retried `stlxr` fails and the loop
// re-reads the (possibly copied) page.
.global __arch_user_cmpxchg32
__arch_user_cmpxchg32:
21: ldaxr   w4, [x0]
    cmp     w4, w1
    b.ne    22f
    stlxr   w5, w2, [x0]
    cbnz    w5, 21b
    b       23f
22: clrex
23: str     w4, [x3]
    mov     x0, #0
    ret

// Fault handler - jumped to by exception handler
// Returns EFAULT (14)
__arch_copy_user_fault:
    mov x0, #14
    ret
    "#
);

// x86_64: the same contract, a different recovery mechanism.
//
// rdi = dst, rsi = src, rdx = len (System V). Returns 0 on success, EFAULT on
// a fault.
//
// There is NO armed per-thread handler here, unlike AArch64. `current_tid()` is
// a constant 0 on this target (`akuma_primitives::preempt`), so the per-thread
// slot would be one kernel-wide word — and a task preempted mid-copy would leave
// it armed for whatever faults next. Instead the page-fault handler
// (`crates/akuma-kernel-amd64/src/idt.rs`) asks [`user_copy_fixup`] whether the faulting `rip` lies
// in `[__arch_copy_user_region_start, __arch_copy_user_region_end)`, and only
// then rewrites the saved `rip` to `__arch_copy_user_fault`. That is Linux's
// exception-table shape: the *instruction* decides, not a flag, so there is
// nothing to arm, nothing to disarm, and no window in which a fault elsewhere
// can be mistaken for a user-copy fault.
//
// THE INVARIANTS carry over with x86 names:
//
//   1. LEAF AND STACKLESS. `iretq` restores the rsp the fault saw, and the fixup
//      then `ret`s through it, so rsp at every faulting instruction must equal
//      rsp at entry — the return address on top. No push, no call, no sub rsp.
//   2. CALLER-SAVED REGISTERS ONLY (rax, rcx, rsi, rdi, rdx). The fixup restores
//      nothing; System V says the caller has already given these up.
//   3. THE EXCEPTION MUST NOT EAT THEM EITHER. A store here can fault on a lazy
//      destination page, be serviced, and `iretq` back to RE-EXECUTE it — so
//      `page_fault_entry` in `idt.rs` saves and restores every caller-saved
//      register around its call into Rust, and Rust preserves the rest.
//      `__arch_copy_user_memory` is `rep movsb`, whose whole state is
//      rcx/rsi/rdi: the CPU updates them as it goes, so a restart after a
//      serviced fault resumes at the right byte, and a fixup after an
//      unserviceable one has copied a prefix. Same partial-write contract as the
//      AArch64 loop: a bare EFAULT, not bytes-not-copied.
//   4. DF MUST BE CLEAR, and `cld` makes it so rather than trusting the ABI.
//
// A NON-CANONICAL address (bit 47 not sign-extended into 48..63) raises #GP,
// not #PF. Two lines hold it: `USER_VA_LIMIT` is the canonical bound on this
// target (below), so no validated pointer reaches here with one; and
// `crates/akuma-kernel-amd64/src/idt.rs` runs vector 13 through the same fixup query as vector 14,
// so a raw caller still gets EFAULT rather than a halt (the boot test takes
// one on purpose).
//
// `rep movsb` rather than a hand-tiered loop: with ERMS (every Zen and every
// Intel core since Ivy Bridge) it is the fastest copy the ISA has for lengths
// this crate sees, and it is one restartable instruction, which is what makes
// the fixup argument above short. `docs/archive/USER_COPY_BYTE_LOOP.md`
// measured the AArch64 tiering; nothing here has been measured yet, and that is
// the order of work — correct first, then `scripts/benchmarks/` decides.
#[cfg(target_arch = "x86_64")]
global_asm!(
    r#"
    /* Naming the section is mandatory — see crates/akuma-kernel-amd64/src/sched.rs for why a
     * missing `.section` puts code in .bss and fails the link. */
    .section .text
.global __arch_copy_user_memory
.global __arch_copy_user_memory_bytes
.global __arch_copy_user_fault
.global __arch_copy_user_region_start
.global __arch_copy_user_region_end
.global __akuma_user_access_smap_active

    /* Whether `CR4.SMAP` is set, as one byte. Defined here rather than in Rust
     * so the asm's `[rip + …]` and the Rust setter reach the same object under
     * every platform's symbol convention — the same arrangement the region
     * labels above already use. `crates/akuma-kernel-amd64/src/uaccess.rs::init_smap` is what sets
     * it, right after it sets the CR4 bit. */
    .section .data
__akuma_user_access_smap_active:
    .byte 0
    /* Back to code. A missing `.section` here puts everything below in .data
     * and the link fails — see the note at the top of this block. */
    .section .text

__arch_copy_user_region_start:

__arch_copy_user_memory:
    mov     rcx, rdx
    cld
    /* SMAP: with CR4.SMAP set, a ring-0 access to a user-accessible page
     * faults unless EFLAGS.AC is set. `stac`/`clac` are the declaration, and
     * they are `#UD` on a CPU (or a VMM) without SMAP — hence the flag test
     * rather than an unconditional pair. Same shape, and the same reason, as
     * the exception stubs in `crates/akuma-kernel-amd64/src/idt.rs`.
     *
     * Absent until 2026-09-07. This crate's copy was the tree's *second* user
     * copy on x86_64 and the only one without the brackets: `crates/akuma-kernel-amd64/src/uaccess.rs`
     * has had them since SMAP was turned on (2026-09-05), and the boot suite
     * even asserts "an unbracketed kernel read of a user page is refused". It
     * went unnoticed because nothing on this target called this function with a
     * real ring-3 pointer until the first syscall was folded into
     * `akuma-syscalls-glue` (C1 step 3) — the kernel's own probes all run
     * inside `BypassValidationGuard` with kernel-stack buffers.
     *
     * Both `stac` and `clac` are inside the fixup region on purpose: a fault
     * anywhere between them must land on `__arch_copy_user_fault`, which
     * `clac`s before returning so AC never leaks out of a failed copy. */
    cmp     byte ptr [rip + __akuma_user_access_smap_active], 0
    je      1f
    stac
1:  rep movsb
    cmp     byte ptr [rip + __akuma_user_access_smap_active], 0
    je      2f
    clac
2:  xor     eax, eax
    ret

/* Byte-at-a-time oracle for `copy_loop_differential_sweep` — the loop above is
 * only trustworthy against an implementation too simple to be wrong. Same
 * invariants: leaf, stackless, caller-saved registers only, inside the fixup
 * range. Not reachable from any copy path. */
__arch_copy_user_memory_bytes:
    cmp     byte ptr [rip + __akuma_user_access_smap_active], 0
    je      4f
    stac
4:  test    rdx, rdx
    jz      2f
1:  mov     al, byte ptr [rsi]
    mov     byte ptr [rdi], al
    inc     rsi
    inc     rdi
    dec     rdx
    jnz     1b
2:  cmp     byte ptr [rip + __akuma_user_access_smap_active], 0
    je      5f
    clac
5:  xor     eax, eax
    ret

/* rdi = user word, esi = expected, edx = new, rcx = kernel out-pointer for the
 * value seen. `lock cmpxchg` leaves the old value in eax whether or not it
 * swapped. Inside the fixup range like the copies, and under the same
 * invariants; the SMAP test clobbers only flags, which nothing reads after. */
.global __arch_user_cmpxchg32
__arch_user_cmpxchg32:
    mov     eax, esi
    cmp     byte ptr [rip + __akuma_user_access_smap_active], 0
    je      6f
    stac
6:  lock cmpxchg dword ptr [rdi], edx
    cmp     byte ptr [rip + __akuma_user_access_smap_active], 0
    je      7f
    clac
7:  mov     dword ptr [rcx], eax
    xor     eax, eax
    ret

__arch_copy_user_region_end:

/* Fixup target: the page-fault handler rewrites the saved rip to here when the
 * fault's rip was inside the range above. rsp is untouched by everything in
 * that range, so this `ret` lands in the Rust caller with EFAULT (14) in rax. */
__arch_copy_user_fault:
    /* Clear AC on the way out: a fault mid-copy must not leave the kernel
     * running with SMAP declared off. `clac` is `#UD` without SMAP, so it is
     * gated the same way the entry is. */
    cmp     byte ptr [rip + __akuma_user_access_smap_active], 0
    je      3f
    clac
3:  mov     eax, 14
    ret
    "#
);

/// x86_64: the address a page fault at `rip` should resume at, if `rip` is
/// inside the user-copy loop — the one place a kernel-mode `#PF` is not fatal.
///
/// The exception-table check, as one comparison. `crates/akuma-kernel-amd64/src/idt.rs`'s page-fault
/// path calls this after demand paging has declined the fault and before it
/// declares the fault fatal. `None` for every other `rip`, including the fixup
/// trampoline itself, which cannot fault.
#[cfg(target_arch = "x86_64")]
#[must_use]
pub fn user_copy_fixup(rip: u64) -> Option<u64> {
    // Taking the address of a linker symbol needs no `unsafe`; nothing is read
    // through it. Both are labels in `.text` defined by the asm block above.
    let start = core::ptr::addr_of!(__arch_copy_user_region_start) as u64;
    let end = core::ptr::addr_of!(__arch_copy_user_region_end) as u64;
    if rip >= start && rip < end {
        Some(__arch_copy_user_fault as *const () as usize as u64)
    } else {
        None
    }
}

/// `EFAULT`, as the byte loop's trampoline returns it and as the syscall ABI wants
/// it (`x0 = -errno` happens at the syscall boundary, not here).
use akuma_primitives::errno::Errno;
const EFAULT: Errno = Errno::EFAULT;

/// The 48-bit user VA limit — the only necessary upper bound, because the kernel's
/// own addresses live in the TTBR1 half (bit 63 set).
///
/// Not a smaller cap, and that is load-bearing: Go on AArch64 allocates goroutine
/// stacks and M-structs from high arenas (e.g. `0x203e000000` ≈ 130 GB) via `mmap`,
/// so any fixed small cap — 4 GB, `stack_top`, … — rejects valid user pointers.
#[cfg(not(target_arch = "x86_64"))]
pub const USER_VA_LIMIT: u64 = 0x0000_FFFF_FFFF_FFFF;

/// x86_64's user half ends at the canonical boundary, one bit lower: bit 47
/// must be sign-extended into 48..63, so `0x0000_8000_0000_0000..` is not a
/// kernel address — it is **unaddressable**, and touching it raises `#GP`
/// rather than `#PF`. Admitting it here would let a validated pointer reach the
/// copy loop and take a fault the page-fault path never sees.
#[cfg(target_arch = "x86_64")]
pub const USER_VA_LIMIT: u64 = 0x0000_7FFF_FFFF_FFFF;

/// Let a kernel address stand in for a user VA, for the boot self-tests that drive
/// `handle_syscall` directly with kernel-stack buffers.
///
/// Lives here rather than in the bin crate's syscall module because the check it
/// disables lives here now; `syscall::BYPASS_VALIDATION` is a re-export, so the ~85
/// boot-test call sites are unchanged.
///
/// # Per thread, not per kernel (2026-08-14)
///
/// This was a single kernel-wide `AtomicBool`, flipped by ~85 hand-paired
/// `store(true)`/`store(false)` sites — so while any one thread had it on,
/// validation was off for **every thread on every core**. `USER_COPY_FOLD.md` §11
/// item 3 recorded that as a defect with "no live leak path today", because a
/// kernel VA passed validation anyway and turning the bypass off early cost nothing.
///
/// The AP-bit fix (§7 there) made it live, and `test_futex_wake_one_of_two` caught
/// it within one boot. That test is the only futex test with **two** syscalls inside
/// one bypass window: `FUTEX_WAKE(1)`, then `FUTEX_WAKE(INT_MAX)`. The waiter woken
/// by the first runs in between and ends with its own `store(false)` — which, on a
/// global flag, closed the *main thread's* window. Its second wake then validated a
/// kernel `.bss` address for real, got `EFAULT`, and the second waiter was never
/// woken. Under the old presence-only check the same race happened and was simply
/// invisible.
///
/// Making the flag per-thread fixes that by construction and needs no call-site
/// changes: `store`/`load` keep the `AtomicBool` signatures and address the calling
/// thread's slot. **Still open** from that item: the pairs are hand-written, so an
/// abnormal exit between a `store(true)` and its `store(false)` leaves that thread's
/// slot on — an RAII guard is what closes it.
#[cfg(kernel_tests)]
pub struct BypassValidation {
    per_thread: [AtomicBool; akuma_primitives::preempt::MAX_THREADS],
}

#[cfg(kernel_tests)]
impl BypassValidation {
    const fn new() -> Self {
        Self { per_thread: [const { AtomicBool::new(false) }; akuma_primitives::preempt::MAX_THREADS] }
    }

    /// Turn the bypass on or off **for the calling thread**.
    ///
    /// An out-of-range tid is ignored rather than panicking, matching every other
    /// per-thread table in the tree (`DroppedWindowLedger`, the thread-state arrays).
    #[inline]
    pub fn store(&self, on: bool, order: Ordering) {
        // Once sealed, nothing can open a window again. Closing one is still
        // allowed, so a guard that drops after the seal leaves its slot off.
        if on && BYPASS_SEALED.load(Ordering::Acquire) {
            return;
        }
        if let Some(slot) = self.per_thread.get(akuma_primitives::preempt::current_tid()) {
            slot.store(on, order);
        }
    }

    /// Whether the calling thread is inside a bypass window. An out-of-range tid
    /// reads as `false` — validation on, the safe answer.
    #[inline]
    #[must_use]
    pub fn load(&self, order: Ordering) -> bool {
        // The slot first: it is `false` on every production path, so the seal
        // costs nothing there.
        self.per_thread
            .get(akuma_primitives::preempt::current_tid())
            .is_some_and(|slot| slot.load(order))
            && !BYPASS_SEALED.load(Ordering::Acquire)
    }
}

#[cfg(kernel_tests)]
pub static BYPASS_VALIDATION: BypassValidation = BypassValidation::new();

/// Set once, by [`seal_bypass`]; never cleared.
#[cfg(kernel_tests)]
static BYPASS_SEALED: AtomicBool = AtomicBool::new(false);

/// End the boot self-tests' right to pass kernel addresses as user pointers,
/// for every thread, for good.
///
/// The bypass exists only for self-tests that drive syscall bodies with kernel
/// buffers, and they all run before the first user program. A kernel calls this
/// immediately before it starts init. From then on [`BypassValidation::load`]
/// answers `false` whatever a slot holds (a slot left on by an abnormal exit
/// from a hand-paired window included) and `store(true)` does nothing, so no
/// later bug can turn a user-supplied kernel address into a kernel write
/// (`docs/archive/SECURITY_AUDIT_2026_11_16.md` M7).
#[cfg(kernel_tests)]
pub fn seal_bypass() {
    BYPASS_SEALED.store(true, Ordering::Release);
}

/// Without the boot self-tests there is no bypass to seal: a no-op, so the kernels call it unconditionally.
#[cfg(not(kernel_tests))]
pub fn seal_bypass() {}

/// Whether the calling thread is inside a bypass window. `false` forever in an image built without the self-tests
/// (`no-tests`), where the flag itself does not exist and the checks below compile to nothing.
#[cfg(kernel_tests)]
#[inline]
fn bypassed() -> bool {
    BYPASS_VALIDATION.load(Ordering::Acquire)
}

#[cfg(not(kernel_tests))]
#[inline]
const fn bypassed() -> bool {
    false
}

/// RAII form of [`BYPASS_VALIDATION`]: on for the calling thread until dropped, and
/// **restoring what it found** rather than forcing `false`, so windows nest.
///
/// The other half of `USER_COPY_FOLD.md` §11 item 3. Nothing enforces the pairing of
/// the ~85 raw `store(true)`/`store(false)` sites, so a `?`, an early `return`, or a
/// panic between a pair leaves that thread's bypass on for whatever runs in the
/// thread next. Prefer this at any new site.
#[must_use]
#[cfg(kernel_tests)]
pub struct BypassValidationGuard {
    prev: bool,
    /// Restores *this* core's/thread's state on drop, so it must drop where it was made: `!Send`.
    _not_send: core::marker::PhantomData<*mut ()>,
}

#[cfg(kernel_tests)]
impl BypassValidationGuard {
    /// Bypass user-pointer validation on this thread until the guard drops.
    pub fn new() -> Self {
        let prev = BYPASS_VALIDATION.load(Ordering::Acquire);
        BYPASS_VALIDATION.store(true, Ordering::Release);
        Self { prev, _not_send: core::marker::PhantomData }
    }
}

#[cfg(kernel_tests)]
impl Default for BypassValidationGuard {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(kernel_tests)]
impl Drop for BypassValidationGuard {
    fn drop(&mut self) {
        BYPASS_VALIDATION.store(self.prev, Ordering::Release);
    }
}

/// Whether a validated range should have its lazy pages faulted in before the copy.
///
/// [`Prefault::Yes`] is what a syscall arm wants: [`prefault_user_range`] allocates
/// frames, takes the address space's `as_lock` and may read from a file, all of
/// which is fine on a syscall stack and fatal on a fault-handling one. Callers that
/// pass [`Prefault::No`] should say why at the call site.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Prefault {
    /// Demand-page lazy pages covering the range (syscall arms).
    Yes,
    /// Check the range only. For fault-time callers, and for "user" pointers that
    /// are really something else (a rump client buffer).
    No,
}

/// The side-effect-free half of the range check: is `[ptr, ptr+len)` a plausible
/// user range at all?
///
/// Rejects the null page, an overflowing `ptr + len`, and anything reaching past
/// [`USER_VA_LIMIT`]. It does **not** exclude the kernel identity-mapped range
/// (`0x4000_0000..0x6000_0000`) — that exclusion was tried and reverted, because
/// Bun's JSC `mmap`s at `0x5000_0000` and every such pointer is legitimate. What
/// stands in for it is the page-table walk in [`validate_user_range`] plus the EL1
/// data-abort recovery, and the reason the copy helpers now fold the check in is
/// that the recovery only catches *unmapped* addresses (see the module header).
#[must_use]
pub const fn user_range_ok(ptr: u64, len: usize) -> bool {
    if ptr < 0x1000 {
        return false;
    }
    match ptr.checked_add(len as u64) {
        Some(end) => end <= USER_VA_LIMIT,
        None => false,
    }
}

/// How many bytes the next chunk of a user C-string read should take.
///
/// The minimum of what the caller still wants (`remaining`), what its buffer
/// holds (`buf_len`) and the distance from `at` to the end of its 4 KiB page.
///
/// **The page bound is the point.** A string that ends just before an unmapped
/// page must read successfully, so no chunk may reach into the next page "to be
/// efficient": a speculative over-read of a page the string never touches turns a
/// valid short string into `EFAULT`. This is the same reason Linux's
/// `strncpy_from_user` stops at page boundaries. Always at least 1 when
/// `remaining` and `buf_len` are non-zero, so the loop that calls this makes
/// progress.
#[must_use]
pub const fn cstr_chunk_len(at: u64, remaining: usize, buf_len: usize) -> usize {
    let to_page_end = 4096 - (at & 0xfff) as usize;
    let mut n = remaining;
    if buf_len < n {
        n = buf_len;
    }
    if to_page_end < n {
        n = to_page_end;
    }
    n
}

/// Full validation: [`user_range_ok`], then confirm the range is mapped — faulting
/// lazy pages in when asked.
///
/// This is what the bin crate's `syscall::validate_user_ptr` was; it moved here so
/// the copy helpers can call it, which is what makes the check unskippable.
///
/// **A zero-length range is valid whatever its pointer**: nothing will be read or
/// written through it, and Linux accepts it too. Rust passes a dangling pointer
/// (address 1, `NonNull::dangling`) for every empty slice, so judging the pointer
/// made `write(fd, &[], ..)` and a zero-length `send` on a datagram socket fail
/// with `EFAULT` where Linux returns 0 (`proposals/FUTURE_WORK.md` K3, closed
/// 2026-12-25). [`user_range_ok`] still judges the pointer: it is the side-effect-free
/// half the copy helpers use, and they return early for an empty copy anyway.
#[must_use]
pub fn validate_user_range(ptr: u64, len: usize, prefault: Prefault) -> bool {
    if len == 0 {
        return true;
    }
    if bypassed() {
        return true;
    }
    if !user_range_ok(ptr, len) {
        return false;
    }
    if akuma_mmu::is_current_user_range_mapped(ptr as usize, len) {
        return true;
    }
    match prefault {
        // Re-assert the real predicate after the fill. `prefault_user_range` skips
        // pages that are already *present* — deliberately, so it never re-maps a
        // `PROT_NONE` guard or a lazily-filled page twice — so on its own it would
        // report success for a range that is mapped but not EL0-accessible, which is
        // exactly the case the AP test in `is_current_user_range_mapped` exists to
        // reject. The second walk only runs on a path that just did per-page frame
        // allocation and possibly file I/O.
        Prefault::Yes => {
            prefault_user_range(ptr as usize, len)
                && akuma_mmu::is_current_user_range_mapped(ptr as usize, len)
        }
        Prefault::No => false,
    }
}

/// A `fn(start, len) -> bool` that demand-pages any lazy user pages covering
/// `[start, start+len)` so a kernel-side access can touch them.
///
/// The body needs a `Process`, the address-space lock and the lazy-region table,
/// none of which this crate can name, so `akuma-exec` registers its
/// implementation (`process::lazy_prefault::prefault_user_range`) here at
/// `akuma_exec::init` time. Until then, and in host tests, it is unregistered
/// and [`prefault_user_range`] returns `false` — fail-closed: a caller that
/// needs a lazy page faulted in gets `EFAULT` rather than a copy into a page
/// that is not there.
type PrefaultFn = fn(usize, usize) -> bool;

static PREFAULT_HOOK: akuma_primitives::OnceCopy<PrefaultFn> = akuma_primitives::OnceCopy::new();

/// Register the demand-paging implementation. Called once from `akuma_exec::init`.
pub fn set_prefault_hook(f: PrefaultFn) {
    PREFAULT_HOOK.set(f);
}

/// Demand-page any lazy user pages covering `[start, start+len)` so a kernel-side
/// access can touch them. Forwards to the hook `akuma-exec` registered via
/// [`set_prefault_hook`]; returns `false` if none is registered (fail-closed).
///
/// **Phase 7f pre-flight**: reached through [`validate_user_range`] from BKL-free
/// syscall windows. The implementation installs each page's PTE + frame
/// bookkeeping under the address space's lock, with frame allocation and the file
/// fill kept OUTSIDE that hold (the hold masks IRQs and the lock is a
/// non-reentrant `Spinlock`; the PMM pressure path re-enters it per page).
#[must_use]
pub fn prefault_user_range(start: usize, len: usize) -> bool {
    PREFAULT_HOOK.get().is_some_and(|f| f(start, len))
}

// ============================================================================
// The folded API: validate, prefault, copy. No `unsafe` at any call site.
// ============================================================================

/// A user virtual address as a syscall argument carried it: **not yet validated**, and not arithmetic-by-default.
///
/// A raw `u64` pointer is what every handler took, offset with plain `+` (`iov + i * 16`, `ptr + i * 8`): a wrap there
/// names a different *user* address, which the next copy validates again, so it was a correctness defect and not a
/// safety one, but it was a defect. [`UserAddr`] has no `Add`; the ways to move are [`UserAddr::offset_of`] and
/// [`UserAddr::add`], both checked. [`UserAddr::slice`] is the validation, and its result [`UserSlice`] is the proof
/// that one was made (`TYPE_SYSTEM_SAFETY_REPORT.md` §8: stage B of the user boundary, begun here).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
#[repr(transparent)]
pub struct UserAddr(u64);

impl UserAddr {
    /// A raw syscall argument. The only constructor.
    #[must_use]
    pub const fn new(raw: u64) -> Self {
        Self(raw)
    }

    /// The raw address, for the helpers that still take a `u64`.
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }

    /// Whether this is `NULL`.
    #[must_use]
    pub const fn is_null(self) -> bool {
        self.0 == 0
    }

    /// `self + bytes`, or `EFAULT` if the address wraps.
    #[allow(clippy::should_implement_trait)] // checked, fallible: not `Add`
    pub fn add(self, bytes: u64) -> Result<Self, Errno> {
        self.0.checked_add(bytes).map(Self).ok_or(EFAULT)
    }

    /// The address of element `index` of an array of `T` that starts here, or `EFAULT` if it wraps. `T` is a [`Pod`]
    /// because an element stride only means something for a type that has a fixed layout on the wire.
    pub fn offset_of<T: Pod>(self, index: usize) -> Result<Self, Errno> {
        let bytes = (index as u64).checked_mul(core::mem::size_of::<T>() as u64).ok_or(EFAULT)?;
        self.add(bytes)
    }

    /// Validate `len` bytes starting here (faulting lazy pages in as `prefault` says) and return the proof.
    pub fn slice(self, len: usize, prefault: Prefault) -> Result<UserSlice, Errno> {
        if self.0.checked_add(len as u64).is_none() || !validate_user_range(self.0, len, prefault) {
            return Err(EFAULT);
        }
        Ok(UserSlice { addr: self, len })
    }
}

impl From<UserAddr> for u64 {
    fn from(a: UserAddr) -> Self {
        a.0
    }
}

/// A range of user memory that [`UserAddr::slice`] validated. A mapping can still go away before the copy (another
/// thread unmaps it); that is safe, because the copy runs under fault recovery and answers `EFAULT`.
#[derive(Clone, Copy, Debug)]
pub struct UserSlice {
    addr: UserAddr,
    len: usize,
}

impl UserSlice {
    #[must_use]
    pub const fn addr(self) -> UserAddr {
        self.addr
    }

    #[must_use]
    pub const fn len(self) -> usize {
        self.len
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.len == 0
    }

    /// Fill `dst` from this range. `EFAULT` if `dst` is not exactly this long: the length cannot silently disagree.
    pub fn read_into(self, dst: &mut [u8]) -> Result<(), Errno> {
        if dst.len() != self.len {
            return Err(EFAULT);
        }
        copy_from_user_with(dst, self.addr.0, Prefault::No)
    }

    /// Write `src` to this range. `EFAULT` if `src` is not exactly this long.
    pub fn write_from(self, src: &[u8]) -> Result<(), Errno> {
        if src.len() != self.len {
            return Err(EFAULT);
        }
        copy_to_user_with(self.addr.0, src, Prefault::No)
    }
}

/// Copy `src` out to user memory at `dst_user`.
///
/// The length comes from the slice, so it cannot disagree with the kernel-side
/// buffer — the invariant the raw `(dst, src, len)` form left to the caller.
pub fn copy_to_user(dst_user: u64, src: &[u8]) -> Result<(), Errno> {
    copy_to_user_with(dst_user, src, Prefault::Yes)
}

/// [`copy_to_user`] with an explicit prefault choice. See [`Prefault`].
pub fn copy_to_user_with(dst_user: u64, src: &[u8], prefault: Prefault) -> Result<(), Errno> {
    if src.is_empty() {
        return Ok(());
    }
    if !validate_user_range(dst_user, src.len(), prefault) {
        return Err(EFAULT);
    }
    // SAFETY: `dst_user` is validated for `src.len()` bytes above (or explicitly
    // bypassed by a boot test); the kernel side is a slice, so its length is its
    // own. A fault on the user side lands in the recovery trampoline.
    unsafe { copy_to_user_safe(dst_user as *mut u8, src.as_ptr(), src.len()) }
}

/// Copy from user memory at `src_user` into `dst`, filling it exactly.
pub fn copy_from_user(dst: &mut [u8], src_user: u64) -> Result<(), Errno> {
    copy_from_user_with(dst, src_user, Prefault::Yes)
}

/// [`copy_from_user`] with an explicit prefault choice. See [`Prefault`].
pub fn copy_from_user_with(dst: &mut [u8], src_user: u64, prefault: Prefault) -> Result<(), Errno> {
    if dst.is_empty() {
        return Ok(());
    }
    if !validate_user_range(src_user, dst.len(), prefault) {
        return Err(EFAULT);
    }
    // SAFETY: as `copy_to_user_with`, with the roles reversed.
    unsafe { copy_from_user_safe(dst.as_mut_ptr(), src_user as *const u8, dst.len()) }
}

/// The upper-half-kernel range check: [`user_range_ok`], or a boot self-test's
/// `BYPASS_VALIDATION` window (which still refuses a wrapping range).
#[cfg(all(target_os = "none", target_arch = "x86_64"))]
fn upper_half_range_ok(ptr: u64, len: usize) -> bool {
    user_range_ok(ptr, len)
        || (bypassed() && ptr.checked_add(len as u64).is_some())
}

/// Copy from user memory at `src_user` into `dst` with **no page-table walk**: the range check, then the
/// copy, whose fault recovery turns an unmapped page into `Err(EFAULT)`; a lazy page is demand-paged by the
/// kernel's own ring-0 `#PF` path during the copy.
///
/// x86_64 only, because that is where the range check alone is enough: the kernel lives in the upper half,
/// so a range below [`USER_VA_LIMIT`] cannot name kernel memory. (On AArch64 the kernel is identity-mapped
/// low, which is why [`validate_user_range`] also walks the tables.)
#[cfg(all(target_os = "none", target_arch = "x86_64"))]
pub fn copy_from_user_upper_half(dst: &mut [u8], src_user: u64) -> Result<(), Errno> {
    if dst.is_empty() {
        return Ok(());
    }
    if !upper_half_range_ok(src_user, dst.len()) {
        return Err(EFAULT);
    }
    // SAFETY: `dst` is a live exclusive slice; the source is a range in the user half (checked above, so
    // it names no kernel memory), and a fault on it lands in the recovery trampoline.
    unsafe { copy_from_user_safe(dst.as_mut_ptr(), src_user as *const u8, dst.len()) }
}

/// [`copy_from_user_upper_half`] in the other direction.
#[cfg(all(target_os = "none", target_arch = "x86_64"))]
pub fn copy_to_user_upper_half(dst_user: u64, src: &[u8]) -> Result<(), Errno> {
    if src.is_empty() {
        return Ok(());
    }
    if !upper_half_range_ok(dst_user, src.len()) {
        return Err(EFAULT);
    }
    // SAFETY: as `copy_from_user_upper_half`, with the roles swapped: the destination is in the user half,
    // so the write cannot reach kernel memory.
    unsafe { copy_to_user_safe(dst_user as *mut u8, src.as_ptr(), src.len()) }
}

/// Read a single byte from user memory, without validating a range first.
///
/// The one folded-API entry point that deliberately skips `validate_user_range`,
/// and the reason is that its caller has no range to validate: a NUL-terminated
/// string's length is not known until it has been read. Routing each byte through
/// [`copy_from_user`] would page-table-walk **per byte** — 4096 walks for a
/// `PATH_MAX` path. What stands in for the range check is the fault trampoline:
/// an unmapped byte returns `Err(EFAULT)` rather than faulting the kernel, so the
/// walk stops at the first byte the process cannot read.
///
/// The caller still owes the *bound*: it must stop at its own length limit and
/// must not walk past `USER_VA_LIMIT`. That is a liveness obligation (an unbounded
/// loop), not a soundness one, which is why this is safe to call.
///
/// Lives here rather than in `src/syscall/` because this is the crate that owns
/// user-memory access; the syscall layer re-exports it.
fn read_user_byte(ptr: u64) -> Result<u8, Errno> {
    let mut b: u8 = 0;
    // SAFETY: the destination is one byte of a live local. The user side is covered
    // by the recovery trampoline, which turns a fault into `Err` instead of taking
    // the kernel down, so an unmapped or non-user `ptr` is a returned error.
    if unsafe { copy_from_user_safe(&raw mut b, ptr as *const u8, 1) }.is_err() {
        return Err(EFAULT);
    }
    Ok(b)
}

/// A NUL-terminated user string as read by [`read_user_cstr`].
pub struct UserCStr {
    /// The bytes before the NUL (or the first `max_len` bytes when none was found).
    pub bytes: Vec<u8>,
    /// Whether a NUL ended the string within `max_len`.
    pub terminated: bool,
}

/// Read a NUL-terminated string from user memory, at most `max_len` bytes.
///
/// This is the only caller `read_user_byte` was ever meant for, and it is private for that reason: a byte walk has
/// no range to validate up front, so the walk itself must refuse what a range check would. It does, once per page it
/// enters, and **uses the answer** on AArch64. The kernel's RAM is mapped below `USER_VA_LIMIT` in every address space
/// as EL1-only blocks, and the byte read runs at EL1, so it does not fault on them: a discarded validation result let
/// a path argument name a kernel address (`symlinkat(<kernel va>, ..)` then `readlink` read it back). The same hole
/// was open in the rump proxy's `copyinstr`, which walked bytes with no per-page check at all.
///
/// The kernel half of amd64 is above `USER_VA_LIMIT` and SMAP faults a ring-0 read of a supervisor page into the fixup,
/// so the per-page *privilege* walk is aarch64's alone; but the per-page **prefault** is every architecture's. The main
/// amd64 kernel fills a lazy page from the fault the byte read takes, which is why this was once left to the fault; the
/// tokio kernels' ring-0 fault handler fills only zero pages (a file fill reads the filesystem, which a ring-0 fault may
/// already hold), so a path in a lazily mapped `.rodata` was `EFAULT` there (`TAOXICHUAN_SHARED_MAPPINGS_AND_LAZY_IMAGE.md`;
/// tokioprobe's `open("/etc/resolv.conf")`, so its DNS, failed on Taoxichuan and Denver after 9cc41207 narrowed this to
/// aarch64: `docs/archive/TOKIO_KERNEL_GATES_RERUN.md`).
///
/// The null page is refused even under `BYPASS_VALIDATION`: the bypass lets the boot self-tests pass *kernel*
/// buffers, and no kernel buffer lives in page 0. On amd64 page 0 reads as zeros in ring 0, so a waived check turned
/// `openat(AT_FDCWD, NULL)` into `openat(AT_FDCWD, "")` and opened the cwd.
///
/// `max_len` is a kernel-side bound the caller chose; the heap only grows as bytes are actually read.
pub fn read_user_cstr(ptr: u64, max_len: usize) -> Result<UserCStr, Errno> {
    let bypass = bypassed();
    if ptr < 0x1000 || (!bypass && ptr >= USER_VA_LIMIT) {
        return Err(EFAULT);
    }
    let mut bytes = Vec::new();
    let mut len = 0usize;
    while len < max_len {
        let addr = ptr.checked_add(len as u64).ok_or(EFAULT)?;
        if !bypass && addr >= USER_VA_LIMIT {
            return Err(EFAULT);
        }
        // One walk per page the string enters (the first byte, then each page boundary).
        if !bypass
            && (len == 0 || addr.trailing_zeros() >= 12)
            && !validate_user_range(addr, 1, Prefault::Yes)
        {
            return Err(EFAULT);
        }
        let c = read_user_byte(addr)?;
        if c == 0 {
            return Ok(UserCStr { bytes, terminated: true });
        }
        bytes.try_reserve(1).map_err(|_| Errno::new(akuma_primitives::errno::ENOMEM))?;
        bytes.push(c);
        len += 1;
    }
    Ok(UserCStr { bytes, terminated: false })
}

/// Read exactly `len` bytes from user memory into a new `Vec`, refusing a length over `max` before any allocation.
///
/// The one spelling of "a user-chosen length sizes a kernel buffer": the bound is an argument, the allocation is
/// fallible (`try_reserve_exact`, so a heap that cannot supply it is `ENOMEM`, not `handle_alloc_error`, which halts
/// the kernel), and the range is validated before it is copied. `E2BIG` past `max`. Never `vec![0u8; n]` with an `n`
/// userspace chose.
pub fn read_user_vec(src_user: u64, len: usize, max: usize) -> Result<Vec<u8>, Errno> {
    if len > max {
        return Err(Errno::new(akuma_primitives::errno::E2BIG));
    }
    let mut v = Vec::new();
    v.try_reserve_exact(len).map_err(|_| Errno::new(akuma_primitives::errno::ENOMEM))?;
    v.resize(len, 0);
    copy_from_user(&mut v, src_user)?;
    Ok(v)
}

/// Write one ABI value out to user memory. The length is `size_of::<T>()`, which
/// kills the `(&raw const v).cast::<u8>()` + separately-written-size pairing.
///
/// `T: Pod` (integers, arrays, and structs admitted with `akuma_pod::pod!`): no
/// padding, so no uninitialised kernel bytes reach user space.
pub fn write_user_val<T: Pod>(dst_user: u64, val: &T) -> Result<(), Errno> {
    write_user_val_with(dst_user, val, Prefault::Yes)
}

/// [`write_user_val`] with an explicit prefault choice. See [`Prefault`] — the
/// callers that need [`Prefault::No`] are holding a spinlock with IRQs masked.
pub fn write_user_val_with<T: Pod>(
    dst_user: u64,
    val: &T,
    prefault: Prefault,
) -> Result<(), Errno> {
    copy_to_user_with(dst_user, akuma_pod::bytes_of(val), prefault)
}

/// Byte view of a slice of plain ABI values, for copying an *array* out to user
/// memory (`epoll_event[]`, `pollfd[]`, an `fd_set`'s `u64` words).
///
/// Exists so the call site can keep its own length arithmetic — `ready_count *
/// EPOLL_EVENT_SIZE`, `fd_set_bytes` — visible and in bytes, while the pointer cast
/// happens once here instead of at every call site. Slice it before passing it on:
/// `copy_to_user(p, &as_user_bytes(&events)[..n * SIZE])`.
#[must_use]
pub fn as_user_bytes<T: Pod>(vals: &[T]) -> &[u8] {
    akuma_pod::as_bytes(vals)
}

/// Mutable byte view of a slice of plain ABI values, for copying an array in.
///
/// `T: Pod`, as [`read_user_into`]: user bytes land on it verbatim, so every bit
/// pattern must be a valid `T`.
#[must_use]
pub fn as_user_bytes_mut<T: Pod>(vals: &mut [T]) -> &mut [u8] {
    akuma_pod::as_bytes_mut(vals)
}

/// Read one ABI value in from user memory, over an existing `T`.
///
/// Takes `&mut T` rather than returning `T` so no value has to be fabricated from
/// user bytes: the caller's `T` is already valid, and on `Err` it is unmodified
/// only up to the byte the fault hit — check the result before trusting it.
/// `T: Pod`: every bit pattern user space can send must be a valid `T` (a `bool`,
/// an enum or a reference is not).
pub fn read_user_into<T: Pod>(dst: &mut T, src_user: u64) -> Result<(), Errno> {
    read_user_into_with(dst, src_user, Prefault::Yes)
}

/// [`read_user_into`] with an explicit prefault choice.
///
/// [`Prefault::No`] is what a caller inside a spinlock-with-IRQs-masked critical
/// section must pass — `src/syscall/sync.rs`'s futex-word reads and
/// `src/syscall/msgqueue.rs`'s in-hold message copies. Both rely on the range
/// having been prefaulted *before* the lock was taken; the range check itself is a
/// read-only page-table walk and is safe to run under the hold.
pub fn read_user_into_with<T: Pod>(
    dst: &mut T,
    src_user: u64,
    prefault: Prefault,
) -> Result<(), Errno> {
    copy_from_user_with(akuma_pod::bytes_of_mut(dst), src_user, prefault)
}

/// Atomically compare-and-swap the `u32` at user address `uaddr`: if it holds
/// `expected`, store `new`. Returns the value it held either way, so the swap
/// happened exactly when the result equals `expected`.
///
/// Atomic against user-mode atomics on other cores (`ldaxr`/`stlxr` on AArch64,
/// `lock cmpxchg` on x86_64), which is what the futex PI ops need: a lock word
/// that userspace releases with its own `cmpxchg`. A misaligned or unmapped
/// address is `EFAULT`.
///
/// Under a spinlock pass [`Prefault::No`], after making the page present and
/// writable first (a swap of the word with its own value does both, CoW
/// included): the swap itself can then not demand-page or copy.
#[cfg(any(target_arch = "aarch64", target_arch = "x86_64"))]
pub fn cmpxchg_user_u32(uaddr: u64, expected: u32, new: u32, prefault: Prefault) -> Result<u32, Errno> {
    if uaddr & 3 != 0 || !validate_user_range(uaddr, 4, prefault) {
        return Err(EFAULT);
    }
    let mut seen = 0u32;
    #[cfg(target_arch = "aarch64")]
    set_user_copy_fault_handler(__arch_copy_user_fault as *const () as usize as u64);
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
    // SAFETY: `uaddr` is a validated, aligned user word; a fault on it lands in
    // the user-copy trampoline (armed above on AArch64, the fixup range on
    // x86_64) and returns EFAULT. `seen` is a live kernel local.
    let res = unsafe { __arch_user_cmpxchg32(uaddr as *mut u32, expected, new, &raw mut seen) };
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
    #[cfg(target_arch = "aarch64")]
    set_user_copy_fault_handler(0);
    if res == 0 { Ok(seen) } else { Err(Errno::from_raw(res)) }
}

/// Copy from user memory to kernel memory safely.
/// Returns Ok(()) on success, Err(EFAULT) on failure.
///
/// **Raw primitive — prefer [`copy_from_user`].** This checks nothing: it is the
/// copy loop plus the fault trampoline. Every remaining caller is either the safe
/// wrapper above or a path that documents why it validates differently.
#[cfg(target_arch = "aarch64")]
pub unsafe fn copy_from_user_safe(dst: *mut u8, src: *const u8, len: usize) -> Result<(), Errno> {
    set_user_copy_fault_handler(__arch_copy_user_fault as *const () as usize as u64);

    // Ensure compiler doesn't reorder these calls
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);

    // SAFETY: the fault trampoline registered above turns an unmapped user
    // address into EFAULT instead of an EL1 panic; the caller owns the kernel-side
    // length invariant (the safe wrappers take slices so it cannot disagree).
    let res = unsafe { __arch_copy_user_memory(dst, src, len) };

    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);
    set_user_copy_fault_handler(0);

    if res == 0 {
        Ok(())
    } else {
        Err(Errno::from_raw(res))
    }
}

/// x86_64: the same primitive, recovered through the page-fault handler's
/// exception-table check instead of an armed per-thread trampoline.
///
/// Nothing is armed and nothing is disarmed around the copy. `crates/akuma-kernel-amd64/src/idt.rs`
/// decides recovery from the faulting `rip` alone ([`user_copy_fixup`]), so a
/// fault outside `__arch_copy_user_memory` is exactly as fatal as it was before
/// this existed, and a task preempted mid-copy leaves no state for the next
/// task to trip over. The compiler fences keep the copy from being moved across
/// anything the caller sequences around it, matching the AArch64 arm.
#[cfg(target_arch = "x86_64")]
pub unsafe fn copy_from_user_safe(dst: *mut u8, src: *const u8, len: usize) -> Result<(), Errno> {
    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);

    // SAFETY: a fault inside `__arch_copy_user_memory` is redirected by the
    // page-fault handler to `__arch_copy_user_fault`, which returns EFAULT
    // instead of halting; the caller owns the kernel-side length invariant (the
    // safe wrappers take slices so it cannot disagree).
    let res = unsafe { __arch_copy_user_memory(dst, src, len) };

    core::sync::atomic::compiler_fence(core::sync::atomic::Ordering::SeqCst);

    if res == 0 {
        Ok(())
    } else {
        Err(Errno::from_raw(res))
    }
}

/// Every other target: no fault-recovery copy mechanism exists.
///
/// `unimplemented!()`, not a silent `Err(EFAULT)`: a caller reading a fake
/// EFAULT as "the address was bad" instead of "this isn't built yet" would
/// mask every future call site that assumes user-copy already works on this
/// target — the exact failure shape `sgi_scheduler_handler_with_sp`'s own
/// non-AArch64 stub (`akuma-threading`) already avoids for the same reason.
/// x86_64 had this stub until 2026-09-05; `docs/archive/AKUMA_USER_ACCESS_GATE_FIX.md`
/// records the experiment that preceded the real arm above.
#[cfg(not(any(target_arch = "aarch64", target_arch = "x86_64")))]
pub unsafe fn copy_from_user_safe(_dst: *mut u8, _src: *const u8, _len: usize) -> Result<(), Errno> {
    unimplemented!(
        "copy_from_user_safe: no fault-recovery copy exists for this target — \
         see proposals/AKUMA_USER_ACCESS_ARCH_PORTABILITY.md"
    )
}

/// Copy to user memory from kernel memory safely.
/// Returns Ok(()) on success, Err(EFAULT) on failure.
///
/// **Raw primitive — prefer [`copy_to_user`].** Note this is literally the same
/// routine as [`copy_from_user_safe`]: the loop is symmetric, so the direction lives
/// only in the name and swapping the arguments compiles.
pub unsafe fn copy_to_user_safe(dst: *mut u8, src: *const u8, len: usize) -> Result<(), Errno> {
    // One routine serves both directions: the copy loop is symmetric, so this is
    // an argument swap and not a second implementation. Worth stating because it
    // is also what made widening that loop (64/16/8-byte chunks, 2026-08-27) a
    // single edit that sped up user->kernel and kernel->user alike.
    unsafe { copy_from_user_safe(dst, src, len) }
}

/// Differential sweep: does the widened copy loop agree with the byte loop?
///
/// `docs/archive/BUSYBOX_HASH_MISCOMPUTE.md` A/B'd the 2026-08-27 widening as the
/// cause of a silent read corruption, but eyeballing the loop finds no defect and
/// a length/tier bug would corrupt deterministically rather than ~50 % of the
/// time. This settles the question the only way that scales: run **both**
/// routines over the cross-product of source alignment, destination alignment and
/// length, on KERNEL memory only, and compare every byte.
///
/// Kernel memory on purpose. It takes user pages, page faults, the prefault path
/// and the emulator's user-page handling entirely out of the picture, so:
///
///   * mismatches here  => the asm itself is wrong, and this names the exact
///     (src_align, dst_align, len) that breaks it;
///   * no mismatches    => the asm is correct in isolation and the corruption
///     lives in its interaction with user pages — which is where to look next.
///
/// Returns `(cases_checked, mismatches, first_bad_key)`, where the key packs
/// `src_align << 32 | dst_align << 16 | len` for the first disagreement.
#[cfg(all(target_os = "none", any(target_arch = "aarch64", target_arch = "x86_64")))]
#[must_use]
pub fn copy_loop_differential_sweep() -> (u32, u32, u64) {
    const BUF: usize = 8192;
    // Static, not heap: this runs from a boot test and must not depend on the
    // allocator being healthy.
    static mut SRC: [u8; BUF] = [0; BUF];
    static mut GOT_WIDE: [u8; BUF] = [0; BUF];
    static mut GOT_BYTE: [u8; BUF] = [0; BUF];

    // SAFETY: single-threaded boot-test context; these are private to this fn.
    let (src, wide, byte) = unsafe {
        (
            &mut *core::ptr::addr_of_mut!(SRC),
            &mut *core::ptr::addr_of_mut!(GOT_WIDE),
            &mut *core::ptr::addr_of_mut!(GOT_BYTE),
        )
    };
    for (i, b) in src.iter_mut().enumerate() {
        *b = (i as u8).wrapping_mul(31).wrapping_add(7);
    }

    let mut checked = 0u32;
    let mut bad = 0u32;
    let mut first_bad = 0u64;

    // Alignments 0..=71 cover every byte offset within a 64-byte group, plus a
    // little past it so a group can start mid-way through the next one.
    //
    // Lengths are chosen so that every tier boundary and every tail remainder is
    // hit exactly. The widened loop is `64-byte groups -> 16-byte pairs -> one
    // 8-byte -> byte tail`, so what matters is which tiers a length activates and
    // what it leaves over for the next one:
    const LENS: [usize; 22] = [
        1,    // byte tail only, minimum non-empty copy
        2,    // byte tail, more than one iteration of it
        7,    // byte tail at its maximum (8 would promote to the 8-byte tier)
        8,    // the 8-byte tier exactly, nothing left over
        9,    // 8-byte tier + 1 byte of tail
        15,   // 8-byte tier + 7 bytes of tail: the largest pre-16 case
        16,   // one 16-byte pair exactly, no tail
        17,   // one 16-byte pair + 1 byte
        23,   // one pair + 7 bytes: pair tier then the full byte tail
        31,   // one pair + 8 + 7: every sub-64 tier active at once
        32,   // two 16-byte pairs exactly
        63,   // the largest length that never enters the 64-byte tier
        64,   // one 64-byte group exactly — the first length that does
        65,   // one group + 1 byte, i.e. group then straight to the byte tail
        79,   // one group + 15: group, then 8-byte tier, then tail
        80,   // one group + one pair exactly
        127,  // one group + 63: group then every lower tier
        128,  // two groups exactly
        129,  // two groups + 1
        1023, // 15 groups + 63: long run, then every tier drains
        1024, // 16 groups exactly, a page-quarter, all tiers idle after
        4097, // one page + 1 byte: the smallest length whose copy must cross a
              // page boundary, which is where a straddling `stp` would land
    ];
    let mut sa = 0usize;
    while sa <= 71 {
        let mut da = 0usize;
        while da <= 71 {
            for &len in &LENS {
                if sa + len >= BUF || da + len >= BUF {
                    continue;
                }
                wide[da..da + len].fill(0xA5);
                byte[da..da + len].fill(0xA5);
                // SAFETY: both ranges are in bounds of their static buffers, and
                // kernel memory never faults, so the trampoline is not needed.
                unsafe {
                    let _ = __arch_copy_user_memory(
                        wide.as_mut_ptr().add(da), src.as_ptr().add(sa), len);
                    let _ = __arch_copy_user_memory_bytes(
                        byte.as_mut_ptr().add(da), src.as_ptr().add(sa), len);
                }
                checked += 1;
                if wide[da..da + len] != byte[da..da + len]
                    || wide[da..da + len] != src[sa..sa + len]
                {
                    if bad == 0 {
                        first_bad = ((sa as u64) << 32) | ((da as u64) << 16) | len as u64;
                    }
                    bad += 1;
                }
            }
            da += 1;
        }
        sa += 1;
    }
    (checked, bad, first_bad)
}

#[cfg(test)]
mod tests {
    use super::*;

    // Only `user_range_ok` is host-testable: everything else here either reads
    // TTBR0, allocates frames or runs the copy asm. That is also where the bugs of
    // this shape live — an off-by-one on the limit, a missed overflow — so the
    // split is the point, not a compromise. See §6.1 of
    // `docs/archive/TRIM_FAT_EMBARASSING_DUPLICATIONS.md`.

    // `BYPASS_VALIDATION` is the exception to the note above: it reads no TTBR0 and
    // touches no frames, and its nesting contract is exactly what went wrong when
    // the AP-bit check (§7 of `USER_COPY_FOLD.md`) made a leaked window observable.
    // `current_tid()` is 0 on the host, so these pin the guard's save/restore rather
    // than the per-thread indexing — which is the half that was hand-written and got
    // it wrong.

    /// One test, not two: `current_tid()` is 0 on the host, so every host test
    /// shares slot 0 and two of these running on cargo's test threads would race
    /// each other on the very state they assert about.
    #[test]
    #[cfg(kernel_tests)]
    fn bypass_guard_restores_and_nests() {
        assert!(!BYPASS_VALIDATION.load(Ordering::Acquire), "must start off");

        let outer = BypassValidationGuard::new();
        assert!(BYPASS_VALIDATION.load(Ordering::Acquire));
        {
            // The failure this rules out: an inner window closing the outer one,
            // which is precisely what a global flag did across *threads* in
            // `test_futex_wake_one_of_two`.
            let _inner = BypassValidationGuard::new();
            assert!(BYPASS_VALIDATION.load(Ordering::Acquire));
        }
        assert!(
            BYPASS_VALIDATION.load(Ordering::Acquire),
            "the inner guard's drop must not close the outer window"
        );

        drop(outer);
        assert!(
            !BYPASS_VALIDATION.load(Ordering::Acquire),
            "the outermost guard restores what it found, rather than forcing a value"
        );
    }

    #[test]
    fn rejects_the_null_page() {
        assert!(!user_range_ok(0, 1));
        assert!(!user_range_ok(0xFFF, 1));
        assert!(user_range_ok(0x1000, 1));
    }

    #[test]
    fn rejects_a_wrapping_length() {
        // The check exists because `ptr + len` on the raw form would wrap to a
        // small number and pass a naive `end <= limit` test.
        assert!(!user_range_ok(u64::MAX - 4, 16));
        assert!(!user_range_ok(0x1000, usize::MAX));
    }

    #[test]
    fn the_limit_is_the_48_bit_boundary_inclusive() {
        assert!(user_range_ok(USER_VA_LIMIT - 8, 8));
        assert!(!user_range_ok(USER_VA_LIMIT - 8, 9));
        // A TTBR1 (kernel-half) address is past the limit by construction.
        assert!(!user_range_ok(0xFFFF_0000_0000_0000, 1));
    }

    #[test]
    fn go_high_arena_addresses_are_valid() {
        // 0x203e000000 ~= 130 GB: a real goroutine-stack address. Any smaller cap
        // than the 48-bit limit rejects these, which is why the limit is what it is.
        assert!(user_range_ok(0x0000_0020_3e00_0000, 4096));
    }

    #[test]
    fn validating_a_zero_length_range_never_fails() {
        // Rust's empty-slice pointer, the null page, the last user address: nothing is touched.
        for ptr in [1, 0, 0xFFF, USER_VA_LIMIT, u64::MAX] {
            assert!(validate_user_range(ptr, 0, Prefault::No), "ptr {ptr:#x}");
        }
        assert!(!validate_user_range(1, 1, Prefault::No), "one byte at address 1 is still refused");
    }

    #[test]
    fn a_zero_length_range_is_judged_on_its_pointer_alone() {
        assert!(user_range_ok(0x1000, 0));
        assert!(!user_range_ok(0, 0));
        assert!(user_range_ok(USER_VA_LIMIT, 0));
    }

    #[test]
    fn a_cstr_chunk_never_crosses_a_page() {
        // At the start of a page: bounded by the buffer or the page, not past it.
        assert_eq!(cstr_chunk_len(0x2000, 10_000, 256), 256);
        assert_eq!(cstr_chunk_len(0x2000, 10_000, 8192), 4096);
        // Four bytes from the end of a page: exactly four, whatever else is wanted.
        assert_eq!(cstr_chunk_len(0x2ffc, 100, 256), 4);
        assert_eq!(cstr_chunk_len(0x2fff, 100, 256), 1);
        // Every offset in a page: the chunk ends at or before the page end.
        for off in 0..4096u64 {
            let at = 0x7000 + off;
            let n = cstr_chunk_len(at, usize::MAX, usize::MAX);
            assert!(n >= 1 && (at & 0xfff) as usize + n <= 4096, "off {off}: chunk {n}");
        }
    }

    #[test]
    fn a_cstr_chunk_respects_what_the_caller_still_wants() {
        assert_eq!(cstr_chunk_len(0x2000, 7, 256), 7);
        assert_eq!(cstr_chunk_len(0x2000, 0, 256), 0, "nothing wanted, nothing read");
        assert_eq!(cstr_chunk_len(0x2000, 100, 0), 0, "no buffer, nothing read");
        // Progress: a non-zero request always makes a non-zero chunk.
        assert!(cstr_chunk_len(0x2fff, 1, 1) == 1);
    }
}
