use crate::fdargs::*;
use crate::irq::*;
use crate::req::*;
use crate::slots::*;
use crate::state::*;

#[test]
fn request_words_roundtrip_and_decode_per_kind() {
    let r = Req::decode(0xC008_AE05);
    assert_eq!((r.dir, r.size, r.ty, r.nr), (3, 8, TYPE, 5));
    assert_eq!(r.encode(), 0xC008_AE05);
    assert_eq!(decode(0xC008_AE05, Kind::System), Some(Op::GetSupportedCpuid));
    assert_eq!(decode(0xC008_AE05, Kind::Vcpu), None);
    assert_eq!(decode(0x0000_AE80, Kind::Vcpu), Some(Op::Run));
    assert_eq!(decode(0x0000_AE03, Kind::Vm), Some(Op::CheckExtension));
    assert_eq!(decode(0x0000_AE03, Kind::Vcpu), None);
    assert_eq!(decode(0xdead_beef, Kind::System), None);
}

#[test]
fn table_codes_are_self_consistent() {
    for op in [Op::GetApiVersion, Op::CreateVm, Op::SetRegs, Op::Run, Op::Ioeventfd, Op::SetLapic] {
        let code = code_of(op);
        assert_eq!(Req::decode(code).ty, TYPE);
        assert_eq!(Req::decode(code).encode(), code);
    }
    // The sizes the VMM sent match the structures this crate parses.
    assert_eq!(Req::decode(code_of(Op::SetRegs)).size as usize, REGS_LEN);
    assert_eq!(Req::decode(code_of(Op::GetSregs)).size as usize, SREGS_LEN);
    assert_eq!(Req::decode(code_of(Op::SetUserMemoryRegion)).size as usize, ARG_LEN);
    assert_eq!(Req::decode(code_of(Op::Irqfd)).size as usize, IRQFD_LEN);
    assert_eq!(Req::decode(code_of(Op::Ioeventfd)).size as usize, IOEVENTFD_LEN);
}

#[test]
fn regs_from_the_first_run_dump() {
    // rbx = 0x6000, rip = 0x201000, rflags = 2: the PVH entry state the VMM set.
    let mut b = [0u8; REGS_LEN];
    b[8..16].copy_from_slice(&0x6000u64.to_le_bytes());
    b[128..136].copy_from_slice(&0x20_1000u64.to_le_bytes());
    b[136..144].copy_from_slice(&2u64.to_le_bytes());
    let r = Regs::parse(&b).unwrap();
    assert_eq!((r.rbx, r.rip, r.rflags, r.rax), (0x6000, 0x20_1000, 2, 0));
    let mut out = [0u8; REGS_LEN];
    r.encode(&mut out);
    assert_eq!(out, b);
    assert!(Regs::parse(&b[..100]).is_none());
}

#[test]
fn sregs_pvh_entry_state_roundtrips_and_maps_to_vmcb_attributes() {
    let flat_code = Segment { limit: 0xffff_ffff, selector: 8, ty: 11, present: 1, db: 1, s: 1, g: 1, ..Segment::default() };
    let flat_data = Segment { limit: 0xffff_ffff, selector: 0x10, ty: 3, present: 1, db: 1, s: 1, g: 1, ..Segment::default() };
    let s = Sregs {
        cs: flat_code,
        ds: flat_data,
        es: flat_data,
        fs: flat_data,
        gs: flat_data,
        ss: flat_data,
        tr: Segment { limit: 0x67, selector: 0x18, ty: 11, present: 1, ..Segment::default() },
        ldt: Segment { unusable: 1, ..Segment::default() },
        gdt: Dtable { base: 0x500, limit: 31 },
        idt: Dtable { base: 0x520, limit: 7 },
        cr0: 0x11,
        ..Sregs::default()
    };
    let mut b = [0u8; SREGS_LEN];
    s.encode(&mut b);
    assert_eq!(Sregs::parse(&b), Some(s));
    // type 11, S, P, D/B, G = 0xB | 0x10 | 0x80 | 0x400 | 0x800.
    assert_eq!(flat_code.vmcb_attrib(), 0xC9B);
    assert_eq!(flat_data.vmcb_attrib(), 0xC93);
    assert_eq!(s.ldt.vmcb_attrib(), 0);
    assert_eq!(Segment::from_vmcb(0, 0xffff_ffff, 8, 0xC9B).vmcb_attrib(), 0xC9B);
    assert!(Sregs::parse(&b[..300]).is_none());
}

