// SPDX-License-Identifier: BSD-2-Clause
//! A scripted BR/EDR controller for host tests, spoken to in H4 bytes, so the
//! tests run [`Headset`](crate::headset::Headset) through the same framing the
//! HCI socket uses. It plays one remote device (headphones) that pages and
//! pairs the way a real controller reports it (Core v5.4 Vol 4 Part E §7):
//! commands get Command Complete or Command Status, a page gets Connection
//! Complete, authentication runs the Secure Simple Pairing event sequence, and
//! every ACL packet is acknowledged with Number Of Completed Packets.

use std::collections::VecDeque;
use std::vec;
use std::vec::Vec;

pub const LOCAL: [u8; 6] = [0x01, 0x00, 0x00, 0xaa, 0x0d, 0xd0];
pub const PEER: [u8; 6] = [0xcc, 0xbb, 0xaa, 0x66, 0x1b, 0x00];
pub const PEER_KEY: [u8; 16] = [0x5a; 16];
pub const HANDLE: u16 = 0x0042;

#[derive(Default)]
pub struct Sim {
    /// Events waiting to go to the host, H4-framed.
    pub to_host: VecDeque<Vec<u8>>,
    /// Every command the host sent: (opcode, parameters).
    pub commands: Vec<(u16, Vec<u8>)>,
    /// Every ACL packet the host sent (header stripped): payloads.
    pub acl: Vec<Vec<u8>>,
    /// The peer refuses the key we offer.
    pub peer_rejects_key: bool,
    /// The peer does not answer pages.
    pub peer_absent: bool,
    pub connected: bool,
}

fn ev(code: u8, params: &[u8]) -> Vec<u8> {
    let mut v = vec![4, code, params.len() as u8];
    v.extend_from_slice(params);
    v
}

impl Sim {
    fn complete(&mut self, op: u16, ret: &[u8]) {
        let mut p = vec![1];
        p.extend_from_slice(&op.to_le_bytes());
        p.extend_from_slice(ret);
        self.to_host.push_back(ev(0x0e, &p));
    }

    fn status(&mut self, op: u16, status: u8) {
        let mut p = vec![status, 1];
        p.extend_from_slice(&op.to_le_bytes());
        self.to_host.push_back(ev(0x0f, &p));
    }

    fn with_addr(prefix: &[u8], addr: &[u8; 6], rest: &[u8]) -> Vec<u8> {
        let mut v = prefix.to_vec();
        v.extend_from_slice(addr);
        v.extend_from_slice(rest);
        v
    }

    /// The remote device pages us.
    pub fn inbound(&mut self, from: [u8; 6]) {
        let mut p = from.to_vec();
        p.extend_from_slice(&[0x18, 0x04, 0x24, 0x01]); // headphones CoD, ACL
        self.to_host.push_back(ev(0x04, &p));
    }

    fn connection_complete(&mut self, status: u8, addr: [u8; 6]) {
        let mut p = vec![status];
        p.extend_from_slice(&HANDLE.to_le_bytes());
        p.extend_from_slice(&addr);
        p.extend_from_slice(&[0x01, 0x00]);
        self.to_host.push_back(ev(0x03, &p));
        self.connected = status == 0;
    }

    /// One packet from the host.
    pub fn feed(&mut self, pkt: &[u8]) {
        match pkt[0] {
            1 => {
                let op = u16::from_le_bytes([pkt[1], pkt[2]]);
                let params = pkt[4..4 + usize::from(pkt[3])].to_vec();
                self.commands.push((op, params.clone()));
                self.command(op, &params);
            }
            2 => {
                let handle = u16::from_le_bytes([pkt[1], pkt[2]]) & 0x0fff;
                self.acl.push(pkt[5..].to_vec());
                let mut p = vec![1];
                p.extend_from_slice(&handle.to_le_bytes());
                p.extend_from_slice(&1u16.to_le_bytes());
                self.to_host.push_back(ev(0x13, &p));
            }
            t => panic!("host sent packet type {t}"),
        }
    }

