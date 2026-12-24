//! A virtual processor of the API VM: its state (a VMCB, the registers `VMRUN` does not carry, the
//! VMM's CPUID table, its FPU image), the marshalling of the `SET_*`/`GET_*` ioctls onto it, and
//! `KVM_RUN`: the world switch in the calling VMM thread's syscall, with in-kernel PIT/PIC/LAPIC
//! and every other port and MMIO access returned to the VMM through the run page
//! ([`akuma_kvm_abi::runpage`]) and completed at the next `RUN`.

use akuma_kvm_abi::fdargs::{Ioeventfd, Irqfd};
use akuma_kvm_abi::runpage::{self, Exit};
use akuma_kvm_abi::slots::Table;
use akuma_kvm_abi::state::{
    CPUID_ENTRY_LEN, CpuidEntry, Dtable, FPU_LEN, MSR_ENTRY_LEN, MsrEntry, Regs, Segment, Sregs,
};
use akuma_svm_amd64 as svm;
use akuma_svm_amd64::{ExitCode, Seg, SegAttr, Vmcb, ctrl, eventinj, exitinfo, mmio, save, tables};
use alloc::boxed::Box;
use core::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use alloc::vec::Vec;
use spinning_top::Spinlock;

use super::platform::{Offer, Platform, Source};
use akuma_kernel_amd64::drivers::services::errno;
use crate::linux::{Guest, GuestRegs, INTR0_BASE, get_reg, init_vmcb, set_reg};
use akuma_svm_switch_amd64::{Asid, Guest as SvmGuest, HostState, Npt};
use alloc::sync::Arc;
use crate::{enable_on_core, next_rip};
use akuma_kernel_amd64::drivers::services::phys::FreshFrame;
use akuma_kernel_amd64::drivers::services::sched::FxArea;

pub(super) const MAX_CPUID: usize = 96;
/// The run mapping is two pages: the structure, then room for the coalesced-MMIO ring.
pub(super) const RUN_PAGES: usize = 2;

/// The VMM's eventfd registrations, copied at the start of a `RUN` (so the exit loop holds no VM lock).
#[derive(Clone, Copy)]
pub(super) struct Events {
    io: [Option<(Ioeventfd, u32)>; super::MAX_IOEVENTFDS],
    irq: [Option<(Irqfd, u32)>; super::MAX_IRQFDS],
}

impl Events {
    pub(super) const EMPTY: Self = Self { io: [None; super::MAX_IOEVENTFDS], irq: [None; super::MAX_IRQFDS] };

    /// Copy the VM's registrations in place (no large temporary on the kernel stack).
    pub(super) fn refresh(
        &mut self,
        io: &[Option<(Ioeventfd, u32)>; super::MAX_IOEVENTFDS],
        irq: &[Option<(Irqfd, u32)>; super::MAX_IRQFDS],
    ) {
        self.io.copy_from_slice(io);
        self.irq.copy_from_slice(irq);
    }

    /// Does a store of `size` bytes of `val` to `addr` (a port when `pio`) ring a registered
    /// doorbell? If so, signal it.
    fn doorbell(&self, pio: bool, addr: u64, size: u8, val: u64) -> bool {
        let Some((_, id)) = self.io.iter().flatten().find(|(e, _)| e.matches(pio, addr, u32::from(size), val)) else {
            return false;
        };
        let _ = akuma_syscalls_glue::eventfd::eventfd_write(*id, 1);
        note("doorbell", addr, DOORBELLS.fetch_add(1, core::sync::atomic::Ordering::Relaxed));
        true
    }

    /// Raise the GSI of every interrupt eventfd that was signalled: through the routing table (an
    /// MSI on a split platform), else 8259 pin `gsi` (`gsi` < 16, a legacy platform's default).
    fn poll_irqs(&self, plat: &Spinlock<Option<Platform>>) {
        for (irqfd, id) in self.irq.iter().flatten() {
            if akuma_syscalls_glue::eventfd::eventfd_read(*id).is_ok() {
                note("irqfd gsi", u64::from(irqfd.gsi), IRQS.fetch_add(1, core::sync::atomic::Ordering::Relaxed));
                with_plat(plat, |p| p.set_gsi(irqfd.gsi, true));
            }
        }
    }
}

static DOORBELLS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);
static IRQS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Log the first few of an event kind (the `kvmapi` census instrument).
fn note(what: &str, v: u64, n: u32) {
    if n < 12 {
        akuma_kernel_amd64::drivers::services::serial::puts("[kvmapi] ");
        akuma_kernel_amd64::drivers::services::serial::puts(what);
        akuma_kernel_amd64::drivers::services::serial::puts(" 0x");
        akuma_kernel_amd64::drivers::services::serial::put_hexn(v, 8);
        akuma_kernel_amd64::drivers::services::serial::puts(" #");
        akuma_kernel_amd64::drivers::services::serial::put_dec(u64::from(n));
        akuma_kernel_amd64::drivers::services::serial::puts("\n");
    }
}

/// What the VMM owes the guest from the exit that returned to it.
#[derive(Clone, Copy)]
enum Pending {
    None,
    /// An `IN`: the value in the run page goes into `RAX` (width `size`), then `RIP` moves to `next`.
    IoIn { size: u8, next: u64 },
    /// An `INS`: copy what the VMM left into guest memory, then step the registers.
    StringIn(StringOp),
    /// An MMIO load or compare: apply the decoded access with the value in the run page.
    Mmio(mmio::Access),
}

pub(super) struct Vcpu {
    id: usize,
    /// The VMCB, the ASID and (from the first `RUN`) the VM's nested page table.
    vmcb: SvmGuest,
    host: HostState,
    /// The run mapping's frames (the VMM maps them; the kernel writes exits through the physmap).
    pub(super) run: [FreshFrame; RUN_PAGES],
    regs: GuestRegs,
    /// The big state lives on the heap, allocated once at `CREATE_VCPU`: a 32 KiB kernel stack cannot
    /// afford to carry (and copy) several kilobytes of it through `RUN`.
    cpuid: Box<[CpuidEntry; MAX_CPUID]>,
    n_cpuid: usize,
    /// `[GUEST_FPU]` is the guest's FP registers while it is not running, `[HOST_FPU]`
    /// the host thread's while it is: up to 2,688 bytes each with AVX-512 on.
    fpu: Box<[FxArea; 2]>,
    /// Taken out for the duration of a `RUN` (so the exit loop can borrow it beside the rest of `self`).
    events: Option<Box<[Events; 1]>>,
    pending: Pending,
    /// The vector a split platform's VMM gave with `INTERRUPT` (its 8259's output), until the guest takes it.
    extint: Option<u8>,
    mp_state: u32,
    xcr0: u64,
    /// `DR0-3` as the VMM set them (the guest's own accesses reach the hardware registers).
    db: [u64; 4],
    /// `ONE_REG` values by id, as set; an id never set reads zero.
    one_regs: [(u64, u64); 8],
    mce: u64,
    /// The memory layout generation this vCPU's table and slot copy are from.
    pub(super) layout_gen: u64,
    /// The memslots as of `layout_gen`, for the kernel's own reads and writes of guest memory
    /// (the nested page table the VMCB holds is built from the same generation).
    pub(super) slots: Table,
}

/// An `INS`/`OUTS` this exit moves: `count` elements of `size` bytes, the first at guest-physical
/// `gpa`, each `step` bytes after the last (one guest page holds them all); after it the index
/// register, `rcx` and (when `done`) `rip` take these values.
#[derive(Clone, Copy)]
pub(super) struct StringOp {
    size: u8,
    count: u32,
    gpa: u64,
    step: i64,
    index_after: u64,
    rcx_after: u64,
    next_rip: Option<u64>,
}

/// A fallible one-time heap allocation of `n` copies of `v` as a fixed-size array.
const GUEST_FPU: usize = 0;
const HOST_FPU: usize = 1;

