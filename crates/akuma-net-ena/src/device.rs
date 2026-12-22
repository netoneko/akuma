//! The ENA device driver: bring-up, admin commands, AENQ and the polled
//! datapath.
//!
//! Pure logic over a [`Regs`] (the mapped register BAR plus a busy-wait) and a
//! [`Mems`] (the nine DMA regions). One interface, one queue pair, no
//! interrupts — everything is driven by explicit polls, which is what the
//! amd64 kernel's netpoll lap wants and what `docs/archive/AWS_ENA_DRIVER.md`
//! scopes as the first milestone. The host-tested `model` feature stands in
//! for the device; real hardware is the acceptance test.
//!
//! # The three clocks this protocol runs on
//!
//! * **Phase bits.** Every ring (admin submission/completion, AENQ, TX/RX
//!   descriptors and completions) flips a bit each pass over the ring; a slot
//!   is valid only when its bit matches the reader's. All cursors here are
//!   *total counts* in `u16`, with index `count & (depth-1)` and phase
//!   `(count >> log2(depth)) & 1` — so a u16 wrap at 65536 lands on a whole
//!   number of phase flips for every depth up to 512, and the phase stays
//!   correct across it.
//! * **Doorbells as totals.** AQ_DB, the SQ doorbells and the two CQ head
//!   doorbells take the total number of entries ever written/consumed, not an
//!   index — the device diffs against its own last-seen value.
//! * **Admin timeouts.** `CAPS` advertises the reset timeout (seconds) and the
//!   admin command timeout (100 ms units). Both are honored; a command that
//!   outlives its window fails with [`Error::AdminTimeout`] and the bring-up
//!   aborts — retrying is the caller's decision, never this loop's.


use crate::admin::{
    self, AcqEntry, AenqEntry, CreateCq, CreateSq, Submission, ENTRY_BYTES,
};
use crate::datapath::{RxComp, TxComp, DESC_BYTES};
use crate::mem::{DmaMem, Mems};
use crate::regs;

/// The mapped register BAR plus a delay primitive.
pub trait Regs {
    /// Read one little-endian word at byte offset `off`.
    fn r32(&mut self, off: u32) -> u32;
    /// Write one little-endian word at byte offset `off`.
    fn w32(&mut self, off: u32, val: u32);
    /// Busy-wait at least `us` microseconds (bounded polls only).
    fn delay_us(&mut self, us: u32);
}

/// Admin command timeout AWS's ena_com defaults to (3 s), when the device
/// does not advertise one.
const DEFAULT_ADMIN_TIMEOUT_US: u32 = 3_000_000;
/// Admin completion poll interval (matches ena_com's `ENA_MIN_ADMIN_POLL_US`).
const ADMIN_POLL_US: u32 = 100;
/// Admin submission queue depth — ena_com's `ENA_ADMIN_QUEUE_DEPTH`.
const ADMIN_Q_DEPTH: usize = 32;
/// AENQ depth — ena_com's `ENA_ASYNC_QUEUE_DEPTH`.
const AENQ_DEPTH: usize = 16;
/// Smallest IO ring depth this driver will bring up.
const MIN_IO_DEPTH: usize = 8;
const MAX_TX_DEPTH: usize = 512;
/// AENQ groups the driver subscribes to: link state, errors, keep-alive.
const AENQ_ENABLED_MASK: u32 = (1u32 << admin::aenq_group::LINK_CHANGE)
    | (1u32 << admin::aenq_group::FATAL_ERROR)
    | (1u32 << admin::aenq_group::WARNING)
    | (1u32 << admin::aenq_group::KEEP_ALIVE);

/// Why a bring-up or a datapath lap gave up.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Error {
    /// The register file read as all zero — no device behind the BAR.
    NoDevice,
    /// `DEV_STS` says the device is not READY, so reset is not permitted.
    NotReady,
    /// The device did not pass through the reset states inside its own
    /// advertised timeout.
    ResetTimeout,
    /// An admin command got no completion inside its timeout.
    AdminTimeout,
    /// The device answered an admin command with a non-zero status.
    /// Carries the opcode we sent and the device's extended status word.
    AdminStatus {
        opcode: u8,
        status: u8,
        ext: u16,
    },
    /// A completion carried a command id this driver never sent.
    AdminMismatch,
    /// The MAC the device reports is implausible — it is not answering us.
    ImplausibleMac([u8; 6]),
    /// Some region's bus addresses exceed the device's DMA width.
    DmaExceeded { width_bits: u8, addr: u64 },
    /// The device reports no IO queues at all.
    NoQueues,
    /// A ring the driver needs is deeper than the device supports.
    DepthExceeded,
    /// The device reports a fatal error (`DEV_STS` or AENQ fatal group).
    Fatal,
    /// A receive completion echoed a request id that was not in flight.
    InvalidRxReqId(u16),
}