#[test]
fn cpuid_entries_use_a_40_byte_stride_and_the_observed_leaf_zero() {
    // Entry 0 of the first SET_CPUID2: leaf 0, eax 0xd, "Auth" "cAMD" "enti".
    let e = CpuidEntry { function: 0, index: 0, flags: 0, eax: 0xd, ebx: 0x6874_7541, ecx: 0x444d_4163, edx: 0x6974_6e65 };
    let mut b = [0u8; CPUID_ENTRY_LEN];
    e.encode(&mut b);
    assert_eq!(&b[16..20], b"Auth");
    assert_eq!(&b[20..24], b"cAMD");
    assert_eq!(CpuidEntry::parse(&b), Some(e));
}

#[test]
fn msr_entries_and_list_bounds() {
    let m = MsrEntry { index: 0x1a0, data: 1 };
    let mut b = [0u8; MSR_ENTRY_LEN];
    m.encode(&mut b);
    assert_eq!(MsrEntry::parse(&b), Some(m));
    let mut hdr = [0u8; 8];
    hdr[0] = 11;
    assert_eq!(list_count(&hdr, MSR_ENTRY_LEN, LIST_HDR + 11 * MSR_ENTRY_LEN), Some(11));
    // A count larger than the buffer the VMM owns is refused, including overflowing ones.
    assert_eq!(list_count(&hdr, MSR_ENTRY_LEN, LIST_HDR + 10 * MSR_ENTRY_LEN), None);
    hdr = [0xff; 8];
    assert_eq!(list_count(&hdr, MSR_ENTRY_LEN, 4096), None);
}

fn region(slot: u32, gpa: u64, size: u64) -> Region {
    Region { slot, flags: 0, gpa, size, uaddr: 0x1_0003_c000 }
}

#[test]
fn memslot_observed_region_is_accepted_and_translated() {
    // From the census: slot 0, gpa 0, 128 MiB, uaddr 0x1_0003_c000.
    let mut raw = [0u8; ARG_LEN];
    raw[16..24].copy_from_slice(&0x0800_0000u64.to_le_bytes());
    raw[24..32].copy_from_slice(&0x1_0003_c000u64.to_le_bytes());
    let r = Region::parse(&raw).unwrap();
    assert_eq!((r.slot, r.gpa, r.size, r.uaddr), (0, 0, 0x0800_0000, 0x1_0003_c000));
    let mut t = Table::new();
    t.set(r, 0x40_0000).unwrap();
    assert_eq!(t.get(0).map(|s| s.slice_off), Some(0x40_0000));
    assert_eq!(t.slice_offset(0), Some(0x40_0000));
    assert_eq!(t.slice_offset(0x1234), Some(0x40_1234));
    assert_eq!(t.slice_offset(0x0800_0000), None);
    assert_eq!(t.user_addr(0x1000), Some(0x1_0003_d000));
}

#[test]
fn memslot_refusals() {
    let t = Table::new();
    assert_eq!(t.check(&region(MAX_SLOTS as u32, 0, PAGE)), Err(Refused::Slot));
    assert_eq!(t.check(&Region { flags: 1, ..region(0, 0, PAGE) }), Err(Refused::Flags));
    assert!(t.check(&Region { flags: READONLY, ..region(0, 0, PAGE) }).is_ok(), "QEMU's ROM slots");
    assert_eq!(t.check(&region(0, 0x800, PAGE)), Err(Refused::Geometry));
    assert_eq!(t.check(&region(0, 0, PAGE + 1)), Err(Refused::Geometry));
    assert_eq!(t.check(&region(0, GPA_LIMIT, PAGE)), Err(Refused::Geometry));
    assert_eq!(t.check(&region(0, u64::MAX - PAGE + 1, PAGE)), Err(Refused::Geometry));
    assert_eq!(t.check(&Region { uaddr: 0x1001, ..region(0, 0, PAGE) }), Err(Refused::UserRange));
    assert_eq!(t.check(&Region { uaddr: USER_TOP - 4096, ..region(0, 0, 2 * PAGE) }), Err(Refused::UserRange));
    assert_eq!(t.check(&Region { uaddr: u64::MAX - 4095, ..region(0, 0, PAGE) }), Err(Refused::UserRange));
    // The LAPIC page is the in-kernel LAPIC's; the rest of the 3-4 GiB window is the VMM's to fill
    // (QEMU's BIOS sits at 0xFFFC0000, a NIC option ROM at 0xFEB80000).
    assert_eq!(t.check(&region(0, LAPIC_PAGE, PAGE)), Err(Refused::Geometry));
    assert_eq!(t.check(&region(0, LAPIC_PAGE - PAGE, 2 * PAGE)), Err(Refused::Geometry));
    assert!(t.check(&region(0, 0xFFFC_0000, 0x4_0000)).is_ok());
    assert!(t.check(&region(0, 0xFEB8_0000, 0x4_0000)).is_ok());
    assert!(t.check(&region(0, LAPIC_PAGE + PAGE, PAGE)).is_ok());
}

