// SPDX-License-Identifier: BSD-2-Clause
//! Two emulated BR/EDR controllers joined by the air, for host tests: our
//! [`Headset`](crate::headset::Headset) on side 0 and a bt-classic-rs host with
//! an `A2dpSink` on side 1, playing the headphones. Both hosts speak H4 bytes to
//! their controller. The controllers carry out what the hosts ask, as the
//! controller procedures in Core v5.4 Vol 4 Part E §7 report them: paging
//! (Connection Request / Complete on both sides), authentication with a stored
//! key or with Secure Simple Pairing (the IO-capability exchange and numeric
//! confirmation on both sides, then the same link key to both), encryption,
//! and ACL data with credits. Nothing about AVDTP, L2CAP or SDP is scripted:
//! those run between the two real host stacks.

use std::boxed::Box;
use std::collections::VecDeque;
use std::vec;
use std::vec::Vec;

use bt_classic_a2dp::{A2dpEvent, A2dpSink, AUDIO_SINK_RECORD, SinkConfig};
use bt_classic_core::pcm::PcmRing;
use bt_classic_core::{
    DefaultHost, Event, HostConfig, OwnerId, PairingAuthorization, PendingActions, ScanEnable, SdpConfig,
    SecurityConfig, SecurityManager, ServiceSet, sdp_services_from_records,
};
use bt_core::{AuthenticationRequirements, ClassOfDevice, ConnHandle, Instant, IoCapabilities, PbFlag, PinCode, Role};

pub const ADDRS: [[u8; 6]; 2] = [[0x01, 0x00, 0x00, 0xaa, 0x0d, 0xd0], [0xcc, 0xbb, 0xaa, 0x66, 0x1b, 0x00]];
/// Class of Device for each side: a laptop, headphones.
const COD: [[u8; 3]; 2] = [[0x0c, 0x01, 0x20], [0x18, 0x04, 0x24]];
const HANDLE: u16 = 0x0042;
const SESSION_KEY: [u8; 16] = [0x3c; 16];

fn ev(code: u8, params: &[u8]) -> Vec<u8> {
    let mut v = vec![4, code, params.len() as u8];
    v.extend_from_slice(params);
    v
}

#[derive(Default)]
pub struct Ctl {
    pub to_host: VecDeque<Vec<u8>>,
    pub commands: Vec<(u16, Vec<u8>)>,
    caps: Option<[u8; 3]>,
    confirmed: bool,
    offered: Option<Option<[u8; 16]>>,
}

#[derive(Default)]
pub struct Air {
    pub side: [Ctl; 2],
    pub connected: bool,
    /// The side that started authentication.
    initiator: Option<usize>,
    /// Hosts that asked for authentication; each gets the Authentication
    /// Complete, as when both ends ask at once.
    requested: [bool; 2],
    /// The link is authenticated: a later request completes at once.
    authenticated: bool,
    /// ACL bytes each side sent.
    pub acl_bytes: [usize; 2],
    /// The responder refuses pages.
    pub b_absent: bool,
}

impl Air {
    fn send(&mut self, s: usize, e: Vec<u8>) {
        self.side[s].to_host.push_back(e);
    }

    fn complete(&mut self, s: usize, op: u16, ret: &[u8]) {
        let mut p = vec![1];
        p.extend_from_slice(&op.to_le_bytes());
        p.extend_from_slice(ret);
        self.send(s, ev(0x0e, &p));
    }

    fn status(&mut self, s: usize, op: u16, status: u8) {
        let mut p = vec![status, 1];
        p.extend_from_slice(&op.to_le_bytes());
        self.send(s, ev(0x0f, &p));
    }

    fn addr_ev(&mut self, s: usize, code: u8, addr: [u8; 6], rest: &[u8]) {
        let mut p = addr.to_vec();
        p.extend_from_slice(rest);
        self.send(s, ev(code, &p));
    }

    fn handle_ev(&mut self, s: usize, code: u8, status: Option<u8>, rest: &[u8]) {
        let mut p = Vec::new();
        if let Some(st) = status {
            p.push(st);
        }
        p.extend_from_slice(&HANDLE.to_le_bytes());
        p.extend_from_slice(rest);
        self.send(s, ev(code, &p));
    }

    fn auth_complete(&mut self, status: u8) {
        self.initiator = None;
        for i in 0..2 {
            if core::mem::take(&mut self.requested[i]) {
                self.handle_ev(i, 0x06, Some(status), &[]);
            }
        }
        self.authenticated = status == 0;
        for c in &mut self.side {
            c.caps = None;
            c.confirmed = false;
            c.offered = None;
        }
    }

