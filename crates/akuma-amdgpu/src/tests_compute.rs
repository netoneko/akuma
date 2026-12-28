//! The compute bring-up against a register file that records every write.
extern crate std;
use std::collections::HashMap;
use std::vec::Vec;

use crate::Regs;
use crate::compute::{self, Block, Hub, Queue, QueueError, pm4, regs::*};
use crate::discovery::{Ip, MAX_BASES};

/// GC 11.5.3 on the yoga7: segment bases from IP discovery.
fn gc() -> Ip {
    let mut bases = [0; MAX_BASES];
    bases[..4].copy_from_slice(&[0x1260, 0xa000, 0x2402c00, 0x3c02c000]);
    Ip { hw_id: 11, instance: 0, major: 11, minor: 5, revision: 3, bases, count: 4 }
}

#[derive(Default)]
struct File {
    regs: HashMap<u32, u32>,
    writes: Vec<(u32, u32)>,
}

impl Regs for File {
    fn read(&mut self, i: u32) -> u32 {
        self.regs.get(&i).copied().unwrap_or(0)
    }
    fn write(&mut self, i: u32, v: u32) {
        self.regs.insert(i, v);
        self.writes.push((i, v));
    }
    fn delay_us(&mut self, _: u32) {}
}

fn idx(ip: &Ip, r: (usize, u32)) -> u32 {
    ip.reg(r.0, r.1).unwrap()
}

fn queue() -> Queue {
    Queue {
        me: 1,
        pipe: 0,
        queue: 0,
        ring: 0x80_1100_0000,
        ring_bytes: 4096,
        eop: 0x80_1100_1000,
        mqd: 0x80_1100_2000,
        rptr_report: 0x80_1100_3000,
        wptr_poll: 0x80_1100_3008,
        doorbell_dw: 6,
    }
}

#[test]
fn fields_and_queue_encodings() {
    assert_eq!(compute::field(0x0000_3f00, 5), 0x500);
    assert_eq!(compute::set(0xffff_ffff, 0x0000_00f0, 2), 0xffff_ff2f);
    let q = queue();
    // QUEUE_SIZE: 2^(n+1) dwords = 1024 dwords; RPTR_BLOCK_SIZE 9 (a 4 KiB page).
    assert_eq!(q.pq_control() & CP_HQD_PQ_CONTROL__QUEUE_SIZE, 9 << CP_HQD_PQ_CONTROL__QUEUE_SIZE.trailing_zeros());
    assert_eq!((q.pq_control() & CP_HQD_PQ_CONTROL__RPTR_BLOCK_SIZE) >> CP_HQD_PQ_CONTROL__RPTR_BLOCK_SIZE.trailing_zeros(), 9);
    for m in [CP_HQD_PQ_CONTROL__UNORD_DISPATCH, CP_HQD_PQ_CONTROL__PRIV_STATE, CP_HQD_PQ_CONTROL__KMD_QUEUE] {
        assert_ne!(q.pq_control() & m, 0);
    }
    assert_eq!(q.pq_control() & CP_HQD_PQ_CONTROL__TUNNEL_DISPATCH, 0);
    // EOP: 2048 bytes = 512 dwords = 2^(8+1).
    assert_eq!((Queue::eop_control() & CP_HQD_EOP_CONTROL__EOP_SIZE) >> CP_HQD_EOP_CONTROL__EOP_SIZE.trailing_zeros(), 8);
    let db = q.doorbell_control();
    assert_eq!((db & CP_HQD_PQ_DOORBELL_CONTROL__DOORBELL_OFFSET) >> CP_HQD_PQ_DOORBELL_CONTROL__DOORBELL_OFFSET.trailing_zeros(), 6);
    assert_ne!(db & CP_HQD_PQ_DOORBELL_CONTROL__DOORBELL_EN, 0);
}

#[test]
fn pm4_packets() {
    // `PACKET3(PACKET3_SET_UCONFIG_REG, 1)`: SCRATCH_REG0 is absolute 0xa000 + 0x2040.
    let scratch = idx(&gc(), SCRATCH_REG0);
    assert_eq!(scratch, 0xc040);
    assert_eq!(pm4::set_uconfig_reg(scratch, 0xdead_beef), [0xc001_7900, 0x40, 0xdead_beef]);
    assert_eq!(pm4::write_data(crate::GpuAddr::new(0x80_1100_3104), 7), [0xc003_3700, 0x0010_0500, 0x1100_3104, 0x80, 7]);
    // `PACKET3(PACKET3_RELEASE_MEM, 6)` as `gfx_v11_0_ring_emit_fence` emits it, 64-bit data.
    let f = pm4::release_mem(crate::GpuAddr::new(0x80_1100_3200), 0x1_0000_0002);
    assert_eq!(f[0], 0xc006_4900);
    assert_eq!(f[1], 0x0660_3514);
    assert_eq!(f[2], 0x4000_0000);
    assert_eq!(&f[3..], &[0x1100_3200, 0x80, 2, 1, 0]);
}

