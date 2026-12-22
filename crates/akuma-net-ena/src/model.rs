//! A simulated ENA device for host tests.
//!
//! Compiles only under the `model` feature (dev-dependencies enable it; the
//! kernel never does). [`Model`] is the device side: it owns the register
//! file and the nine DMA regions the driver sees through [`FakeRegs`] /
//! [`FakeMems`], and reacts to the driver's writes the way the spec says
//! hardware must — admin commands complete with phase bits, TX descriptors
//! are consumed on the doorbell and captured, frames injected with
//! [`Model::deliver_frame`] come back out of `poll_rx`.
//!
//! Everything runs in one `RefCell` because the driver holds the two trait
//! halves as separate values while the device state — registers, regions,
//! cursors — is shared between them, exactly as a real BAR and DMA memory are
//! shared between MMIO and DMA.


extern crate alloc;

use alloc::rc::Rc;
use alloc::vec::Vec;
use core::cell::RefCell;

use crate::admin;
use crate::datapath::{self, RXC_FIRST, RXC_LAST};
use crate::mem::{DmaMem, Mems};
use crate::regs as r;

const DEPTH: usize = 64;
const BUF_LEN: usize = 2048;

// Fake bus addresses. Any distinct, 48-bit-clean values will do; the driver
// only checks they fit its DMA width and match what descriptors say.
const AQ_BASE: u64 = 0x4000_0000;
const ACQ_BASE: u64 = 0x4000_1000;
const AENQ_BASE: u64 = 0x4000_2000;
const TX_SQ_BASE: u64 = 0x4000_3000;
const TX_CQ_BASE: u64 = 0x4000_3800;
const RX_SQ_BASE: u64 = 0x4000_3c00;
const RX_CQ_BASE: u64 = 0x4000_4000;
const RX_BUFS_BASE: u64 = 0x4000_8000;
const TX_BUFS_BASE: u64 = 0x4002_8000;

// Runtime doorbell offsets handed out by CREATE_SQ / CREATE_CQ responses.
const TX_DB_OFF: u32 = 0x80;
const RX_DB_OFF: u32 = 0x84;
const TX_CQ_DB_OFF: u32 = 0x90;
const RX_CQ_DB_OFF: u32 = 0x94;
// delay_us accumulates here, so tests can watch virtual time move.
const VIRT_TIME_OFF: u32 = 0x9c;

#[allow(clippy::struct_excessive_bools)] // a device model: each bool is one register-visible state bit
struct Inner {
    // --- register file: offsets 0x00..0xa0 ---
    regs: [u32; 0xa0 / 4],
    // --- the nine regions ---
    aq: [u32; 32 * 16],
    acq: [u32; 32 * 16],
    aenq: [u32; 16 * 16],
    tx_sq: [u32; DEPTH * 4],
    tx_cq: [u32; DEPTH * 4],
    rx_sq: [u32; DEPTH * 4],
    rx_cq: [u32; DEPTH * 4],
    rx_bufs: [u8; DEPTH * BUF_LEN],
    tx_bufs: [u8; DEPTH * BUF_LEN],
    // --- device-side state ---
    mac: [u8; 6],
    extended_queues: bool,
    /// Ignore AQ_DB writes: admin commands never complete (timeout path).
    fail_admin: bool,
    /// Deliver RX completions with a corrupted request id.
    corrupt_rx_req_id: bool,
    /// The device stops consuming TX descriptors (a wedged peer).
    hold_tx: bool,
    /// Total entries the driver has submitted (the AQ_DB doorbell value).
    aq_tail: u16,
    acq_tail: u16,
    aenq_tail: u16,
    /// Device-side consume cursor on the TX SQ (descriptors consumed, total).
    tx_cons: u16,
    /// Device-side produce cursor on the TX CQ.
    tx_cq_tail: u16,
    /// Device-side consume cursor on the RX SQ (descriptors posted, total).
    rx_cons: u16,
    /// Device-side produce cursor on the RX CQ.
    rx_cq_tail: u16,
    cq_depths: [usize; 2],
    next_cq_idx: u16,
    next_sq_idx: u16,
    /// Frames the device "transmitted", in order, for tests to assert on.
    captured_tx: Vec<Vec<u8>>,
    /// (opcode, status) of the last non-SUCCESS completion, for diagnosis.
    last_reject: Option<(u8, u8)>,
}

