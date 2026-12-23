//! What the API VM's guest sees in-kernel: the 8254, the 8259 pair and the local APIC (what
//! `CREATE_IRQCHIP`/`CREATE_PIT2` ask for), the remembered MSRs, and the rule for which ports
//! belong here. Every other port and every other MMIO address is the VMM's (an exit to userspace).
//!
//! A **split** platform (`ENABLE_CAP` 0x79, QEMU's `kernel-irqchip=split`) has only the local
//! APICs: the VMM keeps the 8259s, the I/O APIC and the 8254, so every port is the VMM's, and its
//! interrupts arrive as MSIs (`SIGNAL_MSI`, or a GSI the routing table sends to an MSI) and as
//! `INTERRUPT` (the 8259's output, which the vCPU holds itself) — `docs/archive/QEMU_KVM_ACCEL.md`.
//!
//! This is the `kvm0` platform (`kvm/linux.rs::Platform`) minus what the VMM emulates itself (the
//! 16550, the keyboard controller, the virtio devices). The interrupt arithmetic is the same and is
//! copied, not shared: `Platform` is welded to the console banner matcher and the `kvm0` guests.

use akuma_kvm_abi::irq::{Msi, Route, Routes, Target};
use akuma_svm_amd64 as svm;
use akuma_svm_amd64::devices::MsrStore;
use akuma_svm_amd64::lapic::{self, Lapic};
use akuma_svm_amd64::pic::PicPair;
use akuma_svm_amd64::pit::{self, Pit};
use akuma_svm_amd64::{Vmcb, save};

use super::MAX_VCPUS;
use crate::linux::{
    APIC_BASE_ADDR, APIC_BASE_BSP, APIC_BASE_ENABLE, MSR_APIC_BASE, MSR_CSTAR, MSR_EFER, MSR_FS_BASE, MSR_GS_BASE,
    MSR_KERNEL_GS_BASE, MSR_LSTAR, MSR_PAT, MSR_SFMASK, MSR_STAR, MSR_SYSENTER_CS, MSR_SYSENTER_EIP, MSR_SYSENTER_ESP,
    MSR_TSC,
};

/// Where an interrupt offered to the guest came from.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Source {
    Pic,
    Lapic,
    /// The VMM's 8259 (`INTERRUPT`), held by the vCPU.
    Ext,
}

#[derive(Clone, Copy)]
pub(super) struct Offer {
    pub vector: u8,
    pub source: Source,
}

/// Remembered MSRs per vCPU (beyond the ones the VMCB carries). A write of zero to one not held
/// takes no slot: it already reads zero.
const MSRS: usize = 64;

/// The local-APIC registers a `SET_LAPIC` image writes, in order: the timer's initial count last
/// (it starts the timer). Never the ICR (a write sends an IPI) or the EOI and ESR (write actions).
const LAPIC_IMAGE_WRITES: [u64; 13] = [0x20, 0x80, 0xD0, 0xE0, 0xF0, 0x2F0, 0x320, 0x330, 0x340, 0x350, 0x360, 0x370, 0x3E0];

pub(super) struct Platform {
    /// The 8254 and the 8259s are here (a `CREATE_IRQCHIP` platform), not the VMM's (a split one).
    legacy: bool,
    pit: Pit,
    pic: PicPair,
    lapics: [Lapic; MAX_VCPUS],
    apic_bases: [u64; MAX_VCPUS],
    msrs: [MsrStore<MSRS>; MAX_VCPUS],
    routes: Routes,
    /// The table a `SET_GSI_ROUTING` is being read into, swapped in whole when it is complete: the
    /// VMM replaces routes while the guest runs, and a line raised or a vector ended against a
    /// half-written table is lost for good (the VMM's I/O APIC has already set Remote IRR).
    staging: Routes,
    /// GSIs `0..pins` are the VMM's I/O APIC pins (`ENABLE_CAP` 0x79's argument): their routes say
    /// which vectors arrive level-triggered and need their EOI reported.
    pins: u32,
}

impl Platform {
    pub(super) fn new() -> Self {
        let mut lapics = [const { Lapic::new() }; MAX_VCPUS];
        let mut i = 0;
        while i < MAX_VCPUS {
            lapics[i] = Lapic::new().with_id(i as u8);
            i += 1;
        }
        // What firmware leaves behind: the APIC enabled at its default base, processor 0 the BSP.
        let mut apic_bases = [lapic::DEFAULT_BASE | APIC_BASE_ENABLE; MAX_VCPUS];
        apic_bases[0] |= APIC_BASE_BSP;
        Self {
            legacy: true,
            pit: Pit::new(),
            pic: PicPair::new(),
            lapics,
            apic_bases,
            msrs: [const { MsrStore::new() }; MAX_VCPUS],
            routes: Routes::new(),
            staging: Routes::new(),
            pins: 0,
        }
    }