/// The two FP areas, each reset in place on the heap: building one by value would put
/// its 2,688 bytes on the `CREATE_VCPU` stack first.
fn heap_fpu() -> Option<Box<[FxArea; 2]>> {
    let mut vec = Vec::new();
    vec.try_reserve_exact(2).ok()?;
    vec.resize_with(2, FxArea::zeroed);
    let mut fpu: Box<[FxArea; 2]> = vec.into_boxed_slice().try_into().ok()?;
    fpu.iter_mut().for_each(FxArea::reset);
    Some(fpu)
}

fn heap_array<T: Clone, const N: usize>(v: T) -> Option<Box<[T; N]>> {
    let mut vec = Vec::new();
    vec.try_reserve_exact(N).ok()?;
    vec.resize(N, v);
    vec.into_boxed_slice().try_into().ok()
}

impl Vcpu {
    pub(super) fn new(id: usize) -> Option<Self> {
        let mut vmcb = SvmGuest::new(Asid::alloc()?)?;
        let host = HostState::alloc()?;
        let run = [FreshFrame::alloc_zeroed()?, FreshFrame::alloc_zeroed()?];
        init_vmcb(vmcb.page_mut(), Guest::Akuma);
        Some(Self {
            id,
            vmcb,
            host,
            run,
            regs: GuestRegs::default(),
            cpuid: heap_array(CpuidEntry::default())?,
            n_cpuid: 0,
            fpu: heap_fpu()?,
            events: Some(heap_array(Events::EMPTY)?),
            pending: Pending::None,
            extint: None,
            mp_state: akuma_kvm_abi::state::MP_STATE_RUNNABLE,
            xcr0: 1,
            db: [0; 4],
            one_regs: [(0, 0); 8],
            mce: 0,
            layout_gen: u64::MAX,
            slots: Table::new(),
        })
        .map(|mut vc: Self| {
            vc.reset_state();
            vc
        })
    }

    /// The architectural state after RESET (APM vol 2 §14.1.3): real mode, `CS` 0xF000 with base
    /// 0xFFFF0000 and `RIP` 0xFFF0 (the first fetch is 0xFFFFFFF0), the other segments at 0,
    /// the descriptor tables at limit 0xFFFF. A VMM states its own start, as QEMU and Firecracker
    /// do; this is what one that reads first sees.
    fn reset_state(&mut self) {
        let mut v = self.vmcb();
        v.set_seg(save::CS, Seg { selector: 0xF000, attr: SegAttr(0x9B), limit: 0xFFFF, base: 0xFFFF_0000 });
        for seg in [save::DS, save::ES, save::FS, save::GS, save::SS] {
            v.set_seg(seg, Seg { selector: 0, attr: SegAttr(0x93), limit: 0xFFFF, base: 0 });
        }
        v.set_seg(save::GDTR, Seg { selector: 0, attr: SegAttr(0), limit: 0xFFFF, base: 0 });
        v.set_seg(save::IDTR, Seg { selector: 0, attr: SegAttr(0), limit: 0xFFFF, base: 0 });
        v.set_seg(save::LDTR, Seg { selector: 0, attr: SegAttr(0x82), limit: 0xFFFF, base: 0 });
        v.set_seg(save::TR, Seg { selector: 0, attr: SegAttr(0x8B), limit: 0xFFFF, base: 0 });
        v.set_cr0(0x6000_0010);
        v.set_cr3(0);
        v.set_cr4(0);
        v.set_efer(svm::msr::EFER_SVME);
        v.set_rflags(2);
        v.set_rip(0xFFF0);
        v.set_rsp(0);
        v.set_rax(0);
        v.set_cpl(0);
    }