#[test]
fn memslot_overlap_replace_and_delete() {
    let mut t = Table::new();
    t.set(region(0, 0, 4 * PAGE), 0x10_0000).unwrap();
    assert_eq!(t.set(region(1, 2 * PAGE, 4 * PAGE), 0), Err(Refused::Overlap));
    t.set(region(1, 4 * PAGE, PAGE), 0x20_0000).unwrap();
    // The same slot may be replaced (it does not overlap itself).
    t.set(region(0, 0, 2 * PAGE), 0x10_0000).unwrap();
    assert_eq!(t.iter().count(), 2);
    assert_eq!(t.slice_offset(3 * PAGE), None);
    // Size 0 deletes, whatever the other fields say; deleting again is fine.
    t.set(Region { flags: 7, ..region(1, 0x1234, 0) }, 0).unwrap();
    t.set(region(1, 0, 0), 0).unwrap();
    assert_eq!(t.iter().count(), 1);
    assert_eq!(t.slice_offset(4 * PAGE), None);
}

/// QEMU's PC layout as recorded (2 GiB, after SeaBIOS's shadow toggles): the low RAM split at
/// 4 KiB boundaries, one VMM range in two slots, slots in the 3-4 GiB window.
#[test]
fn memslot_qemu_pc_layout_is_accepted() {
    let ram = 0x7078_ee60_0000u64;
    let bios = 0x7078_ee20_0000u64;
    let mut t = Table::new();
    let mut set = |slot, gpa, size, uaddr| t.set(Region { slot, flags: 0, gpa, size, uaddr }, 0x1_0000_0000 + gpa).unwrap();
    set(0, 0, 0xc0000, ram);
    set(1, 0xc0000, 0x1000, ram + 0xc0000);
    set(2, 0xc1000, 0x3000, ram + 0xc1000);
    set(4, 0xc4000, 0x24000, ram + 0xc4000);
    set(5, 0xe8000, 0x8000, ram + 0xe8000);
    set(6, 0xf0000, 0x10000, ram + 0xf0000);
    set(7, 0x10_0000, 0x7ff0_0000, ram + 0x10_0000);
    set(3, 0xfffc_0000, 0x4_0000, bios);
    set(8, 0xfeb8_0000, 0x4_0000, 0x7078_ed60_0000);
    assert_eq!(t.iter().count(), 9);
    assert_eq!(t.user_addr(0xc2000), Some(ram + 0xc2000));
    assert_eq!(t.slice_offset(0xffff_fff0), Some(0x1_0000_0000 + 0xffff_fff0));
}

#[test]
fn fd_arguments_from_the_dumps() {
    // IRQFD {fd 0x0e, gsi 1}
    let mut b = [0u8; IRQFD_LEN];
    b[0] = 0x0e;
    b[4] = 1;
    assert_eq!(Irqfd::parse(&b), Some(Irqfd { fd: 14, gsi: 1, flags: 0, resample_fd: 0 }));
    // IOEVENTFD {datamatch 0, addr 0xc0001050, len 4, fd 8, flags 1}
    let mut e = [0u8; IOEVENTFD_LEN];
    e[8..16].copy_from_slice(&0xc000_1050u64.to_le_bytes());
    e[16] = 4;
    e[20] = 8;
    e[24] = 1;
    let io = Ioeventfd::parse(&e).unwrap();
    assert_eq!((io.addr, io.len, io.fd, io.flags), (0xc000_1050, 4, 8, 1));
    assert!(io.matches(false, 0xc000_1050, 4, 0));
    assert!(!io.matches(false, 0xc000_1050, 4, 1), "datamatch is on");
    assert!(!io.matches(false, 0xc000_1054, 4, 0));
    assert!(!io.matches(false, 0xc000_1050, 2, 0));
    assert!(!io.matches(true, 0xc000_1050, 4, 0), "an MMIO registration is not a port");
}