impl Inner {
    // The simulated regions are the point: a 512 KiB struct on the stack for
    // the microsecond it takes to move into an `Rc` is fine in a host test,
    // and this module never compiles into a kernel.
    #[allow(clippy::large_stack_arrays, clippy::large_stack_frames)]
    fn new(mac: [u8; 6]) -> Self {
        let mut regs = [0u32; 0xa0 / 4];
        regs[(r::VERSION / 4) as usize] = 0x0001_0002;
        regs[(r::CONTROLLER_VERSION / 4) as usize] = 0x0102_0304;
        // DMA width 48 bits, reset timeout 10 s, admin timeout 10 × 100 ms.
        regs[(r::CAPS / 4) as usize] = (48 << 8) | (10 << 1) | (10 << 16);
        regs[(r::DEV_STS / 4) as usize] = r::DEV_STS_READY;
        Self {
            regs,
            aq: [0; 32 * 16],
            acq: [0; 32 * 16],
            aenq: [0; 16 * 16],
            tx_sq: [0; DEPTH * 4],
            tx_cq: [0; DEPTH * 4],
            rx_sq: [0; DEPTH * 4],
            rx_cq: [0; DEPTH * 4],
            rx_bufs: [0; DEPTH * BUF_LEN],
            tx_bufs: [0; DEPTH * BUF_LEN],
            mac,
            extended_queues: false,
            fail_admin: false,
            corrupt_rx_req_id: false,
            hold_tx: false,
            aq_tail: 0,
            acq_tail: 0,
            aenq_tail: 0,
            tx_cons: 0,
            tx_cq_tail: 0,
            rx_cons: 0,
            rx_cq_tail: 0,
            cq_depths: [DEPTH; 2],
            next_cq_idx: 0,
            next_sq_idx: 0,
            captured_tx: Vec::new(),
            last_reject: None,
        }
    }

    fn reg(&self, off: u32) -> u32 {
        self.regs[(off / 4) as usize]
    }

    fn set_reg(&mut self, off: u32, val: u32) {
        self.regs[(off / 4) as usize] = val;
    }

    /// Complete the oldest unprocessed AQ command: read its submission for
    /// the command id, write the completion with this pass's phase bit.
    fn complete_oldest(&mut self, resp: [u32; 14], status: u8) {
        let slot = usize::from(self.acq_tail % 32);
        let command_id = self.aq[slot * 16] & 0xffff;
        let opcode = ((self.aq[slot * 16] >> 16) & 0xff) as u8;
        if status != admin::status::SUCCESS {
            self.last_reject = Some((opcode, status));
        }
        let phase = crate::phase_of(self.acq_tail, 32);
        self.acq[slot * 16] = command_id
            | (u32::from(status) << 16)
            | (u32::from(phase) << 24);
        for (i, word) in resp.iter().enumerate() {
            self.acq[slot * 16 + 2 + i] = *word;
        }
        self.acq_tail += 1;
        self.set_reg(r::ACQ_TAIL, u32::from(self.acq_tail));
    }

    fn handle_aq_db(&mut self, val: u32) {
        self.aq_tail = val as u16;
        if self.fail_admin {
            return;
        }
        while self.acq_tail < self.aq_tail {
            let slot = usize::from(self.acq_tail % 32);
            let opcode = ((self.aq[slot * 16] >> 16) & 0xff) as u8;
            match opcode {
                admin::opcode::GET_FEATURE => self.handle_get_feature(slot),
                admin::opcode::SET_FEATURE => self.handle_set_feature(slot),
                admin::opcode::CREATE_CQ => self.handle_create_cq(slot),
                admin::opcode::CREATE_SQ => self.handle_create_sq(slot),
                admin::opcode::DESTROY_SQ | admin::opcode::DESTROY_CQ => {
                    self.complete_oldest([0; 14], admin::status::SUCCESS);
                }
                _ => self.complete_oldest([0; 14], admin::status::BAD_OPCODE),
            }
        }
    }

