// SPDX-License-Identifier: BSD-2-Clause
//! One pair of headphones, driven sans-IO: a bt-classic-rs `Host`, its
//! `SecurityManager` and an `A2dpSource`, and the policy that ties them
//! together for this one job: page or accept the headphones, pair (Just Works,
//! or a stored key), open an A2DP stream, keep it fed.
//!
//! The caller owns all I/O. It hands controller packets to [`Headset::ingest`]
//! (H4 framing, type byte first, as the HCI socket delivers them), calls
//! [`Headset::step`] with a sink for outbound packets, sleeps until
//! [`Headset::next_deadline`], and reads what happened from
//! [`Headset::poll_notice`].
//!
//! The policy is adapted from bt-classic-rs's ESP32 A2DP-source example
//! (`examples/examples-embassy-esp32/src/{app,a2dp}.rs`, MIT OR Apache-2.0):
//! the 1 s grace before opening AVDTP ourselves, the PnP record some sinks
//! query first, the page timeout, and the buffer targets.

use alloc::boxed::Box;
use alloc::collections::VecDeque;
use alloc::string::String;
use alloc::vec::Vec;

use bt_classic_a2dp::codec::{BitpoolPolicy, Capabilities, MAX_PCM_SAMPLES, Preferences, SamplingFrequency};
use bt_classic_a2dp::{A2dpEvent, A2dpSource, AUDIO_SOURCE_RECORD, SourceConfig, SourceState};
use bt_classic_core::pcm::PcmRing;
use bt_classic_core::sdp::{
    BROWSE_GROUP_LIST, ENCODING_UTF8, LANGUAGE_BASE_ATTRIBUTE_ID_LIST, LANGUAGE_ENGLISH, SERVICE_CLASS_ID_LIST,
    SERVICE_NAME, SERVICE_RECORD_HANDLE,
};
use bt_classic_core::{
    Attribute, Event, Host, HostConfig, InquiryMode, InquiryParams, OwnerId, PairingAuthorization, PendingActions,
    ScanEnable, SdpConfig, SecurityConfig, SecurityManager, ServiceRecord, ServiceSet, StoredLinkKey, Value,
    sdp_services_from_records,
};
use bt_core::{
    AuthenticationRequirements, BdAddr, ClassOfDevice, ConnHandle, Duration, EirAdvertisement, Instant,
    IoCapabilities, LinkKey, LinkKeyType, PbFlag, PinCode, Reason, Role, Status, well_known,
};

use crate::text::Addr;

/// One link, four L2CAP channels (AVDTP signaling and media, and SDP both
/// ways), a 1024-byte ACL buffer (the kernel's limit is 1021 of payload).
pub type BtHost = Host<1, 4, 1024, 672, 16, 64>;

const OWNER: OwnerId = OwnerId::new(1);

/// 10.24 s: a page without a prior inquiry has to cover the whole page-scan
/// window of a slow headset.
const PAGE_TIMEOUT: u16 = 0x4000;
const CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
/// 5.12 s, so headphones switched off do not leave a phantom link.
const SUPERVISION_TIMEOUT: u16 = 0x2000;
/// Many sinks open AVDTP themselves; give them this long before we do.
const PEER_INITIATE_GRACE: Duration = Duration::from_secs(1);
const RETRY_DELAY: Duration = Duration::from_secs(2);
/// How long to wait before paging again after a drop or a failed page; grows
/// with each failure up to [`MAX_PAGE_BACKOFF`].
const PAGE_BACKOFF: Duration = Duration::from_secs(10);
const MAX_PAGE_BACKOFF: Duration = Duration::from_secs(60);
const FRAMES_PER_PACKET: u8 = 8;
/// SBC frames of PCM kept queued ahead of the encoder: 48 frames of 128 samples per channel,
/// about 140 ms at 44.1 kHz (six 8-frame packets). Everything queued here is audio a player has
/// already counted as played, so it is lag after a seek; 96 was 279 ms.
pub const TARGET_FRAMES: usize = 48;
/// The PCM ring the caller provides must hold this many samples.
pub const PCM_SAMPLES: usize = TARGET_FRAMES * MAX_PCM_SAMPLES;

/// Major class Computer, minor Laptop; service class Audio.
const LOCAL_CLASS: ClassOfDevice = ClassOfDevice::new(0x20_01_0C);

