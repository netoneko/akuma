//! `/dev/kvm`: the Linux-shaped KVM ioctl protocol for an unmodified VMM (Firecracker).
//!
//! Armed by the `kvmapi` boot flag (with `kvmctl`). `open("/dev/kvm")` is the *system* descriptor;
//! `CREATE_VM` returns a *VM* descriptor and `CREATE_VCPU` a *vCPU* descriptor. All three are
//! `FileDescriptor::DevKvm(id)` with `id > 0` (0 is `/dev/kvm0`), the id naming a slot in
//! [`HANDLES`], so `dup` needs no reference counts; a handle lives until its owner process is gone.
//! The protocol (request codes, argument layouts, the memslot rules) is the pure crate
//! `akuma-kvm-abi`; everything here is effect: user memory, the reserved RAM, the descriptors.
//!
//! **Guest RAM** is a slice of the `kvmmem=` reserve. `SET_USER_MEMORY_REGION` carves it, copies the
//! VMM's range into it and remaps the VMM's PTEs onto it (`mm::remap_user_to_phys`), so the VMM and
//! the guest share the frames. One VM at a time, and not while a `/dev/kvm0` VM exists.
//!
//! A slice is a **backing**: one VMM range, held until the VM dies. A memslot inside a range that
//! already has a backing reuses it (QEMU registers its whole RAM, then splits it into slots, and maps
//! one ROM at two addresses); a range that encloses backings gets a new one and the slots inside the
//! old ones follow it (`Table::rebase`). Slots change while the guest runs (firmware toggling its
//! ROM shadow): every change bumps [`LAYOUT_GEN`], and each vCPU rebuilds — or takes the rebuilt —
//! nested page table before its next entry (`docs/archive/QEMU_KVM_ACCEL.md`).
//!
//! Every ioctl is logged to the serial port (`[kvmapi]`), with the argument structure before and
//! after: this is still the census instrument of `docs/archive/AKUMA_FIRECRACKER_KVM.md`, now with
//! answers. No allocation anywhere: handle and VM tables are statics.

mod platform;
mod vcpu;

use akuma_exec_core::process::FileDescriptor;
use akuma_kvm_abi::irq;
use akuma_kvm_abi::fdargs::{IOEVENTFD_DEASSIGN, IOEVENTFD_LEN, IRQFD_LEN, Ioeventfd, Irqfd};
use akuma_kvm_abi::req::{self, Kind, Op};
use akuma_kvm_abi::slots::{self, MAX_SLOTS, Region, Table};
use akuma_kvm_abi::state::{CPUID_ENTRY_LEN, CpuidEntry, LIST_HDR};
use core::sync::atomic::{AtomicBool, AtomicI64, AtomicU32, AtomicU64, Ordering};
use spinning_top::Spinlock;

use akuma_kernel_amd64::drivers::services::errno;
use akuma_kernel_amd64::drivers::services::serial;
use alloc::boxed::Box;
use alloc::sync::Arc;
use akuma_svm_switch_amd64::{reserve, GuestRam, Npt};
use platform::Platform;
use vcpu::Vcpu;

static ENABLED: AtomicBool = AtomicBool::new(false);
static SEQ: AtomicU32 = AtomicU32::new(0);
/// `RUN` calls since the VM was created (the first few are logged: the hot path stays quiet after).
static RUN_CALLS: AtomicU32 = AtomicU32::new(0);

pub fn set_enabled(on: bool) {
    ENABLED.store(on, Ordering::Release);
    if on {
        serial::puts("[kvmapi] /dev/kvm armed\n");
    }
}

#[must_use]
pub fn enabled() -> bool {
    ENABLED.load(Ordering::Acquire)
}

// ---------------------------------------------------------------------------
// Handles and the one VM
// ---------------------------------------------------------------------------

const MAX_HANDLES: usize = 32;
const RUN_LOG_FIRST: u32 = 0;
/// Ioctls logged in full (request, result, argument bytes); after these only refusals are. A QEMU
/// guest sends tens of thousands of `SIGNAL_MSI`s, and a line on the serial port each is the cost.
const LOG_FIRST: u32 = 600;
pub(super) const MAX_VCPUS: usize = 4;
pub(super) const MAX_IRQFDS: usize = 16;
pub(super) const MAX_IOEVENTFDS: usize = 32;
/// The size of the vCPU's run page the VMM maps (two 4 KiB pages).
const RUN_MAP_SIZE: u64 = 0x2000;
/// Distinct VMM ranges backing memslots (QEMU's pc: RAM, the BIOS, a NIC ROM, the VGA-less legacy ROMs).
const MAX_BACKINGS: usize = 16;

/// `CHECK_EXTENSION`: the capabilities Firecracker and QEMU ask about, and the answer (anything else is
/// 0). Numbers are the ones observed (`docs/archive/QEMU_KVM_ACCEL.md` § Capabilities).
fn cap(c: u32) -> u64 {
    match c {
        // IRQCHIP, USER_MEMORY, SET_TSS_ADDR, EXT_CPUID, MP_STATE, DESTROY_MEMORY_REGION_WORKS,
        // JOIN_MEMORY_REGIONS_WORKS, IRQFD, IOEVENTFD, SET_IDENTITY_MAP_ADDR, ADJUST_CLOCK,
        // INTERNAL_ERROR_DATA, VCPU_EVENTS, DEBUGREGS, X86_ROBUST_SINGLESTEP, XSAVE, SIGNAL_MSI,
        // GET_TSC_KHZ, IOEVENTFD_ANY_LENGTH, IMMEDIATE_EXIT, and Firecracker's 0x21, 0x23, 0x38.
        0x00 | 0x03 | 0x04 | 0x07 | 0x0e | 0x15 | 0x1e | 0x20 | 0x21 | 0x23 | 0x24 | 0x25 | 0x27 | 0x28 | 0x29
        | 0x32 | 0x33 | 0x37 | 0x38 | 0x3d | 0x4d | 0x7a | 0x88 => 1,
        // NR_VCPUS, MAX_VCPUS.
        0x09 | 0x42 => MAX_VCPUS as u64,
        // NR_MEMSLOTS.
        0x0a => MAX_SLOTS as u64,
        // IRQ_ROUTING: the table's entries.
        0x19 => akuma_kvm_abi::irq::MAX_ROUTES as u64,
        // MCE: banks.
        0x1f => u64::from(MCE_BANKS),
        // XSAVE2: the image size.
        0xd0 => akuma_kvm_abi::state::XSAVE_LEN as u64,
        _ => 0,
    }
}

/// Machine-check banks offered (`X86_GET_MCE_CAP_SUPPORTED`'s count; nothing ever reports an error).
const MCE_BANKS: u8 = 10;

/// The MSRs `GET_MSR_INDEX_LIST` names: the ones the VMCB carries and the platform models. A VMM
/// saves and restores these; any other it writes is remembered (`Platform::wrmsr`).
const MSR_INDEX: [u32; 16] = [
    0x10, 0x1b, 0x174, 0x175, 0x176, 0x277, 0xc000_0080, 0xc000_0081, 0xc000_0082, 0xc000_0083, 0xc000_0084, 0xc000_0100,
    0xc000_0101, 0xc000_0102, 0xc000_0103, 0x179,
];