/// Why a transmit attempt failed.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum TxError {
    /// The ring is fully in flight; reclaim first (the caller's next lap does).
    Full,
    /// The frame does not fit this crate's transmit buffer slot.
    BadLength,
    /// The device is in a fatal state.
    Fatal,
}

/// What bring-up learned, for the bring-up log.
#[derive(Clone, Copy, Debug)]
pub struct ProbeInfo {
    pub impl_id: u32,
    pub device_version: u32,
    /// Advertised DMA addressability, bits.
    pub dma_width: u8,
    pub mac_addr: [u8; 6],
    pub max_mtu: u32,
    /// The depths actually configured (device max ∩ ring memory).
    pub tx_depth: usize,
    pub rx_depth: usize,
    pub tx_sq_idx: u16,
    pub tx_cq_idx: u16,
    pub rx_sq_idx: u16,
    pub rx_cq_idx: u16,
    /// Doorbell offsets within the register BAR, for the bring-up log.
    pub tx_db_off: u32,
    pub rx_db_off: u32,
    pub tx_cq_db_off: u32,
    pub rx_cq_db_off: u32,
    /// Whether the AENQ configuration was accepted.
    pub aenq_configured: bool,
}

/// The brought-up device.
pub struct Device<R: Regs, M: Mems> {
    regs: R,
    mems: M,
    // --- admin queue cursors ---
    aq_tail: u16,
    acq_head: u16,
    command_id: u16,
    admin_timeout_us: u32,
    // --- aenq cursors ---
    aenq_head: u16,
    // --- io queues ---
    tx_depth: usize,
    rx_depth: usize,
    tx_sq_idx: u16,
    tx_cq_idx: u16,
    rx_sq_idx: u16,
    rx_cq_idx: u16,
    tx_db_off: u32,
    rx_db_off: u32,
    tx_cq_db_off: u32,
    rx_cq_db_off: u32,
    tx_tail: u16,
    tx_cq_head: u16,
    tx_in_flight: [bool; MAX_TX_DEPTH],
    invalid_tx_req_id: Option<u16>,
    rx_tail: u16,
    rx_cq_head: u16,
    // --- rx buffer geometry ---
    rx_buf_len: usize,
    tx_buf_len: usize,
    // --- device facts ---
    mac_addr: [u8; 6],
    max_mtu: u32,
    impl_id: u32,
    device_version: u32,
    dma_width: u8,
    aenq_configured: bool,
    /// AENQ link state. Assumed up at bring-up: an EC2 ENA link is always up,
    /// and DHCP must not wait for an event that never fires. AENQ LINK_CHANGE
    /// events correct it afterwards.
    link_up: bool,
    /// The device asked for a reset (AENQ fatal / DEV_STS fatal bit seen).
    fatal: bool,
    /// The response words of the most recent admin completion, kept for
    /// `bring_up_with_diag`'s failure report.
    last_acq: [u32; 14],
}

/// Index of a total count in a ring of `depth`.
const fn idx_of(total: u16, depth: usize) -> u16 {
    total & (depth as u16 - 1)
}

/// Phase of a total count in a ring of `depth` (a power of two). Kept in
/// step with `crate::phase_of`; the AENQ applies it to entries-since-start.
const fn phase_of(total: u16, depth: usize) -> bool {
    crate::phase_of(total, depth)
}

/// Raw evidence from a failed bring-up, for a boot log: the registers read
/// up front plus the completion responses of the identity, the queue-limit,
/// and the failing command.
#[derive(Clone, Copy)]
pub struct BringUpDiag {
    pub version: u32,
    pub caps: u32,
    pub dev_sts: u32,
    pub attrs_resp: [u32; 8],
    pub maxq_resp: [u32; 8],
    pub fail_resp: [u32; 8],
}

impl BringUpDiag {
    /// A blank diag; `bring_up_with_diag` fills it as it climbs.
    #[must_use]
    pub const fn new() -> Self {
        Self {
            version: 0,
            caps: 0,
            dev_sts: 0,
            attrs_resp: [0; 8],
            maxq_resp: [0; 8],
            fail_resp: [0; 8],
        }
    }
}

impl<R: Regs, M: Mems> Device<R, M> {
    /// Bring the device up, per the first-milestone sequence: reset, admin
    /// queue, AENQ, identity, queue limits, one CQ+SQ pair per direction,
    /// receive ring posted.
    ///
    /// # Errors
    /// Every step is fallible; see [`Error`]. On error the device is left as
    /// the failing step left it and must not be used — a fresh [`Device`]
    /// (which re-resets) is the only sane retry.
    pub fn bring_up(mut regs: R, mut mems: M) -> Result<Self, Error> {
        let mut diag = BringUpDiag::new();
        Self::bring_up_with_diag(regs, mems, &mut diag)
    }

