// SPDX-License-Identifier: ISC
// Copyright (C) 2021 MediaTek Inc.
//
// Adapted from Linux v6.18: drivers/bluetooth/btmtk.c — btmtk_usb_setup,
// btmtk_setup_firmware_79xx, btmtk_usb_hci_wmt_sync,
// btmtk_usb_submit_wmt_recv_urb / btmtk_usb_wmt_recv, btmtk_usb_reg_read,
// btmtk_usb_uhw_reg_read/_write, btmtk_usb_subsys_reset, btmtk_usb_shutdown.
// Rust translation and Akuma integration: the URB plumbing and the wait on a
// flag became a synchronous control-transfer loop over `crate::Bus`, the
// firmware is read in place through `crate::Firmware`, and every step returns
// an error instead of logging one. Only the MT79xx path is carried; the
// MT7663/MT7668 path (btmtk_setup_firmware, the semaphore query, the TCI
// sleep command) is not.
//! The bring-up sequence.

use crate::fw::{self, Header, Section};
use crate::wmt::{self, Status};
use crate::{Bus, Error, Firmware, regs};

/// Knobs the caller may need to change on real hardware.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Config {
    /// The HCI interface number the command setup packet addresses.
    pub hci_interface: u8,
    /// Wait between two WMT event polls (`udelay(500)` upstream).
    pub wmt_poll_gap_us: u32,
    /// Polls before a WMT operation times out.
    pub wmt_polls: u32,
}

impl Default for Config {
    fn default() -> Self {
        // 4000 polls at >= 500 us is at least 2 s, before transfer time.
        Self { hci_interface: 0, wmt_poll_gap_us: 500, wmt_polls: 4000 }
    }
}

/// What the chip says it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Chip {
    pub dev_id: u32,
    pub fw_version: u32,
    pub flavor: u32,
}

/// What [`setup`] did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Report {
    pub chip: Chip,
    pub header: Header,
    /// Sections whose bytes were sent.
    pub sections_sent: u32,
    /// Sections the controller already had (download query said done).
    pub sections_skipped: u32,
    /// WMT commands issued in total.
    pub wmt_commands: u32,
}

fn read4<B: Bus>(bus: &mut B, setup: [u8; 8], reg: u32) -> Result<u32, Error<B::Error>> {
    let mut b = [0u8; 4];
    let n = bus.control(setup, &mut b).map_err(Error::Bus)?;
    if n < 4 {
        return Err(Error::ShortRead(reg));
    }
    Ok(u32::from_le_bytes(b))
}

/// Read chip register `reg` (`btmtk_usb_reg_read`).
///
/// # Errors
/// The transfer failed or came back short.
pub fn reg_read<B: Bus>(bus: &mut B, reg: u32) -> Result<u32, Error<B::Error>> {
    read4(bus, regs::reg_read(reg), reg)
}

/// Read UHW register `reg` (`btmtk_usb_uhw_reg_read`).
///
/// # Errors
/// The transfer failed or came back short.
pub fn uhw_read<B: Bus>(bus: &mut B, reg: u32) -> Result<u32, Error<B::Error>> {
    read4(bus, regs::uhw_read(reg), reg)
}

/// Write UHW register `reg` (`btmtk_usb_uhw_reg_write`).
///
/// # Errors
/// The transfer failed.
pub fn uhw_write<B: Bus>(bus: &mut B, reg: u32, val: u32) -> Result<(), Error<B::Error>> {
    let mut b = val.to_le_bytes();
    bus.control(regs::uhw_write(reg), &mut b).map(|_| ()).map_err(Error::Bus)
}

/// Read the chip id, firmware version and flavor (the head of
/// `btmtk_usb_setup`).
///
/// # Errors
/// A register read failed.
pub fn identify<B: Bus>(bus: &mut B) -> Result<Chip, Error<B::Error>> {
    let legacy = reg_read(bus, regs::LEGACY_ID)?;
    if legacy == 0x7663 {
        return Ok(Chip { dev_id: legacy, fw_version: 0, flavor: 0 });
    }
    let dev_id = reg_read(bus, regs::DEV_ID)?;
    let fw_version = reg_read(bus, regs::FW_VERSION)?;
    let flavor = (reg_read(bus, regs::FW_FLAVOR)? & 0x80) >> 7;
    Ok(Chip { dev_id, fw_version, flavor })
}