/// Bumped (under the VM lock) whenever the memslots change; a vCPU whose `layout_gen` differs
/// takes the current table before its next entry.
static LAYOUT_GEN: AtomicU64 = AtomicU64::new(0);

/// `SIGNAL_MSI`s delivered and the last one's data word (the idle trace prints them).
static MSIS: AtomicU64 = AtomicU64::new(0);
static MSI_LAST: AtomicU64 = AtomicU64::new(0);
/// `SIGNAL_MSI`s per vector (the idle trace prints the vectors that have any).
static MSI_BY_VECTOR: [AtomicU32; 256] = [const { AtomicU32::new(0) }; 256];

/// `IRQ_LINE`s raised, and I/O APIC EOI exits (the idle trace prints them).
static LINES: AtomicU64 = AtomicU64::new(0);
pub(super) static EOI_EXITS: AtomicU64 = AtomicU64::new(0);

/// Print the `SIGNAL_MSI` count of every vector that has had one.
fn print_msi_histogram() {
    serial::puts("[kvmapi] irq_line=");
    serial::put_dec(LINES.load(Ordering::Relaxed));
    serial::puts(" eoi_exits=");
    serial::put_dec(EOI_EXITS.load(Ordering::Relaxed));
    serial::puts(" msi by vector:");
    for (v, c) in MSI_BY_VECTOR.iter().enumerate() {
        let c = c.load(Ordering::Relaxed);
        if c != 0 {
            serial::puts(" 0x");
            serial::put_hexn(v as u64, 2);
            serial::puts("=");
            serial::put_dec(u64::from(c));
        }
    }
    serial::puts("\n");
}

/// `SET_CLOCK`'s offset from the host's uptime, in ns.
static CLOCK_OFF: AtomicI64 = AtomicI64::new(0);

#[derive(Clone, Copy)]
struct Handle {
    kind: Kind,
    /// The owning process (tgid). A handle whose owner is gone is reclaimed on the next `CREATE_VM`.
    owner: u32,
    vcpu: u8,
}

static HANDLES: Spinlock<[Option<Handle>; MAX_HANDLES]> = Spinlock::new([None; MAX_HANDLES]);

/// One VMM range moved onto reserve frames.
struct Backing {
    uaddr: u64,
    size: u64,
    ram: Arc<GuestRam>,
}

impl Backing {
    fn holds(&self, uaddr: u64, size: u64) -> bool {
        uaddr >= self.uaddr && uaddr + size <= self.uaddr + self.size
    }

    fn touches(&self, uaddr: u64, size: u64) -> bool {
        uaddr < self.uaddr + self.size && self.uaddr < uaddr + size
    }
}

struct Vm {
    owner: u32,
    slots: Table,
    /// Every VMM range a memslot has named, on its slice of the reserve, until the VM dies (or a
    /// larger range encloses it and takes its slots).
    backings: [Option<Backing>; MAX_BACKINGS],
    irqchip: bool,
    pit: bool,
    tss: u64,
    /// The vCPUs; `None` while one is inside `RUN` (its thread owns it) or not yet created.
    /// A one-element array rather than `Box<Vcpu>`: [`boxed`] makes it fallibly without a cast.
    vcpus: [Option<Box<[Vcpu; 1]>>; MAX_VCPUS],
    created: [bool; MAX_VCPUS],
    /// Host-physical addresses of each vCPU's run frames, for `mmap`.
    run_pas: [[usize; vcpu::RUN_PAGES]; MAX_VCPUS],
    /// The table over the current slots, built by the first vCPU to need it after a change; `Err`
    /// when it could not map every slot.
    npt: Option<Result<Arc<Npt>, ()>>,
    /// Each with the kernel id of its eventfd (a reference is held until the VM is destroyed).
    irqfds: [Option<(Irqfd, u32)>; MAX_IRQFDS],
    ioeventfds: [Option<(Ioeventfd, u32)>; MAX_IOEVENTFDS],
}

impl Vm {
    const fn new(owner: u32) -> Self {
        Self {
            owner,
            slots: Table::new(),
            backings: [const { None }; MAX_BACKINGS],
            irqchip: false,
            pit: false,
            tss: 0,
            vcpus: [const { None }; MAX_VCPUS],
            created: [false; MAX_VCPUS],
            run_pas: [[0; vcpu::RUN_PAGES]; MAX_VCPUS],
            npt: None,
            irqfds: [None; MAX_IRQFDS],
            ioeventfds: [None; MAX_IOEVENTFDS],
        }
    }
}

static VM: Spinlock<Option<Vm>> = Spinlock::new(None);
/// The in-kernel PIT/PIC/LAPIC, created by `CREATE_IRQCHIP`.
static PLAT: Spinlock<Option<Platform>> = Spinlock::new(None);

/// The nested page table over the memslots: each backing held, each slot mapped at its
/// guest-physical address from its offset in its backing (2 MiB leaves where both sides allow,
/// read-only for a `READONLY` slot). The LAPIC page (`slots::check` refuses it) and every other gap
/// map nothing: the guest's accesses there are MMIO.
fn build_npt(slots: &Table, backings: &[Option<Backing>; MAX_BACKINGS]) -> Option<Result<Arc<Npt>, ()>> {
    let mut npt = Npt::new()?;
    let mut ids = [None; MAX_BACKINGS];
    let mut ok = true;
    for s in slots.iter() {
        let at = backings.iter().position(|b| {
            b.as_ref().is_some_and(|b| s.slice_off >= b.ram.pa() && s.slice_off + s.region.size <= b.ram.pa() + b.ram.bytes())
        });
        let Some(i) = at else {
            ok = false;
            continue;
        };
        let Some(b) = backings[i].as_ref() else { continue };
        if ids[i].is_none() {
            ids[i] = npt.share_ram(&b.ram);
        }
        let Some(id) = ids[i] else {
            ok = false;
            continue;
        };
        let writable = s.region.flags & slots::READONLY == 0;
        ok &= npt.map_ram_as(id, s.slice_off - b.ram.pa(), s.region.size, s.region.gpa, writable).is_ok();
    }
    Some(if ok { Ok(Arc::new(npt)) } else { Err(()) })
}

/// The current memslot generation.
fn layout_gen() -> u64 {
    LAYOUT_GEN.load(Ordering::Acquire)
}

/// Give `vc` the current nested page table and slots (building the table if this is the first
/// vCPU to need it since the last change). False when it cannot be built.
fn refresh_layout(vc: &mut Vcpu) -> bool {
    let got = irq_off(|| {
        let mut g = VM.lock();
        let v = g.as_mut()?;
        if v.npt.is_none() {
            v.npt = build_npt(&v.slots, &v.backings);
        }
        let npt = v.npt.as_ref()?.as_ref().ok().map(Arc::clone);
        Some((npt, LAYOUT_GEN.load(Ordering::Acquire), v.slots))
    });
    let Some((Some(npt), generation, slots)) = got else {
        serial::puts("[kvmapi] the nested page table could not map every memslot\n");
        return false;
    };
    vc.set_layout(npt, generation, &slots);
    true
}

