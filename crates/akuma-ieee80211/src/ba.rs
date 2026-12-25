//! Immediate Block Ack for HT stations (IEEE 802.11-2020, Block Ack action
//! frames and compressed BAR). Single TID only, no A-MSDU within A-MPDU.
use crate::Addr;
use crate::frame::{Fc, Hdr, TYPE_MGMT, mgmt};

pub const WINDOW: u16 = 64;
const MASK: u16 = 4095;
const IMMEDIATE: u16 = 2;
const CATEGORY: u8 = 3;
const STATUS_US: u64 = 50_000;
const RESPONSE_US: u64 = 100_000;
const RETRY_US: u64 = 5_000_000;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Agreement {
    pub tid: u8,
    pub ssn: u16,
    pub size: u16,
    /// Inactivity limit in TUs, zero for no timeout.
    pub timeout: u16,
}

impl Agreement {
    #[must_use]
    pub const fn expired(self, last: u64, now: u64) -> bool {
        self.timeout != 0 && now.saturating_sub(last) >= self.timeout as u64 * 1024
    }

    /// Clamp a peer request to the resources we can actually reserve.
    #[must_use]
    pub fn accept(mut self, immediate: bool) -> Option<Self> {
        if self.tid >= 8 || !immediate {
            return None;
        }
        self.size = if self.size == 0 { WINDOW } else { self.size.min(WINDOW) };
        Some(self)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Action {
    Request { token: u8, params: Agreement, immediate: bool },
    Response { token: u8, params: Agreement, status: u16, immediate: bool },
    Delete { tid: u8, initiator: bool, reason: u16 },
}

fn word(f: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_le_bytes([*f.get(at)?, *f.get(at + 1)?]))
}

impl Action {
    /// Only the associated AP may change this station's agreements. We
    /// negotiate neither PMF nor +HTC on management frames.
    #[must_use]
    pub fn parse(f: &[u8], ap: &Addr, sta: &Addr) -> Option<Self> {
        let h = Hdr::parse(f)?;
        if h.fc.0 & !0x3800 != Fc::new(TYPE_MGMT, mgmt::ACTION).0
            || h.addr1 != *sta
            || h.addr2 != *ap
            || h.addr3 != *ap
            || h.seq_ctrl & 15 != 0
            || *f.get(24)? != CATEGORY
        {
            return None;
        }
        let code = *f.get(25)?;
        if code == 2 {
            let p = word(f, 26)?;
            return Some(Self::Delete { tid: (p >> 12) as u8, initiator: p & 0x800 != 0, reason: word(f, 28)? });
        }
        if code > 1 {
            return None;
        }
        let token = *f.get(26)?;
        let at = if code == 0 { 27 } else { 29 };
        let bits = word(f, at)?;
        let immediate = bits & IMMEDIATE != 0;
        let mut params =
            Agreement { tid: ((bits >> 2) & 15) as u8, size: bits >> 6, timeout: word(f, at + 2)?, ssn: 0 };
        if code == 0 {
            let start = word(f, 31)?;
            if start & 15 != 0 {
                return None;
            }
            params.ssn = start >> 4;
            Some(Self::Request { token, params, immediate })
        } else {
            Some(Self::Response { token, params, status: word(f, 27)?, immediate })
        }
    }