    pub fn feed(&mut self, s: usize, pkt: &[u8]) {
        let o = 1 - s;
        match pkt[0] {
            1 => {}
            2 => {
                self.acl_bytes[s] += pkt.len() - 5;
                let mut p = vec![1];
                p.extend_from_slice(&HANDLE.to_le_bytes());
                p.extend_from_slice(&1u16.to_le_bytes());
                self.send(s, ev(0x13, &p));
                if self.connected {
                    let raw = u16::from_le_bytes([pkt[1], pkt[2]]);
                    let mut fwd = pkt.to_vec();
                    fwd[1..3].copy_from_slice(&(HANDLE | (raw & 0xf000)).to_le_bytes());
                    self.send(o, fwd);
                }
                return;
            }
            t => panic!("host {s} sent packet type {t}"),
        }
        let op = u16::from_le_bytes([pkt[1], pkt[2]]);
        let p = pkt[4..4 + usize::from(pkt[3])].to_vec();
        self.side[s].commands.push((op, p.clone()));
        let me = ADDRS[s];
        let peer = ADDRS[o];
        let ok_addr = |a: [u8; 6]| {
            let mut v = vec![0];
            v.extend_from_slice(&a);
            v
        };
        match op {
            0x1001 => self.complete(s, op, &[0, 0x0c, 0x00, 0x00, 0x0c, 0x46, 0x00, 0x00, 0x00]),
            0x1002 => {
                let mut r = vec![0];
                r.extend_from_slice(&[0xff; 64]);
                self.complete(s, op, &r);
            }
            0x1003 => self.complete(s, op, &[0, 0xff, 0xff, 0x8f, 0xfe, 0xdb, 0xff, 0x7b, 0x87]),
            0x1004 => self.complete(s, op, &[0, 1, 1, 0x07, 0, 0, 0, 0, 0, 0, 0]),
            0x1005 => self.complete(s, op, &[0, 0xfd, 0x03, 64, 8, 0, 0, 0]),
            0x1009 => self.complete(s, op, &ok_addr(me)),
            0x0c25 => self.complete(s, op, &[0, 0x60, 0x00]),
            0x0405 => {
                self.status(s, op, 0);
                if self.b_absent {
                    let mut r = vec![0x04];
                    r.extend_from_slice(&HANDLE.to_le_bytes());
                    r.extend_from_slice(&peer);
                    r.extend_from_slice(&[1, 0]);
                    self.send(s, ev(0x03, &r));
                } else {
                    let mut rest = COD[s].to_vec();
                    rest.push(1);
                    self.addr_ev(o, 0x04, me, &rest);
                }
            }
            0x0409 => {
                self.status(s, op, 0);
                for (side, addr) in [(s, peer), (o, me)] {
                    let mut r = vec![0];
                    r.extend_from_slice(&HANDLE.to_le_bytes());
                    r.extend_from_slice(&addr);
                    r.extend_from_slice(&[1, 0]);
                    self.send(side, ev(0x03, &r));
                }
                self.connected = true;
            }
            0x040a => {
                self.status(s, op, 0);
                let mut r = vec![p[6]];
                r.extend_from_slice(&HANDLE.to_le_bytes());
                r.extend_from_slice(&me);
                r.extend_from_slice(&[1, 0]);
                self.send(o, ev(0x03, &r));
            }
            0x0406 => {
                self.status(s, op, 0);
                for side in [s, o] {
                    self.handle_ev(side, 0x05, Some(0), &[0x16]);
                }
                self.connected = false;
                // A procedure in progress dies with the link.
                self.initiator = None;
                self.requested = [false; 2];
                self.authenticated = false;
                for c in &mut self.side {
                    c.caps = None;
                    c.confirmed = false;
                    c.offered = None;
                }
            }
            // Authentication_Requested: ask the initiator's host for a key.
            0x0411 => {
                self.status(s, op, 0);
                if self.authenticated {
                    self.handle_ev(s, 0x06, Some(0), &[]);
                } else {
                    self.requested[s] = true;
                    if self.initiator.is_none() {
                        self.initiator = Some(s);
                        self.addr_ev(s, 0x17, peer, &[]);
                    }
                }
            }
            // Link_Key_Request_Reply / Negative_Reply.
            0x040b | 0x040c => {
                self.complete(s, op, &ok_addr(peer));
                let key: Option<[u8; 16]> = (op == 0x040b).then(|| p[6..22].try_into().unwrap());
                self.side[s].offered = Some(key);
                if Some(s) == self.initiator {
                    match key {
                        // The responder's host is asked for its key next.
                        Some(_) => self.addr_ev(o, 0x17, me, &[]),
                        // No key: pair. The initiator's IO capabilities first.
                        None => self.addr_ev(s, 0x31, peer, &[]),
                    }
                } else if let Some(Some(mine)) = self.side[o].offered {
                    let status = match key {
                        Some(k) if k == mine => 0,
                        Some(_) => 0x05,
                        None => 0x06,
                    };
                    self.auth_complete(status);
                }
            }
            // IO_Capability_Request_Reply.
            0x042b => {
                self.complete(s, op, &ok_addr(peer));
                self.side[s].caps = Some([p[6], p[7], p[8]]);
                let caps = [p[6], p[7], p[8]];
                self.addr_ev(o, 0x32, me, &caps);
                if Some(s) == self.initiator {
                    self.addr_ev(o, 0x31, me, &[]);
                } else {
                    for (side, addr) in [(o, me), (s, peer)] {
                        self.addr_ev(side, 0x33, addr, &[0x40, 0xe2, 0x01, 0x00]);
                    }
                }
            }
            // User_Confirmation_Request_Reply.
            0x042c => {
                self.complete(s, op, &ok_addr(peer));
                self.side[s].confirmed = true;
                if self.side[o].confirmed {
                    for (side, addr) in [(s, peer), (o, me)] {
                        // Simple Pairing Complete: status, then the address.
                        self.send(side, ev(0x36, &ok_addr(addr)));
                        let mut k = SESSION_KEY.to_vec();
                        k.push(0x04); // unauthenticated combination key, P-192
                        self.addr_ev(side, 0x18, addr, &k);
                    }
                    self.auth_complete(0);
                }
            }
            0x042d => {
                self.complete(s, op, &ok_addr(peer));
                self.auth_complete(0x05);
            }
            0x0413 => {
                self.status(s, op, 0);
                for side in [s, o] {
                    self.handle_ev(side, 0x08, Some(0), &[1]);
                }
            }
            0x1408 => {
                let mut r = vec![0];
                r.extend_from_slice(&HANDLE.to_le_bytes());
                r.push(16);
                self.complete(s, op, &r);
            }
            0x041b => {
                self.status(s, op, 0);
                self.handle_ev(s, 0x0b, Some(0), &[0xff, 0xff, 0x8f, 0xfe, 0xdb, 0xff, 0x7b, 0x87]);
            }
            0x041c => {
                self.status(s, op, 0);
                self.handle_ev(s, 0x23, Some(0), &[p[2], 1, 0x01, 0, 0, 0, 0, 0, 0, 0]);
            }
            0x041d => {
                self.status(s, op, 0);
                self.handle_ev(s, 0x0c, Some(0), &[0x0b, 0x0f, 0x00, 0x34, 0x12]);
            }
            0x0419 => {
                self.status(s, op, 0);
                let mut r = vec![0];
                r.extend_from_slice(&peer);
                r.extend_from_slice(b"Buds");
                r.resize(1 + 6 + 248, 0);
                self.send(s, ev(0x07, &r));
            }
            0x0c37 | 0x080d | 0x0809 => {
                let mut r = vec![0];
                r.extend_from_slice(&p[..2]);
                self.complete(s, op, &r);
            }
            _ => self.complete(s, op, &[0]),
        }
    }
}