/// The slots changed: drop the table so the next vCPU to enter builds a new one.
fn layout_changed(v: &mut Vm) {
    v.npt = None;
    LAYOUT_GEN.fetch_add(1, Ordering::AcqRel);
}

fn irq_off<T>(f: impl FnOnce() -> T) -> T {
    akuma_primitives::irq::with_irqs_disabled(f)
}

/// A process is forking: if it owns the API VM, say so on the console.
///
/// The guest's RAM is the VMM's memory remapped onto the reserved slice, and a fork would CoW-share frames the guest writes through, so the
/// child and the guest would diverge. Not prevented (the VMM does not fork after `CREATE_VM`), only visible.
pub fn note_fork() {
    if !enabled() {
        return;
    }
    let tgid = current_tgid();
    if irq_off(|| VM.lock().as_ref().is_some_and(|v| v.owner == tgid)) {
        serial::puts("[kvmapi] WARNING: pid ");
        serial::put_dec(u64::from(tgid));
        serial::puts(" forked while it owns a /dev/kvm VM: the child's view of guest RAM is not the guest's\n");
    }
}

/// Is an API VM alive (so a `/dev/kvm0` VM must wait)?
#[must_use]
pub fn vm_live() -> bool {
    let Some(owner) = irq_off(|| VM.lock().as_ref().map(|v| v.owner)) else { return false };
    if owner_gone(owner) {
        destroy_vm();
        return false;
    }
    true
}

/// Give back a VM's reserve slices and drop every handle. The mappings the VMM still holds of the
/// slices must not outlive this: it is only called when the owner is gone (or at `CREATE_VM`
/// finding a dead owner).
fn destroy_vm() {
    let taken = irq_off(|| VM.lock().take());
    if let Some(vm) = taken {
        // Dropping `vm` gives its slices back to the reserve (a vCPU still out in `RUN` keeps the
        // nested page table, and the slices it adopted, alive until it returns).
        for (_, id) in vm.irqfds.into_iter().flatten() {
            akuma_syscalls_glue::eventfd::eventfd_close(id);
        }
        for (_, id) in vm.ioeventfds.into_iter().flatten() {
            akuma_syscalls_glue::eventfd::eventfd_close(id);
        }
    }
    irq_off(|| *PLAT.lock() = None);
    reap_handles();
}

/// Drop every handle whose owner process is gone (a `dup` into a live process keeps its own handle
/// only if it was opened there: the table is keyed by the opener).
fn reap_handles() {
    for i in 0..MAX_HANDLES {
        let owner = irq_off(|| HANDLES.lock()[i].map(|h| h.owner));
        if owner.is_some_and(owner_gone) {
            irq_off(|| HANDLES.lock()[i] = None);
        }
    }
}

fn owner_gone(owner: u32) -> bool {
    owner != 0 && akuma_exec::process::lookup_process_shared(owner).is_none()
}

fn current_tgid() -> u32 {
    akuma_kernel_amd64::drivers::services::usermode::current_process().map_or(0, |p| p.tgid)
}

fn new_handle(kind: Kind, vcpu: u8) -> u64 {
    let owner = current_tgid();
    let Some(proc) = akuma_exec::process::current_process_shared() else {
        return errno::ESRCH;
    };
    let slot = irq_off(|| {
        let mut h = HANDLES.lock();
        let i = h.iter().position(Option::is_none)?;
        h[i] = Some(Handle { kind, owner, vcpu });
        Some(i)
    });
    let Some(i) = slot else { return errno::EMFILE };
    u64::from(proc.alloc_fd(FileDescriptor::DevKvm(i as u32 + 1)))
}

/// `open("/dev/kvm")`: the system descriptor.
#[must_use]
pub fn open(flags: u32) -> u64 {
    reap_handles();
    let r = new_handle(Kind::System, 0);
    if r.cast_signed() >= 0 && flags & akuma_kernel_amd64::drivers::services::fd::open_flags::O_CLOEXEC != 0
        && let Some(proc) = akuma_exec::process::current_process_shared()
    {
        proc.set_cloexec(r as u32);
    }
    r
}

// ---------------------------------------------------------------------------
// The ioctl
// ---------------------------------------------------------------------------

fn answer(h: Handle, op: Op, arg: u64) -> u64 {
    match op {
        Op::GetApiVersion => 12,
        Op::CheckExtension => cap(arg as u32),
        Op::GetSupportedCpuid => supported_cpuid(arg),
        // The guest's TSC is the host's (no scaling, a fixed offset).
        Op::GetTscKhz => akuma_kernel_amd64::drivers::services::lapic::tsc_hz() / 1000,
        Op::GetMsrIndexList => msr_index_list(arg),
        Op::GetMceCapSupported => put_val(arg, u64::from(MCE_BANKS)),
        Op::SetIdentityMapAddr | Op::SetVapicAddr => 0,
        Op::EnableCap => enable_cap(arg),
        Op::IrqLine => match user_bytes::<{ irq::LINE_LEN }>(arg).and_then(|b| irq::Line::parse(&b)) {
            Some(l) => {
                let r = with_plat(|p| {
                    if l.level != 0 {
                        LINES.fetch_add(1, Ordering::Relaxed);
                    }
                    p.set_gsi(l.irq, l.level != 0);
                    0
                });
                vcpu::kick_idle();
                r
            }
            None => errno::EFAULT,
        },
        Op::SignalMsi => match user_bytes::<{ irq::MSI_LEN }>(arg).and_then(|b| irq::Msi::parse(&b)) {
            Some(m) => {
                MSIS.fetch_add(1, Ordering::Relaxed);
                MSI_LAST.store(u64::from(m.data) | u64::from(m.addr_lo) << 32, Ordering::Relaxed);
                MSI_BY_VECTOR[usize::from(m.vector())].fetch_add(1, Ordering::Relaxed);
                let r = with_plat(|p| u64::from(p.deliver_msi(&m)));
                vcpu::kick_idle();
                r
            }
            None => errno::EFAULT,
        },
        Op::SetGsiRouting => set_gsi_routing(arg),
        Op::GetClock => get_clock(arg),
        Op::SetClock => match user_bytes::<8>(arg) {
            Some(b) => {
                let want = u64::from_le_bytes(b).cast_signed();
                CLOCK_OFF.store(want.wrapping_sub(uptime_ns().cast_signed()), Ordering::Relaxed);
                0
            }
            None => errno::EFAULT,
        },
        Op::GetRegs => get_regs(h, arg),
        Op::Interrupt => match user_bytes::<4>(arg) {
            Some(b) => {
                let r = with_vcpu(h.vcpu, |vc, _| {
                    vc.interrupt(b[0]);
                    0
                });
                vcpu::kick_idle();
                r
            }
            None => errno::EFAULT,
        },
        Op::GetMsrs => get_msrs(h, arg),
        Op::GetMpState => with_vcpu(h.vcpu, |vc, _| put_bytes(arg, &vc.mp_state().to_le_bytes())),
        Op::SetMpState => match user_bytes::<4>(arg) {
            Some(b) => with_vcpu(h.vcpu, |vc, _| {
                vc.set_mp_state(u32::from_le_bytes(b));
                0
            }),
            None => errno::EFAULT,
        },
        Op::SetupMce => match user_bytes::<8>(arg) {
            Some(b) => with_vcpu(h.vcpu, |vc, _| {
                vc.set_mce(u64::from_le_bytes(b));
                0
            }),
            None => errno::EFAULT,
        },
        // No exception, NMI or SMI is ever pending between runs here: the state is all zero, and a
        // VMM's restore of zeros (all a VMM at reset sends) changes nothing.
        Op::GetVcpuEvents => put_bytes(arg, &[0u8; akuma_kvm_abi::state::EVENTS_LEN]),
        Op::SetVcpuEvents => 0,
        Op::GetDebugregs => get_debugregs(h, arg),
        Op::SetDebugregs => set_debugregs(h, arg),
        Op::GetXsave | Op::GetXsave2 => get_xsave(h, arg),
        Op::SetXsave => set_xsave(h, arg),
        Op::GetXcrs => get_xcrs(h, arg),
        Op::SetXcrs => set_xcrs(h, arg),
        Op::GetOneReg | Op::SetOneReg => one_reg(h, op == Op::SetOneReg, arg),
        Op::GetVcpuMmapSize => RUN_MAP_SIZE,
        Op::CreateVm => create_vm(),
        Op::SetTssAddr => with_vm(|v| {
            v.tss = arg;
            0
        }),
        Op::CreateIrqchip => create_irqchip(),
        Op::CreatePit2 => with_vm(|v| {
            if v.pit {
                return errno::EEXIST;
            }
            v.pit = true;
            0
        }),
        Op::CreateVcpu => create_vcpu(arg),
        Op::SetUserMemoryRegion => set_memory_region(arg),
        Op::Irqfd => irqfd(arg),
        Op::Ioeventfd => ioeventfd(arg),
        Op::SetMsrs => set_msrs(h, arg),
        Op::SetCpuid2 => set_cpuid2(h, arg),
        Op::SetRegs => set_regs(h, arg),
        Op::SetFpu => set_fpu(h, arg),
        Op::SetSregs => set_sregs(h, arg),
        Op::GetSregs => get_sregs(h, arg),
        Op::GetLapic => lapic_image(h, arg),
        Op::SetLapic => set_lapic(h, arg),
        Op::Run => run_vcpu(h.vcpu),
    }
}