    /// Only the local APICs: the VMM keeps the 8259s, the I/O APIC and the 8254.
    pub(super) fn new_split(pins: u32) -> Self {
        Self { legacy: false, pins: pins.min(akuma_kvm_abi::irq::MAX_ROUTES as u32), ..Self::new() }
    }

    /// Is `vector` one the VMM's I/O APIC sends level-triggered (so the guest's EOI of it must reach
    /// the VMM)?
    pub(super) fn level_pin_vector(&self, vector: u8) -> bool {
        !self.legacy
            && (0..self.pins).any(|gsi| {
                matches!(self.routes.lookup(gsi), Some(Target::Msi(m)) if m.raises_vector() && m.vector() == vector && m.level_triggered())
            })
    }

    /// Start reading a new routing table (the start of a `SET_GSI_ROUTING`); the live one stays.
    pub(super) fn begin_routes(&mut self) {
        self.staging = Routes::new();
    }

    /// Entry `i` of the table being read.
    pub(super) fn stage_route(&mut self, i: usize, r: Option<Route>) -> bool {
        self.staging.set(i, r)
    }

    /// Make the table read since [`Platform::begin_routes`] the live one, in one step.
    pub(super) fn commit_routes(&mut self) {
        core::mem::swap(&mut self.routes, &mut self.staging);
    }

    /// Print the routes of GSIs 0..24 that send an MSI: gsi, vector, trigger (`L` level, `E` edge).
    pub(super) fn print_pin_routes(&self) {
        let s = akuma_kernel_amd64::drivers::services::serial::puts;
        s("[kvmapi] pin routes:");
        for gsi in 0..24u32 {
            if let Some(Target::Msi(m)) = self.routes.lookup(gsi) {
                s(" ");
                akuma_kernel_amd64::drivers::services::serial::put_dec(u64::from(gsi));
                s(":0x");
                akuma_kernel_amd64::drivers::services::serial::put_hexn(u64::from(m.vector()), 2);
                s(if m.data & (1 << 15) != 0 { "L" } else { "E" });
            }
        }
        s("\n");
    }

    /// Deliver an MSI: a fixed or lowest-priority vector to the local APIC it names (broadcast and
    /// lowest priority go to processor 0's). False for what this model does not deliver (NMI,
    /// INIT, SMI, ExtINT, a vector below 16, an absent destination).
    pub(super) fn deliver_msi(&mut self, m: &Msi) -> bool {
        if !m.raises_vector() {
            return false;
        }
        let dest = m.dest();
        let cpu = if dest == 0xFF { Some(0) } else { self.lapics.iter().position(|l| l.id() == dest) };
        match cpu {
            Some(c) => {
                self.lapics[c].raise(m.vector());
                true
            }
            None => false,
        }
    }

    /// A GSI went to `level` (`IRQ_LINE`, an interrupt eventfd): what the routing table says, or
    /// the 8259 pin of the same number on a legacy platform with no route for it.
    pub(super) fn set_gsi(&mut self, gsi: u32, level: bool) -> bool {
        match self.routes.lookup(gsi) {
            Some(Target::Msi(m)) => !level || self.deliver_msi(&m),
            Some(Target::Pin { pin, .. }) if self.legacy && pin < 16 => {
                if level {
                    self.pic.raise(pin as u8);
                }
                true
            }
            None if self.legacy && gsi < 16 => {
                if level {
                    self.pic.raise(gsi as u8);
                }
                true
            }
            _ => false,
        }
    }

    /// `GET_LAPIC`: processor `cpu`'s register page as the guest would read it, a register per
    /// 16 bytes (the EOI register, write-only, reads zero).
    pub(super) fn lapic_image(&mut self, cpu: usize, now: u64, out: &mut [u8; 1024]) {
        out.fill(0);
        let l = &mut self.lapics[cpu];
        let mut off = 0x20u64;
        while off < 0x400 {
            if off != 0xB0 {
                let v = l.read(off, now);
                out[off as usize..off as usize + 4].copy_from_slice(&v.to_le_bytes());
            }
            off += 0x10;
        }
    }

    /// `SET_LAPIC`: write the image's configuration registers back (pending and in-service
    /// vectors are not restored: a VMM sets this image at reset, when there are none).
    pub(super) fn set_lapic_image(&mut self, cpu: usize, now: u64, img: &[u8; 1024]) {
        let l = &mut self.lapics[cpu];
        let word = |o: u64| u32::from_le_bytes([img[o as usize], img[o as usize + 1], img[o as usize + 2], img[o as usize + 3]]);
        for off in LAPIC_IMAGE_WRITES {
            l.write(off, word(off), now);
        }
        l.write(0x380, word(0x380), now);
    }