    fn vmcb(&mut self) -> Vmcb<'_> {
        self.vmcb.vmcb()
    }

    /// Copy the VM's eventfd registrations in (before a `RUN`).
    pub(super) fn refresh_events(
        &mut self,
        io: &[Option<(Ioeventfd, u32)>; super::MAX_IOEVENTFDS],
        irq: &[Option<(Irqfd, u32)>; super::MAX_IRQFDS],
    ) {
        if let Some(e) = self.events.as_mut() {
            e[0].refresh(io, irq);
        }
    }

    // ----- state in -----

    pub(super) fn set_regs(&mut self, r: &Regs) {
        self.regs = GuestRegs {
            rbx: r.rbx,
            rcx: r.rcx,
            rdx: r.rdx,
            rsi: r.rsi,
            rdi: r.rdi,
            rbp: r.rbp,
            r8: r.r8,
            r9: r.r9,
            r10: r.r10,
            r11: r.r11,
            r12: r.r12,
            r13: r.r13,
            r14: r.r14,
            r15: r.r15,
        };
        let mut v = self.vmcb();
        v.set_rax(r.rax);
        v.set_rsp(r.rsp);
        v.set_rip(r.rip);
        v.set_rflags(r.rflags | 2);
    }

    pub(super) fn set_sregs(&mut self, s: &Sregs, plat: &mut Platform) {
        let id = self.id;
        let mut v = self.vmcb();
        let seg = |x: &Segment| Seg { selector: x.selector, attr: SegAttr(x.vmcb_attrib()), limit: x.limit, base: x.base };
        v.set_seg(save::CS, seg(&s.cs));
        v.set_seg(save::DS, seg(&s.ds));
        v.set_seg(save::ES, seg(&s.es));
        v.set_seg(save::FS, seg(&s.fs));
        v.set_seg(save::GS, seg(&s.gs));
        v.set_seg(save::SS, seg(&s.ss));
        v.set_seg(save::TR, seg(&s.tr));
        v.set_seg(save::LDTR, seg(&s.ldt));
        let table = |d: &Dtable| Seg { selector: 0, attr: SegAttr(0), limit: u32::from(d.limit), base: d.base };
        v.set_seg(save::GDTR, table(&s.gdt));
        v.set_seg(save::IDTR, table(&s.idt));
        v.set_cr0(s.cr0);
        v.set_cr3(s.cr3);
        v.set_cr4(s.cr4);
        v.set_save64(save::CR2, s.cr2);
        v.set_efer(s.efer | svm::msr::EFER_SVME);
        v.set_cpl(s.ss.dpl);
        if s.apic_base != 0 {
            plat.set_apic_base(id, s.apic_base);
        }
    }

    pub(super) fn get_sregs(&mut self, plat: &Platform) -> Sregs {
        let apic_base = plat.apic_base(self.id);
        let v = self.vmcb();
        let seg = |off: usize| {
            let s = v.seg(off);
            Segment::from_vmcb(s.base, s.limit, s.selector, s.attr.0)
        };
        let table = |off: usize| {
            let s = v.seg(off);
            Dtable { base: s.base, limit: s.limit as u16 }
        };
        Sregs {
            cs: seg(save::CS),
            ds: seg(save::DS),
            es: seg(save::ES),
            fs: seg(save::FS),
            gs: seg(save::GS),
            ss: seg(save::SS),
            tr: seg(save::TR),
            ldt: seg(save::LDTR),
            gdt: table(save::GDTR),
            idt: table(save::IDTR),
            cr0: v.cr0(),
            cr2: v.save64(save::CR2),
            cr3: v.cr3(),
            cr4: v.cr4(),
            cr8: 0,
            efer: v.efer() & !svm::msr::EFER_SVME,
            apic_base,
            interrupt_bitmap: [0; 4],
        }
    }

    /// `SET_CPUID2`: the VMM's table, kept for the guest's CPUID exits. `false`: more entries than fit.
    pub(super) fn set_cpuid(&mut self, entries: &[u8], n: usize) -> bool {
        if n > MAX_CPUID {
            return false;
        }
        for i in 0..n {
            let Some(e) = CpuidEntry::parse(&entries[i * CPUID_ENTRY_LEN..]) else { return false };
            self.cpuid[i] = e;
        }
        self.n_cpuid = n;
        true
    }

    /// `SET_MSRS`: how many of `n` entries (at `entries`) were taken.
    pub(super) fn set_msrs(&mut self, entries: &[u8], n: usize, plat: &mut Platform) -> usize {
        let id = self.id;
        let mut v = self.vmcb();
        let mut done = 0;
        for i in 0..n {
            let Some(e) = MsrEntry::parse(&entries[i * MSR_ENTRY_LEN..]) else { break };
            if !plat.wrmsr(id, &mut v, e.index, e.data) {
                break;
            }
            done += 1;
        }
        done
    }

    /// `GET_MSRS`: fill each entry's value in place.
    pub(super) fn get_msrs(&mut self, entries: &mut [u8], n: usize, plat: &Platform) {
        let id = self.id;
        let v = self.vmcb();
        for i in 0..n {
            let at = i * MSR_ENTRY_LEN;
            let Some(mut e) = MsrEntry::parse(&entries[at..]) else { break };
            e.data = plat.rdmsr(id, &v, e.index);
            let mut out = [0u8; MSR_ENTRY_LEN];
            e.encode(&mut out);
            entries[at..at + MSR_ENTRY_LEN].copy_from_slice(&out);
        }
    }

    pub(super) fn set_fpu(&mut self, arg: &[u8; FPU_LEN]) {
        let mut legacy = [0u8; 512];
        akuma_kvm_abi::state::fpu_to_fxsave(arg, &mut legacy);
        self.fpu[GUEST_FPU].reset();
        self.fpu[GUEST_FPU].legacy_mut().copy_from_slice(&legacy);
        self.fpu[GUEST_FPU].sanitize();
    }

    /// Enter with `npt` and see guest memory through `slots` from now on (the layout of generation `generation`).
    pub(super) fn set_layout(&mut self, npt: Arc<Npt>, generation: u64, slots: &Table) {
        if !self.vmcb.npt().is_some_and(|n| Arc::ptr_eq(n, &npt)) {
            self.vmcb.set_npt(npt);
        }
        self.layout_gen = generation;
        self.slots = *slots;
    }

    pub(super) fn get_regs(&mut self) -> Regs {
        let g = self.regs;
        let v = self.vmcb();
        Regs {
            rax: v.rax(),
            rbx: g.rbx,
            rcx: g.rcx,
            rdx: g.rdx,
            rsi: g.rsi,
            rdi: g.rdi,
            rsp: v.rsp(),
            rbp: g.rbp,
            r8: g.r8,
            r9: g.r9,
            r10: g.r10,
            r11: g.r11,
            r12: g.r12,
            r13: g.r13,
            r14: g.r14,
            r15: g.r15,
            rip: v.rip(),
            rflags: v.rflags(),
        }
    }

    /// `GET_XSAVE`: the guest's FPU/SSE state as an `XSAVE` image (x87 and SSE only).
    pub(super) fn get_xsave(&self, out: &mut [u8; akuma_kvm_abi::state::XSAVE_HEAD]) {
        let mut legacy = [0u8; 512];
        legacy.copy_from_slice(&self.fpu[GUEST_FPU].bytes()[..512]);
        akuma_kvm_abi::state::xsave_from_fxsave(&legacy, out);
    }

    pub(super) fn set_xsave(&mut self, img: &[u8; akuma_kvm_abi::state::XSAVE_HEAD]) {
        let mut legacy = [0u8; 512];
        akuma_kvm_abi::state::fxsave_from_xsave(img, &mut legacy);
        self.fpu[GUEST_FPU].reset();
        self.fpu[GUEST_FPU].legacy_mut().copy_from_slice(&legacy);
        self.fpu[GUEST_FPU].sanitize();
    }

    pub(super) const fn xcr0(&self) -> u64 {
        self.xcr0
    }

    /// `SET_XCRS`: only x87 (bit 0) and SSE (bit 1) can be on, x87 always (the guest has no `XSAVE`).
    pub(super) fn set_xcr0(&mut self, v: u64) -> bool {
        if v & 1 == 0 || v & !3 != 0 {
            return false;
        }
        self.xcr0 = v;
        true
    }

    pub(super) fn get_debugregs(&mut self) -> akuma_kvm_abi::state::Debugregs {
        let db = self.db;
        let v = self.vmcb();
        akuma_kvm_abi::state::Debugregs { db, dr6: v.dr6(), dr7: v.dr7() }
    }

    pub(super) fn set_debugregs(&mut self, d: &akuma_kvm_abi::state::Debugregs) {
        self.db = d.db;
        let mut v = self.vmcb();
        v.set_save64(save::DR6, d.dr6);
        v.set_save64(save::DR7, d.dr7);
    }

    pub(super) const fn mp_state(&self) -> u32 {
        self.mp_state
    }

    pub(super) fn set_mp_state(&mut self, s: u32) {
        self.mp_state = s;
    }

    pub(super) fn set_mce(&mut self, cap: u64) {
        self.mce = cap;
    }

    pub(super) fn one_reg(&self, id: u64) -> u64 {
        self.one_regs.iter().find(|r| r.0 == id).map_or(0, |r| r.1)
    }

    pub(super) fn set_one_reg(&mut self, id: u64, val: u64) -> bool {
        if let Some(r) = self.one_regs.iter_mut().find(|r| r.0 == id) {
            r.1 = val;
            return true;
        }
        match self.one_regs.iter_mut().find(|r| r.0 == 0) {
            Some(r) => {
                *r = (id, val);
                true
            }
            None => false,
        }
    }

    /// `INTERRUPT`: the VMM's 8259 has `vector` for the guest (QEMU gives it only when the run
    /// page said the guest is ready). One is held; a second replaces it.
    pub(super) fn interrupt(&mut self, vector: u8) {
        self.extint = Some(vector);
    }

    /// What the run page tells the VMM about interrupts on the way out of `RUN`.
    pub(super) fn publish_interrupt_state(&mut self) {
        let (iflag, shadow) = {
            let v = self.vmcb();
            (v.rflags() & (1 << 9) != 0, v.interrupt_shadow())
        };
        let ready = iflag && !shadow && self.extint.is_none() && self.vmcb().v_intr() & ctrl::V_IRQ == 0;
        runpage::set_interrupt_state(self.page(), ready, iflag);
    }

    // ----- the run page -----

    fn page(&mut self) -> &mut [u8; runpage::PAGE] {
        self.run[0].bytes_mut()
    }

    fn cpuid_lookup(&self, leaf: u32, sub: u32) -> [u32; 4] {
        for e in &self.cpuid[..self.n_cpuid] {
            if e.function == leaf && (e.index == sub || e.flags & 1 == 0) {
                return [e.eax, e.ebx, e.ecx, e.edx];
            }
        }
        [0; 4]
    }
}

/// Guest memory as the slot table sees it, for the guest's page walks and instruction fetches.
struct SlotMem<'a>(&'a Table);

impl SlotMem<'_> {
    fn read(&self, gpa: u64, dst: &mut [u8]) -> bool {
        self.0
            .slice_offset(gpa)
            .is_some_and(|pa| akuma_mmu::copy_from_phys(pa as usize, dst))
    }

    fn write(&self, gpa: u64, src: &[u8]) -> bool {
        self.0
            .slice_offset(gpa)
            .is_some_and(|pa| akuma_mmu::copy_to_phys(pa as usize, src))
    }
}

impl tables::PageSource for SlotMem<'_> {
    fn read(&self, table_pa: u64, off: usize) -> u64 {
        let mut b = [0u8; 8];
        if self.read(table_pa + off as u64, &mut b) { u64::from_le_bytes(b) } else { 0 }
    }
}

/// The 16 bytes at the guest's `rip` (through `CS`'s base outside 64-bit mode).
fn guest_code(mem: &SlotMem<'_>, v: &Vmcb<'_>, rip: u64) -> Option<[u8; 16]> {
    let cs = v.seg(save::CS);
    let long64 = v.efer() & svm::msr::EFER_LMA != 0 && cs.attr.0 & (1 << 9) != 0;
    let lin = if long64 { rip } else { cs.base.wrapping_add(rip & 0xFFFF_FFFF) };
    let gpa = linear_to_gpa(mem, v, lin)?;
    let mut code = [0u8; 16];
    mem.read(gpa, &mut code).then_some(code)
}