// The arms of `answer` that hold a state image each get a frame of their own: inlined, their
// buffers (up to 1 KiB for the LAPIC page, 4 KiB for a `Platform`) summed into `answer`'s, an
// 11 KiB frame on the 32 KiB kernel stack of the VMM thread's ioctl (`docs/reference/stack-frames.md`).

#[inline(never)]
fn get_clock(arg: u64) -> u64 {
    let mut b = [0u8; akuma_kvm_abi::state::CLOCK_LEN];
    b[..8].copy_from_slice(&clock_ns().to_le_bytes());
    put_bytes(arg, &b)
}

#[inline(never)]
fn get_regs(h: Handle, arg: u64) -> u64 {
    with_vcpu(h.vcpu, |vc, _| {
        let mut out = [0u8; akuma_kvm_abi::state::REGS_LEN];
        vc.get_regs().encode(&mut out);
        put_bytes(arg, &out)
    })
}

#[inline(never)]
fn set_regs(h: Handle, arg: u64) -> u64 {
    match user_bytes::<{ akuma_kvm_abi::state::REGS_LEN }>(arg).and_then(|b| akuma_kvm_abi::state::Regs::parse(&b)) {
        Some(r) => with_vcpu(h.vcpu, |vc, _| {
            vc.set_regs(&r);
            0
        }),
        None => errno::EFAULT,
    }
}

#[inline(never)]
fn get_sregs(h: Handle, arg: u64) -> u64 {
    with_vcpu(h.vcpu, |vc, p| {
        let mut out = [0u8; akuma_kvm_abi::state::SREGS_LEN];
        vc.get_sregs(p).encode(&mut out);
        if akuma_kernel_amd64::drivers::services::uaccess::write_bytes(arg, &out) { 0 } else { errno::EFAULT }
    })
}

#[inline(never)]
fn set_sregs(h: Handle, arg: u64) -> u64 {
    match user_bytes::<{ akuma_kvm_abi::state::SREGS_LEN }>(arg).and_then(|b| akuma_kvm_abi::state::Sregs::parse(&b)) {
        Some(s) => with_vcpu(h.vcpu, |vc, p| {
            vc.set_sregs(&s, p);
            0
        }),
        None => errno::EFAULT,
    }
}

#[inline(never)]
fn set_fpu(h: Handle, arg: u64) -> u64 {
    match user_bytes::<{ akuma_kvm_abi::state::FPU_LEN }>(arg) {
        Some(b) => with_vcpu(h.vcpu, |vc, _| {
            vc.set_fpu(&b);
            0
        }),
        None => errno::EFAULT,
    }
}

#[inline(never)]
fn get_debugregs(h: Handle, arg: u64) -> u64 {
    with_vcpu(h.vcpu, |vc, _| {
        let mut out = [0u8; akuma_kvm_abi::state::DEBUGREGS_LEN];
        vc.get_debugregs().encode(&mut out);
        put_bytes(arg, &out)
    })
}

#[inline(never)]
fn set_debugregs(h: Handle, arg: u64) -> u64 {
    match user_bytes::<{ akuma_kvm_abi::state::DEBUGREGS_LEN }>(arg).and_then(|b| akuma_kvm_abi::state::Debugregs::parse(&b)) {
        Some(d) => with_vcpu(h.vcpu, |vc, _| {
            vc.set_debugregs(&d);
            0
        }),
        None => errno::EFAULT,
    }
}

#[inline(never)]
fn set_xsave(h: Handle, arg: u64) -> u64 {
    match user_bytes::<{ akuma_kvm_abi::state::XSAVE_HEAD }>(arg) {
        Some(b) => with_vcpu(h.vcpu, |vc, _| {
            vc.set_xsave(&b);
            0
        }),
        None => errno::EFAULT,
    }
}

#[inline(never)]
fn get_xcrs(h: Handle, arg: u64) -> u64 {
    with_vcpu(h.vcpu, |vc, _| {
        let mut out = [0u8; akuma_kvm_abi::state::XCRS_LEN];
        akuma_kvm_abi::state::xcrs_encode(vc.xcr0(), &mut out);
        put_bytes(arg, &out)
    })
}

#[inline(never)]
fn set_xcrs(h: Handle, arg: u64) -> u64 {
    match user_bytes::<{ akuma_kvm_abi::state::XCRS_LEN }>(arg).and_then(|b| akuma_kvm_abi::state::xcr0_of(&b)) {
        Some(x) => with_vcpu(h.vcpu, |vc, _| if vc.set_xcr0(x) { 0 } else { errno::EINVAL }),
        None => errno::EINVAL,
    }
}

#[inline(never)]
fn set_lapic(h: Handle, arg: u64) -> u64 {
    match user_bytes::<1024>(arg) {
        Some(img) => with_vcpu(h.vcpu, |_, p| {
            p.set_lapic_image(h.vcpu as usize, lapic_now(), &img);
            0
        }),
        None => errno::EFAULT,
    }
}