#[test]
fn hqd_load_programs_the_selected_queue_and_activates_it_last() {
    let ip = gc();
    let mut f = File::default();
    let q = queue();
    compute::hqd_load(&mut Block { regs: &mut f, ip: &ip }, &q).unwrap();
    let grbm = idx(&ip, GRBM_GFX_CNTL);
    let sel: Vec<u32> = f.writes.iter().filter(|w| w.0 == grbm).map(|w| w.1).collect();
    assert_eq!(sel, [compute::field(GRBM_GFX_CNTL__MEID, 1), 0], "ME1 selected, then back to 0");
    let pos = |r| f.writes.iter().position(|w| w.0 == idx(&ip, r)).unwrap();
    assert!(pos(CP_HQD_PQ_BASE) < pos(CP_HQD_ACTIVE));
    assert!(pos(CP_HQD_PQ_CONTROL) < pos(CP_HQD_ACTIVE));
    assert!(pos(CP_HQD_ACTIVE) < pos(CP_PQ_STATUS));
    assert!(pos(CP_HQD_ACTIVE) < f.writes.iter().rposition(|w| w.0 == grbm).unwrap());
    let r = |f: &File, reg| f.regs[&idx(&ip, reg)];
    assert_eq!(r(&f, CP_HQD_PQ_BASE), 0x8011_0000);
    assert_eq!(r(&f, CP_HQD_PQ_BASE_HI), 0);
    assert_eq!(r(&f, CP_HQD_EOP_BASE_ADDR), 0x8011_0010);
    assert_eq!(r(&f, CP_MQD_BASE_ADDR), 0x1100_2000);
    assert_eq!(r(&f, CP_MQD_BASE_ADDR_HI), 0x80);
    assert_eq!(r(&f, CP_HQD_ACTIVE), 1);
    assert_eq!(r(&f, CP_MEC_DOORBELL_RANGE_LOWER), 0);
    assert_ne!(r(&f, CP_PQ_STATUS) & CP_PQ_STATUS__DOORBELL_ENABLE, 0);
}

#[test]
fn hqd_load_refuses_bad_queues_and_a_queue_that_never_drains() {
    let ip = gc();
    let mut f = File::default();
    let mut q = queue();
    q.ring_bytes = 3000;
    assert_eq!(compute::hqd_load(&mut Block { regs: &mut f, ip: &ip }, &q), Err(QueueError::RingSize(3000)));
    let mut q = queue();
    q.eop += 0x10;
    assert_eq!(compute::hqd_load(&mut Block { regs: &mut f, ip: &ip }, &q), Err(QueueError::Unaligned("eop")));
    assert!(f.writes.is_empty(), "refused before touching the hardware");
    // An active HQD that ignores the dequeue request.
    f.regs.insert(idx(&ip, CP_HQD_ACTIVE), 1);
    assert_eq!(compute::hqd_load(&mut Block { regs: &mut f, ip: &ip }, &queue()), Err(QueueError::Busy));
    assert_eq!(f.regs[&idx(&ip, GRBM_GFX_CNTL)], 0, "GRBM deselected on the error path too");
}

/// A queue whose waves end only when `kill` has been written with `with`.
struct Hung {
    f: File,
    active: u32,
    kill: u32,
    with: u32,
}

impl Regs for Hung {
    fn read(&mut self, i: u32) -> u32 {
        self.f.read(i)
    }
    fn write(&mut self, i: u32, v: u32) {
        self.f.write(i, v);
        if i == self.kill && v == self.with {
            self.f.regs.insert(self.active, 0);
        }
    }
    fn delay_us(&mut self, _: u32) {}
}

#[test]
fn a_queue_is_drained_if_it_can_be_and_reset_if_not() {
    use compute::Stopped;
    let ip = gc();
    let (active, deq, spi) = (idx(&ip, CP_HQD_ACTIVE), idx(&ip, CP_HQD_DEQUEUE_REQUEST), idx(&ip, SPI_COMPUTE_QUEUE_RESET));
    let stop = |kill, with, on: u32| {
        let mut h = Hung { f: File::default(), active, kill, with };
        h.f.regs.insert(active, on);
        let r = compute::queue_stop(&mut Block { regs: &mut h, ip: &ip }, 1, 0, 0);
        (r, h.f)
    };
    let (r, f) = stop(deq, 1, 0);
    assert_eq!(r, Ok(Stopped::Idle));
    assert!(f.writes.iter().all(|w| w.0 == idx(&ip, GRBM_GFX_CNTL)), "an idle queue is left alone");
    let (r, f) = stop(deq, 1, 1);
    assert_eq!(r, Ok(Stopped::Drained));
    assert!(f.writes.iter().all(|w| w.0 != spi), "no reset for a queue that drains");
    let (r, f) = stop(spi, 1, 1);
    assert_eq!(r, Ok(Stopped::Reset));
    let pos = |w| f.writes.iter().position(|x| *x == w).unwrap();
    assert!(pos((deq, 1)) < pos((deq, 2)) && pos((deq, 2)) < pos((spi, 1)));
    assert!(pos((spi, 1)) < pos((idx(&ip, RLC_SAFE_MODE), RLC_SAFE_MODE__CMD)), "out of safe mode afterwards");
    assert_eq!(stop(u32::MAX, 0, 1).0, Err(QueueError::Busy));
}