    /// Build a management action addressed to the AP.
    pub fn write(self, out: &mut [u8], ap: &Addr, sta: &Addr) -> Option<usize> {
        let len = if matches!(self, Self::Delete { .. }) { 30 } else { 33 };
        let f = out.get_mut(..len)?;
        Hdr { fc: Fc::new(TYPE_MGMT, mgmt::ACTION), duration: 0, addr1: *ap, addr2: *sta, addr3: *ap, seq_ctrl: 0 }
            .write(f);
        f[24] = CATEGORY;
        match self {
            Self::Delete { tid, initiator, reason } => {
                f[25] = 2;
                let bits = (u16::from(tid) << 12) | (u16::from(initiator) << 11);
                f[26..28].copy_from_slice(&bits.to_le_bytes());
                f[28..30].copy_from_slice(&reason.to_le_bytes());
            }
            Self::Request { token, params, immediate } | Self::Response { token, params, immediate, .. } => {
                f[26] = token;
                let at = if let Self::Response { status, .. } = self {
                    f[25] = 1;
                    f[27..29].copy_from_slice(&status.to_le_bytes());
                    29
                } else {
                    f[25] = 0;
                    f[31..33].copy_from_slice(&(params.ssn << 4).to_le_bytes());
                    27
                };
                let bits = (params.size << 6) | (u16::from(params.tid) << 2) | (u16::from(immediate) << 1);
                f[at..at + 2].copy_from_slice(&bits.to_le_bytes());
                f[at + 2..at + 4].copy_from_slice(&params.timeout.to_le_bytes());
            }
        }
        Some(len)
    }
}

/// Requests seen while the station is installing the initial keys. The AP
/// can send ADDBA on several TIDs before the host observes TX-free for M4.
#[derive(Default)]
pub struct EarlyRequests {
    requests: [Option<Action>; 8],
}

impl EarlyRequests {
    pub fn observe(&mut self, f: &[u8], ap: &Addr, sta: &Addr) {
        match Action::parse(f, ap, sta) {
            Some(a @ Action::Request { params, .. }) if params.tid < 8 => {
                self.requests[usize::from(params.tid)] = Some(a);
            }
            Some(Action::Delete { initiator: true, tid, .. }) if tid < 8 => {
                self.requests[usize::from(tid)] = None;
            }
            _ => {}
        }
    }

    pub fn pending(&self) -> impl Iterator<Item = Action> + '_ {
        self.requests.iter().flatten().copied()
    }
}

/// A single-TID compressed Block Ack Request has a 16-byte MAC header.
#[must_use]
pub fn bar(f: &[u8], ap: &Addr, sta: &Addr) -> Option<(u8, u16)> {
    if word(f, 0)? & !0x3800 != 0x84 || f.get(4..10)? != sta || f.get(10..16)? != ap {
        return None;
    }
    let ctl = word(f, 16)?;
    let start = word(f, 18)?;
    (ctl & 0x0ffe == 4 && start.is_multiple_of(16)).then_some(((ctl >> 12) as u8, start >> 4))
}

/// mt7925/mac.c marks unicast QoS data for reorder even outside an
/// aggregate. mt76 agg-rx.c excludes No Ack. Only verified, unfragmented
/// MPDUs may occupy a sequence slot in this WPA2 station.
#[must_use]
pub fn qos_sequence(f: &[u8], ap: &Addr, sta: &Addr) -> Option<(u8, u16)> {
    let h = Hdr::parse(f)?;
    let qos = word(f, 24)?;
    if h.fc.0 & 0x47fc != 0x4288 || h.addr1 != *sta || h.addr2 != *ap || h.seq_ctrl & 15 != 0 || qos & 0x60 == 0x20 {
        return None;
    }
    Some(((qos & 15) as u8, h.seq_ctrl >> 4))
}

/// One originator per used QoS TID. A request alone never enables firmware
/// aggregation (mt7925/main.c, AMPDU_TX_START vs AMPDU_TX_OPERATIONAL).
#[derive(Default)]
pub struct Originator {
    token: u8,
    state: TxState,
    retry: u64,
    last: u64,
}

#[derive(Default)]
enum TxState {
    #[default]
    Idle,
    Status(u8),
    Pending(Agreement),
    Active(Agreement),
}

impl Originator {
    /// Request TX status for the first data MPDU. Pause this queue until
    /// the next hardware sequence is known and the AP has answered.
    #[must_use]
    pub fn need_status(&self, now: u64) -> bool {
        matches!(self.state, TxState::Idle) && now >= self.retry
    }

    #[must_use]
    pub fn waiting(&self) -> bool {
        matches!(self.state, TxState::Status(_) | TxState::Pending(_))
    }

    pub fn sent(&mut self, now: u64, tid: u8) {
        self.last = now;
        if self.need_status(now) && tid < 8 {
            self.state = TxState::Status(tid);
            self.retry = now + RETRY_US;
        }
    }