#[inline(never)]
fn create_irqchip() -> u64 {
    with_vm(|v| {
        if v.irqchip {
            return errno::EEXIST;
        }
        v.irqchip = true;
        irq_off(|| *PLAT.lock() = Some(Platform::new()));
        0
    })
}

/// MSR list requests are walked this many entries at a time (a VMM's restore can carry 135).
const MSR_CHUNK: usize = 32;
/// The most entries one `GET_MSRS`/`SET_MSRS` may name.
const MSR_MAX: usize = 1024;

/// `SET_MSRS`: a header `{nmsrs, pad}` and that many 16-byte entries; returns how many were taken
/// (the first refused one ends it).
#[inline(never)]
fn set_msrs(h: Handle, arg: u64) -> u64 {
    use akuma_kvm_abi::state::MSR_ENTRY_LEN;
    let Some(n) = akuma_kernel_amd64::drivers::services::uaccess::read_val::<u32>(arg).map(|n| n as usize) else { return errno::EFAULT };
    if n > MSR_MAX {
        return errno::E2BIG;
    }
    let mut buf = [0u8; MSR_CHUNK * MSR_ENTRY_LEN];
    let mut done = 0;
    while done < n {
        let k = (n - done).min(MSR_CHUNK);
        let at = arg + (LIST_HDR + done * MSR_ENTRY_LEN) as u64;
        if !akuma_kernel_amd64::drivers::services::uaccess::read_bytes(at, &mut buf[..k * MSR_ENTRY_LEN]) {
            return errno::EFAULT;
        }
        let r = with_vcpu(h.vcpu, |vc, p| vc.set_msrs(&buf[..k * MSR_ENTRY_LEN], k, p) as u64);
        if r.cast_signed() < 0 {
            return r;
        }
        done += r as usize;
        if (r as usize) < k {
            break;
        }
    }
    done as u64
}

/// `GET_MSRS`: the same list, each entry's value filled in; returns the count.
#[inline(never)]
fn get_msrs(h: Handle, arg: u64) -> u64 {
    use akuma_kvm_abi::state::MSR_ENTRY_LEN;
    let Some(n) = akuma_kernel_amd64::drivers::services::uaccess::read_val::<u32>(arg).map(|n| n as usize) else { return errno::EFAULT };
    if n > MSR_MAX {
        return errno::E2BIG;
    }
    let mut buf = [0u8; MSR_CHUNK * MSR_ENTRY_LEN];
    let mut done = 0;
    while done < n {
        let k = (n - done).min(MSR_CHUNK);
        let at = arg + (LIST_HDR + done * MSR_ENTRY_LEN) as u64;
        let chunk = &mut buf[..k * MSR_ENTRY_LEN];
        if !akuma_kernel_amd64::drivers::services::uaccess::read_bytes(at, chunk) {
            return errno::EFAULT;
        }
        let r = with_vcpu(h.vcpu, |vc, p| {
            vc.get_msrs(chunk, k, p);
            0
        });
        if r != 0 {
            return r;
        }
        if !akuma_kernel_amd64::drivers::services::uaccess::write_bytes(at, chunk) {
            return errno::EFAULT;
        }
        done += k;
    }
    n as u64
}

/// `GET_MSR_INDEX_LIST`: `{nmsrs}` then that many `u32` indices; a list too short for them all is
/// told the count with `E2BIG`.
#[inline(never)]
fn msr_index_list(arg: u64) -> u64 {
    let Some(room) = akuma_kernel_amd64::drivers::services::uaccess::read_val::<u32>(arg) else { return errno::EFAULT };
    let _ = akuma_kernel_amd64::drivers::services::uaccess::write_val::<u32>(arg, MSR_INDEX.len() as u32);
    if (room as usize) < MSR_INDEX.len() {
        return errno::E2BIG;
    }
    for (i, m) in MSR_INDEX.iter().enumerate() {
        if !akuma_kernel_amd64::drivers::services::uaccess::write_val::<u32>(arg + 4 + 4 * i as u64, *m) {
            return errno::EFAULT;
        }
    }
    0
}

/// `ENABLE_CAP`: 0x79 is the split irqchip (the VMM keeps the 8259s, I/O APIC and 8254; here only the
/// local APICs). 0x80 is accepted and changes nothing here. Anything else is refused.
#[inline(never)]
fn enable_cap(arg: u64) -> u64 {
    let Some(c) = user_bytes::<{ irq::ENABLE_CAP_LEN }>(arg).and_then(|b| irq::EnableCap::parse(&b)) else { return errno::EFAULT };
    match c.cap {
        irq::CAP_SPLIT_IRQCHIP => with_vm(|v| {
            if v.irqchip {
                return errno::EEXIST;
            }
            v.irqchip = true;
            let pins = u32::try_from(c.args[0]).unwrap_or(0);
            irq_off(|| *PLAT.lock() = Some(Platform::new_split(pins)));
            0
        }),
        0x80 => 0,
        _ => errno::EINVAL,
    }
}

/// `SET_GSI_ROUTING`: `{nr, flags}` then `nr` 48-byte entries, read one at a time; replaces the table.
#[inline(never)]
fn set_gsi_routing(arg: u64) -> u64 {
    let Some(n) = akuma_kernel_amd64::drivers::services::uaccess::read_val::<u32>(arg).map(|n| n as usize) else { return errno::EFAULT };
    if n > irq::MAX_ROUTES {
        return errno::EINVAL;
    }
    let r = with_plat(|p| {
        p.begin_routes();
        0
    });
    if r != 0 {
        return r;
    }
    for i in 0..n {
        let at = arg + (irq::ROUTING_HDR + i * irq::ROUTE_LEN) as u64;
        let Some(e) = user_bytes::<{ irq::ROUTE_LEN }>(at) else { return errno::EFAULT };
        let route = irq::Route::parse(&e);
        with_plat(|p| {
            p.stage_route(i, route);
            0
        });
    }
    with_plat(|p| {
        p.commit_routes();
        0
    })
}

#[inline(never)]
fn get_xsave(h: Handle, arg: u64) -> u64 {
    use akuma_kvm_abi::state::{XSAVE_HEAD, XSAVE_LEN};
    let mut head = [0u8; XSAVE_HEAD];
    let r = with_vcpu(h.vcpu, |vc, _| {
        vc.get_xsave(&mut head);
        0
    });
    if r != 0 {
        return r;
    }
    // The extended components are absent: zero the rest of the image.
    let zero = [0u8; 512];
    let mut at = XSAVE_HEAD;
    while at < XSAVE_LEN {
        let k = (XSAVE_LEN - at).min(zero.len());
        if !akuma_kernel_amd64::drivers::services::uaccess::write_bytes(arg + at as u64, &zero[..k]) {
            return errno::EFAULT;
        }
        at += k;
    }
    put_bytes(arg, &head)
}