    /// [`bring_up`] with a [`BringUpDiag`] the caller can print on failure.
    ///
    /// # Errors
    /// Same as [`bring_up`]; `diag` carries raw register reads and the
    /// completion responses of the identity, queue-limit, and failing
    /// commands.
    pub fn bring_up_with_diag(
        mut regs: R,
        mut mems: M,
        diag: &mut BringUpDiag,
    ) -> Result<Self, Error> {
        // 1. Is anything there?
        let version = regs.r32(regs::VERSION);
        let controller_version = regs.r32(regs::CONTROLLER_VERSION);
        if version == 0 && controller_version == 0 {
            return Err(Error::NoDevice);
        }

        // 2. Capabilities: DMA width and the two timeouts.
        let caps = regs.r32(regs::CAPS);
        diag.version = version;
        diag.caps = caps;
        let dma_width = {
            let w = regs::dma_address_width(caps);
            if w == 0 {
                48
            } else {
                w
            }
        };
        let reset_secs = regs::reset_timeout_secs(caps);
        if reset_secs == 0 {
            return Err(Error::NoDevice);
        }
        let admin_to = {
            let t = regs::admin_cmd_timeout_100ms(caps);
            if t == 0 {
                DEFAULT_ADMIN_TIMEOUT_US
            } else {
                u32::from(t) * 100_000
            }
        };

        // 3. Reset, the ena_com way: only a READY device may be reset; the
        //    reset bit goes up, RESET_IN_PROGRESS confirms, the bit goes down,
        //    RESET_IN_PROGRESS clearing means the device is back.
        let sts = regs.r32(regs::DEV_STS);
        if sts & regs::DEV_STS_READY == 0 {
            return Err(Error::NotReady);
        }
        let reset_budget = u32::from(reset_secs) * 1_000_000;
        regs.w32(regs::DEV_CTL, regs::dev_ctl_reset(regs::RESET_REASON_NORMAL));
        wait_for(&mut regs, reset_budget, regs::DEV_STS_RESET_IN_PROGRESS, true)?;
        regs.w32(regs::DEV_CTL, 0);
        wait_for(&mut regs, reset_budget, regs::DEV_STS_RESET_IN_PROGRESS, false)?;
        let sts = regs.r32(regs::DEV_STS);
        if sts & regs::DEV_STS_READY == 0 || sts & regs::DEV_STS_FATAL_ERROR != 0 {
            return Err(Error::NotReady);
        }

        // 4. Admin queue: bases, caps, and the doorbell is ready for duty.
        let aq_depth = mems.aq().len() / ENTRY_BYTES;
        let acq_depth = mems.acq().len() / ENTRY_BYTES;
        debug_assert_eq!(aq_depth, ADMIN_Q_DEPTH, "admin AQ depth is fixed at 32");
        debug_assert_eq!(acq_depth, ADMIN_Q_DEPTH, "admin ACQ depth is fixed at 32");
        let (aq_base, acq_base) = (mems.aq().phys(), mems.acq().phys());
        regs.w32(regs::AQ_BASE_LO, aq_base as u32);
        regs.w32(regs::AQ_BASE_HI, (aq_base >> 32) as u32);
        regs.w32(regs::ACQ_BASE_LO, acq_base as u32);
        regs.w32(regs::ACQ_BASE_HI, (acq_base >> 32) as u32);
        regs.w32(
            regs::AQ_CAPS,
            regs::queue_caps(ADMIN_Q_DEPTH as u16, ENTRY_BYTES as u16)
                .ok_or(Error::DepthExceeded)?,
        );
        regs.w32(
            regs::ACQ_CAPS,
            regs::queue_caps(ADMIN_Q_DEPTH as u16, ENTRY_BYTES as u16)
                .ok_or(Error::DepthExceeded)?,
        );

        // 5. AENQ: base + caps, then head_db = depth to mark every slot
        //    available (ena_com enables it with `aenq.head == depth`).
        let aenq_depth = mems.aenq().len() / ENTRY_BYTES;
        debug_assert_eq!(aenq_depth, AENQ_DEPTH, "aenq depth is fixed at 16");
        let aenq_base = mems.aenq().phys();
        regs.w32(regs::AENQ_BASE_LO, aenq_base as u32);
        regs.w32(regs::AENQ_BASE_HI, (aenq_base >> 32) as u32);
        regs.w32(
            regs::AENQ_CAPS,
            regs::queue_caps(AENQ_DEPTH as u16, ENTRY_BYTES as u16)
                .ok_or(Error::DepthExceeded)?,
        );

        // 6. Bus addresses must fit the device's DMA width — before anything
        //    is handed over.
        check_dma_width(&mut mems, dma_width)?;

        let mut dev = Self {
            regs,
            command_id: 0,
            aq_tail: 0,
            acq_head: 0,
            aenq_head: AENQ_DEPTH as u16,
            admin_timeout_us: admin_to,
            tx_depth: 0,
            rx_depth: 0,
            tx_sq_idx: 0,
            tx_cq_idx: 0,
            rx_sq_idx: 0,
            rx_cq_idx: 0,
            tx_db_off: 0,
            rx_db_off: 0,
            tx_cq_db_off: 0,
            rx_cq_db_off: 0,
            tx_tail: 0,
            tx_cq_head: 0,
            tx_in_flight: [false; MAX_TX_DEPTH],
            invalid_tx_req_id: None,
            rx_tail: 0,
            rx_cq_head: 0,
            rx_buf_len: mems.rx_buf_len(),
            tx_buf_len: mems.tx_buf_len(),
            mac_addr: [0; 6],
            max_mtu: 1500,
            impl_id: 0,
            device_version: 0,
            dma_width: 0,
            aenq_configured: false,
            link_up: true,
            fatal: false,
            last_acq: [0; 14],
            mems,
        };
        dev.regs.w32(regs::AENQ_HEAD_DB, AENQ_DEPTH as u32);

        // 7. Who are we? MAC + MTU + the feature bitmap.
        let attr_entry = dev.get_feature(admin::feature::DEVICE_ATTRIBUTES)?;
        let attr = admin::DeviceAttr::parse(&attr_entry);
        diag.attrs_resp.copy_from_slice(&attr_entry.response[0..8]);
        if attr.mac_addr == [0; 6] || attr.mac_addr == [0xff; 6] {
            return Err(Error::ImplausibleMac(attr.mac_addr));
        }
        dev.mac_addr = attr.mac_addr;
        dev.max_mtu = if attr.max_mtu == 0 { 1500 } else { attr.max_mtu.min(1500) };
        dev.impl_id = attr.impl_id;
        dev.device_version = attr.device_version;
        dev.dma_width = dma_width;

        // 8. Queue limits. Use the advertised extended format when supported.
        let extended = if attr.supported_features & (1 << admin::feature::MAX_QUEUES_EXT) != 0 {
            match dev.get_feature_version(admin::feature::MAX_QUEUES_EXT, admin::MAX_QUEUES_EXT_VERSION) {
                Ok(entry) => admin::IoQueueLimits::extended(&entry).map(|limits| (entry, limits)),
                Err(Error::AdminStatus { .. }) => None,
                Err(error) => return Err(error),
            }
        } else {
            None
        };
        let (maxq_entry, limits) = match extended {
            Some(result) => result,
            None => {
                let entry = dev.get_feature(admin::feature::MAX_QUEUES_NUM)?;
                let limits = admin::IoQueueLimits::legacy(&entry);
                (entry, limits)
            }
        };
        diag.maxq_resp.copy_from_slice(&maxq_entry.response[0..8]);
        if limits.count == 0 {
            return Err(Error::NoQueues);
        }
        let tx_depth = dev.mems.tx_depth().min(limits.tx_depth as usize).min(MAX_TX_DEPTH);
        let rx_depth = dev.mems.rx_depth().min(limits.rx_depth as usize);
        // The DMA rings and CREATE_CQ require power-of-two depths.
        let tx_depth = tx_depth.checked_ilog2().map_or(0, |log| 1 << log);
        let rx_depth = rx_depth.checked_ilog2().map_or(0, |log| 1 << log);
        if tx_depth < MIN_IO_DEPTH || rx_depth < MIN_IO_DEPTH {
            return Err(Error::DepthExceeded);
        }
        dev.tx_depth = tx_depth;
        dev.rx_depth = rx_depth;

        // 9. AENQ configuration — best effort: a device that refuses it
        //    still runs; it just never reports link changes. GET first for
        //    the supported mask, then subscribe to what bring-up needs.
        let aenq_configured = match dev.get_feature(admin::feature::AENQ_CONFIG) {
            Ok(e) => {
                let supported = e.response[0];
                let enabled = supported & AENQ_ENABLED_MASK;
                dev.set_feature(
                    admin::feature::AENQ_CONFIG,
                    &admin::aenq_config_words(supported, enabled),
                )
                .is_ok()
            }
            Err(_) => false,
        };
        dev.aenq_configured = aenq_configured;

        // 10. CQs, then SQs against them. A failure here snapshots the
        //     failing completion's response words and DEV_STS into the diag
        //     before returning.
        let tx_cq_base = dev.mems.tx_cq().phys();
        let tx_cq = dev.create_cq(tx_depth, tx_cq_base, 2).map_err(|e| {
            diag.fail_resp.copy_from_slice(&dev.last_acq[0..8]);
            diag.dev_sts = dev.regs.r32(regs::DEV_STS);
            e
        })?;
        let rx_cq_base = dev.mems.rx_cq().phys();
        let rx_cq = dev.create_cq(rx_depth, rx_cq_base, 4).map_err(|e| {
            diag.fail_resp.copy_from_slice(&dev.last_acq[0..8]);
            diag.dev_sts = dev.regs.r32(regs::DEV_STS);
            e
        })?;
        dev.tx_cq_idx = tx_cq.cq_idx;
        dev.rx_cq_idx = rx_cq.cq_idx;
        dev.tx_cq_db_off = tx_cq.cq_head_db_offset;
        dev.rx_cq_db_off = rx_cq.cq_head_db_offset;

        let tx_sq_base = dev.mems.tx_sq().phys();
        let tx_sq = dev.create_sq(admin::SQ_DIRECTION_TX, tx_depth, tx_cq.cq_idx, tx_sq_base)?;
        let rx_sq_base = dev.mems.rx_sq().phys();
        let rx_sq = dev.create_sq(admin::SQ_DIRECTION_RX, rx_depth, rx_cq.cq_idx, rx_sq_base)?;
        dev.tx_sq_idx = tx_sq.sq_idx;
        dev.rx_sq_idx = rx_sq.sq_idx;
        dev.tx_db_off = tx_sq.sq_doorbell_offset;
        dev.rx_db_off = rx_sq.sq_doorbell_offset;

        // 11. Post the whole receive ring: slot i ↔ req_id i, one buffer each.
        for i in 0..rx_depth {
            dev.post_rx_desc(i)?;
        }
        dev.rx_tail = rx_depth as u16;
        dev.regs.w32(dev.rx_db_off, u32::from(dev.rx_tail));
        if dev.rx_cq_db_off != 0 {
            dev.regs.w32(dev.rx_cq_db_off, 0);
        }

        Ok(dev)
    }