#[test]
fn run_page_io_and_mmio_records() {
    use crate::runpage::*;
    let mut p = [0u8; PAGE];
    set_io(&mut p, IO_OUT, 1, 0x3f8, u32::from(b'A'));
    assert_eq!(u32::from_le_bytes(p[8..12].try_into().unwrap()), 2);
    assert_eq!((p[off::IO_DIRECTION], p[off::IO_SIZE]), (IO_OUT, 1));
    assert_eq!(u16::from_le_bytes([p[off::IO_PORT], p[off::IO_PORT + 1]]), 0x3f8);
    assert_eq!(u32::from_le_bytes(p[off::IO_COUNT..off::IO_COUNT + 4].try_into().unwrap()), 1);
    assert_eq!(p[IO_DATA], b'A');
    // The VMM answers an IN by writing the data where data_offset points.
    p[IO_DATA] = 0x60;
    assert_eq!(io_in_value(&p, 1), 0x60);
    assert_eq!(io_in_value(&p, 4) & 0xff, 0x60);
    set_mmio(&mut p, 0xc000_1050, 4, true, 7);
    assert_eq!(u32::from_le_bytes(p[8..12].try_into().unwrap()), 6);
    assert_eq!(mmio_value(&p), 7);
    assert_eq!(p[off::MMIO_IS_WRITE], 1);
    assert!(!immediate_exit(&p));
}

#[test]
fn fpu_argument_maps_onto_the_fxsave_area() {
    let mut src = [0u8; FPU_LEN];
    src[0] = 0xAA; // st0 byte 0
    src[16 * 7 + 15] = 0xBB; // st7 last byte
    src[128] = 0x7f;
    src[129] = 0x03; // fcw 0x37f
    src[132] = 0xff; // ftwx
    src[152] = 0xCC; // xmm0 byte 0
    src[152 + 16 * 15 + 15] = 0xDD; // xmm15 last byte
    src[408] = 0x80;
    src[409] = 0x1f; // mxcsr 0x1f80
    let mut out = [0u8; 512];
    fpu_to_fxsave(&src, &mut out);
    assert_eq!(&out[0..2], &[0x7f, 0x03]);
    assert_eq!(out[4], 0xff);
    assert_eq!(&out[24..26], &[0x80, 0x1f]);
    assert_eq!(out[32], 0xAA);
    assert_eq!(out[32 + 16 * 7 + 15], 0xBB);
    assert_eq!(out[160], 0xCC);
    assert_eq!(out[160 + 16 * 15 + 15], 0xDD);
    assert_eq!(&out[28..32], &[0; 4], "mxcsr_mask is the CPU's to say");
}

/// QEMU's IOEVENTFD arguments as recorded: a modern virtio notify of any length (len 0), and a
/// legacy port notify with datamatch (`addr 0xc010, len 2, flags 3` = datamatch | pio).
#[test]
fn qemu_ioeventfds() {
    let mut b = [0u8; IOEVENTFD_LEN];
    b[8..16].copy_from_slice(&0xfebf_f000u64.to_le_bytes());
    b[20..24].copy_from_slice(&0x15u32.to_le_bytes());
    let any = Ioeventfd::parse(&b).unwrap();
    assert!(any.matches(false, 0xfebf_f000, 2, 7) && any.matches(false, 0xfebf_f000, 4, 0));
    let mut b = [0u8; IOEVENTFD_LEN];
    b[0..8].copy_from_slice(&1u64.to_le_bytes());
    b[8..16].copy_from_slice(&0xc010u64.to_le_bytes());
    b[16..20].copy_from_slice(&2u32.to_le_bytes());
    b[24..28].copy_from_slice(&3u32.to_le_bytes());
    let pio = Ioeventfd::parse(&b).unwrap();
    assert!(pio.matches(true, 0xc010, 2, 1));
    assert!(!pio.matches(true, 0xc010, 2, 0), "datamatch");
    assert!(!pio.matches(false, 0xc010, 2, 1), "a port registration is not MMIO");
}

