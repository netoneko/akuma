//! MT7925 BA control plane. mt7925/mac.c starts a host session on QoS
//! traffic, mt7925/main.c enables the TX record only at TX_OPERATIONAL,
//! and starts host reorder alongside the RX record. The MAC sends the
//! immediate Block Ack itself. All operations here run on the card daemon.
use super::{Bssid, Card, Peer, Spinlock, Stage, Station, Txd, ba, join, now_us, scan, uni};
use akuma_primitives::safe_print;

// The station maps all outgoing data to BE TID 0. The AP may use any UP.
pub(super) const TX_TID: u8 = 0;
pub(super) const PID_DATA: u8 = 7;
type Window = ba::Recipient<scan::Decrypted, { akuma_mt7925::bringup::EVT_MAX }>;
pub(super) type Windows = [Window; 8];
// About 1 MiB in static storage. No copies of the table, and only out-of-order
// frames are copied into it. No further allocation on ADDBA or receive.
pub(super) static RX: Spinlock<Windows> = Spinlock::new([const { Window::EMPTY }; 8]);

fn record(card: &mut Card, a: ba::Agreement, tx: bool, enable: bool) -> bool {
    let Some(body) = join::sta_ba(a, tx, enable) else { return false };
    let ok = Station::uni(card, Stage::StaRec, uni::STA_REC_UPDATE, &body).is_ok();
    safe_print!(
        128,
        "[mt7925] BA {} tid={} ssn={} win={} {} {}\n",
        if tx { "TX" } else { "RX" },
        a.tid,
        a.ssn,
        a.size,
        if enable { "start" } else { "stop" },
        if ok { "ok" } else { "failed" }
    );
    ok
}

fn send(card: &mut Card, peer: &Peer, mac: &Bssid, action: ba::Action) -> bool {
    let mut f = [0; 33];
    let Some(n) = action.write(&mut f, &peer.ap.bssid, mac) else { return false };
    let d = Txd {
        wcid: join::AP_WCID,
        fixed_rate: Some(peer.ap.band().basic_rates_idx()),
        protect: false, // no PMF
        pid: None,
        disable_ba: true,
    };
    card.send_frame(&f[..n], &d).is_ok()
}

fn stop_rx(card: &mut Card, w: &mut Window) {
    if let Some(a) = w.active() {
        w.stop();
        record(card, a, false, false);
    }
}

fn stop_tx(card: &mut Card, peer: &mut Peer) {
    if let Some(a) = peer.tx_ba.stop(now_us()) {
        record(card, a, true, false);
    }
}

pub(super) fn clear(card: &mut Card, peer: &mut Peer) {
    stop_tx(card, peer);
    for w in RX.lock().iter_mut() {
        stop_rx(card, w);
    }
}

pub(super) fn handle(card: &mut Card, peer: &mut Peer, mac: &Bssid, rx: &mut Windows, action: ba::Action) {
    use ba::Action::{Delete, Request, Response};
    match action {
        Request { token, params, immediate } => {
            let mut status = 37; // request declined
            let mut reply = params;
            if let Some(a) = params.accept(immediate) {
                let w = &mut rx[usize::from(a.tid)];
                reply = a;
                if w.duplicate(token, a) {
                    status = 0;
                } else {
                    stop_rx(card, w);
                    w.start(token, a, now_us());
                    if record(card, a, false, true) {
                        status = 0;
                    } else {
                        stop_rx(card, w);
                    }
                }
            }
            let response = Response { token, params: reply, status, immediate: true };
            if !send(card, peer, mac, response) && status == 0 {
                stop_rx(card, &mut rx[usize::from(reply.tid)]);
            }
        }
        Response { .. } => {
            if let Some(a) = peer.tx_ba.response(now_us(), action)
                && !record(card, a, true, true)
            {
                stop_tx(card, peer);
                send(card, peer, mac, Delete { tid: a.tid, initiator: true, reason: 37 });
            }
        }
        Delete { tid, initiator: true, .. } => {
            if let Some(w) = rx.get_mut(usize::from(tid)) {
                stop_rx(card, w);
            }
        }
        Delete { tid: TX_TID, initiator: false, .. } => stop_tx(card, peer),
        Delete { .. } => {}
    }
}

// Sample the hardware SN once per attempt. Normal data has no PID and
// BA_DISABLE stays clear, so the MAC can build A-MPDUs after setup.
pub(super) fn poll_tx(card: &mut Card, peer: &mut Peer, mac: &Bssid) -> bool {
    let now = now_us();
    if let Some(s) = card.last_txs.take().filter(|s| s.acked && s.pid == PID_DATA && s.wcid == join::AP_WCID)
        && let Some(request) = peer.tx_ba.status(now, s.seq)
    {
        if send(card, peer, mac, request) {
            return true;
        }
        peer.tx_ba.stop(now);
    }
    if let Some((delete, active)) = peer.tx_ba.poll(now) {
        if let Some(a) = active {
            record(card, a, true, false);
        }
        send(card, peer, mac, delete);
    }
    false
}

pub(super) fn poll_rx(card: &mut Card, peer: &Peer, mac: &Bssid, rx: &mut Windows, expired: u8) {
    for (tid, w) in rx.iter_mut().enumerate() {
        if expired & (1 << tid) != 0 {
            stop_rx(card, w);
            send(card, peer, mac, ba::Action::Delete { tid: tid as u8, initiator: false, reason: 39 });
        }
    }
}
