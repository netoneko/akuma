//! Request codes: `dir(2) size(14) type(8) nr(8)`, the encoding every request uses. All the
//! requests seen are type [`TYPE`].

/// The type byte of every request the VMM sent.
pub const TYPE: u8 = 0xAE;

/// Direction bits (the top two bits of the request).
pub const DIR_NONE: u8 = 0;
/// The VMM writes the argument; the kernel reads it.
pub const DIR_WRITE: u8 = 1;
/// The kernel writes the argument back.
pub const DIR_READ: u8 = 2;

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct Req {
    pub dir: u8,
    pub size: u16,
    pub ty: u8,
    pub nr: u8,
}

impl Req {
    #[must_use]
    pub const fn decode(code: u32) -> Self {
        Self { dir: (code >> 30) as u8, size: ((code >> 16) & 0x3fff) as u16, ty: (code >> 8) as u8, nr: code as u8 }
    }

    #[must_use]
    pub const fn encode(self) -> u32 {
        (self.dir as u32) << 30 | (self.size as u32) << 16 | (self.ty as u32) << 8 | self.nr as u32
    }
}

/// Which kind of descriptor a request was issued on.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Kind {
    /// `open("/dev/kvm")`.
    System,
    /// Returned by `CreateVm`.
    Vm,
    /// Returned by `CreateVcpu`.
    Vcpu,
}

/// The requests seen, by inferred name.
///
/// `code` is the full request word as observed: Firecracker's
/// (`docs/archive/AKUMA_FIRECRACKER_KVM.md`) and then QEMU's (`docs/archive/QEMU_KVM_ACCEL.md`; the
/// names there are strace's). Two requests may share a number (`SetXsave` and `SignalMsi` are both
/// 0xA5): only the whole word identifies one.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Op {
    GetApiVersion,
    CheckExtension,
    GetSupportedCpuid,
    CreateVm,
    GetVcpuMmapSize,
    GetMsrIndexList,
    SetTssAddr,
    CreateIrqchip,
    CreatePit2,
    CreateVcpu,
    SetUserMemoryRegion,
    Irqfd,
    Ioeventfd,
    SetCpuid2,
    SetMsrs,
    SetRegs,
    SetFpu,
    GetSregs,
    SetSregs,
    GetLapic,
    SetLapic,
    Run,
    // QEMU's, beyond Firecracker's.
    GetMceCapSupported,
    SetIdentityMapAddr,
    IrqLine,
    SetGsiRouting,
    SetClock,
    GetClock,
    GetTscKhz,
    EnableCap,
    SignalMsi,
    GetRegs,
    Interrupt,
    GetMsrs,
    SetVapicAddr,
    GetMpState,
    SetMpState,
    SetupMce,
    GetVcpuEvents,
    SetVcpuEvents,
    GetDebugregs,
    SetDebugregs,
    GetXsave,
    SetXsave,
    GetXsave2,
    GetXcrs,
    SetXcrs,
    GetOneReg,
    SetOneReg,
}