/// Send one WMT command and collect its event (`btmtk_usb_hci_wmt_sync`).
///
/// # Errors
/// The command could not be sent, no event came, or it was for another op.
pub fn wmt_sync<B: Bus>(bus: &mut B, cfg: &Config, op: u8, flag: u8, data: &[u8]) -> Result<Status, Error<B::Error>> {
    let mut cmd = [0u8; akuma_bt_hci::h4::MAX_COMMAND];
    let n = wmt::command(op, flag, data, &mut cmd).ok_or(Error::Firmware("WMT command too long"))?;
    // `n <= 258`.
    let setup = akuma_bt_hci::usb::command_setup(cfg.hci_interface, n as u16);
    bus.control(setup, &mut cmd[..n]).map_err(Error::Bus)?;

    // The answer is fetched with a vendor control-IN request that returns
    // nothing until the controller has the event; upstream resubmits it,
    // 500 us apart, until it does — after a transfer error too.
    let mut ev = [0u8; wmt::MAX_EVENT];
    for _ in 0..cfg.wmt_polls {
        if let Ok(got) = bus.control(regs::WMT_EVENT, &mut ev)
            && got > 0
        {
            let e = wmt::Event::parse(&ev[..got.min(ev.len())]).ok_or(Error::WmtMalformed)?;
            if e.op != op {
                return Err(Error::WmtWrongOp(op, e.op));
            }
            return Ok(e.status());
        }
        bus.delay_us(cfg.wmt_poll_gap_us);
    }
    Err(Error::WmtTimeout(op))
}

/// Download every section of a `_hdr.bin` (`btmtk_setup_firmware_79xx`).
///
/// # Errors
/// The file is malformed, or a WMT exchange failed.
pub fn download<B: Bus, F: Firmware>(
    bus: &mut B,
    cfg: &Config,
    file: &mut F,
    report: &mut Report,
) -> Result<Header, Error<B::Error>> {
    let mut head = [0u8; fw::HEADER_SIZE + fw::GLOBAL_DESC_SIZE];
    if !file.read_at(0, &mut head) {
        return Err(Error::Firmware("firmware shorter than its header"));
    }
    let header = Header::parse(&head).map_err(Error::Firmware)?;

    for i in 0..header.section_count {
        let mut map = [0u8; fw::SECTION_MAP_SIZE];
        if !file.read_at(fw::section_map_offset(i), &mut map) {
            return Err(Error::Firmware("section map truncated"));
        }
        let section = Section::parse(&map).map_err(Error::Firmware)?;
        if section.download_size == 0 {
            continue;
        }
        section.check(file.len()).map_err(Error::Firmware)?;

        // Ask whether this section is wanted: legacy download mode (0), then
        // the section's bin_info_spec.
        let mut query = [0u8; 1 + fw::SECTION_MAP_NEED_SEND];
        query[1..].copy_from_slice(&section.spec);
        let mut skip = false;
        for _ in 0..20 {
            report.wmt_commands += 1;
            match wmt_sync(bus, cfg, wmt::op::PATCH_DWNLD, 0, &query)? {
                Status::PatchUndone => break,
                Status::PatchProgress => bus.delay_us(100_000),
                Status::PatchDone => {
                    skip = true;
                    break;
                }
                other => return Err(Error::PatchStatus(other)),
            }
        }
        if skip {
            report.sections_skipped += 1;
            continue;
        }

        let mut at = section.offset as usize;
        let mut left = section.download_size as usize;
        let mut first = true;
        let mut chunk = [0u8; fw::CHUNK];
        while left > 0 {
            let n = left.min(fw::CHUNK);
            if !file.read_at(at, &mut chunk[..n]) {
                return Err(Error::Firmware("section unreadable"));
            }
            let flag = fw::chunk_flag(first, left - n);
            first = false;
            report.wmt_commands += 1;
            wmt_sync(bus, cfg, wmt::op::PATCH_DWNLD, flag, &chunk[..n])?;
            left -= n;
            at += n;
        }
        report.sections_sent += 1;
    }
    // "Wait a few moments for firmware activation done."
    bus.delay_us(100_000);
    Ok(header)
}

