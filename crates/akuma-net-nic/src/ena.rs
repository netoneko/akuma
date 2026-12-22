//! The Amazon ENA as an [`ExternalDevice`] — the kernel side of the port.
//!
//! [`akuma_net_ena`] is the driver: pure logic over a [`akuma_net_ena::Regs`]
//! and a [`akuma_net_ena::Mems`], host-tested against the crate's `model`
//! device. This module is the two things that logic cannot be: the `unsafe`
//! MMIO on the mapped register BAR (through [`akuma_primitives::mmio::
//! MmioWindow`], which vouches for the mapping), and DMA memory with known
//! bus addresses — the same split as the RTL8169 glue beside it, and x86-only
//! in practice (EC2 Nitro amd64 is the machine with the part), behind the
//! `ena` feature.
//!
//! # The memory
//!
//! Nine `.bss` statics: the admin submission/completion queues, the async
//! event queue, one TX/RX descriptor ring and completion ring per direction,
//! and one 2 KiB buffer slot per descriptor in each direction. All rings are
//! 4 KiB aligned ([`A4K`]) because ENA's spec asks page alignment of a
//! normal-SQ base; the buffers are 8-byte aligned. No IOMMU on the target, so
//! `akuma_primitives::addr::virt_to_phys` (which knows the kernel-image
//! window) produces bus addresses, exactly as the virtio and RTL8169 paths
//! do. The layout is printed at bring-up — a wrong translation here is
//! invisible until it is catastrophic.
//!
//! # No zero-copy, one interface
//!
//! Like the RTL8169 path the driver copies: `poll_rx` fills a caller scratch,
//! `transmit` stages into a TX slot. One NIC on this target, so one set of
//! statics; every access runs under the kernel's `NETWORK` spinlock, and the
//! device only touches what its phase bits and request ids say it may.

#![forbid(unsafe_code)]

use core::sync::atomic::{AtomicBool, Ordering};

use akuma_dma::align::{A4K, A64};
use akuma_dma::DmaArray;
use akuma_net_ena::mem::{DmaMem, Mems};
use akuma_net_ena::{BringUpDiag, Device as EnaDriver};
use akuma_primitives::addr::virt_to_phys;
use akuma_primitives::mmio::MmioWindow;
use smoltcp::phy::DeviceCapabilities;

use crate::counters::C;

/// Descriptors per ring. Bring-up NIC, polled kernel — throughput is not the
/// target; a DHCP exchange and an ssh session are.
const DEPTH: usize = 32;

/// Bytes per frame buffer slot. 2048 holds a full MTU-1500 frame with room.
const BUF_LEN: usize = 2048;
const _: () = assert!(crate::device::RX_SCRATCH >= BUF_LEN);

/// Admin queue depths (ena_com's `ENA_ADMIN_QUEUE_DEPTH` / `ENA_ASYNC_QUEUE_DEPTH`).
const ADMIN_DEPTH: usize = 32;
const AENQ_DEPTH: usize = 16;

/// Words per region.
const AQ_WORDS: usize = ADMIN_DEPTH * 16;
const ACQ_WORDS: usize = ADMIN_DEPTH * 16;
const AENQ_WORDS: usize = AENQ_DEPTH * 16;
const SQ_WORDS: usize = DEPTH * 4; // 16-byte descriptors
const CQ_WORDS: usize = DEPTH * 4; // 16-byte completions
const RX_BUF_WORDS: usize = DEPTH * BUF_LEN;
const TX_BUF_WORDS: usize = DEPTH * BUF_LEN;

// One NIC, one set of statics. Rings 4 KiB aligned; buffers 8-byte aligned.
static AQ: DmaArray<u32, AQ_WORDS, A4K> = DmaArray::new();
static ACQ: DmaArray<u32, ACQ_WORDS, A4K> = DmaArray::new();
static AENQ: DmaArray<u32, AENQ_WORDS, A4K> = DmaArray::new();
static TX_SQ: DmaArray<u32, SQ_WORDS, A4K> = DmaArray::new();
static TX_CQ: DmaArray<u32, CQ_WORDS, A4K> = DmaArray::new();
static RX_SQ: DmaArray<u32, SQ_WORDS, A4K> = DmaArray::new();
static RX_CQ: DmaArray<u32, CQ_WORDS, A4K> = DmaArray::new();
static RX_BUFS: DmaArray<u8, RX_BUF_WORDS, A64> = DmaArray::new();
static TX_BUFS: DmaArray<u8, TX_BUF_WORDS, A64> = DmaArray::new();