#[test]
fn a_dequeue_left_pending_does_not_take_the_new_queue_down() {
    let ip = gc();
    let mut f = File::default();
    // An earlier load gave up; the queue went idle afterwards with the request still set.
    f.regs.insert(idx(&ip, CP_HQD_DEQUEUE_REQUEST), 2);
    f.regs.insert(idx(&ip, CP_HQD_PQ_RPTR), 77);
    compute::hqd_load(&mut Block { regs: &mut f, ip: &ip }, &queue()).unwrap();
    assert_eq!((f.regs[&idx(&ip, CP_HQD_DEQUEUE_REQUEST)], f.regs[&idx(&ip, CP_HQD_PQ_RPTR)]), (0, 0));
    let pos = |r| f.writes.iter().position(|w| w.0 == idx(&ip, r)).unwrap();
    assert!(pos(CP_HQD_DEQUEUE_REQUEST) < pos(CP_HQD_ACTIVE));
}

#[test]
fn a_fault_is_taken_once() {
    use crate::gart::{regs as gr, take_fault};
    let ip = gc();
    let mut f = File::default();
    assert_eq!(take_fault(&mut Block { regs: &mut f, ip: &ip }), None);
    assert!(f.writes.is_empty());
    f.regs.insert(idx(&ip, gr::GCVM_L2_PROTECTION_FAULT_CNTL), 0x3ffc_0000);
    f.regs.insert(idx(&ip, gr::GCVM_L2_PROTECTION_FAULT_STATUS), 0x0010_1031);
    f.regs.insert(idx(&ip, gr::GCVM_L2_PROTECTION_FAULT_ADDR_LO32), 0x1234_5678);
    f.regs.insert(idx(&ip, gr::GCVM_L2_PROTECTION_FAULT_ADDR_HI32), 0x1);
    assert_eq!(take_fault(&mut Block { regs: &mut f, ip: &ip }), Some((0x0010_1031, 0x1123_4567_8000)));
    assert_eq!(f.writes, [(idx(&ip, gr::GCVM_L2_PROTECTION_FAULT_CNTL), 0x3ffc_0001)], "only the clear bit is added");
}

#[test]
fn hub_enable_turns_on_vmid0_over_the_system_aperture() {
    let ip = gc();
    let mut f = File::default();
    // As read on the yoga7 with GFX up: TLB on with ECO_BITS, L2 off, context 0 off.
    f.regs.insert(idx(&ip, GCMC_VM_MX_L1_TLB_CNTL), 0x501);
    f.regs.insert(idx(&ip, GCVM_L2_CNTL), 0x0008_0602);
    f.regs.insert(idx(&ip, GCVM_CONTEXT0_CNTL), 0x01ff_fe00);
    let h = Hub { default_page: 0x4_7100_4000, fault_page: 0x4_7100_5000, page_table: 0x4_7100_6000 };
    compute::hub_enable(&mut Block { regs: &mut f, ip: &ip }, &h);
    let r = |reg| f.regs[&idx(&ip, reg)];
    let get = |v: u32, m: u32| (v & m) >> m.trailing_zeros();
    let tlb = r(GCMC_VM_MX_L1_TLB_CNTL);
    assert_eq!(get(tlb, GCMC_VM_MX_L1_TLB_CNTL__SYSTEM_ACCESS_MODE), 3);
    assert_eq!(get(tlb, GCMC_VM_MX_L1_TLB_CNTL__MTYPE), compute::MTYPE_UC);
    assert_eq!(get(tlb, GCMC_VM_MX_L1_TLB_CNTL__ECO_BITS), 0);
    assert_eq!(get(r(GCVM_L2_CNTL), GCVM_L2_CNTL__ENABLE_L2_CACHE), 1);
    let ctx = r(GCVM_CONTEXT0_CNTL);
    assert_eq!(get(ctx, GCVM_CONTEXT0_CNTL__ENABLE_CONTEXT), 1);
    assert_eq!(ctx & 0x01ff_fe00, 0x01ff_fe00, "the fault-enable bits the firmware set survive");
    assert_eq!(r(GCVM_CONTEXT0_PAGE_TABLE_BASE_ADDR_LO32), 0x7100_6001, "PDE: physical address | VALID");
    assert_eq!(r(GCVM_CONTEXT0_PAGE_TABLE_BASE_ADDR_HI32), 4);
    assert_eq!(r(GCMC_VM_AGP_BOT), 0x00ff_ffff);
    assert_eq!(r(GCMC_VM_SYSTEM_APERTURE_DEFAULT_ADDR_LSB), 0x47_1004);
    assert_eq!(r(GCVM_L2_PROTECTION_FAULT_DEFAULT_ADDR_LO32), 0x47_1005);
}