// ---------------------------------------------------------------- the headphones

const SINK: OwnerId = OwnerId::new(1);
static SINK_SERVICES: ServiceSet = sdp_services_from_records![AUDIO_SINK_RECORD];

/// The headphones: a bt-classic-rs host with an A2DP sink, NoInputNoOutput,
/// connectable, accepting whoever pages it.
pub struct Phones {
    host: Box<DefaultHost>,
    sec: SecurityManager,
    pub sink: A2dpSink<'static>,
    pending: PendingActions,
    ready: bool,
    listening: bool,
    pub events: Vec<A2dpEvent>,
    /// Decoded PCM.
    pub pcm: Vec<i16>,
}

impl Phones {
    pub fn new(now: Instant) -> Self {
        let config = HostConfig {
            class_of_device: ClassOfDevice::new(0x24_04_18),
            scan_enable: ScanEnable::Page,
            security: SecurityConfig {
                io_capability: IoCapabilities::NoInputNoOutput,
                auto_reply_io_capability: true,
                pairing_authorization: PairingAuthorization::Always,
                authentication_requirements: AuthenticationRequirements::GENERAL_BONDING,
                ..SecurityConfig::default()
            },
            auto_accept_connections: true,
            accept_role: Role::Peripheral,
            sdp: SdpConfig { services: SINK_SERVICES, ..SdpConfig::default() },
            ..HostConfig::default()
        };
        let mut host = Box::new(DefaultHost::new(config));
        host.init(now);
        let pcm: &'static mut [i16] = Box::leak(vec![0i16; 16 * 1024].into_boxed_slice());
        let sink = A2dpSink::new(SinkConfig::default(), PcmRing::new(pcm)).unwrap();
        Self {
            host,
            sec: SecurityManager::new(PinCode::DEFAULT),
            sink,
            pending: PendingActions::new(),
            ready: false,
            listening: false,
            events: Vec::new(),
            pcm: Vec::new(),
        }
    }

