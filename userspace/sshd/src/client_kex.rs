//! Client transport policy. Time and packet boundaries come from the driver.

pub const REKEY_BYTES: u64 = 1 << 30;
pub const REKEY_INTERVAL_MS: u64 = 60 * 60 * 1000;
pub const KEX_TIMEOUT_MS: u64 = 30_000;

pub const KEXINIT: u8 = 20;
pub const NEWKEYS: u8 = 21;
pub const ECDH_INIT: u8 = 30;
pub const ECDH_REPLY: u8 = 31;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    Idle,
    AwaitInit,
    DiscardGuess,
    AwaitReply,
    AwaitNewKeys,
}

#[derive(Debug, PartialEq, Eq)]
pub enum Incoming {
    Application,
    Disconnect,
    Ignore,
    Init,
    Reply,
    NewKeys,
    Unexpected,
}

pub struct Rekey {
    phase: Phase,
    initial: bool,
    strict: bool,
    deadline: u64,
    last_exchange: u64,
    sent: u64,
    received: u64,
    byte_limit: u64,
    interval_ms: u64,
}

impl Rekey {
    pub const fn new(byte_limit: u64, interval_ms: u64) -> Self {
        Self {
            phase: Phase::Idle,
            initial: true,
            strict: false,
            deadline: 0,
            last_exchange: 0,
            sent: 0,
            received: 0,
            byte_limit,
            interval_ms,
        }
    }

    pub const fn active(&self) -> bool {
        !matches!(self.phase, Phase::Idle)
    }

    pub const fn initial(&self) -> bool {
        self.initial
    }

    pub fn due(&self, now: u64) -> bool {
        !self.initial
            && !self.active()
            && (self.sent.max(self.received) >= self.byte_limit
                || now.saturating_sub(self.last_exchange) >= self.interval_ms)
    }

    pub fn start(&mut self, now: u64) {
        debug_assert!(!self.active());
        self.phase = Phase::AwaitInit;
        self.deadline = now.saturating_add(KEX_TIMEOUT_MS);
    }

    pub fn expired(&self, now: u64) -> bool {
        self.active() && now >= self.deadline
    }

    pub fn sent(&mut self, bytes: usize) {
        self.sent += bytes as u64;
    }

    pub fn received(&mut self, bytes: usize) {
        self.received += bytes as u64;
    }

    /// Strict KEX is negotiated on the initial exchange only. Its sequence
    /// resets apply to both directions on every NEWKEYS.
    pub fn peer_init(&mut self, strict: bool, sequence: u32, discard_guess: bool) -> bool {
        debug_assert!(matches!(self.phase, Phase::AwaitInit));
        if self.initial {
            self.strict = strict;
            if strict && sequence != 0 {
                return false;
            }
        }
        self.phase = if discard_guess {
            Phase::DiscardGuess
        } else {
            Phase::AwaitReply
        };
        true
    }

    pub fn incoming(&mut self, msg: u8) -> Incoming {
        use Incoming::*;
        if msg == 1 {
            return Disconnect;
        }
        if matches!(self.phase, Phase::DiscardGuess) {
            if self.initial && self.strict && !matches!(msg, 30..=49) {
                return Unexpected;
            }
            self.phase = Phase::AwaitReply;
            return Ignore;
        }
        if matches!(msg, 2..=4) && !(self.initial && self.strict && self.active()) {
            return Ignore;
        }
        match (self.phase, msg) {
            (Phase::Idle | Phase::AwaitInit, KEXINIT) => Init,
            (Phase::AwaitReply, ECDH_REPLY) => Reply,
            (Phase::AwaitNewKeys, NEWKEYS) => NewKeys,
            // RFC 4253 §9 requires processing messages already in flight
            // before the peer's KEXINIT when we initiate an exchange.
            (Phase::Idle, 5..=19 | 50..=255) => Application,
            (Phase::AwaitInit, 5..=19 | 50..=255) if !self.initial => Application,
            _ => Unexpected,
        }
    }