    fn handle_get_feature(&mut self, slot: usize) {
        let feature_id = ((self.aq[slot * 16 + 4] >> 8) & 0xff) as u8;
        match feature_id {
            admin::feature::DEVICE_ATTRIBUTES => {
                let mut resp = [0u32; 14];
                resp[0] = 0x1234_0001; // impl_id
                resp[1] = 0x0002_0003; // device_version
                resp[2] = (1 << admin::feature::DEVICE_ATTRIBUTES)
                    | (1 << admin::feature::MAX_QUEUES_NUM)
                    | (1 << admin::feature::AENQ_CONFIG);
                if self.extended_queues {
                    resp[2] |= 1 << admin::feature::MAX_QUEUES_EXT;
                }
                resp[3] = 0; // capabilities
                resp[4] = 48; // phys_addr_width
                resp[5] = 48; // virt_addr_width
                // MAC at entry bytes 32-38 = response words 6-7 (LE bytes).
                resp[6] = u32::from_le_bytes([
                    self.mac[0], self.mac[1], self.mac[2], self.mac[3],
                ]);
                resp[7] = u32::from(self.mac[4]) | (u32::from(self.mac[5]) << 8);
                // max_mtu at entry bytes 40-43 = response word 8.
                resp[8] = 8192;
                self.complete_oldest(resp, admin::status::SUCCESS);
            }
            admin::feature::AENQ_CONFIG => {
                let mut resp = [0u32; 14];
                resp[0] = 0xff; // supported groups
                resp[1] = 0; // enabled groups
                self.complete_oldest(resp, admin::status::SUCCESS);
            }
            admin::feature::MAX_QUEUES_NUM => {
                let mut resp = [0u32; 14];
                resp[0] = 8; // max_sq_num
                resp[1] = 1024; // max_sq_depth
                resp[2] = 8; // max_cq_num
                resp[3] = 1024; // max_cq_depth
                resp[6] = 512; // max_header_size
                resp[7] = 32 | (16 << 16); // tx/rx descs per packet
                self.complete_oldest(resp, admin::status::SUCCESS);
            }
            admin::feature::MAX_QUEUES_EXT if self.extended_queues => {
                let version = (self.aq[slot * 16 + 4] >> 16) as u8;
                if version != 1 {
                    self.complete_oldest([0; 14], admin::status::UNSUPPORTED_OPCODE);
                    return;
                }
                let mut resp = [0; 14];
                resp[..9].copy_from_slice(&[1, 8, 8, 8, 8, 64, 48, 16, 128]);
                self.complete_oldest(resp, admin::status::SUCCESS);
            }
            _ => self.complete_oldest([0; 14], admin::status::UNSUPPORTED_OPCODE),
        }
    }

    fn handle_set_feature(&mut self, slot: usize) {
        let feature_id = ((self.aq[slot * 16 + 4] >> 8) & 0xff) as u8;
        if feature_id == admin::feature::AENQ_CONFIG {
            self.complete_oldest([0; 14], admin::status::SUCCESS);
        } else {
            self.complete_oldest([0; 14], admin::status::UNSUPPORTED_OPCODE);
        }
    }

    fn handle_create_cq(&mut self, slot: usize) {
        // Real layout (ena_admin_aq_create_cq_cmd): word 1 = byte 4
        // cq_caps_1 (interrupt-mode bit 5), byte 5 cq_caps_2 (entry size in
        // 32-bit words, bits 12:8), bytes 6-7 cq_depth; word 2 = msix.
        let caps = self.aq[slot * 16 + 1];
        let entry_words = (caps >> 8) & 0x1f;
        let depth = (caps >> 16) & 0xffff;
        let interrupt_mode = (caps >> 5) & 1;
        let msix = self.aq[slot * 16 + 2];
        let base = u64::from(self.aq[slot * 16 + 3])
            | (u64::from(self.aq[slot * 16 + 4] & 0xffff) << 32);
        let expected = match self.next_cq_idx {
            0 => TX_CQ_BASE,
            1 => RX_CQ_BASE,
            _ => 0,
        };
        // The model expects IO CQs in interrupt mode with a
        // non-zero MSIX vector (vector 0 belongs to the AENQ/admin), and the
        // depth a power of two.
        let expected_words = if self.next_cq_idx == 0 { 2 } else { 4 };
        if entry_words != expected_words
            || depth as usize > DEPTH
            || interrupt_mode != 1
            || msix == 0
            || !depth.is_power_of_two()
            || base != expected
        {
            self.complete_oldest([0; 14], admin::status::ILLEGAL_PARAMETER);
            return;
        }
        let mut resp = [0u32; 14];
        resp[0] = u32::from(self.next_cq_idx) | (depth << 16);
        resp[2] = TX_CQ_DB_OFF + 4 * u32::from(self.next_cq_idx);
        self.cq_depths[usize::from(self.next_cq_idx)] = depth as usize;
        self.next_cq_idx += 1;
        self.complete_oldest(resp, admin::status::SUCCESS);
    }