    /// As in mt76 tx.c, the next sequence is the last QoS SN plus one.
    /// Akuma gets that SN from TXS because the MAC assigns it.
    pub fn status(&mut self, now: u64, seq: u16) -> Option<Action> {
        let TxState::Status(tid) = self.state else { return None };
        if now.saturating_sub(self.last) >= STATUS_US {
            return None;
        }
        self.token = self.token.wrapping_add(1).max(1);
        self.last = now;
        let params = Agreement { tid, ssn: seq.wrapping_add(1) & MASK, size: WINDOW, timeout: 0 };
        self.state = TxState::Pending(params);
        Some(Action::Request { token: self.token, params, immediate: true })
    }

    /// On a command failure the caller must stop the session and send DELBA.
    pub fn response(&mut self, now: u64, action: Action) -> Option<Agreement> {
        let Action::Response { token, params, status, immediate } = action else { return None };
        let TxState::Pending(req) = self.state else { return None };
        if self.token != token || params.tid != req.tid {
            return None;
        }
        if status != 0 {
            self.stop(now);
            return None;
        }
        if !immediate || params.size == 0 || now.saturating_sub(self.last) >= RESPONSE_US {
            // No usable agreement. poll() tears down the unanswered request.
            return None;
        }
        let agreed = Agreement { ssn: req.ssn, size: params.size.min(req.size), ..params };
        self.state = TxState::Active(agreed);
        self.last = now;
        Some(agreed)
    }

    #[must_use]
    pub const fn active(&self) -> Option<Agreement> {
        if let TxState::Active(a) = self.state { Some(a) } else { None }
    }

    /// Bound the pause even if a TX status or response never arrives.
    /// Return the DELBA and any firmware record to disable.
    pub fn poll(&mut self, now: u64) -> Option<(Action, Option<Agreement>)> {
        let elapsed = now.saturating_sub(self.last);
        let tid = match self.state {
            TxState::Status(_) if elapsed >= STATUS_US => {
                self.stop(now);
                return None;
            }
            TxState::Pending(a) if elapsed >= RESPONSE_US => a.tid,
            TxState::Active(a) if a.expired(self.last, now) => a.tid,
            _ => return None,
        };
        Some((Action::Delete { tid, initiator: true, reason: 39 }, self.stop(now)))
    }

    pub fn stop(&mut self, now: u64) -> Option<Agreement> {
        let active = self.active();
        self.state = TxState::Idle;
        self.retry = now + RETRY_US;
        active
    }
}

struct Slot<M, const N: usize> {
    bytes: [u8; N],
    meta: Option<M>,
    len: usize,
    arrived: u64,
}

/// Recipient and its bounded reorder buffer.
///
/// Follow mt76 agg-rx.c release rules,
/// using a 64-slot ring even for smaller windows so wrapping at 4096
/// always preserves indices. M carries the original decryption metadata.
pub struct Recipient<M, const N: usize> {
    slots: [Slot<M, N>; WINDOW as usize],
    session: Option<Agreement>,
    token: u8,
    head: u16,
    started: bool,
    buffered: u64,
    last: u64,
}

impl<M, const N: usize> Recipient<M, N> {
    pub const EMPTY: Self = Self {
        slots: [const { Slot { bytes: [0; N], meta: None, len: 0, arrived: 0 } }; WINDOW as usize],
        session: None,
        token: 0,
        head: 0,
        started: false,
        buffered: 0,
        last: 0,
    };

    #[must_use]
    pub const fn active(&self) -> Option<Agreement> {
        self.session
    }

    /// A retransmitted ADDBA (lost response) must not rewind a live window.
    #[must_use]
    pub fn duplicate(&self, token: u8, params: Agreement) -> bool {
        self.token == token && self.session == Some(params)
    }

    pub fn start(&mut self, token: u8, a: Agreement, now: u64) {
        self.token = token;
        self.stop();
        self.session = a.accept(true);
        self.head = a.ssn & MASK;
        self.last = now;
        self.started = false;
    }

    pub fn stop(&mut self) {
        self.session = None;
        self.discard();
    }

    /// Never carry a queued packet number across a pairwise key change.
    pub fn discard(&mut self) {
        while self.buffered != 0 {
            let i = self.buffered.trailing_zeros() as usize;
            self.slots[i].meta = None;
            self.buffered &= self.buffered - 1;
        }
    }