/// (request word, op, descriptor kind it is valid on). `CheckExtension` is valid on the system and VM
/// descriptors alike (the VMM asked both).
const TABLE: [(u32, Op, Kind); 50] = [
    (0x0000_AE00, Op::GetApiVersion, Kind::System),
    (0x0000_AE03, Op::CheckExtension, Kind::System),
    (0xC008_AE05, Op::GetSupportedCpuid, Kind::System),
    (0x0000_AE01, Op::CreateVm, Kind::System),
    (0x0000_AE04, Op::GetVcpuMmapSize, Kind::System),
    (0xC004_AE02, Op::GetMsrIndexList, Kind::System),
    (0x0000_AE47, Op::SetTssAddr, Kind::Vm),
    (0x0000_AE60, Op::CreateIrqchip, Kind::Vm),
    (0x4040_AE77, Op::CreatePit2, Kind::Vm),
    (0x0000_AE41, Op::CreateVcpu, Kind::Vm),
    (0x4020_AE46, Op::SetUserMemoryRegion, Kind::Vm),
    (0x4020_AE76, Op::Irqfd, Kind::Vm),
    (0x4040_AE79, Op::Ioeventfd, Kind::Vm),
    (0x4008_AE90, Op::SetCpuid2, Kind::Vcpu),
    (0x4008_AE89, Op::SetMsrs, Kind::Vcpu),
    (0x4090_AE82, Op::SetRegs, Kind::Vcpu),
    (0x41A0_AE8D, Op::SetFpu, Kind::Vcpu),
    (0x8138_AE83, Op::GetSregs, Kind::Vcpu),
    (0x4138_AE84, Op::SetSregs, Kind::Vcpu),
    (0x8400_AE8E, Op::GetLapic, Kind::Vcpu),
    (0x4400_AE8F, Op::SetLapic, Kind::Vcpu),
    (0x0000_AE80, Op::Run, Kind::Vcpu),
    (0x8008_AE9D, Op::GetMceCapSupported, Kind::System),
    (0x4008_AE48, Op::SetIdentityMapAddr, Kind::Vm),
    (0x4008_AE61, Op::IrqLine, Kind::Vm),
    (0x4008_AE6A, Op::SetGsiRouting, Kind::Vm),
    (0x4030_AE7B, Op::SetClock, Kind::Vm),
    (0x8030_AE7C, Op::GetClock, Kind::Vm),
    // `_IO(0xAE, 0xA3)`: the guest's TSC rate in kHz as the return value (no argument). A VMM puts
    // it in the KVM timing leaf; without it a guest calibrates its TSC through emulated timers.
    (0x0000_AEA3, Op::GetTscKhz, Kind::Vcpu),
    (0x0000_AEA3, Op::GetTscKhz, Kind::Vm),
    (0x4068_AEA3, Op::EnableCap, Kind::Vm),
    (0x4020_AEA5, Op::SignalMsi, Kind::Vm),
    (0x8090_AE81, Op::GetRegs, Kind::Vcpu),
    (0x4004_AE86, Op::Interrupt, Kind::Vcpu),
    (0xC008_AE88, Op::GetMsrs, Kind::Vcpu),
    (0x4008_AE93, Op::SetVapicAddr, Kind::Vcpu),
    (0x8004_AE98, Op::GetMpState, Kind::Vcpu),
    (0x4004_AE99, Op::SetMpState, Kind::Vcpu),
    (0x4008_AE9C, Op::SetupMce, Kind::Vcpu),
    (0x8040_AE9F, Op::GetVcpuEvents, Kind::Vcpu),
    (0x4040_AEA0, Op::SetVcpuEvents, Kind::Vcpu),
    (0x8080_AEA1, Op::GetDebugregs, Kind::Vcpu),
    (0x4080_AEA2, Op::SetDebugregs, Kind::Vcpu),
    (0x9000_AEA4, Op::GetXsave, Kind::Vcpu),
    (0x5000_AEA5, Op::SetXsave, Kind::Vcpu),
    (0x9000_AECF, Op::GetXsave2, Kind::Vcpu),
    (0x8188_AEA6, Op::GetXcrs, Kind::Vcpu),
    (0x4188_AEA7, Op::SetXcrs, Kind::Vcpu),
    (0x4010_AEAB, Op::GetOneReg, Kind::Vcpu),
    (0x4010_AEAC, Op::SetOneReg, Kind::Vcpu),
];

/// What a request word means on a descriptor of `kind`. `None` is "not a request this protocol
/// has" (the caller answers `ENOTTY`).
#[must_use]
pub fn decode(code: u32, kind: Kind) -> Option<Op> {
    for &(c, op, k) in &TABLE {
        if c == code && (k == kind || (op == Op::CheckExtension && matches!(kind, Kind::Vm))) {
            return Some(op);
        }
    }
    None
}

/// The request word of `op`.
#[must_use]
pub fn code_of(op: Op) -> u32 {
    TABLE.iter().find(|e| e.1 == op).map_or(0, |e| e.0)
}