    fn handle_create_sq(&mut self, slot: usize) {
        let caps = self.aq[slot * 16 + 1];
        let direction = ((caps >> 5) & 0x7) as u8;
        // sq_caps_2 is byte 6 (word 1 bits 16-23): placement [19:16],
        // completion policy [22:20]. sq_caps_3 is byte 7 (bit 24).
        let placement = (caps >> 16) & 0xf;
        let contiguous = (caps >> 24) & 1;
        let queue = self.aq[slot * 16 + 2];
        let cq_idx = queue & 0xffff;
        let depth = (queue >> 16) & 0xffff;
        let base = u64::from(self.aq[slot * 16 + 3])
            | (u64::from(self.aq[slot * 16 + 4] & 0xffff) << 32);
        let expected = match direction {
            admin::SQ_DIRECTION_TX => TX_SQ_BASE,
            admin::SQ_DIRECTION_RX => RX_SQ_BASE,
            _ => 0,
        };
        if expected == 0
            || placement != u32::from(admin::PLACEMENT_HOST)
            || contiguous != 1
            || self.cq_depths.get(cq_idx as usize) != Some(&(depth as usize))
            || base != expected
            || (direction == admin::SQ_DIRECTION_TX && cq_idx != 0)
            || (direction == admin::SQ_DIRECTION_RX && cq_idx != 1)
        {
            self.complete_oldest([0; 14], admin::status::ILLEGAL_PARAMETER);
            return;
        }
        let mut resp = [0u32; 14];
        resp[0] = u32::from(self.next_sq_idx);
        resp[1] = if direction == admin::SQ_DIRECTION_TX {
            TX_DB_OFF
        } else {
            RX_DB_OFF
        };
        self.next_sq_idx += 1;
        self.complete_oldest(resp, admin::status::SUCCESS);
    }

    /// The device consumes TX descriptors on its doorbell: validates the
    /// phase bit, captures the frame from the DMA buffer, posts a completion.
    /// `submitted` is the doorbell value — the driver's total tail.
    fn handle_tx_db(&mut self, submitted: u16) {
        let depth = self.cq_depths[0];
        if self.hold_tx {
            return;
        }
        while self.tx_cons < submitted {
            let slot = usize::from(self.tx_cons % depth as u16);
            let base = slot * 4;
            let w0 = self.tx_sq[base];
            let phase = crate::phase_of(self.tx_cons, depth);
            if w0 & datapath::TX_PHASE != u32::from(phase) << 24 {
                break; // nothing posted in this pass
            }
            let length = (w0 & 0xffff) as usize;
            let is_meta = w0 & datapath::TX_META_DESC != 0;
            let first = w0 & datapath::TX_FIRST != 0;
            let last = w0 & datapath::TX_LAST != 0;
            let comp_req = w0 & datapath::TX_COMP_REQ != 0;
            let w1 = self.tx_sq[base + 1];
            let req_id = (((w0 >> 16) & 0x3f) << 10) | ((w1 >> 22) & 0x3ff);
            let addr = u64::from(self.tx_sq[base + 2])
                | (u64::from(self.tx_sq[base + 3] & 0xffff) << 32);
            if is_meta || !first || !last || !comp_req || length == 0 || length > BUF_LEN {
                break; // malformed for this driver's narrow datapath
            }
            let buf_slot = (addr - TX_BUFS_BASE) as usize / BUF_LEN;
            if addr < TX_BUFS_BASE || buf_slot >= depth || buf_slot != req_id as usize {
                break; // frame pointed somewhere it should not
            }
            self.captured_tx.push(
                self.tx_bufs[buf_slot * BUF_LEN..buf_slot * BUF_LEN + length].to_vec(),
            );
            // Completion: req_id:16 | status:8 | flags(phase):8.
            let cq_slot = usize::from(self.tx_cq_tail % depth as u16);
            let cq_phase = crate::phase_of(self.tx_cq_tail, depth);
            self.tx_cq[cq_slot * 2] =
                req_id | (u32::from(cq_phase) << 24);
            self.tx_cq_tail += 1;
            self.tx_cons += 1;
        }
    }