    /// Station MAC the device reported.
    #[must_use]
    pub const fn mac_addr(&self) -> [u8; 6] {
        self.mac_addr
    }

    /// Largest MTU the driver will run (1500; the device may do more).
    #[must_use]
    pub const fn max_mtu(&self) -> u32 {
        self.max_mtu
    }

    /// AENQ link state.
    #[must_use]
    pub const fn link_up(&self) -> bool {
        self.link_up
    }

    /// The device asked for a reset; the caller must re-bring-up.
    #[must_use]
    pub const fn fatal(&self) -> bool {
        self.fatal
    }

    /// The duplicate or unknown TX completion that stopped the datapath.
    #[must_use]
    pub const fn invalid_tx_req_id(&self) -> Option<u16> {
        self.invalid_tx_req_id
    }

    /// [`ProbeInfo`] for the bring-up log.
    #[must_use]
    pub const fn probe_info(&self) -> ProbeInfo {
        ProbeInfo {
            impl_id: self.impl_id,
            device_version: self.device_version,
            dma_width: self.dma_width,
            mac_addr: self.mac_addr,
            max_mtu: self.max_mtu,
            tx_depth: self.tx_depth,
            rx_depth: self.rx_depth,
            tx_sq_idx: self.tx_sq_idx,
            tx_cq_idx: self.tx_cq_idx,
            rx_sq_idx: self.rx_sq_idx,
            rx_cq_idx: self.rx_cq_idx,
            tx_db_off: self.tx_db_off,
            rx_db_off: self.rx_db_off,
            tx_cq_db_off: self.tx_cq_db_off,
            rx_cq_db_off: self.rx_cq_db_off,
            aenq_configured: self.aenq_configured,
        }
    }