/// The BKL released for as long as the value lives (a guest entry can last a whole quantum).
struct Unlocked;

impl Unlocked {
    fn new() -> Self {
        akuma_bkl::bkl::dropped_window_open();
        Self
    }
}

impl Drop for Unlocked {
    fn drop(&mut self) {
        akuma_bkl::bkl::dropped_window_close();
    }
}

/// The running thread pinned to its core for the duration (the core's `EFER.SVME` and host save area
/// are per-core state), unpinned again on every path out.
struct Pinned;

impl Drop for Pinned {
    fn drop(&mut self) {
        akuma_kernel_amd64::drivers::services::sched::unpin_current();
    }
}

/// A signal the thread may take is waiting: `RUN` returns `EINTR`, as a blocked syscall does.
fn signal_pending() -> bool {
    let tid = akuma_threading::current_thread_id();
    akuma_threading::pending_signals_raw(tid) & !akuma_threading::thread_signal_mask() != 0
}

/// The guest-physical `QUANTUM_US` an entry may last when nothing else bounds it.
const QUANTUM_US: u64 = 5_000;

/// `KVM_RUN`. 0 when the VMM has something to do (the run page says what), `EINTR` for a signal.
pub(super) fn run(vc: &mut Vcpu, plat: &Spinlock<Option<Platform>>) -> u64 {
    let Some(ev) = vc.events.take() else { return errno::EBUSY };
    let r = run_pinned(vc, plat, &ev[0]);
    vc.events = Some(ev);
    vc.publish_interrupt_state();
    let id = vc.id;
    let now = svm::lapic::bus_ticks_from_us(akuma_kernel_amd64::drivers::services::net::uptime_us());
    let (tpr, base) = with_plat(plat, |p| (p.lapic(id).read(0x80, now), p.apic_base(id)));
    runpage::set_apic_state(vc.page(), u64::from(tpr >> 4), base);
    r
}

/// The core vCPU `id` belongs on: its thread's affinity mask (what `taskset` or herd's `cpus =`
/// set on the VMM) against `kvmcores=` (every online core when absent), vCPU `i` on the `i`-th
/// candidate. `None` (stay where the thread is) when neither a mask nor `kvmcores=` says anything.
static PLACED_TRACED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

fn placed_core(id: usize) -> Option<usize> {
    let wanted = akuma_kernel_amd64::drivers::services::sched::affinity_of(akuma_exec::threading::current_thread_id());
    let kvm = crate::vm_cores();
    if wanted == 0 && kvm == 1 {
        return None;
    }
    let online = akuma_kernel_amd64::drivers::services::smp::online_cpus();
    let allowed = if kvm == 1 { akuma_affinity::online_mask(online) } else { kvm };
    let placed = akuma_vm_spec::cores::place(wanted, allowed, |c| (c as usize) < online, id + 1)?;
    Some(usize::from(*placed.get(id.min(akuma_vm_spec::cores::MAX_PLACED - 1))?))
}

fn run_pinned(vc: &mut Vcpu, plat: &Spinlock<Option<Platform>>, ev: &Events) -> u64 {
    // The core must have SVM on and the thread must stay on it.
    let mut me = placed_core(vc.id).unwrap_or_else(akuma_kernel_amd64::drivers::services::smp::cpu_index);
    if PLACED_TRACED.fetch_or(1 << (vc.id & 31), core::sync::atomic::Ordering::Relaxed) & (1 << (vc.id & 31)) == 0 {
        akuma_primitives::safe_print!(
            128,
            "[KVM] vcpu {} -> core {} (thread affinity {:#x}, kvmcores {:#x})\n",
            vc.id,
            me,
            akuma_kernel_amd64::drivers::services::sched::affinity_of(akuma_exec::threading::current_thread_id()),
            crate::vm_cores()
        );
    }
    for _ in 0..3 {
        if !akuma_kernel_amd64::drivers::services::sched::repin_current(me) {
            return errno::EAGAIN;
        }
        if akuma_kernel_amd64::drivers::services::smp::cpu_index() == me {
            break;
        }
        me = akuma_kernel_amd64::drivers::services::smp::cpu_index();
    }
    let _pin = Pinned;
    if !enable_on_core(me) {
        return errno::ENODEV;
    }
    if runpage::immediate_exit(vc.run[0].bytes_mut()) {
        return errno::EINTR;
    }
    let saved_flags = akuma_cpu::daif::read();
    akuma_cpu::daif::unmask_irq();
    let r = run_inner(vc, plat, ev, me);
    akuma_cpu::daif::restore(saved_flags);
    r
}

fn io_ticks() -> u64 {
    svm::pit::ticks_from_us(akuma_kernel_amd64::drivers::services::net::uptime_us())
}

