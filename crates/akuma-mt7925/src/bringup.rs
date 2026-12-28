//! The MT7925 from probe to running firmware.
//!
//! `mt7925_pci_probe`'s register work, `mt7925_dma_init`, `mt7925e_mcu_init` and `mt7925_run_firmware` up
//! to the NIC capability query — each the MT7925/PCIe arm of its mt76
//! namesake, in mt76's order, polled instead of interrupt-driven.
//!
//! # Polled, not interrupt-driven
//!
//! Linux runs the rings from an interrupt handler and a tasklet: they mask
//! the host interrupt, read and acknowledge `HOST_INT_STA`, and schedule NAPI.
//! Here the waits poll the rings themselves (a TX ring's DMA index, an RX
//! descriptor's `DMA_DONE`), and [`Card::service`] performs the tasklet's
//! acknowledgements — `HOST_INT_STA`, and the MCU's software interrupt
//! `MT_MCU_CMD` — without the masking and unmasking around them. The host
//! interrupt stays disabled (`HOST_INT_ENA` = 0) throughout. Those accesses
//! are the ones the golden test leaves out, together with the ring indices,
//! because in Linux they interleave with the rest at the scheduler's whim.

use crate::dma::{self, RxRing, TxRing, layout};
use crate::fw::{self, Plan, Source};
use crate::hw::Hw;
use crate::mcu::{self, Cmd, NicCap, Seq};
use crate::scan;
use crate::{Bus, Mem, regs};

/// Where a bring-up stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Stage {
    FwOwn,
    DrvOwn,
    WfsysReset,
    DmaDisable,
    PatchSem,
    Patch,
    PatchFinish,
    PatchRelease,
    Ram,
    FwStart,
    N9Ready,
    NicCap,
    MacInit,
    Efuse,
    Domain,
    Rts,
    DevInfo,
    BssInfo,
    Scan,
    StaRec,
    Roc,
    Key,
    Tx,
}

impl Stage {
    /// For the console, which prints without formatting.
    #[must_use]
    pub const fn name(self) -> &'static str {
        match self {
            Self::FwOwn => "fw_own",
            Self::DrvOwn => "drv_own",
            Self::WfsysReset => "wfsys_reset",
            Self::DmaDisable => "dma_disable",
            Self::PatchSem => "patch semaphore",
            Self::Patch => "patch download",
            Self::PatchFinish => "patch finish",
            Self::PatchRelease => "patch semaphore release",
            Self::Ram => "RAM code download",
            Self::FwStart => "FW_START",
            Self::N9Ready => "FW_N9_RDY",
            Self::NicCap => "NIC capability",
            Self::MacInit => "mac_init",
            Self::Efuse => "EFUSE buffer mode",
            Self::Domain => "SET_DOMAIN_INFO",
            Self::Rts => "RTS threshold",
            Self::DevInfo => "DEV_INFO",
            Self::BssInfo => "BSS_INFO",
            Self::Scan => "SCAN_REQ",
            Self::StaRec => "STA_REC",
            Self::Roc => "ROC",
            Self::Key => "STA_REC key",
            Self::Tx => "frame TX",
        }
    }
}

/// Why it stopped.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Error {
    /// A register poll gave up; the last value it read.
    Poll(Stage, u32),
    /// No answer to a command within the MCU timeout.
    Timeout(Stage, Cmd),
    /// The command ring stayed full.
    RingFull(Stage),
    /// The command and its body do not fit a buffer.
    TooLong(Stage),
    /// The firmware said no; its status.
    Refused(Stage, u8),
    /// A firmware file is malformed.
    File(Stage, fw::Bad),
    /// A firmware file could not be read.
    Read(Stage),
    /// The answer was not the shape expected.
    BadEvent(Stage),
}

/// `MT792x_DRV_OWN_RETRY_COUNT`.
const OWN_RETRIES: u32 = 10;
/// `mdev->mcu.timeout` after `mt7925_mcu_send_message`: 3 s.
const MCU_TIMEOUT_US: u32 = 3_000_000;
/// How long one turn of a wait loop sleeps.
const STEP_US: u32 = 20;

/// The interrupt sources `mt792x_dma_enable` enables (`MT_INT_TX_DONE_ALL |
/// MT_INT_RX_DONE_DATA | _WM | MT_INT_MCU_CMD`); [`Card::service`]
/// acknowledges exactly these.
const IRQ_MASK: u32 = (regs::HOST_TX_DONE_INT_ENA15 | regs::HOST_TX_DONE_INT_ENA16 | regs::HOST_TX_DONE_INT_ENA17)
    | regs::HOST_TX_DONE_INT_ENA0
    | 0x0007_fff0 // GENMASK(18, 4)
    | regs::HOST_RX_DONE_INT_ENA2
    | regs::HOST_RX_DONE_INT_ENA0
    | regs::INT_MCU_CMD;

/// The largest event kept (`MT_RX_BUF_SIZE`).
pub const EVT_MAX: usize = 2048;