    /// The device posts one received frame: reads the RX descriptor at its
    /// consume cursor, DMAs the frame into that buffer, writes the CQE.
    fn deliver_frame(&mut self, frame: &[u8]) -> bool {
        let depth = self.cq_depths[1];
        if frame.len() > BUF_LEN || frame.is_empty() {
            return false;
        }
        let slot = usize::from(self.rx_cons % depth as u16);
        let base = slot * 4;
        let w0 = self.rx_sq[base];
        let phase = crate::phase_of(self.rx_cons, depth);
        // ctrl is byte 2 of the descriptor = word 0 bits 16-23.
        if (w0 >> 16) & u32::from(datapath::RX_PHASE) != u32::from(phase) {
            return false; // driver has not (re)posted this slot
        }
        let req_id = self.rx_sq[base + 1] & 0xffff;
        let addr = u64::from(self.rx_sq[base + 2])
            | (u64::from(self.rx_sq[base + 3] & 0xffff) << 32);
        if addr < RX_BUFS_BASE {
            return false;
        }
        let buf_slot = (addr - RX_BUFS_BASE) as usize / BUF_LEN;
        if buf_slot >= depth || buf_slot != req_id as usize {
            return false;
        }
        self.rx_bufs[buf_slot * BUF_LEN..buf_slot * BUF_LEN + frame.len()]
            .copy_from_slice(frame);
        // CQE: status = phase | first | last; length | req_id<<16.
        let cq_slot = usize::from(self.rx_cq_tail % depth as u16);
        let cq_phase = crate::phase_of(self.rx_cq_tail, depth);
        let req = if self.corrupt_rx_req_id { req_id ^ 0x1 } else { req_id };
        self.rx_cq[cq_slot * 4] =
            (u32::from(cq_phase) << 24) | RXC_FIRST | RXC_LAST;
        self.rx_cq[cq_slot * 4 + 1] =
            u32::from(frame.len() as u16) | (req << 16);
        self.rx_cq_tail += 1;
        self.rx_cons += 1;
        true
    }

    fn deliver_aenq(&mut self, group: u16, payload_word0: u32) {
        let slot = usize::from(self.aenq_tail % 16);
        let phase = crate::phase_of(self.aenq_tail, 16);
        // word 0: group:16 | syndrome:16; word 1 flags: phase bit 0.
        self.aenq[slot * 16] = u32::from(group);
        self.aenq[slot * 16 + 1] = u32::from(phase);
        self.aenq[slot * 16 + 4] = payload_word0;
        self.aenq_tail += 1;
        self.set_reg(r::AENQ_TAIL, u32::from(self.aenq_tail));
    }
}

// ---------------------------------------------------------------------------
// The trait halves the driver sees
// ---------------------------------------------------------------------------

/// The driver's register window. Doorbell writes carry the device's reactive
/// behavior; everything else is plain state.
pub struct FakeRegs(Rc<RefCell<Inner>>);

impl crate::Regs for FakeRegs {
    fn r32(&mut self, off: u32) -> u32 {
        self.0.borrow().reg(off)
    }