    fn advance(&mut self, target: u16, emit: &mut impl FnMut(&[u8], M)) {
        let distance = target.wrapping_sub(self.head) & MASK;
        if distance >= 2048 {
            return;
        }
        for _ in 0..distance.min(WINDOW) {
            if self.buffered == 0 {
                break;
            }
            let i = usize::from(self.head % WINDOW);
            let slot = &mut self.slots[i];
            if let Some(meta) = slot.meta.take() {
                self.buffered &= !(1 << i);
                emit(&slot.bytes[..slot.len], meta);
            }
            self.head = (self.head + 1) & MASK;
        }
        self.head = target & MASK;
    }

    fn contiguous(&mut self, emit: &mut impl FnMut(&[u8], M)) {
        while self.buffered & (1 << (self.head % WINDOW)) != 0 {
            self.advance(self.head + 1, emit);
        }
    }

    /// Deliver contiguous frames by borrow. Only frames behind a hole
    /// need copying. Duplicate and stale packets never reach replay state.
    pub fn receive(&mut self, now: u64, seq: u16, f: &[u8], meta: M, emit: &mut impl FnMut(&[u8], M)) {
        let Some(a) = self.session else { return emit(f, meta) };
        self.last = now;
        let delta = seq.wrapping_sub(self.head) & MASK;
        if delta >= 2048 {
            if !self.started {
                emit(f, meta);
            }
            return;
        }
        self.started = true;
        if delta >= a.size {
            self.advance(seq.wrapping_add(1).wrapping_sub(a.size), emit);
        }
        if self.head == seq {
            self.head = (self.head + 1) & MASK;
            emit(f, meta);
        } else {
            let i = usize::from(seq % WINDOW);
            let slot = &mut self.slots[i];
            if slot.meta.is_none() && f.len() <= N {
                slot.bytes[..f.len()].copy_from_slice(f);
                slot.len = f.len();
                slot.meta = Some(meta);
                slot.arrived = now;
                self.buffered |= 1 << i;
            }
        }
        self.contiguous(emit);
    }

    pub fn bar(&mut self, now: u64, ssn: u16, emit: &mut impl FnMut(&[u8], M)) {
        if self.session.is_some() && ssn.wrapping_sub(self.head) & MASK < 2048 {
            self.last = now;
            self.started = true;
            self.advance(ssn, emit);
            self.contiguous(emit);
        }
    }

