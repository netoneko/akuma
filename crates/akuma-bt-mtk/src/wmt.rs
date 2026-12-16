// SPDX-License-Identifier: ISC
// Copyright (C) 2021 MediaTek Inc.
//
// Adapted from Linux v6.18: drivers/bluetooth/btmtk.h (the WMT opcodes and
// states, struct btmtk_wmt_hdr, struct btmtk_hci_wmt_cmd/_evt/_evt_funcc,
// HCI_EV_WMT) and drivers/bluetooth/btmtk.c (the framing and the event
// decode in btmtk_usb_hci_wmt_sync). Rust translation and Akuma integration.
//! WMT commands and events.
//!
//! A WMT command is HCI vendor command `0xfc6f` whose parameters are a 5-byte
//! header — `dir = 1`, `op`, `dlen + 1` (little-endian), `flag` — and `dlen`
//! data bytes. Its answer is HCI event `0xe4` with the same header shape;
//! for `FUNC_CTRL` a big-endian status follows.

/// The HCI vendor command carrying WMT.
pub const HCI_OPCODE: u16 = 0xfc6f;
/// `HCI_EV_WMT`, the event carrying the answer.
pub const HCI_EV_WMT: u8 = 0xe4;
/// `HCI_WMT_MAX_EVENT_SIZE`.
pub const MAX_EVENT: usize = 64;
/// The header in front of a command's data.
pub const HEADER: usize = 5;
/// The largest `dlen`: the whole command must fit one HCI parameter block.
pub const MAX_DATA: usize = 255 - HEADER;

/// WMT operations.
pub mod op {
    pub const PATCH_DWNLD: u8 = 0x01;
    pub const TEST: u8 = 0x02;
    pub const WAKEUP: u8 = 0x03;
    pub const HIF: u8 = 0x04;
    pub const FUNC_CTRL: u8 = 0x06;
    pub const RST: u8 = 0x07;
    pub const REGISTER: u8 = 0x08;
    pub const SEMAPHORE: u8 = 0x17;
}

/// What a WMT event says, as `btmtk_usb_hci_wmt_sync` decodes it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Status {
    Invalid,
    PatchUndone,
    PatchProgress,
    PatchDone,
    OnUndone,
    OnDone,
    OnProgress,
}

/// Build the HCI command packet (header first, no H4 type byte) for WMT
/// `op` with `flag` and `data` into `out`; returns its length.
///
/// `None` if `data` is longer than [`MAX_DATA`] or `out` too small.
#[must_use]
pub fn command(op: u8, flag: u8, data: &[u8], out: &mut [u8]) -> Option<usize> {
    if data.len() > MAX_DATA {
        return None;
    }
    let mut p = [0u8; 255];
    // `data.len() + 1 <= 251`.
    let dlen = (data.len() as u16 + 1).to_le_bytes();
    p[..HEADER].copy_from_slice(&[1, op, dlen[0], dlen[1], flag]);
    p[HEADER..HEADER + data.len()].copy_from_slice(data);
    akuma_bt_hci::h4::command(HCI_OPCODE, &p[..HEADER + data.len()], out)
}

/// A decoded WMT event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Event {
    pub op: u8,
    pub flag: u8,
    /// `FUNC_CTRL`'s big-endian status word, when present.
    pub func_status: Option<u16>,
}

impl Event {
    /// Decode an event as the vendor control-IN request returns it: HCI event
    /// header first (`0xe4`, length), then the WMT header.
    #[must_use]
    pub fn parse(b: &[u8]) -> Option<Self> {
        if b.len() < 2 + HEADER || b[0] != HCI_EV_WMT {
            return None;
        }
        Some(Self { op: b[3], flag: b[6], func_status: b.get(7..9).map(|s| u16::from_be_bytes([s[0], s[1]])) })
    }

    /// The status this event reports for operation `op`.
    #[must_use]
    pub fn status(&self) -> Status {
        match self.op {
            op::SEMAPHORE => {
                if self.flag == 2 {
                    Status::PatchUndone
                } else {
                    Status::PatchDone
                }
            }
            op::FUNC_CTRL => match self.func_status {
                Some(0x404) => Status::OnDone,
                Some(0x420) => Status::OnProgress,
                _ => Status::OnUndone,
            },
            op::PATCH_DWNLD => match self.flag {
                2 => Status::PatchDone,
                1 => Status::PatchProgress,
                _ => Status::PatchUndone,
            },
            _ => Status::Invalid,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn func_ctrl_on_frames_as_upstream() {
        let mut b = [0u8; 16];
        let n = command(op::FUNC_CTRL, 0, &[1], &mut b).unwrap();
        // 0xfc6f, plen 6: dir 1, op 6, dlen 2, flag 0, data 1.
        assert_eq!(&b[..n], &[0x6f, 0xfc, 6, 1, 6, 2, 0, 0, 1]);
    }

    #[test]
    fn data_limit() {
        let mut b = [0u8; 300];
        assert!(command(op::PATCH_DWNLD, 2, &[0; 250], &mut b).is_some());
        assert!(command(op::PATCH_DWNLD, 2, &[0; 251], &mut b).is_none());
    }

    #[test]
    fn event_decode() {
        let e = Event::parse(&[0xe4, 7, 0x02, 0x06, 0x03, 0x00, 0x00, 0x04, 0x04]).unwrap();
        assert_eq!(e.status(), Status::OnDone);
        let e = Event::parse(&[0xe4, 5, 0x02, 0x01, 0x01, 0x00, 0x01]).unwrap();
        assert_eq!(e.status(), Status::PatchProgress);
        let e = Event::parse(&[0xe4, 5, 0x02, 0x01, 0x01, 0x00, 0x00]).unwrap();
        assert_eq!(e.status(), Status::PatchUndone);
        assert!(Event::parse(&[0x0e, 5, 2, 1, 1, 0, 0]).is_none());
        assert!(Event::parse(&[0xe4, 4, 2, 1, 1, 0]).is_none());
    }
}