    pub(super) fn lapic(&mut self, cpu: usize) -> &mut Lapic {
        &mut self.lapics[cpu]
    }

    pub(super) fn set_apic_base(&mut self, cpu: usize, v: u64) {
        self.apic_bases[cpu] = v;
    }

    pub(super) fn apic_base(&self, cpu: usize) -> u64 {
        self.apic_bases[cpu]
    }

    /// Is processor `cpu`'s local APIC on, and where does its page sit?
    pub(super) fn lapic_page(&self, cpu: usize) -> Option<u64> {
        let base = self.apic_bases[cpu];
        (base & APIC_BASE_ENABLE != 0).then_some(base & APIC_BASE_ADDR)
    }

    /// Bring every source `cpu` sees up to `now_us` and say which vector, if any, it is offered.
    pub(super) fn offer(&mut self, cpu: usize, now_us: u64) -> Option<Offer> {
        if !self.legacy {
            self.lapic_page(cpu)?;
            let lapic = &mut self.lapics[cpu];
            lapic.poll(lapic::bus_ticks_from_us(now_us));
            return lapic.pending().map(|vector| Offer { vector, source: Source::Lapic });
        }
        if cpu == 0 && self.pit.take_irq0(pit::ticks_from_us(now_us)) {
            self.pic.raise(0);
        }
        if self.lapic_page(cpu).is_some() {
            let lapic = &mut self.lapics[cpu];
            lapic.poll(lapic::bus_ticks_from_us(now_us));
            if let Some(vector) = lapic.pending() {
                return Some(Offer { vector, source: Source::Lapic });
            }
            // The virtual wire: with LINT0 in ExtINT mode the PIC's output reaches the processor.
            if cpu == 0 && lapic.lint0_extint() {
                return self.pic.pending().map(|vector| Offer { vector, source: Source::Pic });
            }
            return None;
        }
        if cpu == 0 { self.pic.pending().map(|vector| Offer { vector, source: Source::Pic }) } else { None }
    }

    /// `cpu` took `offer`: the INTA cycle. False if the PIC acknowledged a different vector.
    pub(super) fn accept(&mut self, cpu: usize, offer: Offer) -> bool {
        match offer.source {
            Source::Pic => self.pic.acknowledge() == Some(offer.vector),
            Source::Lapic => {
                self.lapics[cpu].acknowledge(offer.vector);
                true
            }
            Source::Ext => true,
        }
    }

    /// `cpu` left the guest without taking `offer`, which was acknowledged when it was injected
    /// (a local APIC vector): requested again. Other sources are acknowledged after the exit.
    pub(super) fn unaccept(&mut self, cpu: usize, offer: Offer) {
        if offer.source == Source::Lapic {
            self.lapics[cpu].unacknowledge(offer.vector);
        }
    }