fn run_inner(vc: &mut Vcpu, plat: &Spinlock<Option<Platform>>, ev: &Events, _core: usize) -> u64 {
    let id = vc.id;
    let nrips = true;

    // Finish what the previous exit left the VMM to do.
    complete_pending(vc);

    // The host's FPU/SSE state belongs to the VMM thread: park it, run the guest's, put it back.
    loop {
        if signal_pending() {
            return errno::EINTR;
        }
        // The VMM moved a memslot (QEMU does at every firmware ROM-shadow toggle): new table.
        if super::layout_gen() != vc.layout_gen && !super::refresh_layout(vc) {
            return errno::ENOMEM;
        }
        // Other host threads (the VMM's own device thread, the network) get the core between entries:
        // the kernel switches cooperatively, and the switch expects interrupts masked.
        akuma_cpu::daif::mask_irq();
        akuma_kernel_amd64::drivers::services::sched::yield_now();
        akuma_cpu::daif::unmask_irq();
        ev.poll_irqs(plat);
        let now = akuma_kernel_amd64::drivers::services::net::uptime_us();
        // Offer the best vector (bringing the PIT and the APIC timer up to now), and find when the next
        // timer will want a host interrupt. The VMM's 8259 vector (`INTERRUPT`) comes after the LAPIC's.
        let (mut offered, due) = with_plat(plat, |p| (p.offer(id, now), p.next_event_us(id)));
        if offered.is_none()
            && let Some(vector) = vc.extint
        {
            offered = Some(Offer { vector, source: Source::Ext });
        }
        // The VMM has an 8259 interrupt for the guest and asks when it can give it: now, or when
        // the guest opens its window (a virtual INTR whose dispatch is intercepted, APM vol 2 §15.21.4).
        let want_window = offered.is_none() && runpage::interrupt_window_requested(vc.page());
        if want_window {
            let v = vc.vmcb();
            if v.rflags() & (1 << 9) != 0 && !v.interrupt_shadow() {
                runpage::set_exit(vc.page(), Exit::IrqWindowOpen);
                return 0;
            }
        }
        {
            let mut v = vc.vmcb();
            v.set_intr0(if want_window { INTR0_BASE | svm::intr0::VINTR } else { INTR0_BASE });
            v.set_v_intr(match offered {
                Some(o) => ctrl::v_intr_extint(o.vector),
                None if want_window => ctrl::v_intr_extint(0),
                None => ctrl::V_INTR_MASKING,
            });
            evring::push(
                evring::ENTRY,
                v.rflags(),
                offered.map_or(0x100, |o| u64::from(o.vector)) | v.v_intr() << 16,
                due.map_or(0, |d| d.saturating_sub(now)),
            );
            // The switch flushes this vCPU's ASID on its first entry on a core.
            v.set_tlb_control(ctrl::TLB_DO_NOTHING);
        }
        // A local APIC vector is acknowledged as it is injected (the INTA cycle is the guest taking
        // it, inside the entry). Acknowledging after the exit cleared a request the VMM raised for
        // the same vector while the guest's handler ran: a disk completion lost until some later
        // interrupt made the guest look at its ring again (`docs/archive/QEMU_KVM_ACCEL.md` § 6).
        if let Some(o) = offered.filter(|o| o.source == Source::Lapic) {
            with_plat(plat, |p| p.accept(id, o));
        }
        // A host interrupt at the guest's next deadline (or this quantum's end) ends the entry.
        let wake = due.unwrap_or(u64::MAX).min(now + QUANTUM_US);
        akuma_cpu::daif::mask_irq();
        let _ = akuma_kernel_amd64::drivers::services::lapic::arm_oneshot_in_us(wake.saturating_sub(akuma_kernel_amd64::drivers::services::net::uptime_us()));
        akuma_cpu::daif::unmask_irq();

        akuma_kernel_amd64::drivers::services::sched::fpu_save_live(&mut vc.fpu[HOST_FPU]);
        akuma_kernel_amd64::drivers::services::sched::fpu_restore_live(&vc.fpu[GUEST_FPU]);
        // `enable_on_core` succeeded on this core, to which the thread is pinned.
        let unlocked = Unlocked::new();
        let entered = vc.vmcb.run(&mut vc.host, &mut vc.regs);
        drop(unlocked);
        akuma_kernel_amd64::drivers::services::sched::fpu_save_live(&mut vc.fpu[GUEST_FPU]);
        vc.fpu[HOST_FPU].sanitize();
        akuma_kernel_amd64::drivers::services::sched::fpu_restore_live(&vc.fpu[HOST_FPU]);
        if entered.is_err() {
            return errno::ENODEV;
        }

        let mut v = vc.vmcb.vmcb();
        trace_exit(v.exitcode(), v.rip(), v.exitinfo1(), v.exitinfo2());
        evring::push(evring::EXIT, v.rip(), v.exitcode() << 32 | (v.exitinfo1() & 0xffff_ffff), v.exitinfo2());
        if want_window {
            // The window's virtual INTR was only a probe: never left pending for a later entry.
            v.set_v_intr(ctrl::V_INTR_MASKING);
        }
        // The INTA cycle: V_IRQ comes back cleared once the guest has dispatched the vector.
        if let Some(o) = offered {
            let taken = v.v_intr() & ctrl::V_IRQ == 0;
            if taken {
                evring::push(evring::ACCEPT, u64::from(o.vector), 0, 0);
            }
            match o.source {
                Source::Lapic if !taken => with_plat(plat, |p| p.unaccept(id, o)),
                Source::Lapic => {}
                Source::Ext if taken => vc.extint = None,
                Source::Pic if taken => {
                    with_plat(plat, |p| p.accept(id, o));
                }
                Source::Ext | Source::Pic => {}
            }
        }
        let code = ExitCode::from_u64(v.exitcode());
        match code {
            ExitCode::Vintr => {
                runpage::set_exit(vc.page(), Exit::IrqWindowOpen);
                return 0;
            }
            ExitCode::Cpuid => {
                let (leaf, sub) = (v.rax() as u32, vc.regs.rcx as u32);
                let [eax, ebx, ecx, edx] = vc.cpuid_lookup(leaf, sub);
                let mut v = vc.vmcb.vmcb();
                v.set_rax(u64::from(eax));
                vc.regs.rbx = u64::from(ebx);
                vc.regs.rcx = u64::from(ecx);
                vc.regs.rdx = u64::from(edx);
                let next = next_rip(&v, nrips, 2);
                v.complete_instruction(next);
            }
            ExitCode::Msr => {
                let msr = vc.regs.rcx as u32;
                let write = exitinfo::msr_is_write(v.exitinfo1());
                if write {
                    let val = (vc.regs.rdx << 32) | (v.rax() & 0xFFFF_FFFF);
                    with_plat(plat, |p| {
                        p.wrmsr(id, &mut v, msr, val);
                    });
                } else {
                    let val = with_plat(plat, |p| p.rdmsr(id, &v, msr));
                    v.set_rax(val & 0xFFFF_FFFF);
                    vc.regs.rdx = val >> 32;
                }
                let next = next_rip(&v, nrips, 2);
                v.complete_instruction(next);
            }
            ExitCode::Ioio => {
                let io = exitinfo::Io::decode(v.exitinfo1());
                if io.size == 0 {
                    return internal_error(vc, 1);
                }
                if io.string {
                    if let Some(r) = string_exit(vc, &io) {
                        return r;
                    }
                    continue;
                }
                let next = v.exitinfo2();
                let ticks = io_ticks();
                if io.is_in {
                    let mine = with_plat(plat, |p| p.io_in(io.port, ticks));
                    if let Some(val) = mine {
                        let val = u64::from(val) & io.mask();
                        let rax = v.rax();
                        v.set_rax(if io.size == 4 { val } else { (rax & !io.mask()) | val });
                        v.complete_instruction(next);
                    } else {
                        vc.pending = Pending::IoIn { size: io.size, next };
                        runpage::set_io(vc.page(), runpage::IO_IN, io.size, io.port, 0);
                        return 0;
                    }
                } else {
                    let val = (v.rax() & io.mask()) as u32;
                    let taken = with_plat(plat, |p| p.io_out(io.port, val, ticks));
                    v.complete_instruction(next);
                    if !taken && !ev.doorbell(true, u64::from(io.port), io.size, u64::from(val)) {
                        runpage::set_io(vc.page(), runpage::IO_OUT, io.size, io.port, val);
                        return 0;
                    }
                }
            }
            ExitCode::Hlt => {
                if v.rflags() & (1 << 9) == 0 {
                    // Nothing can wake it: the VMM decides (a halted-forever guest ends the run).
                    runpage::set_exit(vc.page(), Exit::Hlt);
                    return 0;
                }
                let next = next_rip(&v, nrips, 1);
                v.complete_instruction(next);
                if let Some(r) = idle(vc, plat, ev) {
                    return r;
                }
            }
            ExitCode::Other(0x60 | 0x61) => {}
            ExitCode::Pause => {
                let next = next_rip(&v, nrips, 2);
                v.complete_instruction(next);
            }
            ExitCode::Ud | ExitCode::Gp | ExitCode::Pf | ExitCode::Other(0x48) => {
                let (vector, err) = match v.exitcode() {
                    0x46 => (6u8, None),
                    0x4D => (13, Some(v.exitinfo1() as u32)),
                    0x4E => (14, Some(v.exitinfo1() as u32)),
                    _ => (8, Some(0)),
                };
                if v.exitintinfo() & (1 << 31) != 0 {
                    return internal_error(vc, 2);
                }
                if vector == 14 {
                    let addr = v.exitinfo2();
                    v.set_save64(save::CR2, addr);
                }
                // Real mode has no error codes: an exception there is delivered without one.
                let err = if v.cr0() & svm::cr0::PE == 0 { None } else { err };
                v.set_eventinj(eventinj::exception(vector, err));
            }
            ExitCode::Npf => {
                let gpa = v.exitinfo2();
                let lapic_off = with_plat(plat, |p| p.lapic_page(id)).filter(|b| (*b..*b + svm::lapic::PAGE_LEN).contains(&gpa));
                if code_is_16bit(&v) {
                    // The decoder knows 32- and 64-bit code; a 16-bit access is stopped, not guessed.
                    return internal_error(vc, 5);
                }
                let mem = SlotMem(&vc.slots);
                let long64 = v.efer() & svm::msr::EFER_LMA != 0 && v.seg(save::CS).attr.0 & (1 << 9) != 0;
                let dec = if long64 { mmio::decode } else { mmio::decode_32 };
                let Some(a) = guest_code(&mem, &v, v.rip()).and_then(|code| dec(&code)) else {
                    return internal_error(vc, 3);
                };
                if let Some(base) = lapic_off {
                    let off = gpa - base;
                    let now = svm::lapic::bus_ticks_from_us(akuma_kernel_amd64::drivers::services::net::uptime_us());
                    let report = with_plat(plat, |p| {
                        let mut dev = LapicDev { lapic: p.lapic(id), off, now, eoi: None };
                        emulate(&a, &mut dev, &mut v, &mut vc.regs);
                        dev.eoi.filter(|vector| p.level_pin_vector(*vector))
                    });
                    if let Some(vector) = report {
                        super::EOI_EXITS.fetch_add(1, core::sync::atomic::Ordering::Relaxed);
                        runpage::set_ioapic_eoi(vc.page(), vector);
                        return 0;
                    }
                } else if let Some(r) = mmio_exit(vc, ev, gpa, a) {
                    return r;
                }
            }
            ExitCode::Shutdown => {
                runpage::set_exit(vc.page(), Exit::Shutdown);
                return 0;
            }
            _ => return internal_error(vc, 4),
        }
    }
}