/// Set only after a full bring-up; a failed probe leaves the statics
/// untouched so a corrected re-probe can retry. One NIC owns them, ever.
static ENA_CLAIMED: AtomicBool = AtomicBool::new(false);

/// MMIO on the mapped register BAR. Register writes go to serial during
/// bring-up so a failed probe can be replayed from the console log.
struct EnaRegs {
    win: MmioWindow,
}

/// Offset -> short name for the trace lines.
fn reg_name(off: u32) -> &'static str {
    match off {
        0x0 => "VERSION",
        0x8 => "CAPS",
        0x10 => "AQ_BASE_LO",
        0x14 => "AQ_BASE_HI",
        0x18 => "AQ_CAPS",
        0x20 => "ACQ_BASE_LO",
        0x24 => "ACQ_BASE_HI",
        0x28 => "ACQ_CAPS",
        0x2c => "AQ_DB",
        0x30 => "ACQ_TAIL",
        0x34 => "AENQ_CAPS",
        0x38 => "AENQ_BASE_LO",
        0x3c => "AENQ_BASE_HI",
        0x40 => "AENQ_HEAD_DB",
        0x44 => "AENQ_TAIL",
        0x54 => "DEV_CTL",
        0x58 => "DEV_STS",
        _ => "?",
    }
}

/// One trace line per driver register write: `ena w DEV_CTL=0x00000003`.
fn serial_trace_w32(off: u32, val: u32) {
    akuma_comconsole::puts("  ena w ");
    akuma_comconsole::puts(reg_name(off));
    akuma_comconsole::puts("=0x");
    akuma_comconsole::put_hex(u64::from(val));
    akuma_comconsole::puts("\n");
}

impl akuma_net_ena::Regs for EnaRegs {
    fn r32(&mut self, off: u32) -> u32 {
        self.win.read::<u32>(off as usize)
    }

    fn w32(&mut self, off: u32, val: u32) {
        // Data-path doorbells run under the network lock. A synchronous
        // serial write for each packet can stall the stack under load.
        if !ENA_CLAIMED.load(Ordering::Relaxed) {
            serial_trace_w32(off, val);
        }
        self.win.write::<u32>(off as usize, val);
    }

    fn delay_us(&mut self, us: u32) {
        // Same rule as the RTL8169 glue: assume a >= 1 GHz TSC (every x86_64
        // part is) so a bounded poll over-waits on a fast box rather than
        // under-waiting into a false timeout.
        let target = u64::from(us) * 1000;
        let start = akuma_cpu::tsc::rdtsc();
        while akuma_cpu::tsc::rdtsc().wrapping_sub(start) < target {
            core::hint::spin_loop();
        }
    }
}

/// A word ring backed by a `DmaArray`.
struct RingRegion<const N: usize> {
    arr: &'static DmaArray<u32, N, A4K>,
    phys: u64,
}

impl<const N: usize> RingRegion<N> {
    fn new(arr: &'static DmaArray<u32, N, A4K>) -> Self {
        Self { phys: virt_to_phys(arr.addr()) as u64, arr }
    }
}

impl<const N: usize> DmaMem for RingRegion<N> {
    fn len(&self) -> usize {
        N * 4
    }

    fn phys(&self) -> u64 {
        self.phys
    }

    fn get32(&self, off: usize) -> u32 {
        self.arr.get(off / 4)
    }

    fn set32(&mut self, off: usize, v: u32) {
        self.arr.set(off / 4, v);
    }

    fn read_bytes(&self, off: usize, dst: &mut [u8]) {
        for (i, b) in dst.iter_mut().enumerate() {
            let o = off + i;
            *b = (self.arr.get(o / 4) >> ((o % 4) * 8)) as u8;
        }
    }

    fn write_bytes(&mut self, off: usize, src: &[u8]) {
        for (i, byte) in src.iter().enumerate() {
            let o = off + i;
            let shift = ((o % 4) * 8) as u32;
            let w = self.arr.get(o / 4);
            self.arr.set(o / 4, (w & !(0xffu32 << shift)) | (u32::from(*byte) << shift));
        }
    }

    fn flush(&self, off: usize, len: usize) {
        self.arr.flush(off, len);
    }
}