/// What a successful bring-up found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Report {
    /// `(MT_HW_CHIPID << 16) | (MT_HW_REV & 0xff)`: `0x79250000` on yoga7.
    pub rev: u32,
    /// `PATCH_IS_DL`: the patch was already in, from a previous owner.
    pub patch_was_loaded: bool,
    pub patch_build: [u8; 16],
    pub ram_build: [u8; 16],
    pub cap: NicCap,
    /// Events that arrived while waiting for something else.
    pub unsolicited: u32,
}

/// The card: register file, DMA memory, the rings' host halves, the MCU
/// sequence counter, and the last event read.
pub struct Card<B, M> {
    pub hw: Hw<B>,
    pub mem: M,
    pub wm: TxRing,
    pub fwdl: TxRing,
    pub tx0: TxRing,
    pub evt: RxRing,
    pub rx: RxRing,
    seq: Seq,
    evt_buf: [u8; EVT_MAX],
    evt_len: usize,
    rx_buf: [u8; EVT_MAX],
    rx_len: usize,
    /// TX0 slots (= tokens) the card still holds.
    tx_busy: crate::tokens::Tokens,
    /// Tokens returned by TX-free notifications, and TX statuses seen.
    pub tx_freed: u32,
    /// The last TX status with a PID, as [`crate::tx::Status`].
    pub last_txs: Option<crate::tx::Status>,
    /// An `EID_ROC` event arrived (while a command waited, or through
    /// [`Card::next_event`]); the caller clears it before asking.
    pub roc_granted: bool,
    scan_done: bool,
    beacon_loss: Option<mcu::BeaconLoss>,
    pub unsolicited: u32,
    pub rx_packets: u64,
    pub mcu_intr_seen: u32,
    pub last_eid: u8,
    pub evt_packets: u64,
}

impl<B: Bus, M: Mem> Card<B, M> {
    pub const fn new(bus: B, mem: M) -> Self {
        Self {
            hw: Hw::new(bus),
            mem,
            wm: TxRing::new(layout::WM, 0),
            fwdl: TxRing::new(layout::FWDL, 0),
            tx0: TxRing::new(layout::TX0, 0),
            evt: RxRing::new(layout::EVT, 0),
            rx: RxRing::new(layout::RX, 0),
            seq: Seq::new(),
            evt_buf: [0; EVT_MAX],
            evt_len: 0,
            rx_buf: [0; EVT_MAX],
            rx_len: 0,
            tx_busy: crate::tokens::Tokens::new(),
            tx_freed: 0,
            last_txs: None,
            roc_granted: false,
            scan_done: false,
            beacon_loss: None,
            unsolicited: 0,
            rx_packets: 0,
            mcu_intr_seen: 0,
            last_eid: 0,
            evt_packets: 0,
        }
    }

    /// The last event [`Card::command`] returned: header and payload.
    #[must_use]
    pub fn event(&self) -> &[u8] {
        &self.evt_buf[..self.evt_len]
    }

    // ---------------------------------------------------------------- probe

    /// `mt792xe_mcu_fw_pmctrl`: give the chip to the firmware.
    fn fw_own(&mut self) -> Result<(), Error> {
        let mut last = 0;
        for _ in 0..OWN_RETRIES {
            self.hw.wr(regs::CONN_ON_LPCTL, regs::PCIE_LPCR_HOST_SET_OWN);
            match self.hw.poll(regs::CONN_ON_LPCTL, regs::PCIE_LPCR_HOST_OWN_SYNC, regs::PCIE_LPCR_HOST_OWN_SYNC, 50, 1) {
                Ok(_) => return Ok(()),
                Err(v) => last = v,
            }
        }
        Err(Error::Poll(Stage::FwOwn, last))
    }

    /// `__mt792xe_mcu_drv_pmctrl`: take it back for the driver. (mt76 also
    /// sleeps 2–3 ms after each write when ASPM is supported; that is a delay
    /// only, so it is done unconditionally.)
    fn drv_own(&mut self) -> Result<(), Error> {
        let mut last = 0;
        for _ in 0..OWN_RETRIES {
            self.hw.wr(regs::CONN_ON_LPCTL, regs::PCIE_LPCR_HOST_CLR_OWN);
            self.hw.bus.delay_us(2000);
            match self.hw.poll(regs::CONN_ON_LPCTL, regs::PCIE_LPCR_HOST_OWN_SYNC, 0, 50, 1) {
                Ok(_) => return Ok(()),
                Err(v) => last = v,
            }
        }
        Err(Error::Poll(Stage::DrvOwn, last))
    }

    /// `mt792x_wfsys_reset`.
    fn wfsys_reset(&mut self) -> Result<(), Error> {
        self.hw.clear(regs::WFSYS_SW_RST, regs::WFSYS_SW_RST_B);
        self.hw.bus.delay_us(50_000);
        self.hw.set(regs::WFSYS_SW_RST, regs::WFSYS_SW_RST_B);
        self.hw
            .poll_msec(regs::WFSYS_SW_RST, regs::WFSYS_SW_INIT_DONE, regs::WFSYS_SW_INIT_DONE, 500)
            .map(|_| ())
            .map_err(|v| Error::Poll(Stage::WfsysReset, v))
    }