    // -----------------------------------------------------------------------
    // Admin queue
    // -----------------------------------------------------------------------

    /// Submit one admin command and wait for its completion.
    ///
    /// Single-outstanding by construction (bring-up is sequential), so the
    /// rolling `command_id` identifies the completion unambiguously.
    fn admin_command(
        &mut self,
        opcode: u8,
        body: &[u32],
    ) -> Result<AcqEntry, Error> {
        let phase = phase_of(self.aq_tail, ADMIN_Q_DEPTH);
        let slot = usize::from(idx_of(self.aq_tail, ADMIN_Q_DEPTH));
        let aq = self.mems.aq();
        admin::write_submission(
            aq,
            slot,
            &Submission {
                command_id: self.command_id,
                opcode,
                flags: if phase { admin::FLAG_PHASE } else { 0 },
            },
            body,
        );
        aq.flush(slot * ENTRY_BYTES, ENTRY_BYTES);
        self.aq_tail = self.aq_tail.wrapping_add(1);
        self.regs.w32(regs::AQ_DB, u32::from(self.aq_tail));

        // Poll the completion queue. The phase bit gates every read.
        let mut waited_us = 0u32;
        loop {
            let acq_slot = usize::from(idx_of(self.acq_head, ADMIN_Q_DEPTH));
            let acq_phase = phase_of(self.acq_head, ADMIN_Q_DEPTH);
            if let Some(entry) = AcqEntry::read(self.mems.acq(), acq_slot, acq_phase) {
                if entry.command_id != self.command_id {
                    // A completion for a command we did not send is ring
                    // corruption; the spec would reset the device.
                    return Err(Error::AdminMismatch);
                }
                self.acq_head = self.acq_head.wrapping_add(1);
                self.command_id = (self.command_id + 1) % ADMIN_Q_DEPTH as u16;
                self.last_acq = entry.response;
                if entry.status != admin::status::SUCCESS {
                    return Err(Error::AdminStatus {
                        opcode,
                        status: entry.status,
                        ext: entry.extended_status,
                    });
                }
                return Ok(entry);
            }
            if waited_us >= self.admin_timeout_us {
                return Err(Error::AdminTimeout);
            }
            // A fatal bit mid-command is the answer arriving the hard way.
            if self.regs.r32(regs::DEV_STS) & regs::DEV_STS_FATAL_ERROR != 0 {
                self.fatal = true;
                return Err(Error::Fatal);
            }
            self.regs.delay_us(ADMIN_POLL_US);
            waited_us += ADMIN_POLL_US;
        }
    }