/// Is the guest executing 16-bit code (real mode, or a protected-mode segment with `D` clear)?
fn code_is_16bit(v: &Vmcb<'_>) -> bool {
    let cs = v.seg(save::CS);
    let long64 = v.efer() & svm::msr::EFER_LMA != 0 && cs.attr.0 & (1 << 9) != 0;
    !long64 && (v.cr0() & svm::cr0::PE == 0 || cs.attr.0 & (1 << 10) == 0)
}

/// Where linear address `lin` is in guest-physical memory: itself with paging off, the walk of
/// the guest's four-level tables in long mode. `None` for 32-bit paging (no guest here uses it
/// for I/O) or an unmapped address.
fn linear_to_gpa(mem: &SlotMem<'_>, v: &Vmcb<'_>, lin: u64) -> Option<u64> {
    if v.cr0() & svm::cr0::PG == 0 {
        return Some(lin & 0xFFFF_FFFF);
    }
    if v.efer() & svm::msr::EFER_LMA == 0 {
        return None;
    }
    tables::translate(mem, v.cr3() & !0xFFF, lin).ok()
}

/// An `INS`/`OUTS` to a port that is the VMM's: as many elements as fit in one guest page and the
/// run page's data area go out in one exit (`OUT`: copied now; `IN`: copied at the next `RUN`), and
/// a longer `rep` is resumed by the guest re-executing the instruction (RIP is left).
/// `Some(r)` ends the `RUN` with `r`; `None` (a `rep` with a zero count) continues the guest.
fn string_exit(vc: &mut Vcpu, io: &exitinfo::Io) -> Option<u64> {
    let regs = vc.regs;
    let (rflags, next, lin, mask, index) = {
        let v = vc.vmcb();
        let mask: u64 = match io.addr_bits {
            16 => 0xFFFF,
            32 => 0xFFFF_FFFF,
            64 => u64::MAX,
            _ => return Some(internal_error(vc, 6)),
        };
        let seg = if io.is_in {
            save::ES
        } else {
            match io.seg {
                0 => save::ES,
                1 => save::CS,
                2 => save::SS,
                3 => save::DS,
                4 => save::FS,
                5 => save::GS,
                _ => return Some(internal_error(vc, 6)),
            }
        };
        let long64 = v.efer() & svm::msr::EFER_LMA != 0 && v.seg(save::CS).attr.0 & (1 << 9) != 0;
        let base = if long64 && seg != save::FS && seg != save::GS { 0 } else { v.seg(seg).base };
        let index = if io.is_in { regs.rdi } else { regs.rsi };
        (v.rflags(), v.exitinfo2(), base.wrapping_add(index & mask), mask, index)
    };
    let size = u64::from(io.size);
    let want = if io.rep { regs.rcx & mask } else { 1 };
    if want == 0 {
        let mut v = vc.vmcb();
        v.complete_instruction(next);
        return None;
    }
    let down = rflags & (1 << 10) != 0;
    let in_page = lin & 0xFFF;
    let room = if down { in_page / size + 1 } else { (4096 - in_page) / size };
    if room == 0 {
        // The element itself straddles a page boundary.
        return Some(internal_error(vc, 7));
    }
    let count = want.min(room).min(runpage::IO_DATA_MAX as u64 / size);
    // `size` is 1, 2 or 4.
    let step = if down { -i64::from(io.size) } else { i64::from(io.size) };
    let gpa = {
        let v = vc.vmcb.vmcb();
        let mem = SlotMem(&vc.slots);
        match linear_to_gpa(&mem, &v, lin) {
            Some(g) => g,
            None => return Some(internal_error(vc, 8)),
        }
    };
    let op = StringOp {
        size: io.size,
        count: count as u32,
        gpa,
        step,
        index_after: (index & !mask) | (index.wrapping_add((step as u64).wrapping_mul(count)) & mask),
        rcx_after: if io.rep { (regs.rcx & !mask) | ((regs.rcx & mask) - count) } else { regs.rcx },
        next_rip: (count == want).then_some(next),
    };
    if io.is_in {
        vc.pending = Pending::StringIn(op);
        runpage::set_io_string(vc.page(), runpage::IO_IN, io.size, io.port, op.count);
        return Some(0);
    }
    let n = usize::from(io.size);
    for k in 0..count {
        let g = op.gpa.wrapping_add((op.step as u64).wrapping_mul(k));
        let mut el = [0u8; 4];
        if !SlotMem(&vc.slots).read(g, &mut el[..n]) {
            return Some(internal_error(vc, 8));
        }
        let at = k as usize * n;
        runpage::io_data(vc.run[0].bytes_mut())[at..at + n].copy_from_slice(&el[..n]);
    }
    finish_string(vc, &op, false);
    runpage::set_io_string(vc.page(), runpage::IO_OUT, io.size, io.port, op.count);
    Some(0)
}

/// Step the registers past the elements a string I/O moved (`INS` advances `RDI`, `OUTS` `RSI`).
fn finish_string(vc: &mut Vcpu, op: &StringOp, is_in: bool) {
    vc.regs.rcx = op.rcx_after;
    if is_in {
        vc.regs.rdi = op.index_after;
    } else {
        vc.regs.rsi = op.index_after;
    }
    if let Some(rip) = op.next_rip {
        let mut v = vc.vmcb();
        v.complete_instruction(rip);
    }
}

fn with_plat<T>(plat: &Spinlock<Option<Platform>>, f: impl FnOnce(&mut Platform) -> T) -> T {
    akuma_primitives::irq::with_irqs_disabled(|| {
        let mut g = plat.lock();
        f(g.as_mut().expect("the platform exists while a vCPU runs"))
    })
}

fn internal_error(vc: &mut Vcpu, suberror: u32) -> u64 {
    let page = vc.page();
    runpage::set_exit(page, Exit::InternalError);
    page[runpage::off::UNION..runpage::off::UNION + 4].copy_from_slice(&suberror.to_le_bytes());
    0
}

/// A load/store/compare outside the in-kernel devices: tell the VMM, finish stores now, loads on re-entry.
fn mmio_exit(vc: &mut Vcpu, ev: &Events, gpa: u64, a: mmio::Access) -> Option<u64> {
    let (is_write, val) = {
        let regs = vc.regs;
        let v = vc.vmcb();
        match a.kind {
            mmio::Kind::Store { reg, .. } => (true, a.store_value(get_reg(&v, &regs, reg))),
            mmio::Kind::StoreImm(_) => (true, a.store_value(0)),
            _ => (false, 0),
        }
    };
    if is_write && ev.doorbell(false, gpa, a.size, val) {
        // A registered doorbell: signal the eventfd and carry on, no trip to the VMM.
        let mut v = vc.vmcb();
        v.complete_instruction(v.rip() + u64::from(a.len));
        return None;
    }
    runpage::set_mmio(vc.page(), gpa, a.size, is_write, val);
    if is_write {
        let mut v = vc.vmcb();
        v.complete_instruction(v.rip() + u64::from(a.len));
    } else {
        vc.pending = Pending::Mmio(a);
    }
    Some(0)
}