    /// `mt792x_dma_disable(dev, force = true)`.
    fn dma_disable(&mut self) -> Result<(), Error> {
        self.hw.clear(
            regs::WFDMA0_GLO_CFG,
            regs::GLO_CFG_TX_DMA_EN
                | regs::GLO_CFG_RX_DMA_EN
                | regs::GLO_CFG_CSR_DISP_BASE_PTR_CHAIN_EN
                | regs::GLO_CFG_OMIT_TX_INFO
                | regs::GLO_CFG_OMIT_RX_INFO
                | regs::GLO_CFG_OMIT_RX_INFO_PFET2,
        );
        self.hw
            .poll(regs::WFDMA0_GLO_CFG, regs::GLO_CFG_TX_DMA_BUSY | regs::GLO_CFG_RX_DMA_BUSY, 0, 100, 1)
            .map_err(|v| Error::Poll(Stage::DmaDisable, v))?;
        self.hw.clear(regs::WFDMA0_GLO_CFG_EXT0, regs::WFDMA0_CSR_TX_DMASHDL_ENABLE);
        self.hw.set(regs::DMASHDL_SW_CONTROL, regs::DMASHDL_BYPASS);
        let rst = regs::WFDMA0_RST_DMASHDL_ALL_RST | regs::WFDMA0_RST_LOGIC_RST;
        self.hw.clear(regs::WFDMA0_RST, rst);
        self.hw.set(regs::WFDMA0_RST, rst);
        Ok(())
    }

    /// `mt792x_dma_prefetch` (MT7925 arm).
    fn dma_prefetch(&mut self) {
        let h = &mut self.hw;
        h.wr(regs::rx_ring_ext_ctrl(0), regs::prefetch(0x0000, 0x4));
        h.wr(regs::rx_ring_ext_ctrl(1), regs::prefetch(0x0040, 0x4));
        h.wr(regs::rx_ring_ext_ctrl(2), regs::prefetch(0x0080, 0x4));
        h.wr(regs::rx_ring_ext_ctrl(3), regs::prefetch(0x00c0, 0x4));
        h.wr(regs::tx_ring_ext_ctrl(0), regs::prefetch(0x0100, 0x10));
        h.wr(regs::tx_ring_ext_ctrl(1), regs::prefetch(0x0200, 0x10));
        h.wr(regs::tx_ring_ext_ctrl(2), regs::prefetch(0x0300, 0x10));
        h.wr(regs::tx_ring_ext_ctrl(3), regs::prefetch(0x0400, 0x10));
        h.wr(regs::tx_ring_ext_ctrl(15), regs::prefetch(0x0500, 0x4));
        h.wr(regs::tx_ring_ext_ctrl(16), regs::prefetch(0x0540, 0x4));
    }

    /// `mt792x_dma_enable` (MT7925 arm), without `mt76_connac_irq_enable`:
    /// the host interrupt stays off.
    fn dma_enable(&mut self) {
        self.dma_prefetch();
        let h = &mut self.hw;
        h.wr(regs::WFDMA0_RST_DTX_PTR, !0);
        h.wr(regs::WFDMA0_RST_DRX_PTR, !0);
        h.wr(regs::WFDMA0_PRI_DLY_INT_CFG0, 0);
        h.set(
            regs::WFDMA0_GLO_CFG,
            regs::GLO_CFG_TX_WB_DDONE
                | regs::GLO_CFG_FIFO_LITTLE_ENDIAN
                | regs::GLO_CFG_CLK_GAT_DIS
                | regs::GLO_CFG_OMIT_TX_INFO
                | crate::field_prep(regs::GLO_CFG_DMA_SIZE, 3)
                | regs::GLO_CFG_FIFO_DIS_CHECK
                | regs::GLO_CFG_RX_WB_DDONE
                | regs::GLO_CFG_CSR_DISP_BASE_PTR_CHAIN_EN
                | regs::GLO_CFG_OMIT_RX_INFO_PFET2,
        );
        h.set(regs::WFDMA0_GLO_CFG, regs::GLO_CFG_TX_DMA_EN | regs::GLO_CFG_RX_DMA_EN);
        h.rmw(regs::UWFDMA0_GLO_CFG_EXT1, 1 << 28, 1 << 28);
        h.set(regs::WFDMA0_INT_RX_PRI, 0x0f00);
        h.set(regs::WFDMA0_INT_TX_PRI, 0x7f00);
        h.set(regs::WFDMA_DUMMY_CR, regs::WFDMA_NEED_REINIT);
        h.set(regs::MCU2HOST_SW_INT_ENA, regs::MCU_CMD_WAKE_RX_PCIE);
    }

    /// `mt7925_dma_init`.
    fn dma_init(&mut self) -> Result<(), Error> {
        self.dma_disable()?;
        let bus = &mut self.hw.bus;
        let tx0 = dma::alloc(bus, &mut self.mem, &layout::TX0);
        self.tx0 = TxRing::new(layout::TX0, tx0);
        self.tx_busy.clear();
        bus.wr(regs::tx_ring_ext_ctrl(0), 0x4);
        let wm = dma::alloc(bus, &mut self.mem, &layout::WM);
        let fwdl = dma::alloc(bus, &mut self.mem, &layout::FWDL);
        let evt = dma::alloc(bus, &mut self.mem, &layout::EVT);
        let rx = dma::alloc(bus, &mut self.mem, &layout::RX);
        self.wm = TxRing::new(layout::WM, wm);
        self.fwdl = TxRing::new(layout::FWDL, fwdl);
        self.evt = RxRing::new(layout::EVT, evt);
        self.rx = RxRing::new(layout::RX, rx);
        // `mt76_init_queues`: the frame queue first, then the event queue.
        self.rx.fill(&mut self.hw.bus, &mut self.mem);
        self.evt.fill(&mut self.hw.bus, &mut self.mem);
        self.dma_enable();
        Ok(())
    }