static PNP_CLASSES: [Value<'static>; 1] = [Value::Uuid(well_known::PNP_INFORMATION)];
static PNP_BROWSE: [Value<'static>; 1] = [Value::Uuid(well_known::PUBLIC_BROWSE_GROUP)];
static PNP_LANGUAGE: [Value<'static>; 3] =
    [Value::Uint16(LANGUAGE_ENGLISH), Value::Uint16(ENCODING_UTF8), Value::Uint16(SERVICE_NAME)];
/// Device ID (Bluetooth Device ID Profile): some headphones read it before
/// anything else and stop when it is missing. Vendor is the radio's
/// manufacturer, MediaTek (Bluetooth SIG company id 0x0046).
static PNP_ATTRIBUTES: [Attribute; 11] = [
    Attribute::new(SERVICE_RECORD_HANDLE, Value::Uint(0x000b_0001)),
    Attribute::new(SERVICE_CLASS_ID_LIST, Value::Sequence(&PNP_CLASSES)),
    Attribute::new(BROWSE_GROUP_LIST, Value::Sequence(&PNP_BROWSE)),
    Attribute::new(LANGUAGE_BASE_ATTRIBUTE_ID_LIST, Value::Sequence(&PNP_LANGUAGE)),
    Attribute::new(SERVICE_NAME, Value::Text(b"Device ID")),
    Attribute::new(0x0200, Value::Uint16(0x0103)),
    Attribute::new(0x0201, Value::Uint16(0x0046)),
    Attribute::new(0x0202, Value::Uint16(0x0001)),
    Attribute::new(0x0203, Value::Uint16(0x0001)),
    Attribute::new(0x0204, Value::Bool(true)),
    Attribute::new(0x0205, Value::Uint16(1)),
];
static PNP_RECORD: ServiceRecord = ServiceRecord::new(0x000b_0001, &PNP_ATTRIBUTES);
static SERVICES: ServiceSet = sdp_services_from_records![PNP_RECORD, AUDIO_SOURCE_RECORD];

fn host_config(name: &str) -> HostConfig {
    let mut eir = EirAdvertisement::new();
    let _ = eir.add_service_uuids16(true, &[0x110a]);
    let _ = eir.add_class_of_device(LOCAL_CLASS);
    HostConfig {
        local_name: name.try_into().unwrap_or_default(),
        class_of_device: LOCAL_CLASS,
        eir: Some(eir),
        inquiry_mode: Some(InquiryMode::RssiAndExtended),
        // Connectable, not discoverable: headphones reconnect to us; nothing
        // needs to find us.
        scan_enable: ScanEnable::Page,
        page_timeout: PAGE_TIMEOUT,
        connect_timeout: CONNECT_TIMEOUT,
        link_supervision_timeout: Some(SUPERVISION_TIMEOUT),
        security: SecurityConfig {
            io_capability: IoCapabilities::NoInputNoOutput,
            auto_reply_io_capability: true,
            pairing_authorization: PairingAuthorization::Always,
            authentication_requirements: AuthenticationRequirements::GENERAL_BONDING,
            ..SecurityConfig::default()
        },
        auto_accept_connections: false,
        accept_role: Role::Central,
        accept_incoming_sco: false,
        sdp: SdpConfig { services: SERVICES, ..SdpConfig::default() },
        ..HostConfig::default()
    }
}

/// What happened, for the daemon to log and to answer clients with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Notice {
    Ready { addr: Addr },
    InitFailed { status: u8 },
    Found { addr: Addr, cod: u32, rssi: Option<i8>, name: Option<String> },
    ScanDone,
    Connected { addr: Addr },
    ConnectFailed { addr: Addr, status: u8 },
    /// A new link key: the caller saves it, with its type.
    Paired { addr: Addr, key: [u8; 16], key_type: u8 },
    /// The stored key was refused: the headphones forgot us.
    KeyRejected { addr: Addr },
    Secure { addr: Addr },
    Streaming { rate: u32, channels: u8, bitpool: u8 },
    Suspended,
    Disconnected { addr: Addr, reason: u8 },
    Underrun { frames: u32 },
    Error(&'static str),
}

/// The state that is not the `Host` (split so an event borrowed from the
/// host can be handled with the rest mutable).
struct App {
    security: SecurityManager,
    source: A2dpSource<'static>,
    pending: PendingActions,
    notices: VecDeque<Notice>,
    ready: bool,
    psms: bool,
    /// Devices allowed to connect to us, and to be paged: bonds plus a pairing target.
    known: Vec<Addr>,
    /// The device to keep connected, and whether to keep trying.
    target: Option<Addr>,
    keep: bool,
    next_page: Option<Instant>,
    page_fails: u32,
    connecting: bool,
    inquiry: bool,
    want_inquiry: Option<u8>,
    link: Option<(ConnHandle, Addr)>,
    incoming: Option<(Addr, bool)>,
    want_drop: bool,
    secure_told: bool,
    initiate_at: Option<Instant>,
    retry_at: Option<Instant>,
    media_ready: bool,
}

pub struct Headset {
    host: Box<BtHost>,
    app: App,
    acl: Box<[u8; 1024]>,
}

const fn addr_of(a: BdAddr) -> Addr {
    a.octets()
}

impl Headset {
    /// A headset manager advertising `name`, encoding from `pcm` (at least
    /// [`PCM_SAMPLES`] samples; it must outlive the process, as a leaked buffer does).
    pub fn new(name: &str, pcm: &'static mut [i16], now: Instant) -> Result<Self, &'static str> {
        let config = SourceConfig {
            local_capabilities: Capabilities::a2dp_mandatory(),
            preferences: Preferences {
                frequency: SamplingFrequency::Hz44100,
                bitpool: BitpoolPolicy::TargetBitrate(229_000),
                ..Preferences::default()
            },
            frames_per_packet: FRAMES_PER_PACKET,
            ..SourceConfig::default()
        };
        let source = A2dpSource::new(config, PcmRing::new(pcm)).map_err(|_| "A2DP source configuration")?;
        let mut host = Box::new(BtHost::new(host_config(name)));
        host.init(now);
        Ok(Self {
            host,
            app: App {
                security: SecurityManager::new(PinCode::DEFAULT),
                source,
                pending: PendingActions::new(),
                notices: VecDeque::new(),
                ready: false,
                psms: false,
                known: Vec::new(),
                target: None,
                keep: false,
                next_page: None,
                page_fails: 0,
                connecting: false,
                inquiry: false,
                want_inquiry: None,
                link: None,
                incoming: None,
                want_drop: false,
                secure_told: false,
                initiate_at: None,
                retry_at: None,
                media_ready: false,
            },
            acl: Box::new([0; 1024]),
        })
    }

    /// Remember a bonded device: its key answers the controller's link-key
    /// request, and it may connect to us.
    pub fn add_bond(&mut self, addr: Addr, key: [u8; 16], key_type: Option<u8>) {
        let (a, k) = (BdAddr::new(addr), LinkKey::new(key));
        let entry = match key_type.and_then(LinkKeyType::from_hci) {
            Some(t) => StoredLinkKey::with_type(a, k, t),
            None => StoredLinkKey::new(a, k),
        };
        self.app.security.store_link_key(entry);
        if !self.app.known.contains(&addr) {
            self.app.known.push(addr);
        }
    }

    /// Forget every bond (before re-reading them).
    pub fn clear_bonds(&mut self) {
        for a in core::mem::take(&mut self.app.known) {
            self.app.security.forget(BdAddr::new(a));
        }
    }

    /// Keep `addr` connected: page it now and again after drops. A device with
    /// no stored key is paired on connection.
    pub fn connect(&mut self, now: Instant, addr: Addr) {
        let app = &mut self.app;
        if !app.known.contains(&addr) {
            app.known.push(addr);
        }
        app.target = Some(addr);
        app.keep = true;
        app.page_fails = 0;
        app.next_page = Some(now);
        app.want_drop = false;
    }

    /// Drop the link and stop paging until the next [`Headset::connect`].
    pub fn disconnect(&mut self, now: Instant) {
        self.app.keep = false;
        self.app.next_page = None;
        self.app.want_drop = true;
        let _ = self.app.source.disconnect(now);
    }

    /// Look for devices for `secs` seconds; results arrive as [`Notice::Found`].
    pub fn scan(&mut self, secs: u8) {
        self.app.want_inquiry = Some(secs);
    }

    pub fn poll_notice(&mut self) -> Option<Notice> {
        self.app.notices.pop_front()
    }

    pub const fn ready(&self) -> bool {
        self.app.ready
    }

    /// The connected device, if any.
    pub fn link(&self) -> Option<Addr> {
        self.app.link.map(|(_, a)| a)
    }

    pub const fn target(&self) -> Option<Addr> {
        self.app.target
    }

    pub fn streaming(&self) -> bool {
        self.app.source.state() == SourceState::Streaming
    }

    /// The negotiated PCM format, once a stream is configured.
    pub fn format(&self) -> Option<(u32, u8)> {
        let c = self.app.source.codec()?;
        Some((c.sample_rate(), c.channels() as u8))
    }

    /// Whole SBC frames of PCM the encoder could take now, and the samples in one.
    pub fn pcm_wanted(&self) -> (usize, usize) {
        let feeding = matches!(self.app.source.state(), SourceState::Opening | SourceState::Streaming);
        let Some(c) = self.app.source.codec() else { return (0, 0) };
        let frame = c.pcm_samples();
        if !feeding || frame == 0 || frame > MAX_PCM_SAMPLES {
            return (0, 0);
        }
        (TARGET_FRAMES.saturating_sub(self.app.source.buffered_frames()), frame)
    }

    /// Queue interleaved PCM in the negotiated format; returns samples taken.
    pub fn write_pcm(&mut self, samples: &[i16]) -> usize {
        self.app.source.write_pcm(samples).unwrap_or(0)
    }

    /// One H4 packet from the controller.
    pub fn ingest(&mut self, now: Instant, pkt: &[u8]) {
        let r = match pkt.first() {
            Some(4) if pkt.len() >= 3 => {
                let len = usize::from(pkt[2]).min(pkt.len() - 3);
                self.host.handle_hci_event(now, pkt[1], &pkt[3..3 + len])
            }
            Some(2) if pkt.len() >= 5 => {
                let raw = u16::from_le_bytes([pkt[1], pkt[2]]);
                let len = usize::from(u16::from_le_bytes([pkt[3], pkt[4]])).min(pkt.len() - 5);
                let handle = raw & 0x0fff;
                if handle > 0x0eff {
                    return;
                }
                let pb = PbFlag::from_bits((raw >> 12) as u8);
                self.host.handle_acl_data(now, ConnHandle::from_bits(handle), pb, &pkt[5..5 + len])
            }
            _ => Ok(()),
        };
        if r.is_err() {
            self.app.notices.push_back(Notice::Error("controller packet rejected"));
        }
        self.drain(now);
    }

    pub fn handle_timeout(&mut self, now: Instant) {
        self.host.handle_timeout(now);
        self.app.source.handle_timeout(now);
        self.drain(now);
    }

    pub fn next_deadline(&self) -> Option<Instant> {
        let a = &self.app;
        let page = if a.ready && a.link.is_none() && !a.connecting && !a.inquiry && a.keep { a.next_page } else { None };
        bt_core::earliest([self.host.next_deadline(), a.source.next_deadline(), a.retry_at, a.initiate_at, page])
    }

    /// One service pass: policy, profile, then every outbound packet, each
    /// handed to `send` with its H4 type byte.
    pub fn step(&mut self, now: Instant, send: &mut impl FnMut(&[u8])) {
        self.drain(now);
        self.app.service(now, &mut self.host);
        self.drain(now);
        let mut buf = [0u8; 1 + 3 + 255];
        while let Some(cmd) = self.host.poll_command() {
            buf[0] = 1;
            match cmd.encode(&mut buf[1..]) {
                Ok(n) => send(&buf[..1 + n]),
                Err(_) => self.app.notices.push_back(Notice::Error("command too large")),
            }
        }
        let mut pkt = [0u8; 5 + 1024];
        while let Some(tx) = self.host.poll_acl(&mut self.acl[..]) {
            let pb = if tx.pb == PbFlag::Complete { PbFlag::FirstNonFlushable } else { tx.pb };
            let raw = tx.handle.raw() | (u16::from(pb.to_bits()) << 12);
            let n = tx.data.len().min(1024);
            pkt[0] = 2;
            pkt[1..3].copy_from_slice(&raw.to_le_bytes());
            pkt[3..5].copy_from_slice(&(n as u16).to_le_bytes());
            pkt[5..5 + n].copy_from_slice(&tx.data[..n]);
            send(&pkt[..5 + n]);
        }
    }

    fn drain(&mut self, now: Instant) {
        while let Some(routed) = self.host.poll_routed_event() {
            self.app.on_event(now, &routed.event, routed.owner);
        }
    }
}

impl App {
    fn note(&mut self, n: Notice) {
        if self.notices.len() < 256 {
            self.notices.push_back(n);
        }
    }

    fn on_event(&mut self, now: Instant, event: &Event<'_>, owner: Option<OwnerId>) {
        match event {
            Event::Ready { bd_addr, .. } => {
                self.ready = true;
                self.note(Notice::Ready { addr: addr_of(*bd_addr) });
            }
            Event::InitFailed { status, .. } => self.note(Notice::InitFailed { status: status.raw() }),
            Event::DeviceDiscovered(d) => self.note(Notice::Found {
                addr: addr_of(d.addr),
                cod: d.class_of_device.raw(),
                rssi: d.rssi,
                name: d.name.map(String::from),
            }),
            Event::RemoteName { addr, name: Some(name), .. } => self.note(Notice::Found {
                addr: addr_of(*addr),
                cod: 0,
                rssi: None,
                name: Some(String::from(*name)),
            }),
            Event::InquiryComplete { .. } => {
                self.inquiry = false;
                self.note(Notice::ScanDone);
            }
            Event::ConnectionRequest { addr, .. } => {
                let a = addr_of(*addr);
                self.incoming = Some((a, self.known.contains(&a)));
            }
            Event::Connected { handle, addr, .. } => {
                let a = addr_of(*addr);
                self.link = Some((*handle, a));
                self.connecting = false;
                self.page_fails = 0;
                self.secure_told = false;
                if self.target.is_none() {
                    self.target = Some(a);
                }
                self.security.on_connected(*handle);
                self.note(Notice::Connected { addr: a });
            }
            Event::Disconnected { addr, reason, .. } => {
                let a = addr_of(*addr);
                self.link = None;
                self.connecting = false;
                self.media_ready = false;
                self.initiate_at = None;
                self.security.reset();
                if self.keep {
                    self.next_page = Some(now.wrapping_add(PAGE_BACKOFF));
                }
                if *reason == Status::AUTHENTICATION_FAILURE || *reason == Status::PIN_OR_KEY_MISSING {
                    self.note(Notice::KeyRejected { addr: a });
                }
                self.note(Notice::Disconnected { addr: a, reason: reason.raw() });
            }
            Event::ConnectionFailed { addr, status } => {
                self.connecting = false;
                if *status != Status::CONNECTION_ALREADY_EXISTS {
                    self.page_fails = self.page_fails.saturating_add(1);
                    self.security.reset();
                }
                let wait = PAGE_BACKOFF.as_micros().saturating_mul(u64::from(self.page_fails.max(1)));
                let wait = Duration::from_micros(wait.min(MAX_PAGE_BACKOFF.as_micros()));
                self.next_page = Some(now.wrapping_add(wait));
                self.note(Notice::ConnectFailed { addr: addr_of(*addr), status: status.raw() });
            }
            Event::PairingRequest { addr, .. } => self.security.accept_pairing(*addr),
            Event::LinkKeyNotification { addr, key, key_type } => {
                self.note(Notice::Paired { addr: addr_of(*addr), key: *key.as_bytes(), key_type: key_type.to_hci() });
            }
            Event::AuthenticationComplete { addr, status, .. } if !status.is_success() => {
                if *status == Status::AUTHENTICATION_FAILURE || *status == Status::PIN_OR_KEY_MISSING {
                    self.note(Notice::KeyRejected { addr: addr_of(*addr) });
                }
            }
            Event::L2capTxReady { cid } if Some(*cid) == self.source.media_cid() => self.media_ready = true,
            Event::L2capChannelClosed { cid, .. } if Some(*cid) == self.source.media_cid() => {
                self.media_ready = false;
            }
            _ => {}
        }
        self.security.handle_event(event);
        if (owner.is_none() || owner == Some(OWNER)) && self.source.handle_core_event(now, event).is_err() {
            self.note(Notice::Error("A2DP rejected an event"));
        }
    }

    fn service(&mut self, now: Instant, host: &mut BtHost) {
        self.security.service(now, host);
        while self.security.poll_notice().is_some() {}
        if !self.ready {
            return;
        }
        if !self.psms {
            self.psms = self.source.register_psms(host, OWNER).is_ok();
        }

        if let Some((addr, ok)) = self.incoming.take() {
            let a = BdAddr::new(addr);
            let r = if ok {
                host.accept_connection(a, Role::Central)
            } else {
                host.reject_connection(a, Reason::CONNECTION_REJECTED_SECURITY_REASONS)
            };
            if r.is_err() {
                self.incoming = Some((addr, ok));
            }
        }

        if self.want_drop {
            self.want_drop = false;
            if let Some((h, _)) = self.link {
                let _ = host.disconnect(h, Reason::REMOTE_USER_TERMINATED_CONNECTION);
            }
        }

        if let Some(secs) = self.want_inquiry
            && !self.connecting
        {
            let params = InquiryParams { duration: Duration::from_secs(u64::from(secs)), ..InquiryParams::default() };
            match host.start_inquiry(now, params) {
                Ok(()) => {
                    self.inquiry = true;
                    self.want_inquiry = None;
                }
                Err(bt_core::Error::WouldBlock) => {}
                Err(_) => {
                    self.want_inquiry = None;
                    self.note(Notice::Error("inquiry refused"));
                    self.note(Notice::ScanDone);
                }
            }
        }

        if self.keep
            && self.link.is_none()
            && !self.connecting
            && !self.inquiry
            && let (Some(t), Some(at)) = (self.target, self.next_page)
            && Instant::reached(now, at)
        {
            match host.connect(now, BdAddr::new(t)) {
                Ok(()) => {
                    self.connecting = true;
                    self.next_page = None;
                }
                Err(bt_core::Error::WouldBlock) => {}
                Err(_) => self.next_page = Some(now.wrapping_add(PAGE_BACKOFF)),
            }
        }

        if let Some((_, addr)) = self.link
            && self.security.is_ready()
        {
            if !self.secure_told {
                self.secure_told = true;
                self.note(Notice::Secure { addr });
            }
            self.attach(now, addr);
        }

        if bt_classic_core::drive_for(&mut self.source, OWNER, host, now, &mut self.pending).is_err() {
            self.note(Notice::Error("A2DP action failed"));
        }
        while let Some(ev) = self.source.poll_event() {
            self.on_profile_event(now, ev);
        }
        if self.media_ready
            && let Some(media) = self.source.poll_media()
        {
            // Sent or busy, the next one waits for `L2capTxReady`.
            let _ = media.apply_for(OWNER, host);
            self.media_ready = false;
        }
    }

    /// Open the stream over a secure link, unless the headphones do it first.
    fn attach(&mut self, now: Instant, addr: Addr) {
        if self.source.state() != SourceState::Idle {
            return;
        }
        if let Some(at) = self.retry_at {
            if !Instant::reached(now, at) {
                return;
            }
            self.retry_at = None;
        }
        if self.source.session().signaling_cid().is_some() {
            self.initiate_at = None;
            return;
        }
        match self.initiate_at {
            None => {
                self.initiate_at = Some(now.wrapping_add(PEER_INITIATE_GRACE));
                return;
            }
            Some(at) if !Instant::reached(now, at) => return,
            Some(_) => {}
        }
        self.initiate_at = None;
        if self.source.connect(now, BdAddr::new(addr)).is_err() {
            self.retry_at = Some(now.wrapping_add(RETRY_DELAY));
        }
    }

    fn on_profile_event(&mut self, now: Instant, ev: A2dpEvent) {
        match ev {
            A2dpEvent::Configured { codec, .. } => {
                let _ = codec;
            }
            A2dpEvent::Streaming { .. } => {
                self.media_ready = true;
                if let Some(c) = self.source.codec() {
                    self.note(Notice::Streaming { rate: c.sample_rate(), channels: c.channels() as u8, bitpool: c.sbc.bitpool });
                }
            }
            A2dpEvent::Suspended { .. } => {
                self.media_ready = false;
                self.note(Notice::Suspended);
            }
            A2dpEvent::Disconnected { .. } => {
                self.media_ready = false;
                self.initiate_at = None;
                self.retry_at = None;
            }
            A2dpEvent::PcmUnderrun { frames, .. } => self.note(Notice::Underrun { frames: frames as u32 }),
            A2dpEvent::Error(_) => {
                self.note(Notice::Error("A2DP stream setup failed"));
                let _ = self.source.disconnect(now);
                self.retry_at = Some(now.wrapping_add(RETRY_DELAY));
                self.initiate_at = None;
                self.media_ready = false;
            }
            _ => {}
        }
    }
}