    fn get_feature(&mut self, feature_id: u8) -> Result<AcqEntry, Error> {
        self.get_feature_version(feature_id, 0)
    }

    fn get_feature_version(&mut self, feature_id: u8, version: u8) -> Result<AcqEntry, Error> {
        self.admin_command(
            admin::opcode::GET_FEATURE,
            &[0, 0, 0, admin::feature_common(admin::FEATURE_SELECT_CURRENT, feature_id, version)],
        )
    }

    fn set_feature(&mut self, feature_id: u8, payload: &[u32]) -> Result<AcqEntry, Error> {
        // Feature commands reserve words 1–3 for the optional control buffer.
        let mut body = [0; admin::ENTRY_WORDS - 1];
        body[3] = admin::feature_common(admin::FEATURE_SELECT_CURRENT, feature_id, 0);
        body[4..4 + payload.len()].copy_from_slice(payload);
        self.admin_command(admin::opcode::SET_FEATURE, &body)
    }

    fn create_cq(&mut self, depth: usize, base: u64, entry_size_words: u8) -> Result<admin::CreatedCq, Error> {
        // Interrupt-mode bit set unconditionally, as ena_com does. A polling
        // driver simply never writes the unmask register, so no interrupt
        // fires; completions are DMA'd to the ring regardless. The vector
        // mirrors FreeBSD's ENA_IO_IRQ_IDX(0) — vector 0 is the admin/AENQ
        // vector, IO queues start at 1.
        let cmd = CreateCq {
            interrupt_mode: true,
            entry_size_words,
            depth: depth as u16,
            msix_vector: 1,
            base_addr: base,
        };
        let e = self.admin_command(admin::opcode::CREATE_CQ, &cmd.words())?;
        Ok(admin::CreatedCq::parse(&e))
    }

    fn create_sq(
        &mut self,
        direction: u8,
        depth: usize,
        cq_idx: u16,
        base: u64,
    ) -> Result<admin::CreatedSq, Error> {
        let cmd = CreateSq {
            direction,
            placement: admin::PLACEMENT_HOST,
            completion_policy: admin::COMPLETION_POLICY_DESC,
            contiguous: true,
            cq_idx,
            depth: depth as u16,
            base_addr: base,
        };
        let e = self.admin_command(admin::opcode::CREATE_SQ, &cmd.words())?;
        Ok(admin::CreatedSq::parse(&e))
    }

    // -----------------------------------------------------------------------
    // Transmit
    // -----------------------------------------------------------------------