/// A byte region backed by a `DmaArray` (the frame buffer slots).
struct BufRegion<const N: usize> {
    arr: &'static DmaArray<u8, N, A64>,
    phys: u64,
}

impl<const N: usize> BufRegion<N> {
    fn new(arr: &'static DmaArray<u8, N, A64>) -> Self {
        Self { phys: virt_to_phys(arr.addr()) as u64, arr }
    }
}

impl<const N: usize> DmaMem for BufRegion<N> {
    fn len(&self) -> usize {
        N
    }

    fn phys(&self) -> u64 {
        self.phys
    }

    fn get32(&self, off: usize) -> u32 {
        u32::from(self.arr.get(off))
            | (u32::from(self.arr.get(off + 1)) << 8)
            | (u32::from(self.arr.get(off + 2)) << 16)
            | (u32::from(self.arr.get(off + 3)) << 24)
    }

    fn set32(&mut self, off: usize, v: u32) {
        for (i, byte) in v.to_le_bytes().into_iter().enumerate() {
            self.arr.set(off + i, byte);
        }
    }

    fn read_bytes(&self, off: usize, dst: &mut [u8]) {
        self.arr.read_range(off, dst.len(), |src| dst.copy_from_slice(src));
    }

    fn write_bytes(&mut self, off: usize, src: &[u8]) {
        self.arr.write_range(off, src.len(), |dst| dst.copy_from_slice(src));
    }

    fn flush(&self, off: usize, len: usize) {
        self.arr.flush(off, len);
    }
}

/// The nine regions, wired to the statics. Built once per probe.
struct EnaMems {
    aq: RingRegion<AQ_WORDS>,
    acq: RingRegion<ACQ_WORDS>,
    aenq: RingRegion<AENQ_WORDS>,
    tx_sq: RingRegion<SQ_WORDS>,
    tx_cq: RingRegion<CQ_WORDS>,
    rx_sq: RingRegion<SQ_WORDS>,
    rx_cq: RingRegion<CQ_WORDS>,
    rx_bufs: BufRegion<RX_BUF_WORDS>,
    tx_bufs: BufRegion<TX_BUF_WORDS>,
}

impl EnaMems {
    fn new() -> Self {
        Self {
            aq: RingRegion::new(&AQ),
            acq: RingRegion::new(&ACQ),
            aenq: RingRegion::new(&AENQ),
            tx_sq: RingRegion::new(&TX_SQ),
            tx_cq: RingRegion::new(&TX_CQ),
            rx_sq: RingRegion::new(&RX_SQ),
            rx_cq: RingRegion::new(&RX_CQ),
            rx_bufs: BufRegion::new(&RX_BUFS),
            tx_bufs: BufRegion::new(&TX_BUFS),
        }
    }
}

impl Mems for EnaMems {
    type Aq = RingRegion<AQ_WORDS>;
    type Acq = RingRegion<ACQ_WORDS>;
    type Aenq = RingRegion<AENQ_WORDS>;
    type TxSq = RingRegion<SQ_WORDS>;
    type TxCq = RingRegion<CQ_WORDS>;
    type RxSq = RingRegion<SQ_WORDS>;
    type RxCq = RingRegion<CQ_WORDS>;
    type RxBufs = BufRegion<RX_BUF_WORDS>;
    type TxBufs = BufRegion<TX_BUF_WORDS>;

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
        self.rx_bufs.phys + (slot * BUF_LEN) as u64
    }

    fn tx_buf_phys(&self, slot: usize) -> u64 {
        self.tx_bufs.phys + (slot * BUF_LEN) as u64
    }
}

/// The ENA as the stack sees it.
pub struct EnaDevice {
    dev: EnaDriver<EnaRegs, EnaMems>,
    /// Transmit staging: smoltcp may build a reply through a `TxToken` while
    /// the `RxToken` is live, so transmit needs its own buffer.
    tx_scratch: [u8; BUF_LEN],
}

/// Why bring-up failed: a short phrase plus, for admin status errors, the
/// opcode we sent, the device's status, and its extended status word.
#[derive(Debug, Clone, Copy)]
pub struct ProbeFail {
    pub why: &'static str,
    /// `(opcode, status, extended_status)` when the device answered a
    /// command with a non-zero admin status.
    pub admin: Option<(u8, u8, u16)>,
    /// Raw bring-up evidence: VERSION, CAPS, DEV_STS at failure, then the
    /// DEVICE_ATTRIBUTES response words 0-3, MAX_QUEUES response 0-3, and
    /// the failing completion's response words 0-3.
    pub diag: [u32; 16],
}