    fn w32(&mut self, off: u32, val: u32) {
        let mut inner = self.0.borrow_mut();
        match off {
            r::DEV_CTL => {
                inner.set_reg(off, val);
                if val & r::DEV_CTL_DEV_RESET != 0 {
                    // Reset armed: READY drops, RESET_IN_PROGRESS rises.
                    inner.set_reg(r::DEV_STS, r::DEV_STS_RESET_IN_PROGRESS);
                } else if val == 0 {
                    // Reset released: READY returns, RESET_FINISHED marks it.
                    inner
                        .set_reg(r::DEV_STS, r::DEV_STS_READY | r::DEV_STS_RESET_FINISHED);
                }
            }
            r::AQ_DB => inner.handle_aq_db(val),
            TX_DB_OFF => inner.handle_tx_db(val as u16),
            // RX / CQ head / AENQ head doorbells: recorded; the device reads
            // ring memory directly, the doorbells only pace it.
            RX_DB_OFF | TX_CQ_DB_OFF | RX_CQ_DB_OFF => inner.set_reg(off, val),
            _ => inner.set_reg(off, val),
        }
    }

    fn delay_us(&mut self, us: u32) {
        let mut inner = self.0.borrow_mut();
        let t = inner.reg(VIRT_TIME_OFF);
        inner.set_reg(VIRT_TIME_OFF, t.wrapping_add(us));
    }
}

/// One region handle: a named window into the shared `Inner`.
pub struct Handle {
    inner: Rc<RefCell<Inner>>,
    which: Which,
}

#[derive(Clone, Copy)]
pub enum Which {
    Aq,
    Acq,
    Aenq,
    TxSq,
    TxCq,
    RxSq,
    RxCq,
    RxBufs,
    TxBufs,
}

impl Handle {
    fn phys(&self) -> u64 {
        match self.which {
            Which::Aq => AQ_BASE,
            Which::Acq => ACQ_BASE,
            Which::Aenq => AENQ_BASE,
            Which::TxSq => TX_SQ_BASE,
            Which::TxCq => TX_CQ_BASE,
            Which::RxSq => RX_SQ_BASE,
            Which::RxCq => RX_CQ_BASE,
            Which::RxBufs => RX_BUFS_BASE,
            Which::TxBufs => TX_BUFS_BASE,
        }
    }
}

impl DmaMem for Handle {
    fn len(&self) -> usize {
        let inner = self.inner.borrow();
        match self.which {
            Which::Aq | Which::Acq => inner.aq.len() * 4,
            Which::Aenq => inner.aenq.len() * 4,
            Which::TxSq | Which::TxCq | Which::RxSq | Which::RxCq => inner.tx_sq.len() * 4,
            Which::RxBufs => inner.rx_bufs.len(),
            Which::TxBufs => inner.tx_bufs.len(),
        }
    }

    fn phys(&self) -> u64 {
        Self::phys(self)
    }

    fn get32(&self, off: usize) -> u32 {
        let inner = self.inner.borrow();
        match self.which {
            Which::Aq => inner.aq[off / 4],
            Which::Acq => inner.acq[off / 4],
            Which::Aenq => inner.aenq[off / 4],
            Which::TxSq => inner.tx_sq[off / 4],
            Which::TxCq => inner.tx_cq[off / 4],
            Which::RxSq => inner.rx_sq[off / 4],
            Which::RxCq => inner.rx_cq[off / 4],
            Which::RxBufs => u32::from_le_bytes([
                inner.rx_bufs[off],
                inner.rx_bufs[off + 1],
                inner.rx_bufs[off + 2],
                inner.rx_bufs[off + 3],
            ]),
            Which::TxBufs => u32::from_le_bytes([
                inner.tx_bufs[off],
                inner.tx_bufs[off + 1],
                inner.tx_bufs[off + 2],
                inner.tx_bufs[off + 3],
            ]),
        }
    }

    fn set32(&mut self, off: usize, v: u32) {
        let mut inner = self.inner.borrow_mut();
        match self.which {
            Which::Aq => inner.aq[off / 4] = v,
            Which::Acq => inner.acq[off / 4] = v,
            Which::Aenq => inner.aenq[off / 4] = v,
            Which::TxSq => inner.tx_sq[off / 4] = v,
            Which::TxCq => inner.tx_cq[off / 4] = v,
            Which::RxSq => inner.rx_sq[off / 4] = v,
            Which::RxCq => inner.rx_cq[off / 4] = v,
            Which::RxBufs => inner.rx_bufs[off..off + 4].copy_from_slice(&v.to_le_bytes()),
            Which::TxBufs => inner.tx_bufs[off..off + 4].copy_from_slice(&v.to_le_bytes()),
        }
    }