/// SET_GSI_ROUTING as QEMU sent it: 48-byte entries, type 2 = MSI with address lo/hi and data at 16.
#[test]
fn gsi_routes_and_msi_decode() {
    let mut b = [0u8; 3 * ROUTE_LEN];
    for (i, (gsi, data)) in [(0u32, 0u32), (4, 0x8090), (24, 0x33)].into_iter().enumerate() {
        let e = &mut b[i * ROUTE_LEN..];
        e[0..4].copy_from_slice(&gsi.to_le_bytes());
        e[4..8].copy_from_slice(&ROUTE_MSI.to_le_bytes());
        if data != 0 {
            e[16..20].copy_from_slice(&0xfee0_0000u32.to_le_bytes());
            e[24..28].copy_from_slice(&data.to_le_bytes());
        }
    }
    let t = Routes::parse(&b, 3).unwrap();
    let Some(Target::Msi(m)) = t.lookup(24) else { panic!("gsi 24 routes to an MSI") };
    assert_eq!((m.dest(), m.vector(), m.delivery()), (0, 0x33, Delivery::Fixed));
    assert!(m.raises_vector());
    let Some(Target::Msi(m)) = t.lookup(4) else { panic!() };
    assert_eq!((m.vector(), m.delivery()), (0x90, Delivery::Fixed), "bit 15 is the trigger mode");
    assert!(m.level_triggered());
    let Some(Target::Msi(empty)) = t.lookup(0) else { panic!() };
    assert!(!empty.raises_vector(), "QEMU's placeholder routes carry vector 0");
    assert_eq!(t.lookup(5), None);
    assert!(Routes::parse(&b, MAX_ROUTES + 1).is_none());
    // SIGNAL_MSI {addr 0xfee01000 (APIC 1), data 0x4041 (vector 0x41, fixed, level)}
    let mut s = [0u8; MSI_LEN];
    s[0..4].copy_from_slice(&0xfee0_1000u32.to_le_bytes());
    s[8..12].copy_from_slice(&0x4041u32.to_le_bytes());
    let m = Msi::parse(&s).unwrap();
    assert_eq!((m.dest(), m.vector(), m.delivery()), (1, 0x41, Delivery::Fixed));
    let nmi = Msi { data: 0x400, ..m };
    assert!(!nmi.raises_vector());
}

#[test]
fn enable_cap_and_line_from_the_recording() {
    let mut b = [0u8; ENABLE_CAP_LEN];
    b[0] = 0x79;
    b[8] = 0x18;
    let c = EnableCap::parse(&b).unwrap();
    assert_eq!((c.cap, c.args[0]), (CAP_SPLIT_IRQCHIP, 24));
    let l = Line::parse(&[2, 0, 0, 0, 1, 0, 0, 0]).unwrap();
    assert_eq!((l.irq, l.level), (2, 1));
    assert_eq!(Req::decode(code_of(Op::EnableCap)).size as usize, ENABLE_CAP_LEN);
    assert_eq!(Req::decode(code_of(Op::SignalMsi)).size as usize, MSI_LEN);
    assert_eq!(Req::decode(code_of(Op::IrqLine)).size as usize, LINE_LEN);
}

/// SET_XSAVE and SIGNAL_MSI share number 0xA5; the whole word tells them apart.
#[test]
fn shared_request_numbers_decode_by_word() {
    assert_eq!(decode(0x5000_AEA5, Kind::Vcpu), Some(Op::SetXsave));
    assert_eq!(decode(0x4020_AEA5, Kind::Vm), Some(Op::SignalMsi));
    assert_eq!(decode(0x4020_AEA5, Kind::Vcpu), None);
    assert_eq!(Req::decode(code_of(Op::GetXsave)).size as usize, XSAVE_LEN);
    assert_eq!(Req::decode(code_of(Op::GetXcrs)).size as usize, XCRS_LEN);
    assert_eq!(Req::decode(code_of(Op::GetDebugregs)).size as usize, DEBUGREGS_LEN);
    assert_eq!(Req::decode(code_of(Op::GetOneReg)).size as usize, ONE_REG_LEN);
    assert_eq!(Req::decode(code_of(Op::GetClock)).size as usize, CLOCK_LEN);
    // GET_TSC_KHZ and ENABLE_CAP share the number 0xA3; only the size field tells them apart.
    assert_eq!(code_of(Op::GetTscKhz), 0x0000_AEA3);
    assert_ne!(code_of(Op::GetTscKhz), code_of(Op::EnableCap));
    assert_eq!(Req::decode(code_of(Op::GetVcpuEvents)).size as usize, EVENTS_LEN);
}