    /// Hand one whole frame to the device (single-buffer, no offloads).
    ///
    /// # Errors
    /// [`TxError::Full`] when every descriptor is in flight — reclaim on the
    /// next lap — [`TxError::BadLength`] when the frame exceeds the transmit
    /// buffer slot, [`TxError::Fatal`] after a fatal event.
    pub fn transmit(&mut self, frame: &[u8]) -> Result<(), TxError> {
        if self.fatal {
            return Err(TxError::Fatal);
        }
        self.reclaim_tx();
        if self.fatal {
            return Err(TxError::Fatal);
        }
        let slot = idx_of(self.tx_tail, self.tx_depth);
        let slot_us = usize::from(slot);
        // The buffer and SQ slot share an index. If that specific buffer
        // is still in flight across a wrap, leave it untouched even if a
        // different request has already completed.
        if self.tx_in_flight[slot_us] {
            return Err(TxError::Full);
        }
        let buf_len = self.tx_buf_len;
        if frame.is_empty() || frame.len() > buf_len {
            return Err(TxError::BadLength);
        }
        // Frame copy: the stack hands over a borrow, the device wants its own
        // DMA-visible buffer. Same no-zero-copy trade the RTL8169 glue made.
        let buf_off = slot_us * buf_len;
        self.mems.tx_bufs().write_bytes(buf_off, frame);
        self.mems.tx_bufs().flush(buf_off, frame.len());
        let addr = self.mems.tx_buf_phys(slot_us);
        let desc = crate::datapath::tx_desc(
            frame.len() as u16,
            slot,
            phase_of(self.tx_tail, self.tx_depth),
            addr,
        );
        let base = slot_us * DESC_BYTES;
        let sq = self.mems.tx_sq();
        for (i, w) in desc.iter().enumerate() {
            sq.set32(base + i * 4, *w);
        }
        sq.flush(base, DESC_BYTES);
        self.tx_in_flight[slot_us] = true;
        self.tx_tail = self.tx_tail.wrapping_add(1);
        self.regs.w32(self.tx_db_off, u32::from(self.tx_tail));
        Ok(())
    }

    /// Reclaim transmit completions; returns how many frames the device
    /// accepted. Completion order can differ from submission order. Free
    /// the buffer named by the CQE and stop on an unknown or duplicate ID.
    pub fn reclaim_tx(&mut self) -> usize {
        let mut reclaimed = 0;
        loop {
            let slot = idx_of(self.tx_cq_head, self.tx_depth);
            let phase = phase_of(self.tx_cq_head, self.tx_depth);
            let Some(c) = TxComp::read(self.mems.tx_cq(), usize::from(slot), phase) else {
                break;
            };
            let id = usize::from(c.req_id);
            if id >= self.tx_depth || !self.tx_in_flight[id] {
                self.invalid_tx_req_id = Some(c.req_id);
                self.fatal = true;
                break;
            }
            self.tx_in_flight[id] = false;
            self.tx_cq_head = self.tx_cq_head.wrapping_add(1);
            reclaimed += 1;
        }
        if reclaimed > 0 {
            if self.tx_cq_db_off != 0 {
                self.regs.w32(self.tx_cq_db_off, u32::from(self.tx_cq_head));
            }
        }
        reclaimed
    }

    // -----------------------------------------------------------------------
    // Receive
    // -----------------------------------------------------------------------

    /// Write the receive descriptor for buffer slot `i` (full slot length).
    /// The descriptor write itself cannot fail; the signature keeps `Result`
    /// so a future refill that must allocate an error path already has one.
    #[allow(clippy::unnecessary_wraps)]
    fn post_rx_desc(&mut self, slot: usize) -> Result<(), Error> {
        let desc = crate::datapath::rx_desc(
            self.rx_buf_len as u16,
            slot as u16,
            phase_of(self.rx_tail, self.rx_depth),
            self.mems.rx_buf_phys(slot),
        );
        let base = slot * DESC_BYTES;
        let sq = self.mems.rx_sq();
        for (i, w) in desc.iter().enumerate() {
            sq.set32(base + i * 4, *w);
        }
        sq.flush(base, DESC_BYTES);
        self.rx_tail = self.rx_tail.wrapping_add(1);
        Ok(())
    }

    /// Poll one received frame into `out`; `Some(len)` when a frame came off
    /// the ring (the descriptor is re-posted and both doorbells rung before
    /// returning), `None` when the ring is quiet.
    ///
    /// # Errors
    /// [`Error::InvalidRxReqId`] (ring corruption, device marked fatal),
    /// [`Error::Fatal`]. A frame larger than `out` is dropped (re-posted,
    /// counted via a zero-length `Some(0)` — the next lap continues).
    pub fn poll_rx(&mut self, out: &mut [u8]) -> Result<Option<usize>, Error> {
        if self.fatal {
            return Err(Error::Fatal);
        }
        let slot = idx_of(self.rx_cq_head, self.rx_depth);
        let phase = phase_of(self.rx_cq_head, self.rx_depth);
        let Some(c) = RxComp::read(self.mems.rx_cq(), usize::from(slot), phase) else {
            return Ok(None);
        };
        // The completion must name the buffer we posted at this slot.
        if c.req_id != slot {
            self.fatal = true;
            return Err(Error::InvalidRxReqId(c.req_id));
        }
        let start = c.offset as usize;
        let end = start + c.length as usize;
        // A base CQE can report a valid packet with BUFFER clear. Only
        // deliver whole frames since this driver does not assemble fragments.
        let delivered = if c.first
            && c.last
            && end <= self.rx_buf_len
            && c.length > 0
            && out.len() >= c.length as usize
        {
            self.mems.rx_bufs().read_bytes(
                usize::from(slot) * self.rx_buf_len + start,
                &mut out[..c.length as usize],
            );
            Some(c.length as usize)
        } else {
            Some(0)
        };
        // Advance the completion ring, ring its head doorbell...
        self.rx_cq_head = self.rx_cq_head.wrapping_add(1);
        if self.rx_cq_db_off != 0 {
            self.regs.w32(self.rx_cq_db_off, u32::from(self.rx_cq_head));
        }
        // ...and re-post this slot's descriptor (buffers cycle one slot at a
        // time), then ring the SQ doorbell.
        self.post_rx_desc(usize::from(slot))?;
        self.regs.w32(self.rx_db_off, u32::from(self.rx_tail));
        Ok(delivered)
    }