    /// Skip holes before timed-out frames. As in mt76 agg-rx.c, 100 ms
    /// for BE/BK, 40 ms for the higher priorities. Return session expiry.
    pub fn poll(&mut self, now: u64, emit: &mut impl FnMut(&[u8], M)) -> bool {
        let Some(a) = self.session else { return false };
        let limit = if a.tid >= 4 { 40_000 } else { 100_000 };
        if self.buffered != 0 {
            for offset in (1..a.size).rev() {
                let seq = (self.head + offset) & MASK;
                let s = &self.slots[usize::from(seq % WINDOW)];
                if s.meta.is_some() && now.saturating_sub(s.arrived) >= limit {
                    self.advance(seq, emit);
                    self.contiguous(emit);
                    break;
                }
            }
        }
        a.expired(self.last, now)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ccmp::{Replay, Rx};
    use crate::sta::{self, Data};

    const AP: Addr = [2, 1, 2, 3, 4, 5];
    const ME: Addr = [2, 6, 7, 8, 9, 10];
    const A: Agreement = Agreement { tid: 5, ssn: 0xabc, size: 32, timeout: 17 };

    #[test]
    fn action_vectors_and_address_checks() {
        let request = Action::Request { token: 9, params: A, immediate: true };
        let response = Action::Response { token: 9, params: Agreement { ssn: 0, ..A }, status: 37, immediate: true };
        let delete = Action::Delete { tid: 5, initiator: true, reason: 39 };
        for (action, body) in [
            (request, &[3, 0, 9, 0x16, 8, 17, 0, 0xc0, 0xab][..]),
            (response, &[3, 1, 9, 37, 0, 0x16, 8, 17, 0][..]),
            (delete, &[3, 2, 0, 0x58, 39, 0][..]),
        ] {
            let mut f = [0xff; 33];
            let n = action.write(&mut f, &AP, &ME).unwrap();
            assert_eq!(&f[24..n], body);
            assert_eq!(&f[4..10], &AP);
            assert_eq!(&f[10..16], &ME);
            assert_eq!(&f[16..22], &AP);
            assert!(action.write(&mut f[..n - 1], &AP, &ME).is_none());
            assert!(Action::parse(&f, &AP, &ME).is_none());
            f[4..10].copy_from_slice(&ME);
            f[10..16].copy_from_slice(&AP);
            assert_eq!(Action::parse(&f[..n], &AP, &ME), Some(action));
            for len in 0..n {
                assert!(Action::parse(&f[..len], &AP, &ME).is_none());
            }
            for i in [4, 10, 16, 22, 24] {
                f[i] ^= 1;
                assert!(Action::parse(&f, &AP, &ME).is_none());
                f[i] ^= 1;
            }
        }
        assert!(A.accept(false).is_none());
        assert!(Agreement { tid: 8, ..A }.accept(true).is_none());
        for (size, want) in [(0, 64), (1, 1), (17, 17), (255, 64)] {
            assert_eq!(Agreement { size, ..A }.accept(true).unwrap().size, want);
        }
    }

    #[test]
    fn handshake_retains_latest_request_per_tid_unless_deleted() {
        let mut early = EarlyRequests::default();
        let req = |token, tid| Action::Request { token, params: Agreement { tid, ..A }, immediate: true };
        for action in [req(1, 0), req(2, 5), req(3, 5), Action::Delete { tid: 0, initiator: true, reason: 39 }] {
            let mut f = [0; 33];
            let n = action.write(&mut f, &ME, &AP).unwrap();
            f[16..22].copy_from_slice(&AP);
            early.observe(&f[..n], &AP, &ME);
        }
        assert!(early.pending().eq([req(3, 5)]));
    }

    #[test]
    fn bar_vector_and_invalid_variants() {
        let mut f = [0; 20];
        f[0] = 0x84;
        f[4..10].copy_from_slice(&ME);
        f[10..16].copy_from_slice(&AP);
        f[16..].copy_from_slice(&[4, 0x50, 0xc0, 0xab]);
        assert_eq!(bar(&f, &AP, &ME), Some((5, 0xabc)));
        assert!(bar(&f, &ME, &AP).is_none());
        assert!(bar(&f[..19], &AP, &ME).is_none());
        f[16] = 6;
        assert!(bar(&f, &AP, &ME).is_none());
    }

    #[test]
    fn tx_after_status_and_matching_response_only() {
        let mut tx = Originator::default();
        assert!(tx.need_status(10));
        tx.sent(10, 5);
        assert!(tx.waiting());
        let req = Agreement { ssn: 0, size: 64, timeout: 0, ..A };
        assert_eq!(tx.status(20, 4095), Some(Action::Request { token: 1, params: req, immediate: true }));
        let response =
            |token, tid| Action::Response { token, params: Agreement { tid, ssn: 0, ..A }, status: 0, immediate: true };
        assert!(tx.response(21, response(2, 5)).is_none());
        assert!(tx.response(22, response(1, 0)).is_none());
        assert!(tx.active().is_none());
        assert!(tx.waiting());
        let agreed = Agreement { ssn: 0, ..A };
        assert_eq!(tx.response(23, response(1, 5)), Some(agreed));
        assert!(!tx.waiting());
        assert_eq!(tx.active(), Some(agreed));
        assert!(tx.response(24, response(1, 5)).is_none());
        tx.sent(1000, 5);
        assert!(tx.poll(999 + 17 * 1024).is_none());
        assert_eq!(
            tx.poll(1000 + 17 * 1024),
            Some((Action::Delete { tid: 5, initiator: true, reason: 39 }, Some(agreed)))
        );
        assert!(tx.active().is_none());
    }

    #[test]
    fn no_status_rejection_timeout_and_retry() {
        let mut tx = Originator::default();
        tx.sent(0, 5);
        assert!(tx.poll(STATUS_US).is_none());
        assert!(!tx.waiting());
        assert!(tx.status(STATUS_US + 1, 5).is_none());
        assert!(!tx.need_status(STATUS_US + 1));
        let now = STATUS_US + RETRY_US;
        tx.sent(now, 5);
        tx.status(now + 1, 1).unwrap();
        let refused = Action::Response { token: 1, params: A, status: 37, immediate: true };
        assert!(tx.response(now + 2, refused).is_none());
        assert!(!tx.waiting());
        let later = now + 2 + RETRY_US;
        tx.sent(later, 5);
        tx.status(later + 1, 2).unwrap();
        let late = Action::Response { token: 2, params: A, status: 0, immediate: true };
        assert!(tx.response(later + 1 + RESPONSE_US, late).is_none());
        assert!(matches!(tx.poll(later + 1 + RESPONSE_US), Some((Action::Delete { .. }, None))));
        assert!(!tx.waiting());
        assert!(tx.active().is_none());
    }

    #[test]
    fn reorder_before_replay_across_wrap() {
        let mut r = Recipient::<u64, 64>::EMPTY;
        let mut replay = Replay::new();
        r.start(1, Agreement { ssn: 4094, ..A }, 1);
        let mut count = 0;
        for (seq, pn) in [(4095, 2), (0, 3), (0, 3), (4094, 1), (4094, 1), (1, 4)] {
            let mut f = [0; 64];
            let n = sta::data_frame(&mut f, &ME, &AP, &AP, 5, seq, None, sta::ETHERTYPE_IPV4, &[pn]).unwrap();
            f[1] = 0x42; // From DS, Protected, MIC and CCMP header stripped
            let f = &mut f[..n];
            assert_eq!(qos_sequence(f, &AP, &ME), Some((5, seq)));
            f[24] |= 0x20;
            assert!(qos_sequence(f, &AP, &ME).is_none());
            f[24] = 5;
            r.receive(10, seq, f, u64::from(pn), &mut |frame, pn| {
                let d = Data::parse_stripped(frame).unwrap();
                assert!(d.protected);
                assert_eq!(d.payload, &[pn as u8]);
                assert!(replay.accept(&Rx { tid: 5, group: false, keyid: 0, pn }));
                count += 1;
                assert_eq!(pn, count);
            });
        }
        assert_eq!(count, 4);
        assert_eq!(replay.replays, 0);
    }

    #[test]
    fn bar_window_overrun_holes_and_stop() {
        let mut r = Recipient::<u16, 1>::EMPTY;
        let a = Agreement { tid: 0, ssn: 10, size: 5, timeout: 0 };
        r.start(7, a, 0);
        assert!(r.duplicate(7, a));
        let mut out = [0; 6];
        let mut n = 0;
        let mut emit = |_: &[u8], seq| {
            out[n] = seq;
            n += 1;
        };
        for seq in [12, 11, 14, 16, 17] {
            r.receive(10, seq, &[0], seq, &mut emit);
        }
        r.bar(20, 16, &mut emit);
        r.bar(21, 10, &mut emit);
        r.receive(22, 15, &[0], 15, &mut emit);
        r.receive(30, 20, &[0], 20, &mut emit);
        assert!(!r.poll(100029, &mut emit));
        assert_eq!(r.head, 18);
        assert!(!r.poll(100030, &mut emit));
        r.receive(100040, 22, &[0], 22, &mut emit);
        r.discard();
        r.bar(100050, 23, &mut emit);
        r.receive(100060, 24, &[0], 24, &mut emit);
        r.stop();
        assert_eq!(out, [11, 12, 14, 16, 17, 20]);
        assert_eq!(r.buffered, 0);
        assert!(r.active().is_none());
    }

    #[test]
    fn high_priority_hole_and_inactivity_deadlines() {
        let mut r = Recipient::<(), 1>::EMPTY;
        r.start(2, Agreement { timeout: 50, ..A }, 0);
        r.receive(1, A.ssn + 1, &[7], (), &mut |_, ()| panic!());
        assert!(!r.poll(40000, &mut |_, ()| panic!()));
        let mut got = 0;
        assert!(!r.poll(40001, &mut |f, ()| got = f[0]));
        assert_eq!(got, 7);
        assert!(r.poll(51201, &mut |_, ()| panic!()));
    }
}