impl ProbeFail {
    fn plain(why: &'static str) -> Self {
        Self { why, admin: None, diag: [0; 16] }
    }

    fn with_diag(why: &'static str, admin: Option<(u8, u8, u16)>, d: BringUpDiag) -> Self {
        let mut diag = [0u32; 16];
        diag[0] = d.version;
        diag[1] = d.caps;
        diag[2] = d.dev_sts;
        diag[3] = 0;
        diag[4..8].copy_from_slice(&d.attrs_resp[0..4]);
        diag[8..12].copy_from_slice(&d.maxq_resp[0..4]);
        diag[12..16].copy_from_slice(&d.fail_resp[0..4]);
        Self { why, admin, diag }
    }
}

impl EnaDevice {
    /// Probe and bring the device up on the mapped register BAR.
    ///
    /// `win` is the NIC's register BAR (`pci::map_bar_window` is the one place
    /// that vouches for it); the register file lies within its first 0x100
    /// bytes. Called once: the ring statics serve one device.
    ///
    /// # Errors
    /// A [`ProbeFail`] naming why the device did not come up.
    pub fn probe(win: MmioWindow) -> Result<Self, ProbeFail> {
        assert!(win.len() >= 0x100, "ena register window shorter than the register file");
        let mut diag = BringUpDiag::new();
        let dev = EnaDriver::bring_up_with_diag(EnaRegs { win }, EnaMems::new(), &mut diag)
            .map_err(|e| match e {
                akuma_net_ena::Error::NoDevice => ProbeFail::plain("registers read zero (no device)"),
                akuma_net_ena::Error::NotReady => {
                    ProbeFail::plain("device not READY (reset not permitted)")
                }
                akuma_net_ena::Error::ResetTimeout => {
                    ProbeFail::plain("reset timed out (device wedged)")
                }
                akuma_net_ena::Error::AdminTimeout => ProbeFail::plain("admin command timed out"),
                akuma_net_ena::Error::AdminStatus { opcode, status, ext } => ProbeFail::with_diag(
                    match status {
                        1 => "admin: resource allocation failure",
                        2 => "admin: bad opcode",
                        3 => "admin: unsupported opcode",
                        4 => "admin: malformed request",
                        5 => "admin: illegal parameter",
                        6 => "admin: unknown error",
                        7 => "admin: resource busy",
                        _ => "admin: unknown status",
                    },
                    Some((opcode, status, ext)),
                    diag,
                ),
                akuma_net_ena::Error::AdminMismatch => {
                    ProbeFail::plain("admin completion mismatched our command")
                }
                akuma_net_ena::Error::ImplausibleMac(_) => {
                    ProbeFail::plain("implausible MAC — device not answering")
                }
                akuma_net_ena::Error::DmaExceeded { .. } => {
                    ProbeFail::plain("DMA region exceeds device address width")
                }
                akuma_net_ena::Error::NoQueues => {
                    ProbeFail::with_diag("device reports no IO queues", None, diag)
                }
                akuma_net_ena::Error::DepthExceeded => {
                    ProbeFail::plain("ring deeper than the device supports")
                }
                akuma_net_ena::Error::Fatal => {
                    ProbeFail::with_diag("device reported a fatal error during bring-up", None, diag)
                }
                akuma_net_ena::Error::InvalidRxReqId(_) => {
                    ProbeFail::plain("rx completion with a foreign request id")
                }
            })?;
        assert!(
            !ENA_CLAIMED.swap(true, Ordering::AcqRel),
            "ena probe called twice: the ring statics are already claimed",
        );
        crate::counters::set_link_state(true, 0, true);
        Ok(Self { dev, tx_scratch: [0; BUF_LEN] })
    }

    #[must_use]
    pub fn mac_address(&self) -> [u8; 6] {
        self.dev.mac_addr()
    }