    /// The register half of `mt7925_pci_probe`, from `__mt792x_mcu_fw_pmctrl`
    /// to `mt7925_dma_init`. Returns the revision.
    ///
    /// # Errors
    ///
    /// As [`Error`].
    pub fn probe(&mut self) -> Result<u32, Error> {
        self.fw_own()?;
        self.drv_own()?;
        let rev = (self.hw.rr(regs::HW_CHIPID) << 16) | (self.hw.rr(regs::HW_REV) & 0xff);
        self.hw.rmw_field(regs::HW_EMI_CTL, regs::HW_EMI_CTL_SLPPROT_EN, 1);
        self.wfsys_reset()?;
        self.hw.wr(regs::WFDMA0_HOST_INT_ENA, 0);
        self.hw.wr(regs::PCIE_MAC_INT_ENABLE, 0xff);
        self.dma_init()?;
        Ok(rev)
    }

    // ------------------------------------------------------------------ MCU

    /// The tasklet's acknowledgements, without its masking: clear the
    /// `HOST_INT_STA` bits that are set, and the MCU's software interrupt.
    pub fn service(&mut self) {
        let intr = self.hw.rr(regs::WFDMA0_HOST_INT_STA) & IRQ_MASK;
        if intr == 0 {
            return;
        }
        self.hw.wr(regs::WFDMA0_HOST_INT_STA, intr);
        if intr & regs::INT_MCU_CMD != 0 {
            let sw = self.hw.rr(regs::MCU_CMD);
            self.mcu_intr_seen |= sw;
            self.hw.wr(regs::MCU_CMD, sw);
        }
    }

    /// Queue one buffer on `ring`, reaping completed entries and waiting
    /// while it is full.
    fn push(&mut self, stage: Stage, fwdl: bool, parts: &[&[u8]]) -> Result<(), Error> {
        let mut waited = 0;
        loop {
            let ring = if fwdl { &mut self.fwdl } else { &mut self.wm };
            match ring.push(&mut self.hw.bus, &mut self.mem, parts) {
                Ok(_) => return Ok(()),
                Err(dma::RingError::TooLong) => return Err(Error::TooLong(stage)),
                Err(dma::RingError::Full) => {
                    ring.reap(&mut self.hw.bus);
                    self.service();
                    if waited >= MCU_TIMEOUT_US {
                        return Err(Error::RingFull(stage));
                    }
                    self.hw.bus.delay_us(STEP_US);
                    waited += STEP_US;
                }
            }
        }
    }

    /// Wait for the command's own reply. Unsolicited events share the ring
    /// and can arrive before it, including during a scan or a rekey.
    fn wait(&mut self, stage: Stage, cmd: Cmd, seq: u8) -> Result<(), Error> {
        let mut waited = 0;
        loop {
            if let Some(rx) = self.evt.peek(&self.mem) {
                let len = rx.len.min(EVT_MAX);
                self.mem.read(self.evt.spec.buf, rx.buf_off, &mut self.evt_buf[..len]);
                self.evt_len = len;
                self.evt.release(&mut self.hw.bus, &mut self.mem);
                self.evt_packets = self.evt_packets.wrapping_add(1);
                let reply = mcu::parse_event(self.event()).is_some_and(|event| {
                    event.seq == seq && mcu::unsolicited_event(self.event()).is_none()
                        && match cmd {
                            Cmd::Uni { id: mcu::uni::CHIP_CONFIG, .. } => event.eid == mcu::eid::UNI_CHIP_CONFIG,
                            Cmd::Uni { id, .. } => event.eid == mcu::eid::UNI_RESULT
                                && scan::result_status(self.event()).is_some_and(|(cid, _)| cid == id),
                            _ => true,
                        }
                });
                if reply {
                    return Ok(());
                }
                self.note_unsolicited();
                self.unsolicited += 1;
                continue;
            }
            self.service();
            if waited >= MCU_TIMEOUT_US {
                return Err(Error::Timeout(stage, cmd));
            }
            self.hw.bus.delay_us(STEP_US);
            waited += STEP_US;
        }
    }

    /// `mt76_mcu_send_and_get_msg`: frame `body` as `cmd`, send it on the
    /// command ring, and with `wait_resp` wait for its answer
    /// ([`Card::event`]).
    ///
    /// # Errors
    ///
    /// As [`Error`].
    pub fn command(&mut self, stage: Stage, cmd: Cmd, body: &[u8], wait_resp: bool) -> Result<(), Error> {
        let seq = self.seq.take();
        let hlen = mcu::header_len(cmd);
        let mut hdr = [0u8; mcu::LEGACY_HDR];
        mcu::write_header(&mut hdr[..hlen], cmd, seq, body.len());
        self.push(stage, false, &[&hdr[..hlen], body])?;
        if wait_resp { self.wait(stage, cmd, seq) } else { Ok(()) }
    }