    // -----------------------------------------------------------------------
    // AENQ
    // -----------------------------------------------------------------------

    /// Drain the async event queue. Link changes update [`Device::link_up`];
    /// fatal groups raise the fatal flag for the caller to act on.
    ///
    /// The AENQ head counts consumed entries but *starts at the depth* — that
    /// is what the head doorbell must read when the queue is armed (all slots
    /// free), per ena_com. Slot and phase therefore derive from entries
    /// processed since the start, not from the raw head.
    pub fn poll_aenq(&mut self) {
        let mut consumed = 0u16;
        for _ in 0..AENQ_DEPTH {
            let processed = self.aenq_head.wrapping_sub(AENQ_DEPTH as u16);
            let slot = idx_of(processed, AENQ_DEPTH);
            let phase = phase_of(processed, AENQ_DEPTH);
            let Some(e) = AenqEntry::read(self.mems.aenq(), usize::from(slot), phase) else {
                break;
            };
            match e.group {
                admin::aenq_group::LINK_CHANGE => {
                    self.link_up = e.payload[0] & 0x1 == 1;
                }
                admin::aenq_group::FATAL_ERROR | admin::aenq_group::DEVICE_REQUEST_RESET => {
                    self.fatal = true;
                }
                // KEEP_ALIVE / WARNING / NOTIFICATION / the rest: counted, not
                // acted on — this driver has no watchdog yet (S7 in
                // proposals/FUTURE_WORK.md keeps that out of scope too).
                _ => {}
            }
            self.aenq_head = self.aenq_head.wrapping_add(1);
            consumed += 1;
        }
        if consumed > 0 {
            self.regs.w32(regs::AENQ_HEAD_DB, u32::from(self.aenq_head));
        }
    }
}

/// Poll `DEV_STS` until `bit` reaches `want`, within `budget_us`.
fn wait_for<R: Regs>(regs: &mut R, budget_us: u32, bit: u32, want: bool) -> Result<(), Error> {
    let mut waited = 0u32;
    loop {
        let sts = regs.r32(regs::DEV_STS);
        if (sts & bit != 0) == want {
            return Ok(());
        }
        if sts & regs::DEV_STS_FATAL_ERROR != 0 {
            return Err(Error::Fatal);
        }
        if waited >= budget_us {
            return Err(Error::ResetTimeout);
        }
        regs.delay_us(ADMIN_POLL_US);
        waited += ADMIN_POLL_US;
    }
}

/// Every region's bus window must fit the device's DMA width.
fn check_dma_width<M: Mems>(mems: &mut M, width_bits: u8) -> Result<(), Error> {
    let limit = 1u64 << width_bits.min(64);
    let regions: [(u64, usize, &str); 9] = [
        (mems.aq().phys(), mems.aq().len(), "aq"),
        (mems.acq().phys(), mems.acq().len(), "acq"),
        (mems.aenq().phys(), mems.aenq().len(), "aenq"),
        (mems.tx_sq().phys(), mems.tx_sq().len(), "tx_sq"),
        (mems.tx_cq().phys(), mems.tx_cq().len(), "tx_cq"),
        (mems.rx_sq().phys(), mems.rx_sq().len(), "rx_sq"),
        (mems.rx_cq().phys(), mems.rx_cq().len(), "rx_cq"),
        (mems.rx_bufs().phys(), mems.rx_bufs().len(), "rx_bufs"),
        (mems.tx_bufs().phys(), mems.tx_bufs().len(), "tx_bufs"),
    ];
    for (phys, len, _name) in regions {
        let end = phys + len as u64;
        if end > limit {
            return Err(Error::DmaExceeded { width_bits, addr: end });
        }
    }
    Ok(())
}