    /// Where this driver's DMA memory actually is: `(name, virtual, physical)`
    /// per region, printed at bring-up for the same reason the RTL8169 glue
    /// prints its four — a wrong `virt_to_phys` here is invisible until it is
    /// catastrophic.
    #[must_use]
    pub fn dma_layout() -> [(&'static str, usize, u64); 9] {
        [
            ("aq", AQ.addr(), virt_to_phys(AQ.addr()) as u64),
            ("acq", ACQ.addr(), virt_to_phys(ACQ.addr()) as u64),
            ("aenq", AENQ.addr(), virt_to_phys(AENQ.addr()) as u64),
            ("tx_sq", TX_SQ.addr(), virt_to_phys(TX_SQ.addr()) as u64),
            ("tx_cq", TX_CQ.addr(), virt_to_phys(TX_CQ.addr()) as u64),
            ("rx_sq", RX_SQ.addr(), virt_to_phys(RX_SQ.addr()) as u64),
            ("rx_cq", RX_CQ.addr(), virt_to_phys(RX_CQ.addr()) as u64),
            ("rx_bufs", RX_BUFS.addr(), virt_to_phys(RX_BUFS.addr()) as u64),
            ("tx_bufs", TX_BUFS.addr(), virt_to_phys(TX_BUFS.addr()) as u64),
        ]
    }

    #[allow(clippy::unused_self)] // symmetry with the other `ExternalDevice` arms
    pub(crate) fn capabilities(&self) -> DeviceCapabilities {
        let mut caps = DeviceCapabilities::default();
        caps.max_transmission_unit = 1500;
        caps
    }

    /// The next received frame, copied into `scratch`.
    pub(crate) fn take_rx_frame<'s>(&mut self, scratch: &'s mut [u8]) -> Option<crate::device::RxFrame<'s>> {
        if self.dev.fatal() {
            return None;
        }
        // The AENQ is this driver's only signal channel: link changes and
        // fatal events land there. Drain it every lap — it is one memory
        // scan of a 16-entry ring, no MMIO unless entries were consumed.
        self.dev.poll_aenq();
        if self.dev.fatal() {
            C.tx_drop_count.fetch_add(1, Ordering::Relaxed);
            return None;
        }

        // Reap finished transmits each lap, as the RTL8169 glue does.
        let reclaimed = self.dev.reclaim_tx();
        if reclaimed > 0 {
            C.tx_frames_completed.fetch_add(reclaimed, Ordering::Relaxed);
        }

        match self.dev.poll_rx(scratch) {
            // Before the `len` arm, which would otherwise take it.
            Ok(Some(0)) => {
                // A frame arrived that no scratch could hold: dropped, but
                // the ring keeps moving. The stack's own counters see
                // nothing, by design — this is a device-shaped drop.
                None
            }
            Ok(Some(len)) => {
                C.rx_frames_received.fetch_add(1, Ordering::Relaxed);
                Some(crate::device::RxFrame::Scratch(&scratch[..len]))
            }
            Ok(None) => None,
            Err(e) => {
                // Ring corruption or a device-reported fatal: the datapath is
                // shut until a re-probe. Say so once per state change.
                C.rx_kicks.fetch_add(1, Ordering::Relaxed);
                crate::safe_print!(128, "[ena] rx stopped: {:?}, invalid TX request: {:?}\n",
                    e, self.dev.invalid_tx_req_id());
                None
            }
        }
    }

    pub(crate) fn emit_frame<R>(
        &mut self,
        len: usize,
        fill: impl FnOnce(&mut [u8]) -> R,
        divert: impl FnOnce(&[u8]) -> bool,
    ) -> R {
        debug_assert!(len <= BUF_LEN, "ena: emit_frame longer than the TX slot");
        let res = fill(&mut self.tx_scratch[..len]);
        if divert(&self.tx_scratch[..len]) {
            return res;
        }
        if self.dev.fatal() {
            C.tx_drop_count.fetch_add(1, Ordering::Relaxed);
            return res;
        }
        match self.dev.transmit(&self.tx_scratch[..len]) {
            Ok(()) => {
                C.tx_frames_sent.fetch_add(1, Ordering::Relaxed);
            }
            Err(akuma_net_ena::TxError::Full) => {
                // smoltcp retries; the next lap's reclaim frees slots first.
                C.tx_drop_count.fetch_add(1, Ordering::Relaxed);
            }
            Err(e) => {
                C.tx_drop_count.fetch_add(1, Ordering::Relaxed);
                crate::safe_print!(128, "[ena] tx refused: {:?}, invalid TX request: {:?}\n",
                    e, self.dev.invalid_tx_req_id());
            }
        }
        res
    }
}