    pub fn ingest(&mut self, now: Instant, pkt: &[u8]) {
        let _ = match pkt[0] {
            4 => self.host.handle_hci_event(now, pkt[1], &pkt[3..3 + usize::from(pkt[2])]),
            2 => {
                let raw = u16::from_le_bytes([pkt[1], pkt[2]]);
                let len = usize::from(u16::from_le_bytes([pkt[3], pkt[4]]));
                self.host.handle_acl_data(
                    now,
                    ConnHandle::from_bits(raw & 0x0fff),
                    PbFlag::from_bits((raw >> 12) as u8),
                    &pkt[5..5 + len],
                )
            }
            _ => Ok(()),
        };
        self.drain(now);
    }

    fn drain(&mut self, now: Instant) {
        while let Some(routed) = self.host.poll_routed_event() {
            let e = &routed.event;
            if let Event::Ready { .. } = e {
                self.ready = true;
            }
            if let Event::Connected { handle, .. } = e {
                self.sec.on_connected(*handle);
            }
            if let Event::Disconnected { .. } = e {
                self.sec.reset();
            }
            self.sec.handle_event(e);
            if routed.owner.is_none() || routed.owner == Some(SINK) {
                let _ = self.sink.handle_core_event(now, e);
            }
        }
    }

    pub fn deadline(&self) -> Option<Instant> {
        bt_core::earliest([self.host.next_deadline(), self.sink.next_deadline()])
    }

    pub fn timeout(&mut self, now: Instant) {
        self.host.handle_timeout(now);
        self.sink.handle_timeout(now);
        self.drain(now);
    }

    pub fn step(&mut self, now: Instant, send: &mut impl FnMut(&[u8])) {
        self.drain(now);
        self.sec.service(now, &mut self.host);
        if self.ready && !self.listening && self.sink.register_psms(&mut *self.host, SINK).is_ok() {
            self.listening = self.sink.listen(now).is_ok();
        }
        let _ = bt_classic_core::drive_for(&mut self.sink, SINK, &mut *self.host, now, &mut self.pending);
        while let Some(e) = self.sink.poll_event() {
            self.events.push(e);
        }
        let mut buf = [0i16; 1024];
        loop {
            let n = self.sink.read_pcm(&mut buf);
            if n == 0 {
                break;
            }
            self.pcm.extend_from_slice(&buf[..n]);
        }
        self.drain(now);
        let mut cmd = [0u8; 260];
        while let Some(c) = self.host.poll_command() {
            cmd[0] = 1;
            let n = c.encode(&mut cmd[1..]).unwrap();
            send(&cmd[..1 + n]);
        }
        let mut acl = [0u8; 1024];
        let mut pkt = [0u8; 1029];
        while let Some(tx) = self.host.poll_acl(&mut acl) {
            let pb = if tx.pb == PbFlag::Complete { PbFlag::FirstNonFlushable } else { tx.pb };
            let raw = tx.handle.raw() | (u16::from(pb.to_bits()) << 12);
            let n = tx.data.len();
            pkt[0] = 2;
            pkt[1..3].copy_from_slice(&raw.to_le_bytes());
            pkt[3..5].copy_from_slice(&(n as u16).to_le_bytes());
            pkt[5..5 + n].copy_from_slice(tx.data);
            send(&pkt[..5 + n]);
        }
    }
}