    fn read_bytes(&self, off: usize, dst: &mut [u8]) {
        let inner = self.inner.borrow();
        match self.which {
            Which::RxBufs => {
                dst.copy_from_slice(&inner.rx_bufs[off..off + dst.len()]);
            }
            Which::TxBufs => {
                dst.copy_from_slice(&inner.tx_bufs[off..off + dst.len()]);
            }
            which => {
                let words: &[u32] = match which {
                    Which::Aq => &inner.aq,
                    Which::Acq => &inner.acq,
                    Which::Aenq => &inner.aenq,
                    Which::TxSq => &inner.tx_sq,
                    Which::TxCq => &inner.tx_cq,
                    Which::RxSq => &inner.rx_sq,
                    Which::RxCq => &inner.rx_cq,
                    Which::RxBufs | Which::TxBufs => unreachable!(),
                };
                for (i, b) in dst.iter_mut().enumerate() {
                    let o = off + i;
                    *b = (words[o / 4] >> ((o % 4) * 8)) as u8;
                }
            }
        }
    }

    fn write_bytes(&mut self, off: usize, src: &[u8]) {
        let mut inner = self.inner.borrow_mut();
        match self.which {
            Which::RxBufs => inner.rx_bufs[off..off + src.len()].copy_from_slice(src),
            Which::TxBufs => inner.tx_bufs[off..off + src.len()].copy_from_slice(src),
            which => {
                let words: &mut [u32] = match which {
                    Which::Aq => &mut inner.aq,
                    Which::Acq => &mut inner.acq,
                    Which::Aenq => &mut inner.aenq,
                    Which::TxSq => &mut inner.tx_sq,
                    Which::TxCq => &mut inner.tx_cq,
                    Which::RxSq => &mut inner.rx_sq,
                    Which::RxCq => &mut inner.rx_cq,
                    Which::RxBufs | Which::TxBufs => unreachable!(),
                };
                for (i, byte) in src.iter().enumerate() {
                    let o = off + i;
                    let shift = ((o % 4) * 8) as u32;
                    words[o / 4] =
                        (words[o / 4] & !(0xffu32 << shift)) | (u32::from(*byte) << shift);
                }
            }
        }
    }
}

/// The driver's nine DMA regions, all backed by the shared `Inner`.
pub struct FakeMems {
    aq: Handle,
    acq: Handle,
    aenq: Handle,
    tx_sq: Handle,
    tx_cq: Handle,
    rx_sq: Handle,
    rx_cq: Handle,
    rx_bufs: Handle,
    tx_bufs: Handle,
}

fn handle(inner: &Rc<RefCell<Inner>>, which: Which) -> Handle {
    Handle { inner: Rc::clone(inner), which }
}

impl FakeMems {
    fn new(inner: &Rc<RefCell<Inner>>) -> Self {
        Self {
            aq: handle(inner, Which::Aq),
            acq: handle(inner, Which::Acq),
            aenq: handle(inner, Which::Aenq),
            tx_sq: handle(inner, Which::TxSq),
            tx_cq: handle(inner, Which::TxCq),
            rx_sq: handle(inner, Which::RxSq),
            rx_cq: handle(inner, Which::RxCq),
            rx_bufs: handle(inner, Which::RxBufs),
            tx_bufs: handle(inner, Which::TxBufs),
        }
    }
}

impl Mems for FakeMems {
    type Aq = Handle;
    type Acq = Handle;
    type Aenq = Handle;
    type TxSq = Handle;
    type TxCq = Handle;
    type RxSq = Handle;
    type RxCq = Handle;
    type RxBufs = Handle;
    type TxBufs = Handle;