/// `GET/SET_ONE_REG {id, addr}`: 8-byte registers only, kept per vCPU by id.
#[inline(never)]
fn one_reg(h: Handle, set: bool, arg: u64) -> u64 {
    let Some(r) = user_bytes::<{ akuma_kvm_abi::state::ONE_REG_LEN }>(arg).and_then(|b| akuma_kvm_abi::state::OneReg::parse(&b)) else {
        return errno::EFAULT;
    };
    if r.size() != 8 {
        return errno::EINVAL;
    }
    if set {
        let Some(b) = user_bytes::<8>(r.addr) else { return errno::EFAULT };
        with_vcpu(h.vcpu, |vc, _| if vc.set_one_reg(r.id, u64::from_le_bytes(b)) { 0 } else { errno::ENOMEM })
    } else {
        let mut val = 0;
        let got = with_vcpu(h.vcpu, |vc, _| {
            val = vc.one_reg(r.id);
            0
        });
        if got != 0 { got } else { put_bytes(r.addr, &val.to_le_bytes()) }
    }
}

#[inline(never)]
fn lapic_image(h: Handle, arg: u64) -> u64 {
    let mut img = [0u8; 1024];
    let r = with_vcpu(h.vcpu, |_, p| {
        p.lapic_image(h.vcpu as usize, lapic_now(), &mut img);
        0
    });
    if r != 0 { r } else { put_bytes(arg, &img) }
}

fn lapic_now() -> u64 {
    akuma_svm_amd64::lapic::bus_ticks_from_us(akuma_kernel_amd64::drivers::services::net::uptime_us())
}

fn uptime_ns() -> u64 {
    akuma_kernel_amd64::drivers::services::net::uptime_us().saturating_mul(1000)
}

/// The guest's `kvmclock` base: the host's uptime moved by what `SET_CLOCK` asked for.
fn clock_ns() -> u64 {
    uptime_ns().cast_signed().wrapping_add(CLOCK_OFF.load(Ordering::Relaxed)).cast_unsigned()
}

fn put_bytes(arg: u64, b: &[u8]) -> u64 {
    if akuma_kernel_amd64::drivers::services::uaccess::write_bytes(arg, b) { 0 } else { errno::EFAULT }
}

fn put_val(arg: u64, v: u64) -> u64 {
    put_bytes(arg, &v.to_le_bytes())
}

fn with_plat(f: impl FnOnce(&mut Platform) -> u64) -> u64 {
    irq_off(|| PLAT.lock().as_mut().map_or(errno::EINVAL, f))
}

/// `SET_CPUID2`: a header `{nent, pad}` and that many 40-byte entries.
#[inline(never)]
fn set_cpuid2(h: Handle, arg: u64) -> u64 {
    let Some(n) = akuma_kernel_amd64::drivers::services::uaccess::read_val::<u32>(arg).map(|n| n as usize) else { return errno::EFAULT };
    if n > vcpu::MAX_CPUID {
        return errno::E2BIG;
    }
    let mut buf = [0u8; vcpu::MAX_CPUID * CPUID_ENTRY_LEN];
    let len = n * CPUID_ENTRY_LEN;
    if !akuma_kernel_amd64::drivers::services::uaccess::read_bytes(arg + LIST_HDR as u64, &mut buf[..len]) {
        return errno::EFAULT;
    }
    with_vcpu(h.vcpu, |vc, _| if vc.set_cpuid(&buf[..len], n) { 0 } else { errno::E2BIG })
}

fn with_vm(f: impl FnOnce(&mut Vm) -> u64) -> u64 {
    irq_off(|| VM.lock().as_mut().map_or(errno::EINVAL, f))
}

#[inline(never)]
fn create_vm() -> u64 {
    if !super::svm_armed() {
        return errno::ENODEV;
    }
    if super::ctl::vm_active() {
        return errno::EBUSY;
    }
    let stale = irq_off(|| VM.lock().as_ref().map(|v| v.owner));
    match stale {
        Some(owner) if owner_gone(owner) => destroy_vm(),
        Some(_) => return errno::EBUSY,
        None => {}
    }
    RUN_CALLS.store(0, Ordering::Relaxed);
    vcpu::reset_trace();
    CLOCK_OFF.store(0, Ordering::Relaxed);
    irq_off(|| *VM.lock() = Some(Vm::new(current_tgid())));
    let fd = new_handle(Kind::Vm, 0);
    if fd.cast_signed() < 0 {
        irq_off(|| *VM.lock() = None);
    }
    fd
}

#[inline(never)]
fn create_vcpu(id: u64) -> u64 {
    if id as usize >= MAX_VCPUS {
        return errno::EINVAL;
    }
    let id = id as usize;
    let r = with_vm(|v| if v.created[id] { errno::EEXIST } else { 0 });
    if r != 0 {
        return r;
    }
    let Some(vc) = Vcpu::new(id).and_then(boxed) else { return errno::ENOMEM };
    let pas = [vc[0].run[0].pa().as_usize(), vc[0].run[1].pa().as_usize()];
    let r = with_vm(|v| {
        v.created[id] = true;
        v.run_pas[id] = pas;
        v.vcpus[id] = Some(vc);
        0
    });
    if r != 0 {
        return r;
    }
    new_handle(Kind::Vcpu, id as u8)
}

/// One fallible heap allocation holding `v` (the vCPU is kept off the kernel stack: 32 KiB is all there is).
/// The result stays a one-element array: turning it into `Box<T>` is a pointer cast, and
/// indexing `[0]` costs nothing.
fn boxed<T>(v: T) -> Option<Box<[T; 1]>> {
    let mut one = alloc::vec::Vec::new();
    one.try_reserve_exact(1).ok()?;
    one.push(v);
    one.into_boxed_slice().try_into().ok()
}

/// Run `f` on vCPU `id` if it is here (not running on another thread).
fn with_vcpu(id: u8, f: impl FnOnce(&mut Vcpu, &mut Platform) -> u64) -> u64 {
    irq_off(|| {
        let mut vm = VM.lock();
        let mut plat = PLAT.lock();
        let (Some(v), Some(p)) = (vm.as_mut(), plat.as_mut()) else { return errno::EINVAL };
        match v.vcpus[id as usize].as_mut() {
            Some(vc) => f(&mut vc[0], p),
            None => errno::EBUSY,
        }
    })
}

fn user_bytes<const N: usize>(arg: u64) -> Option<[u8; N]> {
    let mut b = [0u8; N];
    akuma_kernel_amd64::drivers::services::uaccess::read_bytes(arg, &mut b).then_some(b)
}

fn run_vcpu(id: u8) -> u64 {
    let taken = irq_off(|| {
        let mut g = VM.lock();
        let v = g.as_mut()?;
        let mut vc = v.vcpus[id as usize].take()?;
        vc[0].refresh_events(&v.ioeventfds, &v.irqfds);
        Some(vc)
    });
    let Some(mut vc) = taken else { return errno::EBUSY };
    let put_back = |vc| {
        irq_off(|| {
            if let Some(v) = VM.lock().as_mut() {
                v.vcpus[id as usize] = Some(vc);
            }
        });
    };
    if irq_off(|| PLAT.lock().is_none()) {
        put_back(vc);
        return errno::EINVAL;
    }
    if vc[0].layout_gen != layout_gen() && !refresh_layout(&mut vc[0]) {
        put_back(vc);
        return errno::ENOMEM;
    }
    let r = vcpu::run(&mut vc[0], &PLAT);
    put_back(vc);
    r
}