#[test]
fn xsave_xcrs_debugregs_one_reg() {
    let mut legacy = [0u8; 512];
    legacy[0..2].copy_from_slice(&0x037fu16.to_le_bytes());
    legacy[24..28].copy_from_slice(&0x7f80u32.to_le_bytes());
    legacy[160] = 0xaa;
    let mut img = [0u8; XSAVE_HEAD];
    xsave_from_fxsave(&legacy, &mut img);
    assert_eq!(&img[XSTATE_BV..XSTATE_BV + 8], &3u64.to_le_bytes());
    let mut back = [0u8; 512];
    fxsave_from_xsave(&img, &mut back);
    assert_eq!(back, legacy);
    // XSTATE_BV clear: both components read as their initial state, MXCSR kept.
    img[XSTATE_BV] = 0;
    fxsave_from_xsave(&img, &mut back);
    assert_eq!(&back[0..2], &0x037fu16.to_le_bytes());
    assert_eq!(back[160], 0);
    assert_eq!(&back[24..28], &0x7f80u32.to_le_bytes());

    let mut x = [0u8; XCRS_LEN];
    xcrs_encode(1, &mut x);
    assert_eq!(xcr0_of(&x), Some(1));
    x[8] = 1; // the only entry names XCR1
    assert_eq!(xcr0_of(&x), None);

    let mut dr = [0u8; DEBUGREGS_LEN];
    dr[32..40].copy_from_slice(&0xffff_0ff0u64.to_le_bytes());
    dr[40..48].copy_from_slice(&0x400u64.to_le_bytes());
    let regs = Debugregs::parse(&dr).unwrap();
    assert_eq!((regs.dr6, regs.dr7), (0xffff_0ff0, 0x400));
    let mut enc = [0u8; DEBUGREGS_LEN];
    regs.encode(&mut enc);
    assert_eq!(enc, dr);

    // GET_ONE_REG {id 0x2030000300000000, addr}: an 8-byte register.
    let mut o = [0u8; ONE_REG_LEN];
    o[0..8].copy_from_slice(&0x2030_0003_0000_0000u64.to_le_bytes());
    assert_eq!(OneReg::parse(&o).unwrap().size(), 8);
}

#[test]
fn run_page_string_io_and_interrupt_state() {
    let mut p = [0u8; crate::runpage::PAGE];
    crate::runpage::set_io_string(&mut p, crate::runpage::IO_OUT, 1, 0x15, 4);
    assert_eq!(p[crate::runpage::off::EXIT_REASON], 2);
    assert_eq!(&p[crate::runpage::off::IO_COUNT..crate::runpage::off::IO_COUNT + 4], &4u32.to_le_bytes());
    assert_eq!(crate::runpage::io_data(&mut p).len(), crate::runpage::IO_DATA_MAX);
    crate::runpage::set_interrupt_state(&mut p, true, true);
    assert_eq!((p[12], p[13]), (1, 1));
    p[0] = 1;
    assert!(crate::runpage::interrupt_window_requested(&p));
    crate::runpage::set_exit(&mut p, crate::runpage::Exit::IrqWindowOpen);
    assert_eq!(p[crate::runpage::off::EXIT_REASON], 7);
    // EXIT reason=26 union 90 ...: com0's level vector, as QEMU saw it on Linux KVM.
    crate::runpage::set_ioapic_eoi(&mut p, 0x90);
    assert_eq!((p[8], p[32]), (26, 0x90));
    crate::runpage::set_apic_state(&mut p, 2, 0xfee0_0900);
    assert_eq!(&p[16..32], &[2, 0, 0, 0, 0, 0, 0, 0, 0, 0x09, 0xe0, 0xfe, 0, 0, 0, 0]);
}

/// A backing moved onto a larger enclosing one: only the slots inside it follow.
#[test]
fn memslot_rebase() {
    let mut t = Table::new();
    t.set(region(0, 0, 2 * PAGE), 0x10_0000).unwrap();
    t.set(region(1, 0xe0000, PAGE), 0x20_1000).unwrap();
    t.rebase(0x20_0000, 0x2_0000, 0x30_0000);
    assert_eq!(t.slice_offset(0xe0000), Some(0x30_1000));
    assert_eq!(t.slice_offset(PAGE), Some(0x10_1000));
}