/// Apply what the VMM left in the run page for the last exit.
fn complete_pending(vc: &mut Vcpu) {
    let pending = core::mem::replace(&mut vc.pending, Pending::None);
    match pending {
        Pending::None => {}
        Pending::IoIn { size, next } => {
            let val = u64::from(runpage::io_in_value(vc.run[0].bytes_mut(), size));
            let mask = if size >= 4 { 0xFFFF_FFFF } else { (1u64 << (u32::from(size) * 8)) - 1 };
            let mut v = vc.vmcb();
            let rax = v.rax();
            v.set_rax(if size == 4 { val & mask } else { (rax & !mask) | (val & mask) });
            v.complete_instruction(next);
        }
        Pending::StringIn(op) => {
            let n = usize::from(op.size);
            for k in 0..u64::from(op.count) {
                let g = op.gpa.wrapping_add((op.step as u64).wrapping_mul(k));
                let at = k as usize * n;
                let mut el = [0u8; 4];
                el[..n].copy_from_slice(&runpage::io_data(vc.run[0].bytes_mut())[at..at + n]);
                let _ = SlotMem(&vc.slots).write(g, &el[..n]);
            }
            finish_string(vc, &op, true);
        }
        Pending::Mmio(a) => {
            let val = runpage::mmio_value(vc.run[0].bytes_mut());
            let mut dev = ValueDev(val);
            let mut regs = vc.regs;
            let mut v = vc.vmcb();
            emulate(&a, &mut dev, &mut v, &mut regs);
            vc.regs = regs;
        }
    }
}

/// A "device" whose only content is the value the VMM supplied for a load.
struct ValueDev(u64);

impl MmioDev for ValueDev {
    fn load(&mut self, _size: u8) -> u64 {
        self.0
    }

    fn store(&mut self, _size: u8, _val: u64) {}
}

trait MmioDev {
    fn load(&mut self, size: u8) -> u64;
    fn store(&mut self, size: u8, val: u64);
}

struct LapicDev<'a> {
    lapic: &'a mut svm::lapic::Lapic,
    off: u64,
    now: u64,
    /// The vector an EOI write ended.
    eoi: Option<u8>,
}

impl MmioDev for LapicDev<'_> {
    fn load(&mut self, _size: u8) -> u64 {
        u64::from(self.lapic.read(self.off, self.now))
    }

    fn store(&mut self, _size: u8, val: u64) {
        evring::push(evring::LAPIC_W, self.off, val, self.now);
        if self.off == svm::lapic::reg::EOI {
            self.lapic.poll(self.now);
            self.eoi = self.lapic.eoi();
        } else {
            self.lapic.write(self.off, val as u32, self.now);
        }
    }
}

/// Carry out a decoded access against `dev` and step the guest past the instruction (the `kvm0`
/// `mmio_emulate`, over this module's device trait).
fn emulate(a: &mmio::Access, dev: &mut dyn MmioDev, v: &mut Vmcb<'_>, regs: &mut GuestRegs) {
    match a.kind {
        mmio::Kind::Load { reg, .. } => {
            let val = dev.load(a.size);
            let old = get_reg(v, regs, reg);
            set_reg(v, regs, reg, a.load_result(old, val));
        }
        mmio::Kind::Store { reg, .. } => dev.store(a.size, a.store_value(get_reg(v, regs, reg))),
        mmio::Kind::StoreImm(_) => dev.store(a.size, a.store_value(0)),
        mmio::Kind::Compare { other, .. } => {
            let device = dev.load(a.size);
            let reg_value = match other {
                mmio::Other::Reg { reg, .. } => get_reg(v, regs, reg),
                mmio::Other::Imm(_) => 0,
            };
            let flags = a.compare_flags(reg_value, device);
            v.set_rflags((v.rflags() & !mmio::ARITH_FLAGS) | flags);
        }
    }
    v.complete_instruction(v.rip() + u64::from(a.len));
}

/// Where each vCPU's thread sleeps in [`idle`]: `(core + 1) << 32 | (tid + 1)`, 0 while it is not
/// idle. An interrupt the VMM posts from another thread ([`kick_idle`]) uses it to wake that thread
/// now rather than at its next timed look.
static IDLE_AT: [AtomicU64; super::MAX_VCPUS] = [const { AtomicU64::new(0) }; super::MAX_VCPUS];
/// Set by [`kick_idle`], cleared by the vCPU at the top of each idle turn and re-read with interrupts
/// masked just before it sleeps: an IPI taken before the mask is consumed by its handler, not
/// latched, and without the flag it would be slept through (`linux::machine`'s `poke`, the same rule).
static POKE: [AtomicBool; super::MAX_VCPUS] = [const { AtomicBool::new(false) }; super::MAX_VCPUS];

/// The VMM posted an interrupt (`SIGNAL_MSI`, `IRQ_LINE`, `INTERRUPT`): wake every idle vCPU so it
/// looks at its local APIC now. A guest waiting on its disk otherwise saw each completion only at
/// its vCPU's next timed wake, a host tick later: about 100 requests a second.
pub(super) fn kick_idle() {
    for (at, poke) in IDLE_AT.iter().zip(POKE.iter()) {
        let w = at.load(Ordering::Acquire);
        if w == 0 {
            continue;
        }
        poke.store(true, Ordering::Release);
        let (core, tid) = ((w >> 32) - 1, (w & 0xffff_ffff) - 1);
        let _ = akuma_kernel_amd64::drivers::services::sched::wake(tid as usize);
        akuma_kernel_amd64::drivers::services::smp::kick_core(core as usize);
    }
}

/// `HLT` with `IF` set: sleep until the guest has something to be offered, a signal arrives, a
/// [`kick_idle`], or a host deadline passes. `Some(errno)` ends the `RUN`.
///
/// The park is the scheduler's (`block_until_deadline`), which on the yoga wakes at the host tick
/// (10 ms) for a 1 ms deadline; an interrupt the VMM posts does not wait for it ([`kick_idle`]).
/// Halting the core here instead (`sched::allow_tick` behind a one-shot, as `linux::machine` does)
/// was tried and lost the guest's own timer wakeups: `allow_tick` re-arms the timer itself and
/// cancels a shot armed before it (`docs/archive/QEMU_KVM_ACCEL.md` § 6).
fn idle(vc: &mut Vcpu, plat: &Spinlock<Option<Platform>>, ev: &Events) -> Option<u64> {
    let id = vc.id;
    let here = akuma_kernel_amd64::drivers::services::smp::cpu_index();
    let tid = akuma_exec::threading::current_thread_id();
    let _idle = IdleMark::new(id, here, tid);
    loop {
        POKE[id].store(false, Ordering::Release);
        if signal_pending() {
            return Some(errno::EINTR);
        }
        if vc.extint.is_some() {
            return None;
        }
        ev.poll_irqs(plat);
        let now = akuma_kernel_amd64::drivers::services::net::uptime_us();
        let (offer, due, can_wake): (Option<Offer>, Option<u64>, bool) =
            with_plat(plat, |p| (p.offer(id, now), p.next_event_us(id), p.can_wake(id)));
        if let Some(o) = offer {
            // The offer was consumed by `offer`'s polling only as a peek; the entry loop re-offers it.
            let _: Source = o.source;
            return None;
        }
        let deadline = due.unwrap_or(now + 1_000).min(now + 1_000);
        if IDLE_TURNS.load(core::sync::atomic::Ordering::Relaxed).is_multiple_of(4000) {
            let st = with_plat(plat, |p| p.irq_state(id, now));
            akuma_primitives::safe_print!(200, "[kvmapi] irq state pic={:#x} imr={:#x}/{:#x} lapic={:#x} ppr={:#x} lvt_timer={:#x} count={:#x} extint={} msi={} last={:#x}\n", st[0], st[1], st[2], st[3], st[4], st[5], st[6], st[7], super::MSIS.load(core::sync::atomic::Ordering::Relaxed), super::MSI_LAST.load(core::sync::atomic::Ordering::Relaxed));
            super::print_msi_histogram();
            with_plat(plat, |p| p.print_pin_routes());
        }
        idle_note(vc, now, due, can_wake);
        akuma_cpu::daif::mask_irq();
        if POKE[id].load(Ordering::Acquire) {
            akuma_cpu::daif::unmask_irq();
            continue;
        }
        akuma_kernel_amd64::drivers::services::sched::block_until_deadline(deadline.max(now + 50));
        akuma_cpu::daif::unmask_irq();
    }
}