    fn command(&mut self, op: u16, p: &[u8]) {
        match op {
            // Read_Local_Version_Information: HCI 5.3, LMP 5.3, MediaTek.
            0x1001 => self.complete(op, &[0, 0x0c, 0x00, 0x00, 0x0c, 0x46, 0x00, 0x00, 0x00]),
            // Read_Local_Supported_Commands: everything.
            0x1002 => {
                let mut r = vec![0];
                r.extend_from_slice(&[0xff; 64]);
                self.complete(op, &r);
            }
            // Read_Local_Supported_Features: SSP, EDR, eSCO, encryption ...
            0x1003 => self.complete(op, &[0, 0xff, 0xff, 0x8f, 0xfe, 0xdb, 0xff, 0x7b, 0x87]),
            0x1004 => self.complete(op, &[0, 1, 1, 0x07, 0, 0, 0, 0, 0, 0, 0]),
            // Read_Buffer_Size: ACL 1021 x 8, SCO 64 x 0.
            0x1005 => self.complete(op, &[0, 0xfd, 0x03, 64, 8, 0, 0, 0]),
            0x1009 => {
                let mut r = vec![0];
                r.extend_from_slice(&LOCAL);
                self.complete(op, &r);
            }
            0x0c25 => self.complete(op, &[0, 0x60, 0x00]),
            // Inquiry: one result, then complete.
            0x0401 => {
                self.status(op, 0);
                let mut r = vec![1];
                r.extend_from_slice(&PEER);
                r.extend_from_slice(&[1, 0, 0x18, 0x04, 0x24, 0, 0, 0xc0]); // R1, rsvd, CoD, offset, RSSI -64
                self.to_host.push_back(ev(0x22, &r));
                self.to_host.push_back(ev(0x01, &[0]));
            }
            0x0402 => self.complete(op, &[0]),
            // Create_Connection.
            0x0405 => {
                let addr: [u8; 6] = p[..6].try_into().unwrap();
                self.status(op, 0);
                if self.peer_absent || addr != PEER {
                    self.connection_complete(0x04, addr);
                } else {
                    self.connection_complete(0, addr);
                }
            }
            // Disconnect.
            0x0406 => {
                self.status(op, 0);
                let mut r = vec![0];
                r.extend_from_slice(&HANDLE.to_le_bytes());
                r.push(0x16);
                self.to_host.push_back(ev(0x05, &r));
                self.connected = false;
            }
            // Accept_Connection_Request.
            0x0409 => {
                self.status(op, 0);
                let addr: [u8; 6] = p[..6].try_into().unwrap();
                self.connection_complete(0, addr);
            }
            // Reject_Connection_Request.
            0x040a => {
                self.status(op, 0);
                let addr: [u8; 6] = p[..6].try_into().unwrap();
                self.connection_complete(p[6], addr);
            }
            // Link_Key_Request_Reply: the host had a key.
            0x040b => {
                self.complete(op, &Self::with_addr(&[0], &PEER, &[]));
                let status = if self.peer_rejects_key { 0x06 } else { 0 };
                let mut r = vec![status];
                r.extend_from_slice(&HANDLE.to_le_bytes());
                self.to_host.push_back(ev(0x06, &r));
            }
            // Link_Key_Request_Negative_Reply: pair.
            0x040c => {
                self.complete(op, &Self::with_addr(&[0], &PEER, &[]));
                self.to_host.push_back(ev(0x31, &PEER)); // IO Capability Request
            }
            // IO_Capability_Request_Reply: the peer answers NoInputNoOutput too,
            // so Just Works: a confirmation the host accepts on its own.
            0x042b => {
                self.complete(op, &Self::with_addr(&[0], &PEER, &[]));
                self.to_host.push_back(ev(0x32, &Self::with_addr(&[], &PEER, &[3, 0, 4])));
                self.to_host.push_back(ev(0x33, &Self::with_addr(&[], &PEER, &[0x40, 0xe2, 0x01, 0x00])));
            }
            // User_Confirmation_Request_Reply.
            0x042c => {
                self.complete(op, &Self::with_addr(&[0], &PEER, &[]));
                self.to_host.push_back(ev(0x36, &Self::with_addr(&[0], &PEER, &[])));
                let mut k = PEER.to_vec();
                k.extend_from_slice(&PEER_KEY);
                k.push(0x04); // unauthenticated P-192
                self.to_host.push_back(ev(0x18, &k));
                let mut r = vec![0];
                r.extend_from_slice(&HANDLE.to_le_bytes());
                self.to_host.push_back(ev(0x06, &r));
            }
            // Authentication_Requested.
            0x0411 => {
                self.status(op, 0);
                self.to_host.push_back(ev(0x17, &PEER)); // Link Key Request
            }
            // Set_Connection_Encryption.
            0x0413 => {
                self.status(op, 0);
                let mut r = vec![0];
                r.extend_from_slice(&HANDLE.to_le_bytes());
                r.push(1);
                self.to_host.push_back(ev(0x08, &r));
            }
            // Remote_Name_Request.
            0x0419 => {
                self.status(op, 0);
                let mut r = Self::with_addr(&[0], &PEER, b"Buds");
                r.resize(1 + 6 + 248, 0);
                self.to_host.push_back(ev(0x07, &r));
            }
            // Read_Remote_Supported_Features.
            0x041b => {
                self.status(op, 0);
                let mut r = vec![0];
                r.extend_from_slice(&HANDLE.to_le_bytes());
                r.extend_from_slice(&[0xff, 0xff, 0x8f, 0xfe, 0xdb, 0xff, 0x7b, 0x87]);
                self.to_host.push_back(ev(0x0b, &r));
            }
            // Read_Remote_Extended_Features.
            0x041c => {
                self.status(op, 0);
                let mut r = vec![0];
                r.extend_from_slice(&HANDLE.to_le_bytes());
                r.extend_from_slice(&[p[2], 1]);
                r.extend_from_slice(&[0x01, 0, 0, 0, 0, 0, 0, 0]);
                self.to_host.push_back(ev(0x23, &r));
            }
            // Read_Remote_Version_Information.
            0x041d => {
                self.status(op, 0);
                let mut r = vec![0];
                r.extend_from_slice(&HANDLE.to_le_bytes());
                r.extend_from_slice(&[0x0b, 0x0f, 0x00, 0x34, 0x12]);
                self.to_host.push_back(ev(0x0c, &r));
            }
            // Read_Encryption_Key_Size.
            0x1408 => {
                let mut r = vec![0];
                r.extend_from_slice(&HANDLE.to_le_bytes());
                r.push(16);
                self.complete(op, &r);
            }
            // Write_Link_Supervision_Timeout and similar: status + handle.
            0x0c37 => {
                let mut r = vec![0];
                r.extend_from_slice(&p[..2]);
                self.complete(op, &r);
            }
            // Everything else: a plain success.
            _ => self.complete(op, &[0]),
        }
    }

    pub fn sent(&self, op: u16) -> Option<&Vec<u8>> {
        self.commands.iter().find(|(o, _)| *o == op).map(|(_, p)| p)
    }

    /// The first L2CAP Connection Request the host sent, by PSM.
    pub fn l2cap_connect_psms(&self) -> Vec<u16> {
        self.acl
            .iter()
            .filter(|p| p.len() >= 12 && p[2] == 1 && p[3] == 0 && p[4] == 0x02)
            .map(|p| u16::from_le_bytes([p[8], p[9]]))
            .collect()
    }
}