    /// `__mt76_mcu_send_firmware`: `len` bytes of `src` from `off`, in
    /// [`fw::CHUNK`]s, on the download ring, unanswered.
    fn scatter(&mut self, stage: Stage, src: &mut impl Source, off: usize, len: usize) -> Result<(), Error> {
        let mut done = 0;
        while done < len {
            let n = (len - done).min(fw::CHUNK);
            let _seq = self.seq.take();
            let mut chunk = [0u8; fw::CHUNK];
            if !src.read_at(off + done, &mut chunk[..n]) {
                return Err(Error::Read(stage));
            }
            self.push(stage, true, &[&chunk[..n]])?;
            self.fwdl.reap(&mut self.hw.bus);
            done += n;
        }
        Ok(())
    }

    /// `mt76_connac_mcu_init_download`.
    fn init_download(&mut self, stage: Stage, r: &fw::Region) -> Result<(), Error> {
        let mut body = [0u8; 12];
        body[0..4].copy_from_slice(&r.addr.to_le_bytes());
        body[4..8].copy_from_slice(&r.len.to_le_bytes());
        body[8..12].copy_from_slice(&r.mode.to_le_bytes());
        let id = if fw::is_patch_addr(r.addr) { mcu::cid::PATCH_START_REQ } else { mcu::cid::TARGET_ADDRESS_LEN_REQ };
        self.command(stage, Cmd::Legacy(id), &body, true)
    }

    /// `mt76_connac_mcu_patch_sem_ctrl`: the status byte.
    fn patch_sem(&mut self, stage: Stage, get: bool) -> Result<u8, Error> {
        let op: u32 = u32::from(get);
        self.command(stage, Cmd::Legacy(mcu::cid::PATCH_SEM_CONTROL), &op.to_le_bytes(), true)?;
        mcu::legacy_status(self.event()).ok_or(Error::BadEvent(stage))
    }

    /// `mt76_connac2_load_patch`. `Ok(true)` if the patch was already in.
    fn load_patch(&mut self, src: &mut impl Source, plan: &Plan) -> Result<bool, Error> {
        match self.patch_sem(Stage::PatchSem, true)? {
            mcu::PATCH_IS_DL => return Ok(true),
            mcu::PATCH_NOT_DL_SEM_SUCCESS => {}
            s => return Err(Error::Refused(Stage::PatchSem, s)),
        }
        let result = (|| {
            for r in plan.regions() {
                self.init_download(Stage::Patch, r)?;
                self.scatter(Stage::Patch, src, r.off, r.len as usize)?;
            }
            // `mt76_connac_mcu_start_patch`: check_crc 0.
            self.command(Stage::PatchFinish, Cmd::Legacy(mcu::cid::PATCH_FINISH_REQ), &[0; 4], true)?;
            match mcu::legacy_status(self.event()) {
                Some(0) => Ok(()),
                Some(s) => Err(Error::Refused(Stage::PatchFinish, s)),
                None => Err(Error::BadEvent(Stage::PatchFinish)),
            }
        })();
        // The semaphore is released whatever happened, as mt76's `out:` does.
        let rel = self.patch_sem(Stage::PatchRelease, false);
        result?;
        match rel? {
            mcu::PATCH_REL_SEM_SUCCESS => Ok(false),
            s => Err(Error::Refused(Stage::PatchRelease, s)),
        }
    }

    /// `mt76_connac_mcu_send_ram_firmware` (WM only; the MT7925 has no WA).
    fn load_ram(&mut self, src: &mut impl Source, plan: &Plan) -> Result<(), Error> {
        for r in plan.regions() {
            self.init_download(Stage::Ram, r)?;
            self.scatter(Stage::Ram, src, r.off, r.len as usize)?;
        }
        let mut body = [0u8; 8];
        body[0..4].copy_from_slice(&plan.start_option.to_le_bytes());
        body[4..8].copy_from_slice(&plan.start_addr.to_le_bytes());
        self.command(Stage::FwStart, Cmd::Legacy(mcu::cid::FW_START_REQ), &body, true)
    }

    /// `mt7925_mcu_get_nic_capability`.
    fn nic_capability(&mut self) -> Result<NicCap, Error> {
        let mut body = [0u8; 8];
        mcu::tlv(&mut body[4..], 3, 4); // UNI_CHIP_CONFIG_NIC_CAPA
        self.command(Stage::NicCap, Cmd::Uni { id: mcu::uni::CHIP_CONFIG, query: false }, &body, true)?;
        let ev = self.event();
        ev.get(mcu::EVT_HDR..).and_then(mcu::parse_nic_cap).ok_or(Error::BadEvent(Stage::NicCap))
    }