/// [`IDLE_AT`] for one vCPU for the length of an [`idle`] call, cleared on every way out.
struct IdleMark(usize);

impl IdleMark {
    fn new(id: usize, core: usize, tid: usize) -> Self {
        IDLE_AT[id].store(((core as u64 + 1) << 32) | (tid as u64 + 1), Ordering::Release);
        Self(id)
    }
}

impl Drop for IdleMark {
    fn drop(&mut self) {
        IDLE_AT[self.0].store(0, Ordering::Release);
    }
}

/// The last `N` things the vCPU thread did, newest overwriting oldest, for the lost-interrupt hunt: what was
/// offered and injected, what the guest exited for, and the LAPIC registers it wrote. Fixed statics, one writer
/// (the vCPU thread), no allocation; dumped by [`idle_note`] when a guest halts with nothing that can wake it.
mod evring {
    use core::sync::atomic::{AtomicU64, AtomicUsize, Ordering::Relaxed};

    const N: usize = 160;
    const WORDS: usize = 4;
    pub(super) const ENTRY: u8 = 1;
    pub(super) const EXIT: u8 = 2;
    pub(super) const LAPIC_W: u8 = 3;
    pub(super) const ACCEPT: u8 = 4;

    static RING: [AtomicU64; N * WORDS] = [const { AtomicU64::new(0) }; N * WORDS];
    static HEAD: AtomicUsize = AtomicUsize::new(0);

    pub(super) fn push(kind: u8, a: u64, b: u64, c: u64) {
        let us = akuma_kernel_amd64::drivers::services::net::uptime_us() & 0x00ff_ffff_ffff_ffff;
        let at = HEAD.fetch_add(1, Relaxed) % N * WORDS;
        RING[at].store(u64::from(kind) << 56 | us, Relaxed);
        RING[at + 1].store(a, Relaxed);
        RING[at + 2].store(b, Relaxed);
        RING[at + 3].store(c, Relaxed);
    }

    pub(super) fn reset() {
        HEAD.store(0, Relaxed);
        for w in &RING {
            w.store(0, Relaxed);
        }
    }

    /// Print the ring oldest first. Times are microseconds before the newest record.
    pub(super) fn dump() {
        let head = HEAD.load(Relaxed);
        let newest = RING[head.wrapping_sub(1) % N * WORDS].load(Relaxed) & 0x00ff_ffff_ffff_ffff;
        akuma_primitives::safe_print!(96, "[kvmapi] trace: last {} records, newest at uptime {} us\n", head.min(N), newest);
        for i in head.saturating_sub(N)..head {
            let at = i % N * WORDS;
            let w0 = RING[at].load(Relaxed);
            let (a, b, c) = (RING[at + 1].load(Relaxed), RING[at + 2].load(Relaxed), RING[at + 3].load(Relaxed));
            let back = newest.saturating_sub(w0 & 0x00ff_ffff_ffff_ffff);
            match (w0 >> 56) as u8 {
                ENTRY => akuma_primitives::safe_print!(
                    160,
                    "[kvmapi] -{:>8} ENTRY rflags={:#x} offered={:#x} vintr={:#x} due_in={}\n",
                    back, a, b & 0x1ff, b >> 16, c
                ),
                EXIT => akuma_primitives::safe_print!(
                    160,
                    "[kvmapi] -{:>8} EXIT  code={:#x} rip={:#x} i1={:#x} i2={:#x}\n",
                    back, b >> 32, a, b & 0xffff_ffff, c
                ),
                LAPIC_W => akuma_primitives::safe_print!(160, "[kvmapi] -{:>8} LAPIC write off={:#x} val={:#x}\n", back, a, b),
                ACCEPT => akuma_primitives::safe_print!(160, "[kvmapi] -{:>8} ACCEPT vector={:#x}\n", back, a),
                _ => {}
            }
        }
    }
}

static TRACE_DUMPED: core::sync::atomic::AtomicBool = core::sync::atomic::AtomicBool::new(false);

static IDLE_TURNS: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// A guest idling a long time with nothing due is the signature of a lost interrupt: say what it is waiting on, a
/// few times (the `kvmapi` census instrument; lines go to the console ring).
fn idle_note(vc: &mut Vcpu, now: u64, due: Option<u64>, can_wake: bool) {
    use core::sync::atomic::Ordering;
    let n = IDLE_TURNS.fetch_add(1, Ordering::Relaxed);
    if n == 0 || !n.is_multiple_of(4000) {
        return;
    }
    // The lost-interrupt signature: halted with IF set and nothing that could ever wake the guest.
    let stuck = due.is_none() && !can_wake;
    if n > 4000 * 6 && !n.is_multiple_of(4000 * 16) && (!stuck || TRACE_DUMPED.load(Ordering::Relaxed)) {
        return;
    }
    let (rip, rflags) = {
        let v = vc.vmcb();
        (v.rip(), v.rflags())
    };
    let s = akuma_kernel_amd64::drivers::services::serial::puts;
    s("[kvmapi] vcpu idle turns=");
    akuma_kernel_amd64::drivers::services::serial::put_dec(u64::from(n));
    s(" rip=0x");
    akuma_kernel_amd64::drivers::services::serial::put_hexn(rip, 16);
    s(" rflags=0x");
    akuma_kernel_amd64::drivers::services::serial::put_hexn(rflags, 8);
    s(" due_in_us=");
    match due {
        Some(d) => akuma_kernel_amd64::drivers::services::serial::put_dec(d.saturating_sub(now)),
        None => s("none"),
    }
    s(" can_wake=");
    s(if can_wake { "yes" } else { "no" });
    s("\n");
    if stuck && !TRACE_DUMPED.swap(true, Ordering::Relaxed) {
        evring::dump();
    }
}

static EXITS_TRACED: core::sync::atomic::AtomicU32 = core::sync::atomic::AtomicU32::new(0);

/// Forget the exit trace (a new VM): the first exits of each VM are logged.
pub(super) fn reset_trace() {
    EXITS_TRACED.store(0, core::sync::atomic::Ordering::Relaxed);
    IDLE_TURNS.store(0, core::sync::atomic::Ordering::Relaxed);
    evring::reset();
    TRACE_DUMPED.store(false, core::sync::atomic::Ordering::Relaxed);
    PLACED_TRACED.store(0, core::sync::atomic::Ordering::Relaxed);
}

/// The first 24 exits of a VM, then one in 8192: code, rip, the two info words (the `kvmapi` census instrument).
fn trace_exit(code: u64, rip: u64, i1: u64, i2: u64) {
    use core::sync::atomic::Ordering;
    let n = EXITS_TRACED.fetch_add(1, Ordering::Relaxed);
    if n >= 24 && !n.is_multiple_of(8192) {
        return;
    }
    let s = akuma_kernel_amd64::drivers::services::serial::puts;
    s("[kvmapi] exit #");
    akuma_kernel_amd64::drivers::services::serial::put_dec(u64::from(n));
    s(" code=0x");
    akuma_kernel_amd64::drivers::services::serial::put_hexn(code, 4);
    s(" rip=0x");
    akuma_kernel_amd64::drivers::services::serial::put_hexn(rip, 16);
    s(" i1=0x");
    akuma_kernel_amd64::drivers::services::serial::put_hexn(i1, 8);
    s(" i2=0x");
    akuma_kernel_amd64::drivers::services::serial::put_hexn(i2, 8);
    s("\n");
}