/// `mmap` of a vCPU descriptor: the run page(s) as shared memory.
#[must_use]
pub fn mmap_vcpu(id: u32, addr: u64, len: u64, prot: u64, flags: u64) -> u64 {
    let Some(h) = irq_off(|| HANDLES.lock().get(id as usize - 1).copied().flatten()) else { return errno::EBADF };
    if h.kind != Kind::Vcpu {
        return errno::ENODEV;
    }
    let pages = (len as usize).div_ceil(4096);
    if pages == 0 || pages > vcpu::RUN_PAGES {
        return errno::EINVAL;
    }
    let pas = irq_off(|| VM.lock().as_ref().map(|v| v.run_pas[h.vcpu as usize]));
    let Some(pas) = pas else { return errno::EINVAL };
    akuma_kernel_amd64::drivers::services::mm::mmap_frames(addr, flags as u32, prot as u32, &pas[..pages])
}

#[inline(never)]
fn set_memory_region(arg: u64) -> u64 {
    let mut raw = [0u8; slots::ARG_LEN];
    if !akuma_kernel_amd64::drivers::services::uaccess::read_bytes(arg, &mut raw) {
        return errno::EFAULT;
    }
    let Some(r) = Region::parse(&raw) else { return errno::EFAULT };
    // Validate; a deletion, or a range a backing already holds, is done here and now.
    let mut enclosed = [false; MAX_BACKINGS];
    let decided = with_vm(|v| {
        match v.slots.check(&r) {
            Ok(()) => {}
            Err(slots::Refused::Overlap) => return errno::EEXIST,
            Err(_) => return errno::EINVAL,
        }
        if r.size == 0 {
            let _ = v.slots.set(r, 0);
            layout_changed(v);
            return 0;
        }
        if let Some(b) = v.backings.iter().flatten().find(|b| b.holds(r.uaddr, r.size)) {
            let pa = b.ram.pa() + (r.uaddr - b.uaddr);
            if v.slots.set(r, pa).is_err() {
                return errno::EINVAL;
            }
            layout_changed(v);
            return 0;
        }
        for (i, b) in v.backings.iter().enumerate() {
            if let Some(b) = b
                && b.touches(r.uaddr, r.size)
            {
                if b.uaddr < r.uaddr || b.uaddr + b.size > r.uaddr + r.size {
                    // Neither inside the new range nor holding it: its frames cannot be one run.
                    serial::puts("[kvmapi] memslot straddles a range already backing another slot\n");
                    return errno::EINVAL;
                }
                enclosed[i] = true;
            }
        }
        if v.backings.iter().filter(|b| b.is_none()).count() + enclosed.iter().filter(|e| **e).count() == 0 {
            return errno::ENOMEM;
        }
        1
    });
    if decided != 1 {
        return decided;
    }
    let ram = match reserve::carve(r.size) {
        reserve::Carve::Ram(ram) => ram,
        reserve::Carve::NoReserve => {
            serial::puts("[kvmapi] guest RAM needs the kvmmem= reserve\n");
            return errno::ENOMEM;
        }
        reserve::Carve::Refused { .. } => {
            serial::puts("[kvmapi] guest RAM does not fit the kvmmem= reserve\n");
            return errno::ENOMEM;
        }
    };
    let pa = ram.pa();
    // Copies what the VMM's range holds — an enclosed backing's bytes included — onto the slice.
    if !akuma_kernel_amd64::drivers::services::mm::remap_user_to_phys(r.uaddr as usize, r.size as usize, pa as usize) {
        return errno::ENOMEM;
    }
    // The VMM's range now lives on the slice: from here on it may only be given back when the VM
    // dies (freeing it under a live mapping would hand the VMM another guest's memory).
    let mut ram = Some(Arc::new(ram));
    let set = with_vm(|v| {
        for (i, e) in enclosed.iter().enumerate() {
            if *e && let Some(old) = v.backings[i].take() {
                // Its slots follow its bytes; a vCPU still entering through the old table holds it.
                v.slots.rebase(old.ram.pa(), old.size, pa + (old.uaddr - r.uaddr));
            }
        }
        let Some(free) = v.backings.iter().position(Option::is_none) else { return errno::ENOMEM };
        let Some(ram) = ram.take() else { return errno::EINVAL };
        v.backings[free] = Some(Backing { uaddr: r.uaddr, size: r.size, ram });
        let r = match v.slots.set(r, pa) {
            Ok(()) => 0,
            Err(_) => errno::EINVAL,
        };
        layout_changed(v);
        r
    });
    if let Some(orphan) = ram {
        // The VM is gone: no table holds it, so it is leaked for good (the VMM's range still maps it).
        core::mem::forget(orphan);
    }
    set
}

#[inline(never)]
fn irqfd(arg: u64) -> u64 {
    let mut raw = [0u8; IRQFD_LEN];
    if !akuma_kernel_amd64::drivers::services::uaccess::read_bytes(arg, &mut raw) {
        return errno::EFAULT;
    }
    let Some(a) = Irqfd::parse(&raw) else { return errno::EFAULT };
    let deassign = a.flags & 1 != 0;
    let id = akuma_kernel_amd64::drivers::services::fd::eventfd_id_of(u64::from(a.fd));
    with_vm(|v| {
        if deassign {
            for s in &mut v.irqfds {
                if let Some((x, eid)) = *s
                    && x.fd == a.fd
                    && x.gsi == a.gsi
                {
                    akuma_syscalls_glue::eventfd::eventfd_close(eid);
                    *s = None;
                }
            }
            return 0;
        }
        let Some(eid) = id else { return errno::EBADF };
        match v.irqfds.iter_mut().find(|s| s.is_none()) {
            Some(s) => {
                akuma_syscalls_glue::eventfd::eventfd_clone_ref(eid);
                *s = Some((a, eid));
                0
            }
            None => errno::ENOMEM,
        }
    })
}

#[inline(never)]
fn ioeventfd(arg: u64) -> u64 {
    let mut raw = [0u8; IOEVENTFD_LEN];
    if !akuma_kernel_amd64::drivers::services::uaccess::read_bytes(arg, &mut raw) {
        return errno::EFAULT;
    }
    let Some(a) = Ioeventfd::parse(&raw) else { return errno::EFAULT };
    let id = akuma_kernel_amd64::drivers::services::fd::eventfd_id_of(a.fd.cast_unsigned().into());
    with_vm(|v| {
        if a.flags & IOEVENTFD_DEASSIGN != 0 {
            for s in &mut v.ioeventfds {
                if let Some((x, eid)) = *s
                    && x.addr == a.addr
                    && x.fd == a.fd
                {
                    akuma_syscalls_glue::eventfd::eventfd_close(eid);
                    *s = None;
                }
            }
            return 0;
        }
        let Some(eid) = id else { return errno::EBADF };
        match v.ioeventfds.iter_mut().find(|s| s.is_none()) {
            Some(s) => {
                akuma_syscalls_glue::eventfd::eventfd_clone_ref(eid);
                *s = Some((a, eid));
                0
            }
            None => errno::ENOMEM,
        }
    })
}