    /// `mt7925e_mcu_init` through `mt7925_mcu_get_nic_capability`: own
    /// handshake, L0s off, ROM patch, RAM code, `FW_N9_RDY`, capabilities.
    ///
    /// # Errors
    ///
    /// As [`Error`].
    pub fn run_firmware(&mut self, patch: &mut impl Source, ram: &mut impl Source, rev: u32) -> Result<Report, Error> {
        let pplan = fw::patch_plan(patch).map_err(|e| Error::File(Stage::Patch, e))?;
        let rplan = fw::ram_plan(ram).map_err(|e| Error::File(Stage::Ram, e))?;
        self.fw_own()?;
        self.drv_own()?;
        self.hw.rmw_field(regs::PCIE_MAC_PM, regs::PCIE_MAC_PM_L0S_DIS, 1);
        let patch_was_loaded = self.load_patch(patch, &pplan)?;
        self.load_ram(ram, &rplan)?;
        self.hw
            .poll_msec(regs::CONN_ON_MISC, regs::TOP_MISC2_FW_N9_RDY, regs::TOP_MISC2_FW_N9_RDY, 1500)
            .map_err(|v| Error::Poll(Stage::N9Ready, v))?;
        let cap = self.nic_capability()?;
        Ok(Report {
            rev,
            patch_was_loaded,
            patch_build: pplan.build,
            ram_build: rplan.build,
            cap,
            unsolicited: self.unsolicited,
        })
    }

    /// [`Card::probe`] then [`Card::run_firmware`].
    ///
    /// # Errors
    ///
    /// As [`Error`].
    pub fn bring_up(&mut self, patch: &mut impl Source, ram: &mut impl Source) -> Result<Report, Error> {
        let rev = self.probe()?;
        self.run_firmware(patch, ram, rev)
    }

    // ------------------------------------------------------------------- W2

    /// `mt7925_mac_init`: MDP limits, every WTBL entry's airtime counters
    /// cleared, both bands' MAC blocks, and the basic-rate table.
    ///
    /// # Errors
    ///
    /// [`Error::Poll`] if a WTBL update stays busy.
    pub fn mac_init(&mut self) -> Result<(), Error> {
        let h = &mut self.hw;
        h.rmw_field(regs::MDP_DCR1, regs::MDP_DCR1_MAX_RX_LEN, 1536);
        h.set(regs::MDP_DCR0, regs::MDP_DCR0_DAMSDU_EN);
        for i in 0..regs::WTBL_SIZE {
            // `mt7925_mac_wtbl_update`
            h.rmw(regs::WTBL_UPDATE, regs::WTBL_UPDATE_WLAN_IDX, i | regs::WTBL_UPDATE_ADM_COUNT_CLEAR);
            h.poll(regs::WTBL_UPDATE, regs::WTBL_UPDATE_BUSY, 0, 5000, 1).map_err(|v| Error::Poll(Stage::MacInit, v))?;
        }
        for b in 0..2 {
            // `mt792x_mac_init_band`
            h.rmw_field(regs::tmac_ctcr0(b), regs::TMAC_CTCR0_INS_DDLMT_REFTIME, 0x3f);
            h.set(regs::tmac_ctcr0(b), regs::TMAC_CTCR0_INS_DDLMT_VHT_SMPDU_EN | regs::TMAC_CTCR0_INS_DDLMT_EN);
            h.set(regs::rmac_mib_time0(b), regs::RMAC_MIB_RXTIME_EN);
            h.set(regs::rmac_mib_airtime0(b), regs::RMAC_MIB_RXTIME_EN);
            h.set(regs::mib_scr1(b), regs::MIB_TXDUR_EN);
            h.set(regs::mib_scr1(b), regs::MIB_RXDUR_EN);
            h.rmw_field(regs::dma_dcr0(b), regs::DMA_DCR0_MAX_RX_LEN, 1536);
            h.clear(regs::dma_dcr0(b), regs::DMA_DCR0_RXD_G5_EN);
            h.rmw(regs::wtbloff_rscr(b), regs::WTBLOFF_RSCR_RCPI_MODE | regs::WTBLOFF_RSCR_RCPI_PARAM, 0x0300_0000);
        }
        // `mt7925_mac_init_basic_rates`: `mt76_rates[]`' hardware values as
        // `MT_TX_RATE_MODE | MT_TX_RATE_IDX` — CCK 1/2/5.5/11, then OFDM
        // 6/9/12/18/24/36/48/54 (mode 1, rate codes 0xb..0xc).
        const RATES: [u32; 12] = [0x00, 0x01, 0x02, 0x03, 0x4b, 0x4f, 0x4a, 0x4e, 0x49, 0x4d, 0x48, 0x4c];
        for (i, r) in RATES.iter().enumerate() {
            // `mt7925_mac_set_fixed_rate_table`
            h.wr(regs::WTBL_ITDR0, *r);
            h.wr(regs::WTBL_ITDR1, regs::WTBL_SPE_IDX_SEL);
            h.wr(regs::WTBL_ITCR, regs::WTBL_ITCR_WR | regs::WTBL_ITCR_EXEC | (regs::BASIC_RATES_TBL + i as u32));
        }
        Ok(())
    }

    /// A UNI set command that must succeed: sent, answered, and the answer's
    /// status 0. Returns nothing; the answer is [`Card::event`].
    fn uni_ok(&mut self, stage: Stage, id: u16, body: &[u8]) -> Result<(), Error> {
        self.command(stage, Cmd::Uni { id, query: false }, body, true)?;
        match scan::result_status(self.event()) {
            Some((_, 0)) => Ok(()),
            Some((_, st)) => Err(Error::Refused(stage, st as u8)),
            None => Err(Error::BadEvent(stage)),
        }
    }