    /// The host `uptime_us` at which `cpu`'s earliest timer next has something to deliver.
    pub(super) fn next_event_us(&self, cpu: usize) -> Option<u64> {
        let pit = if cpu == 0 && self.legacy { self.pit.next_irq0_tick().map(pit::us_from_ticks) } else { None };
        if self.lapic_page(cpu).is_none() {
            return pit;
        }
        let lapic = &self.lapics[cpu];
        let per_us = lapic::bus_ticks_from_us(1);
        let apic = lapic.next_event().map(|t| t.div_ceil(per_us));
        match (apic, if lapic.lint0_extint() { pit } else { None }) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Could an interrupt ever reach `cpu`, halted with `IF` set?
    /// The interrupt state a stuck idle vCPU is waiting on (the `kvmapi` census instrument):
    /// PIC vector offered (0xffff none), master/slave masks, LAPIC pending vector (0xffff none), PPR,
    /// LVT timer, timer initial count, and whether LINT0 passes the PIC through.
    pub(super) fn irq_state(&mut self, cpu: usize, now: u64) -> [u32; 8] {
        let none = |v: Option<u8>| v.map_or(0xffff, u32::from);
        let l = &mut self.lapics[cpu];
        [
            self.pic.pending().map_or(0xffff, u32::from),
            u32::from(self.pic.read(0x21).unwrap_or(0)),
            u32::from(self.pic.read(0xA1).unwrap_or(0)),
            none(l.pending()),
            u32::from(l.ppr()),
            l.read(0x320, now),
            l.read(0x380, now),
            u32::from(l.lint0_extint()),
        ]
    }

    pub(super) fn can_wake(&self, cpu: usize) -> bool {
        let pit = cpu == 0 && self.legacy && self.pit.next_irq0_tick().is_some();
        if self.lapic_page(cpu).is_none() {
            return pit;
        }
        let lapic = &self.lapics[cpu];
        lapic.next_event().is_some() || (lapic.lint0_extint() && pit)
    }

    /// `IN` from a port this platform owns; `None` is "the VMM's".
    pub(super) fn io_in(&mut self, port: u16, now_ticks: u64) -> Option<u32> {
        if !self.legacy {
            return None;
        }
        Some(match port {
            0x20 | 0x21 | 0xA0 | 0xA1 => u32::from(self.pic.read(port).unwrap_or(0xFF)),
            0x4D0 | 0x4D1 => 0,
            0x40..=0x43 => u32::from(self.pit.read((port - 0x40) as u8, now_ticks)),
            0x61 => u32::from(self.pit.port_b_read(now_ticks)),
            _ => return None,
        })
    }

    /// `OUT` to a port this platform owns; false is "the VMM's".
    pub(super) fn io_out(&mut self, port: u16, val: u32, now_ticks: u64) -> bool {
        if !self.legacy {
            return false;
        }
        match port {
            0x20 | 0x21 | 0xA0 | 0xA1 => {
                self.pic.write(port, val as u8);
            }
            0x4D0 | 0x4D1 => {}
            0x40..=0x43 => self.pit.write((port - 0x40) as u8, val as u8, now_ticks),
            0x61 => self.pit.port_b_write(val as u8, now_ticks),
            _ => return false,
        }
        true
    }

    /// `RDMSR`: the VMCB-backed registers read their save-area field; the rest read what was last
    /// written, or zero.
    pub(super) fn rdmsr(&self, cpu: usize, v: &Vmcb<'_>, msr: u32) -> u64 {
        match msr {
            MSR_EFER => v.efer() & !svm::msr::EFER_SVME,
            MSR_STAR => v.save64(save::STAR),
            MSR_LSTAR => v.save64(save::LSTAR),
            MSR_CSTAR => v.save64(save::CSTAR),
            MSR_SFMASK => v.save64(save::SFMASK),
            MSR_FS_BASE => v.seg(save::FS).base,
            MSR_GS_BASE => v.seg(save::GS).base,
            MSR_KERNEL_GS_BASE => v.save64(save::KERNEL_GS_BASE),
            MSR_SYSENTER_CS => v.save64(save::SYSENTER_CS),
            MSR_SYSENTER_ESP => v.save64(save::SYSENTER_ESP),
            MSR_SYSENTER_EIP => v.save64(save::SYSENTER_EIP),
            MSR_PAT => v.save64(save::G_PAT),
            MSR_TSC => akuma_cpu::tsc::rdtsc(),
            MSR_APIC_BASE => self.apic_bases[cpu],
            _ => self.msrs[cpu].get(msr).unwrap_or(0),
        }
    }

    /// `WRMSR`. False if the remembered-MSR table is full.
    pub(super) fn wrmsr(&mut self, cpu: usize, v: &mut Vmcb<'_>, msr: u32, val: u64) -> bool {
        match msr {
            MSR_EFER => {
                // LMA is the hardware's to set; SVME must stay on or VMRUN refuses the guest.
                let keep = v.efer() & svm::msr::EFER_LMA;
                v.set_efer((val & !svm::msr::EFER_LMA) | keep | svm::msr::EFER_SVME);
            }
            MSR_STAR => v.set_save64(save::STAR, val),
            MSR_LSTAR => v.set_save64(save::LSTAR, val),
            MSR_CSTAR => v.set_save64(save::CSTAR, val),
            MSR_SFMASK => v.set_save64(save::SFMASK, val),
            MSR_FS_BASE => {
                let mut s = v.seg(save::FS);
                s.base = val;
                v.set_seg(save::FS, s);
            }
            MSR_GS_BASE => {
                let mut s = v.seg(save::GS);
                s.base = val;
                v.set_seg(save::GS, s);
            }
            MSR_KERNEL_GS_BASE => v.set_save64(save::KERNEL_GS_BASE, val),
            MSR_SYSENTER_CS => v.set_save64(save::SYSENTER_CS, val),
            MSR_SYSENTER_ESP => v.set_save64(save::SYSENTER_ESP, val),
            MSR_SYSENTER_EIP => v.set_save64(save::SYSENTER_EIP, val),
            MSR_PAT => v.set_save64(save::G_PAT, val),
            // Base and enable are the guest's; the BSP flag is ours.
            MSR_APIC_BASE => {
                let bsp = if cpu == 0 { APIC_BASE_BSP } else { 0 };
                self.apic_bases[cpu] = (val & (APIC_BASE_ADDR | APIC_BASE_ENABLE)) | bsp;
            }
            _ if val == 0 && self.msrs[cpu].get(msr).is_none() => {}
            _ => return self.msrs[cpu].set(msr, val),
        }
        true
    }
}