/// Bring an MT79xx controller from power-on to a standard HCI controller
/// (`btmtk_usb_setup`, MT79xx path): identify, download the firmware the
/// chip names, reset the endpoint option, switch Bluetooth on.
///
/// `open` is handed the firmware's path under `/lib/firmware/` and returns
/// the file, or `None` if it is not there.
///
/// # Errors
/// An unsupported chip, a missing or malformed file, or a failed exchange.
pub fn setup<B: Bus, F: Firmware>(
    bus: &mut B,
    cfg: &Config,
    open: impl FnOnce(&str) -> Option<F>,
) -> Result<Report, Error<B::Error>> {
    let chip = identify(bus)?;
    if !matches!(chip.dev_id, 0x7922 | 0x7925 | 0x7961) {
        return Err(Error::Unsupported(chip.dev_id));
    }
    let mut name = [0u8; 64];
    let path = fw::file_name(chip.dev_id, chip.fw_version, chip.flavor, &mut name);
    let mut file = open(path).ok_or(Error::Firmware("firmware file not found"))?;

    let mut report = Report {
        chip,
        header: Header { datetime: [0; 16], hw_version: 0, sw_version: 0, patch_version: 0, section_count: 0 },
        sections_sent: 0,
        sections_skipped: 0,
        wmt_commands: 0,
    };
    report.header = download(bus, cfg, &mut file, &mut report)?;

    uhw_write(bus, regs::EP_RST_OPT, regs::EP_RST_IN_OUT_OPT)?;

    // Enable the Bluetooth function.
    report.wmt_commands += 1;
    wmt_sync(bus, cfg, wmt::op::FUNC_CTRL, 0, &[1])?;
    Ok(report)
}

/// Switch the Bluetooth function off (`btmtk_usb_shutdown`).
///
/// # Errors
/// The WMT exchange failed.
pub fn shutdown<B: Bus>(bus: &mut B, cfg: &Config) -> Result<(), Error<B::Error>> {
    wmt_sync(bus, cfg, wmt::op::FUNC_CTRL, 0, &[0]).map(|_| ())
}

/// Reset the Bluetooth subsystem through the UHW window
/// (`btmtk_usb_subsys_reset`). Returns the chip id read afterwards.
///
/// # Errors
/// A register access failed, or the reset never reported done.
pub fn subsys_reset<B: Bus>(bus: &mut B, dev_id: u32) -> Result<u32, Error<B::Error>> {
    match dev_id {
        0x7922 => {
            let v = uhw_read(bus, regs::BT_SUBSYS_RST)?;
            uhw_write(bus, regs::BT_SUBSYS_RST, v | 0x0000_2020)?;
            uhw_write(bus, regs::EP_RST_OPT, regs::EP_RST_IN_OUT_OPT)?;
            let v = uhw_read(bus, regs::BT_SUBSYS_RST)?;
            uhw_write(bus, regs::BT_SUBSYS_RST, v | 1)?;
            bus.delay_us(100_000);
        }
        0x7925 => {
            let v = uhw_read(bus, regs::BT_RESET_REG_CONNV3)?;
            uhw_write(bus, regs::BT_RESET_REG_CONNV3, v | (1 << 5))?;
            let v = uhw_read(bus, regs::BT_RESET_REG_CONNV3)?;
            uhw_write(bus, regs::BT_RESET_REG_CONNV3, (v & 0xffff_00ff) | (1 << 13))?;
            uhw_write(bus, regs::EP_RST_OPT, regs::EP_RST_IN_OUT_OPT)?;
            let v = uhw_read(bus, regs::BT_RESET_REG_CONNV3)?;
            uhw_write(bus, regs::BT_RESET_REG_CONNV3, v | 1)?;
            uhw_write(bus, regs::UDMA_INT_STA_BT, 0xff)?;
            uhw_read(bus, regs::UDMA_INT_STA_BT)?;
            uhw_write(bus, regs::UDMA_INT_STA_BT1, 0xff)?;
            uhw_read(bus, regs::UDMA_INT_STA_BT1)?;
            bus.delay_us(100_000);
        }
        _ => {
            uhw_write(bus, regs::EP_RST_OPT, regs::EP_RST_IN_OUT_OPT)?;
            uhw_read(bus, regs::BT_WDT_STATUS)?;
            uhw_write(bus, regs::BT_SUBSYS_RST, 1)?;
            uhw_write(bus, regs::UDMA_INT_STA_BT, 0xff)?;
            uhw_read(bus, regs::UDMA_INT_STA_BT)?;
            uhw_write(bus, regs::UDMA_INT_STA_BT1, 0xff)?;
            uhw_read(bus, regs::UDMA_INT_STA_BT1)?;
            bus.delay_us(20_000);
            uhw_write(bus, regs::BT_SUBSYS_RST, 0)?;
            uhw_read(bus, regs::BT_SUBSYS_RST)?;
        }
    }
    // Poll for done: every 20 ms, for up to 1 s.
    let mut done = false;
    for _ in 0..50 {
        if uhw_read(bus, regs::BT_MISC)? & regs::BT_RST_DONE != 0 {
            done = true;
            break;
        }
        bus.delay_us(20_000);
    }
    if dev_id == 0x7922 {
        uhw_write(bus, regs::UDMA_INT_STA_BT, 0xff)?;
    }
    if !done {
        return Err(Error::ResetTimeout);
    }
    reg_read(bus, regs::DEV_ID)
}