    /// From running firmware to an interface that can scan: `mt7925_mac_init`,
    /// `mt7925_mcu_set_eeprom`, `__mt7925_start` (channel domain, RTS
    /// threshold) and `mt7925_add_interface` for a station on own-MAC 0 with
    /// address `mac`. What Linux also sends here and this does not: the CLC
    /// and per-rate power limits, the firmware log switch, `EDCA_UPDATE` and
    /// the RX filter.
    ///
    /// # Errors
    ///
    /// As [`Error`].
    pub fn start_station(&mut self, mac: &[u8; 6]) -> Result<(), Error> {
        self.mac_init()?;
        let mut b = [0u8; 16 + scan::CHANNELS.len() * 8];
        let n = scan::efuse_buffer_mode(&mut b).ok_or(Error::TooLong(Stage::Efuse))?;
        self.uni_ok(Stage::Efuse, mcu::uni::EFUSE_CTRL, &b[..n])?;
        let n = scan::channel_domain(&mut b, &scan::CHANNELS).ok_or(Error::TooLong(Stage::Domain))?;
        self.uni_ok(Stage::Domain, mcu::uni::SET_DOMAIN_INFO, &b[..n])?;
        let n = scan::rts_thresh(&mut b, 0x92b).ok_or(Error::TooLong(Stage::Rts))?;
        self.uni_ok(Stage::Rts, mcu::uni::BAND_CONFIG, &b[..n])?;
        // `mt7925_mac_link_bss_add`: the interface's WTBL entry, then add_dev.
        self.hw.rmw(
            regs::WTBL_UPDATE,
            regs::WTBL_UPDATE_WLAN_IDX,
            u32::from(scan::vif_wcid(0)) | regs::WTBL_UPDATE_ADM_COUNT_CLEAR,
        );
        self.hw
            .poll(regs::WTBL_UPDATE, regs::WTBL_UPDATE_BUSY, 0, 5000, 1)
            .map_err(|v| Error::Poll(Stage::DevInfo, v))?;
        let n = scan::dev_info(&mut b, 0, mac).ok_or(Error::TooLong(Stage::DevInfo))?;
        self.uni_ok(Stage::DevInfo, mcu::uni::DEV_INFO_UPDATE, &b[..n])?;
        let n = scan::bss_basic(&mut b, 0).ok_or(Error::TooLong(Stage::BssInfo))?;
        self.uni_ok(Stage::BssInfo, mcu::uni::BSS_INFO_UPDATE, &b[..n])
    }

    /// Start a passive scan of `channels` as scan number `seq`; its frames
    /// and its [`scan::EID_SCAN_DONE`] arrive through [`Card::next_event`].
    ///
    /// # Errors
    ///
    /// As [`Error`].
    pub fn scan(&mut self, seq: u8, channels: &[scan::Channel]) -> Result<(), Error> {
        let mut b = [0u8; scan::SCAN_LEN];
        let n = scan::scan_req(&mut b, 0, seq, channels).ok_or(Error::TooLong(Stage::Scan))?;
        self.uni_ok(Stage::Scan, mcu::uni::SCAN_REQ, &b[..n])
    }

    pub fn cancel_scan(&mut self, seq: u8) -> Result<(), Error> {
        self.uni_ok(Stage::Scan, mcu::uni::SCAN_REQ, &scan::cancel_request(0, seq))
    }

    /// Consume a completion, including one received while waiting for an MCU reply.
    pub fn take_scan_done(&mut self) -> bool {
        core::mem::take(&mut self.scan_done)
    }

    /// Consume a firmware beacon-loss report. The card has one station BSS.
    pub fn take_beacon_loss(&mut self) -> Option<mcu::BeaconLoss> {
        self.beacon_loss.take()
    }

    /// The next buffer on the event ring, if one is there: copied into
    /// [`Card::event`] and its slot given back to the card. Never waits.
    /// TX-free notifications and TX statuses are consumed here (and still
    /// returned); an `EID_ROC` event sets [`Card::roc_granted`].
    pub fn next_event(&mut self) -> Option<&[u8]> {
        self.service();
        let rx = self.evt.peek(&self.mem)?;
        let len = rx.len.min(EVT_MAX);
        self.mem.read(self.evt.spec.buf, rx.buf_off, &mut self.evt_buf[..len]);
        self.evt_len = len;
        self.evt.release(&mut self.hw.bus, &mut self.mem);
        self.evt_packets = self.evt_packets.wrapping_add(1);
        self.note_unsolicited();
        Some(self.event())
    }

    /// What an event that nobody waited for means to the card's own state.
    fn note_unsolicited(&mut self) {
        if let Some(event) = mcu::unsolicited_event(self.event()) {
            self.last_eid = event.eid;
        }
        self.note_tx(true);
        let buf = &self.evt_buf[..self.evt_len];
        self.scan_done |= scan::hw_scan_done(buf);
        if let Some(event) = mcu::beacon_loss(buf).filter(|event| event.bss_index == 0) {
            self.beacon_loss = Some(event);
        }
        if crate::tx::pkt_type(buf) == Some(7) && mcu::parse_event(buf).is_some_and(|e| e.eid == crate::join::EID_ROC) {
            self.roc_granted = true;
        }
    }