    fn aq(&mut self) -> &mut Self::Aq {
        &mut self.aq
    }
    fn acq(&mut self) -> &mut Self::Acq {
        &mut self.acq
    }
    fn aenq(&mut self) -> &mut Self::Aenq {
        &mut self.aenq
    }
    fn tx_sq(&mut self) -> &mut Self::TxSq {
        &mut self.tx_sq
    }
    fn tx_cq(&mut self) -> &mut Self::TxCq {
        &mut self.tx_cq
    }
    fn rx_sq(&mut self) -> &mut Self::RxSq {
        &mut self.rx_sq
    }
    fn rx_cq(&mut self) -> &mut Self::RxCq {
        &mut self.rx_cq
    }
    fn rx_bufs(&mut self) -> &mut Self::RxBufs {
        &mut self.rx_bufs
    }
    fn tx_bufs(&mut self) -> &mut Self::TxBufs {
        &mut self.tx_bufs
    }

    fn rx_depth(&self) -> usize {
        DEPTH
    }

    fn tx_depth(&self) -> usize {
        DEPTH
    }

    fn rx_buf_phys(&self, slot: usize) -> u64 {
        RX_BUFS_BASE + (slot * BUF_LEN) as u64
    }

    fn tx_buf_phys(&self, slot: usize) -> u64 {
        TX_BUFS_BASE + (slot * BUF_LEN) as u64
    }
}

/// The simulated device. `regs()` / `mems()` hand the driver its trait
/// halves; the rest is the test's view of the hardware side.
pub struct Model(Rc<RefCell<Inner>>);

impl Model {
    /// A device reporting `mac`, with the register defaults above.
    #[must_use]
    #[allow(clippy::large_stack_frames)]
    pub fn new(mac: [u8; 6]) -> Self {
        Self(Rc::new(RefCell::new(Inner::new(mac))))
    }

    pub fn enable_extended_queues(&self) {
        self.0.borrow_mut().extended_queues = true;
    }

    #[must_use]
    pub fn regs(&self) -> FakeRegs {
        FakeRegs(Rc::clone(&self.0))
    }

    #[must_use]
    pub fn mems(&self) -> FakeMems {
        FakeMems::new(&self.0)
    }

    /// Frames the device has transmitted so far, in order.
    #[must_use]
    pub fn captured_tx(&self) -> Vec<Vec<u8>> {
        self.0.borrow().captured_tx.clone()
    }

    /// Hand one frame to the device for delivery into the RX ring.
    #[must_use]
    pub fn deliver_frame(&self, frame: &[u8]) -> bool {
        self.0.borrow_mut().deliver_frame(frame)
    }

    /// Inject an AENQ LINK_CHANGE entry.
    pub fn deliver_link_change(&self, up: bool) {
        self.0.borrow_mut().deliver_aenq(admin::aenq_group::LINK_CHANGE, u32::from(up));
    }

    /// Inject an AENQ FATAL_ERROR entry.
    pub fn deliver_fatal(&self) {
        self.0.borrow_mut().deliver_aenq(admin::aenq_group::FATAL_ERROR, 0);
    }

    /// Raise the DEV_STS fatal bit (what the driver watches mid-command).
    pub fn raise_fatal_bit(&self) {
        let mut inner = self.0.borrow_mut();
        let sts = inner.reg(r::DEV_STS);
        inner.set_reg(r::DEV_STS, sts | r::DEV_STS_FATAL_ERROR);
    }

    /// Make admin commands never complete (timeout path).
    pub fn fail_admin(&self, yes: bool) {
        self.0.borrow_mut().fail_admin = yes;
    }

    /// Corrupt RX completion request ids (InvalidRxReqId path).
    pub fn corrupt_rx_req_id(&self, yes: bool) {
        self.0.borrow_mut().corrupt_rx_req_id = yes;
    }

    /// Withhold the device from consuming TX descriptors (backpressure).
    pub fn hold_tx(&self, yes: bool) {
        self.0.borrow_mut().hold_tx = yes;
    }

    /// Virtual microseconds the device clock consumed (`delay_us` total).
    #[must_use]
    pub fn virt_us(&self) -> u32 {
        self.0.borrow().reg(VIRT_TIME_OFF)
    }

    /// (opcode, status) of the last rejected admin command.
    #[must_use]
    pub fn last_reject(&self) -> Option<(u8, u8)> {
        self.0.borrow().last_reject
    }
}