    pub fn sent_newkeys(&mut self, sequence: &mut u32) {
        debug_assert!(matches!(self.phase, Phase::AwaitReply));
        self.phase = Phase::AwaitNewKeys;
        self.sent = 0;
        if self.strict {
            *sequence = 0;
        }
    }

    pub fn received_newkeys(&mut self, now: u64, sequence: &mut u32) {
        debug_assert!(matches!(self.phase, Phase::AwaitNewKeys));
        self.phase = Phase::Idle;
        self.initial = false;
        self.received = 0;
        self.last_exchange = now;
        if self.strict {
            *sequence = 0;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn complete(kex: &mut Rekey, now: u64) {
        assert_eq!(kex.incoming(KEXINIT), Incoming::Init);
        assert!(kex.peer_init(false, 0, false));
        assert_eq!(kex.incoming(ECDH_REPLY), Incoming::Reply);
        let mut outgoing = 10;
        kex.sent_newkeys(&mut outgoing);
        assert_eq!(outgoing, 10);
        assert_eq!(kex.incoming(NEWKEYS), Incoming::NewKeys);
        let mut incoming = 13;
        kex.received_newkeys(now, &mut incoming);
        assert_eq!(incoming, 13);
    }

    #[test]
    fn per_direction_bytes_and_completed_exchange_time_trigger() {
        let mut kex = Rekey::new(100, 50);
        kex.start(5);
        complete(&mut kex, 10);
        kex.sent(80);
        kex.received(99);
        assert!(!kex.due(59));
        assert!(kex.due(60));
        kex.received(1);
        assert!(kex.due(59));
        kex.start(59);
        assert!(!kex.due(60));
        complete(&mut kex, 61);
        assert!(!kex.due(62));
        kex.sent(100);
        assert!(kex.due(62));
    }

    #[test]
    fn in_flight_channel_allowed_only_before_peer_init() {
        let mut kex = Rekey::new(100, 50);
        assert_eq!(kex.incoming(94), Incoming::Application);
        kex.start(0);
        complete(&mut kex, 8);
        kex.start(10);
        assert_eq!(kex.incoming(94), Incoming::Application);
        assert_eq!(kex.incoming(KEXINIT), Incoming::Init);
        assert!(kex.peer_init(false, 12, false));
        assert_eq!(kex.incoming(94), Incoming::Unexpected);
        assert_eq!(kex.incoming(KEXINIT), Incoming::Unexpected);
        assert_eq!(kex.incoming(NEWKEYS), Incoming::Unexpected);
    }

    #[test]
    fn strict_has_directional_resets_and_checks_first_packet() {
        let mut kex = Rekey::new(100, 50);
        kex.start(0);
        assert_eq!(kex.incoming(2), Incoming::Ignore);
        assert!(!kex.peer_init(true, 1, false));
        assert!(kex.peer_init(true, 0, false));
        assert_eq!(kex.incoming(2), Incoming::Unexpected);
        let mut outgoing = 3;
        let mut incoming = 2;
        kex.sent_newkeys(&mut outgoing);
        assert_eq!((outgoing, incoming), (0, 2));
        kex.received_newkeys(2, &mut incoming);
        assert_eq!(incoming, 0);
        kex.start(4);
        assert!(kex.peer_init(false, 10, false));
        assert_eq!(kex.incoming(2), Incoming::Ignore);
        outgoing = 11;
        incoming = 12;
        kex.sent_newkeys(&mut outgoing);
        assert_eq!((outgoing, incoming), (0, 12));
        kex.received_newkeys(5, &mut incoming);
        assert_eq!(incoming, 0);
    }

    #[test]
    fn wrong_guess_consumed_once_and_deadline_never_slides() {
        let mut kex = Rekey::new(100, 50);
        kex.start(10);
        assert!(kex.peer_init(false, 0, true));
        assert_eq!(kex.incoming(31), Incoming::Ignore);
        assert_eq!(kex.incoming(31), Incoming::Reply);
        kex.received(777);
        assert!(!kex.expired(10 + KEX_TIMEOUT_MS - 1));
        assert!(kex.expired(10 + KEX_TIMEOUT_MS));
        assert_eq!(kex.incoming(1), Incoming::Disconnect);
    }
}