    /// Free the tokens of a TX-free notification, or record a TX status,
    /// in the event buffer (`evt`) or the frame buffer.
    fn note_tx(&mut self, evt: bool) {
        let buf = if evt { &self.evt_buf[..self.evt_len] } else { &self.rx_buf[..self.rx_len] };
        let mut busy = self.tx_busy;
        let n = crate::tx::tx_free(buf, |t| busy.give(t));
        let mut last = self.last_txs;
        crate::tx::tx_status(buf, |s| last = Some(s));
        self.tx_busy = busy;
        self.last_txs = last;
        self.tx_freed += n as u32;
    }

    /// The next buffer on the **frame** ring (RX ring 2), copied out and its
    /// slot given back; TX-free notifications and TX statuses are consumed
    /// on the way and still returned. Never waits.
    pub fn next_rx(&mut self) -> Option<&[u8]> {
        self.service();
        let rx = self.rx.peek(&self.mem)?;
        let len = rx.len.min(EVT_MAX);
        self.mem.read(self.rx.spec.buf, rx.buf_off, &mut self.rx_buf[..len]);
        self.rx_len = len;
        self.rx.release(&mut self.hw.bus, &mut self.mem);
        self.rx_packets = self.rx_packets.wrapping_add(1);
        self.note_tx(false);
        Some(&self.rx_buf[..self.rx_len])
    }

    /// The card has returned `token` (or never had it).
    #[must_use]
    pub const fn tx_done(&self, token: u16) -> bool {
        self.tx_busy.is_free(token)
    }

    /// TX0 tokens still held by the card.
    #[must_use]
    pub fn tx_in_flight(&self) -> u32 {
        self.tx_busy.held()
    }

    /// Hand out at most `n` TX0 tokens (`wifitx=`), clamped to at least one
    /// and at most [`crate::tokens::MAX`].
    pub fn set_tx_tokens(&mut self, n: usize) {
        self.tx_busy.set_limit(n);
    }

    /// How many TX0 tokens may be held at once.
    #[must_use]
    pub const fn tx_token_limit(&self) -> u16 {
        self.tx_busy.limit()
    }

    /// Whether a data frame can be sent now. Ask before taking one off a queue: a frame [`Card::send_frame`] refuses is
    /// lost. A few tokens stay back for the frames that keep the link (EAPOL, Block Ack).
    #[must_use]
    pub fn tx_has_room(&self) -> bool {
        const KEPT: u32 = 8;
        let limit = u32::from(self.tx_token_limit());
        self.tx_in_flight() < limit.saturating_sub(KEPT).max(1)
    }

    /// Give every TX0 token back, for a card that stopped returning them
    /// (after its DMA index shows the ring drained); returns how many.
    pub fn tx_forget(&mut self) -> u32 {
        self.tx_busy.clear()
    }

    /// Send an 802.11 frame on TX ring 0 as `d` says; returns its token.
    ///
    /// # Errors
    ///
    /// [`Error::RingFull`] with every token held, [`Error::TooLong`] for a
    /// frame that does not fit a slot.
    pub fn send_frame(&mut self, frame: &[u8], d: &crate::tx::Txd) -> Result<u16, Error> {
        self.tx0.reap(&mut self.hw.bus);
        let Some(token) = self.tx_busy.take() else {
            return Err(Error::RingFull(Stage::Tx));
        };
        let addr = self.tx0.frame_addr(&self.mem, token);
        let pushed = crate::tx::txwi(frame, d, token, addr)
            .ok_or(Error::TooLong(Stage::Tx))
            .and_then(|w| match self.tx0.push_frame(&mut self.hw.bus, &mut self.mem, token, &w, frame) {
                Ok(_) => Ok(token),
                Err(dma::RingError::Full) => Err(Error::RingFull(Stage::Tx)),
                Err(dma::RingError::TooLong) => Err(Error::TooLong(Stage::Tx)),
            });
        if pushed.is_err() {
            self.tx_busy.give(token);
        }
        pushed
    }

    /// A UNI set command that must succeed (`STA_REC`, `BSS_INFO`, `ROC`, a
    /// key), for the station: its status-0 answer is [`Card::event`].
    ///
    /// # Errors
    ///
    /// As [`Error`]; [`Error::Refused`] with the firmware's status.
    pub fn uni(&mut self, stage: Stage, id: u16, body: &[u8]) -> Result<(), Error> {
        self.uni_ok(stage, id, body)
    }

    /// Quiesce the card for the next owner: DMA off and the chip handed
    /// back to its firmware, as `mt7925_pci_remove` → `mt792x_dma_cleanup`
    /// and `mt792xe_mcu_fw_pmctrl` leave it. Errors are ignored: this runs on
    /// the way out.
    pub fn shutdown(&mut self) {
        let _ = self.dma_disable();
        self.hw.wr(regs::WFDMA0_HOST_INT_ENA, 0);
        let _ = self.fw_own();
    }
}