/// `ioctl(fd, req, arg)` on a `/dev/kvm` descriptor with handle `id`.
pub fn ioctl(fd: u64, id: u32, req: u32, arg: u64) -> u64 {
    let n = SEQ.fetch_add(1, Ordering::Relaxed);
    // `RUN` is the hot path: log the first few, then only count (a line per exit would be the cost).
    if req == 0xAE80 && n > RUN_LOG_FIRST + 40 {
        if RUN_CALLS.fetch_add(1, Ordering::Relaxed) < 8 {
            serial::puts("[kvmapi] RUN called\n");
        }
        return match irq_off(|| HANDLES.lock().get(id as usize - 1).copied().flatten()) {
            Some(h) if h.kind == Kind::Vcpu => run_vcpu(h.vcpu),
            _ => errno::EBADF,
        };
    }
    let h = irq_off(|| HANDLES.lock().get(id as usize - 1).copied().flatten());
    let size = ((req >> 16) & 0x3fff) as usize;
    let census = n < LOG_FIRST;
    if census && size > 0 && req >> 30 & 1 != 0 {
        serial::puts("[kvmapi]   in: ");
        dump(arg, var_len(arg, req).unwrap_or_else(|| size.min(288)));
    }
    let r = match h {
        None => errno::EBADF,
        Some(h) => match req::decode(req, h.kind) {
            Some(op) => answer(h, op, arg),
            None => errno::ENOTTY,
        },
    };
    if !census && r.cast_signed() >= 0 {
        return r;
    }
    serial::puts("[kvmapi] #");
    serial::put_dec(u64::from(n));
    serial::puts(" fd=");
    serial::put_dec(fd);
    serial::puts(" req=0x");
    serial::put_hexn(u64::from(req), 8);
    serial::puts(" nr=0x");
    serial::put_hexn(u64::from(req & 0xff), 2);
    serial::puts(" arg=0x");
    serial::put_hexn(arg, 16);
    serial::puts(" -> ");
    if r.cast_signed() < 0 {
        serial::puts("-");
        serial::put_dec(r.cast_signed().unsigned_abs());
    } else {
        serial::put_dec(r);
    }
    serial::puts("\n");
    if census && size > 0 && req >> 30 & 2 != 0 {
        serial::puts("[kvmapi]   out: ");
        dump(arg, var_len(arg, req).unwrap_or_else(|| size.min(288)));
    }
    r
}

/// Upper bound on entries offered.
const MAX_LEAVES: usize = 128;

/// The (leaf, subleaf) pairs offered: every basic and extended leaf the host has, with the subleaves
/// of the leaves that have them. Values are the host's, through the guest filter.
fn leaves(out: &mut [(u32, u32); MAX_LEAVES]) -> usize {
    use core::arch::x86_64::__cpuid_count as cpuid;
    let mut n = 0;
    let mut push = |l: u32, s: u32| {
        if n < MAX_LEAVES {
            out[n] = (l, s);
            n += 1;
        }
    };
    let basic = cpuid(0, 0).eax.min(0x20);
    for l in 0..=basic {
        let subs = match l {
            4 => 5,
            7 => cpuid(7, 0).eax.min(2) + 1,
            0xb => 3,
            0xd => 3,
            _ => 1,
        };
        for s in 0..subs {
            push(l, s);
        }
    }
    let ext = cpuid(0x8000_0000, 0).eax.min(0x8000_0021);
    for l in 0x8000_0000..=ext {
        let subs = if l == 0x8000_001d { 5 } else { 1 };
        for s in 0..subs {
            push(l, s);
        }
    }
    n
}

#[inline(never)]
fn supported_cpuid(arg: u64) -> u64 {
    let Some(nent) = akuma_kernel_amd64::drivers::services::uaccess::read_val::<u32>(arg) else {
        return errno::EFAULT;
    };
    let mut table = [(0u32, 0u32); MAX_LEAVES];
    let n = leaves(&mut table);
    if (nent as usize) < n {
        let _ = akuma_kernel_amd64::drivers::services::uaccess::write_val::<u32>(arg, n as u32);
        return (-7i64) as u64; // E2BIG
    }
    for (i, &(leaf, sub)) in table[..n].iter().enumerate() {
        let r = core::arch::x86_64::__cpuid_count(leaf, sub);
        let mut f = akuma_svm_amd64::cpuid::filter(leaf, [r.eax, r.ebx, r.ecx, r.edx]);
        if leaf == 1 {
            // Every vCPU here has a local APIC (the in-kernel one, split or not).
            f[3] |= 1 << 9;
        }
        let mut bytes = [0u8; CPUID_ENTRY_LEN];
        CpuidEntry { function: leaf, index: sub, flags: 0, eax: f[0], ebx: f[1], ecx: f[2], edx: f[3] }.encode(&mut bytes);
        if !akuma_kernel_amd64::drivers::services::uaccess::write_bytes(arg + LIST_HDR as u64 + (i * CPUID_ENTRY_LEN) as u64, &bytes) {
            return errno::EFAULT;
        }
    }
    let _ = akuma_kernel_amd64::drivers::services::uaccess::write_val::<u32>(arg, n as u32);
    0
}

/// The bytes of the argument structure (first `n`), eight words per line.
fn dump(arg: u64, n: usize) {
    let mut b = [0u8; 288];
    if !akuma_kernel_amd64::drivers::services::uaccess::read_bytes(arg, &mut b[..n]) {
        serial::puts("(arg unreadable)\n");
        return;
    }
    for (i, c) in b[..n].iter().enumerate() {
        serial::put_hexn(u64::from(*c), 2);
        if i % 4 == 3 {
            serial::puts(" ");
        }
    }
    serial::puts("\n");
}

/// Log an `mmap` of a `/dev/kvm` descriptor (fd, address hint, length, prot, flags, offset).
pub fn note_mmap(fd: u64, addr: u64, len: u64, prot: u64, flags: u64, off: u64) {
    serial::puts("[kvmapi] mmap fd=");
    serial::put_dec(fd);
    serial::puts(" addr=0x");
    serial::put_hexn(addr, 16);
    serial::puts(" len=0x");
    serial::put_hexn(len, 8);
    serial::puts(" prot=");
    serial::put_dec(prot);
    serial::puts(" flags=0x");
    serial::put_hexn(flags, 4);
    serial::puts(" off=0x");
    serial::put_hexn(off, 8);
    serial::puts("\n");
}

/// How much of a variable-length argument to dump: the 8-byte header plus up to six entries.
fn var_len(arg: u64, req: u32) -> Option<usize> {
    let (stride, _) = match req & 0xff00_ffff {
        0x4000_ae90 | 0xc000_ae05 | 0x4000_ae91 => (40usize, 0),
        0x4000_ae89 | 0xc000_ae88 => (16, 0),
        _ => return None,
    };
    let n = akuma_kernel_amd64::drivers::services::uaccess::read_val::<u32>(arg)? as usize;
    Some(8 + stride * n.min(6))
}
