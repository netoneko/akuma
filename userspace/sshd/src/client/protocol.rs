//! SSH-2 transport, public-key authentication and a single session channel.

use alloc::collections::VecDeque;
use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;

use ed25519_dalek::{Signer, SigningKey, VerifyingKey};
use x25519_dalek::{PublicKey as X25519PublicKey, StaticSecret};

use akuma_ssh_crypto::auth::{build_signed_data, parse_key_blob, parse_signature_blob};

use libakuma::net::{Error as NetError, ErrorKind as NetErrorKind, TcpStream};
use libakuma::*;

use sshd::client_kex::{
    ECDH_INIT as SSH_MSG_KEX_ECDH_INIT, Incoming, KEXINIT as SSH_MSG_KEXINIT,
    NEWKEYS as SSH_MSG_NEWKEYS, REKEY_BYTES, REKEY_INTERVAL_MS, Rekey,
};
use sshd::client_resilience::{Keepalive, ProbeOutcome};
use sshd::client_wire;

use super::crypto::*;
use super::keys;

// ============================================================================
// Wire constants
// ============================================================================

const CLIENT_VERSION: &[u8] = b"SSH-2.0-Akuma-ssh_0.1\r\n";

const SSH_MSG_SERVICE_REQUEST: u8 = 5;
const SSH_MSG_SERVICE_ACCEPT: u8 = 6;
const SSH_MSG_USERAUTH_REQUEST: u8 = 50;
const SSH_MSG_USERAUTH_BANNER: u8 = 53;
const SSH_MSG_GLOBAL_REQUEST: u8 = 80;
const SSH_MSG_REQUEST_FAILURE: u8 = 82;
const SSH_MSG_CHANNEL_OPEN: u8 = 90;
const SSH_MSG_CHANNEL_OPEN_CONFIRMATION: u8 = 91;
const SSH_MSG_CHANNEL_OPEN_FAILURE: u8 = 92;
const SSH_MSG_CHANNEL_WINDOW_ADJUST: u8 = 93;
const SSH_MSG_CHANNEL_DATA: u8 = 94;
const SSH_MSG_CHANNEL_EXTENDED_DATA: u8 = 95;
const SSH_MSG_CHANNEL_EOF: u8 = 96;
const SSH_MSG_CHANNEL_CLOSE: u8 = 97;
const SSH_MSG_CHANNEL_REQUEST: u8 = 98;
const SSH_MSG_CHANNEL_SUCCESS: u8 = 99;
const SSH_MSG_CHANNEL_FAILURE: u8 = 100;

use akuma_ssh_crypto::auth::{SSH_MSG_USERAUTH_FAILURE, SSH_MSG_USERAUTH_SUCCESS};

const LOCAL_CHANNEL: u32 = 0;
const INITIAL_WINDOW: u32 = 0x0010_0000; // 1 MiB — matches sshd's own confirmation
const MAX_PACKET: u32 = 0x4000; // 16 KiB
const WINDOW_ADJUST_THRESHOLD: u32 = 64 * 1024;
const IO_CHUNK: usize = 4096;
const MAX_STDIN_PENDING: usize = 64 * 1024;
const MAX_WIRE_QUEUED: usize = 64 * 1024;
const WRITE_IDLE_TIMEOUT_MS: u64 = 30_000;

/// Wall-clock ceiling for the whole handshake (version exchange + KEX + auth).
/// A peer that can't finish inside this window — stalled TCP on a lossy link,
/// a hung server, a tarpit — is dropped with a clear error instead of holding
/// the terminal open forever. Based on `uptime()` (monotonic), so it doesn't
/// drift with RTC changes.
const HANDSHAKE_TOTAL_TIMEOUT_MS: u64 = 120_000;
/// How long any single stretch of *silence* from the peer may last during the
/// handshake. Reset by every received byte, so a genuinely slow but live
/// server keeps making progress while a dead one is cut off quickly.
const HANDSHAKE_IDLE_TIMEOUT_MS: u64 = 30_000;

/// Client keepalive: a `keepalive@openssh.com` global request goes out after
/// this much inbound silence, and the connection is declared dead after
/// `DEFAULT_ALIVE_COUNT_MAX` consecutive probes with no reply. This is what
/// keeps NAT/firewall state and lossy wifi links from silently dropping an
/// idle interactive session, and what turns a dead connection into a clear
/// error instead of a hung terminal. Tunable at runtime via `SSH_ALIVE_INTERVAL`
/// (seconds, 0 = off) and `SSH_ALIVE_COUNT_MAX` — same names/units as
/// OpenSSH's `ServerAliveInterval` / `ServerAliveCountMax`.
use sshd::client_resilience::{DEFAULT_ALIVE_COUNT_MAX, DEFAULT_ALIVE_INTERVAL_MS};

/// How many times `connect()` is attempted before giving up. A single failed
/// connect on a flaky link is indistinguishable from "the wifi glitched for
/// 100 ms" — retry with a short backoff before punishing the user.
const CONNECT_ATTEMPTS: u32 = 3;

/// Auto-reconnect: after a lost session (any error once we've started
/// connecting), start over — fresh TCP, fresh KEX, fresh auth, fresh channel
/// — up to this many total attempts (the initial connection counts).
/// Enabled by default (`SSH_AUTO_RECONNECT=0` turns it off);
/// `SSH_RECONNECT_ATTEMPTS` overrides the count. The session itself does not
/// survive server-side, but for an interactive shell on a flapping link a
/// fresh prompt beats a dead terminal. A command (`exec`) is never sent twice: once it
/// was sent, a lost connection is an error, because it may have run or still be running. Delay between attempts grows linearly from
/// `RECONNECT_DELAY_BASE_MS`, capped at `RECONNECT_DELAY_CAP_MS`.
const DEFAULT_RECONNECT_ATTEMPTS: u64 = 10;
const RECONNECT_DELAY_BASE_MS: u64 = 2_000;
const RECONNECT_DELAY_CAP_MS: u64 = 30_000;

/// Raw mode flags (`akuma_tty::mode_flags`), duplicated locally the same
/// way `userspace/probes/termtest` does — libakuma doesn't re-export them.
mod mode_flags {
    pub const RAW_MODE_ENABLE: u64 = 0x01;
    pub const RAW_MODE_DISABLE: u64 = 0x02;
}

// ============================================================================
// Public entry points
// ============================================================================

pub struct ClientConfig {
    pub host: String,
    pub port: u16,
    pub username: String,
    pub identity: Option<String>,
    pub command: Option<String>,
    pub term: String,
    /// `-y` / `SSH_ACCEPT_NEW_HOSTKEY=1`: record a host key never seen before without asking.
    /// A CHANGED key is still refused.
    pub accept_new_hostkey: bool,
}

pub enum ClientError {
    Net(NetError),
    /// A transient failure: `run` reconnects.
    Msg(String),
    /// An answer, not a fault (host key declined or changed, authentication refused): retrying
    /// asks the same question again, so `run` returns it at once.
    Fatal(String),
}

impl From<NetError> for ClientError {
    fn from(e: NetError) -> Self {
        ClientError::Net(e)
    }
}

impl core::fmt::Display for ClientError {
    fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
        match self {
            ClientError::Net(e) => write!(f, "{} ({:?})", e.message, e.kind()),
            ClientError::Msg(m) | ClientError::Fatal(m) => write!(f, "{m}"),
        }
    }
}

/// Entry point: runs the session, auto-reconnecting on failure.
///
/// Every error out of `run_once` — connect refused mid-flap, handshake
/// timeout, keepalive-dead, reset mid-shell — is retried from a clean
/// slate (new TCP connection, new KEX, re-auth, new channel) up to
/// `DEFAULT_RECONNECT_ATTEMPTS` total attempts, with a linearly growing
/// delay between them, unless disabled via `SSH_AUTO_RECONNECT=0`. A clean
/// remote exit (`Ok`) never reconnects.
pub fn run(cfg: ClientConfig) -> Result<i32, ClientError> {
    let max_attempts = if env_u64("SSH_AUTO_RECONNECT").unwrap_or(1) != 0 {
        env_u64("SSH_RECONNECT_ATTEMPTS")
            .filter(|a| *a > 0)
            .unwrap_or(DEFAULT_RECONNECT_ATTEMPTS)
    } else {
        1
    };

    let mut attempt: u64 = 0;
    loop {
        attempt += 1;
        match run_once(&cfg) {
            Ok(code) => return Ok(code),
            Err(e) => {
                if matches!(e, ClientError::Fatal(_)) {
                    return Err(e);
                }
                if !sshd::client_resilience::should_retry(attempt, max_attempts) {
                    if max_attempts > 1 {
                        eprintln(&format!(
                            "[ssh] giving up after {attempt} attempts; last error: {e}"
                        ));
                    }
                    return Err(e);
                }
                let delay = sshd::client_resilience::reconnect_delay_ms(
                    attempt,
                    RECONNECT_DELAY_BASE_MS,
                    RECONNECT_DELAY_CAP_MS,
                );
                eprintln(&format!("[ssh] connection lost: {e}"));
                eprintln(&format!(
                    "[ssh] reconnecting in {delay}s (attempt {attempt}/{max_attempts})",
                    delay = delay / 1000,
                ));
                sleep_ms(delay);
            }
        }
    }
}

fn run_once(cfg: &ClientConfig) -> Result<i32, ClientError> {
    let ip = resolve_target(&cfg.host)?;
    let addr = format!("{}:{}", net::format_ip(ip), cfg.port);
    eprintln(&format!("[ssh] connecting to {addr}..."));
    let stream = connect_with_retry(&addr)?;
    let sock = stream.as_raw_fd();
    enable_nonblocking(sock, nonblocking_flags(sock)?)?;

    let mut conn = Connection {
        stream,
        rng: new_seeded_rng(),
        crypto: CryptoState::new(),
        rekey: Rekey::new(
            rekey_limit("SSH_REKEY_BYTES", REKEY_BYTES),
            rekey_limit("SSH_REKEY_SECONDS", REKEY_INTERVAL_MS / 1000) * 1000,
        ),
        server_version: Vec::new(),
        client_kexinit: Vec::new(),
        peer_exchange: None,
        next_incoming: None,
        session_id: None,
        host_key: None,
        input_buffer: Vec::new(),
        wire_out: VecDeque::new(),
        last_write_progress: 0,
        deferred_global_replies: 0,
        handshake_deadline: now_ms().saturating_add(HANDSHAKE_TOTAL_TIMEOUT_MS),
    };

    conn.queue_wire(CLIENT_VERSION)?;
    conn.server_version = read_version_line(&mut conn)?;
    conn.start_kex(now_ms())?;
    conn.recv_setup(true)?;
    let host_key = conn
        .host_key
        .as_ref()
        .expect("key exchange verified host signature");
    verify_initial_host(cfg, host_key)?;

    let mut svc = vec![SSH_MSG_SERVICE_REQUEST];
    write_string(&mut svc, b"ssh-userauth");
    conn.send_payload(&svc)?;
    let (msg_type, _) = conn.recv_packet()?;
    if msg_type != SSH_MSG_SERVICE_ACCEPT {
        return Err(ClientError::Msg(format!(
            "service request refused (message type {msg_type})"
        )));
    }

    let identity = keys::load_identity(cfg.identity.as_deref())
        .ok_or_else(|| ClientError::Msg(String::from("no usable SSH identity key available")))?;
    let session_id = conn
        .session_id
        .expect("initial exchange established session ID");
    authenticate(&mut conn, &session_id, &cfg.username, &identity)?;

    let mut open_payload = vec![SSH_MSG_CHANNEL_OPEN];
    write_string(&mut open_payload, b"session");
    write_u32(&mut open_payload, LOCAL_CHANNEL);
    write_u32(&mut open_payload, INITIAL_WINDOW);
    write_u32(&mut open_payload, MAX_PACKET);
    conn.send_payload(&open_payload)?;
    // OpenSSH sends unsolicited SSH_MSG_GLOBAL_REQUEST (e.g.
    // "hostkeys-00@openssh.com") right after auth succeeds, before replying
    // to our CHANNEL_OPEN — RFC 4254 permits global requests at any time
    // once the connection service is running. Swallow any of those here the
    // same way the interactive loop does further down, instead of treating
    // the first one as a protocol violation.
    let (msg_type, payload) = loop {
        let (msg_type, payload) = conn.recv_packet()?;
        if msg_type == SSH_MSG_GLOBAL_REQUEST {
            conn.reply_to_global(&payload)?;
            continue;
        }
        break (msg_type, payload);
    };
    let (remote_channel, mut send_window, send_max_packet) = match msg_type {
        SSH_MSG_CHANNEL_OPEN_CONFIRMATION => {
            let mut off = 0;
            let _recipient = read_u32(&payload, &mut off);
            let remote_channel = read_u32(&payload, &mut off).ok_or_else(|| {
                ClientError::Msg(String::from("malformed CHANNEL_OPEN_CONFIRMATION"))
            })?;
            let window = read_u32(&payload, &mut off).unwrap_or(0);
            let max_packet = read_u32(&payload, &mut off).unwrap_or(MAX_PACKET).max(1);
            (remote_channel, window, max_packet)
        }
        SSH_MSG_CHANNEL_OPEN_FAILURE => {
            return Err(ClientError::Msg(String::from(
                "server refused to open a session channel",
            )));
        }
        other => {
            return Err(ClientError::Msg(format!(
                "expected CHANNEL_OPEN_CONFIRMATION, got message type {other}"
            )));
        }
    };

    let want_pty = cfg.command.is_none();
    if want_pty {
        let (cols, rows) = get_local_winsize();
        let mut req = vec![SSH_MSG_CHANNEL_REQUEST];
        write_u32(&mut req, remote_channel);
        write_string(&mut req, b"pty-req");
        req.push(1); // want_reply
        write_string(&mut req, cfg.term.as_bytes());
        write_u32(&mut req, u32::from(cols));
        write_u32(&mut req, u32::from(rows));
        write_u32(&mut req, 0);
        write_u32(&mut req, 0);
        write_string(&mut req, b"");
        conn.send_payload(&req)?;
        expect_channel_reply(&mut conn, "pty-req", &mut send_window)?;
    }

    let mut req = vec![SSH_MSG_CHANNEL_REQUEST];
    write_u32(&mut req, remote_channel);
    if let Some(cmd) = &cfg.command {
        write_string(&mut req, b"exec");
        req.push(1);
        write_string(&mut req, cmd.as_bytes());
        conn.send_payload(&req)
            .and_then(|()| expect_channel_reply(&mut conn, "exec", &mut send_window))
            .map_err(command_lost)?;
    } else {
        write_string(&mut req, b"shell");
        req.push(1);
        conn.send_payload(&req)?;
        expect_channel_reply(&mut conn, "shell", &mut send_window)?;
    }

    let stdin_flags = nonblocking_flags(fd::STDIN)?;
    let stdout_flags = nonblocking_flags(fd::STDOUT)?;
    enable_nonblocking(fd::STDIN, stdin_flags)?;
    if let Err(error) = enable_nonblocking(fd::STDOUT, stdout_flags) {
        set_fd_status_flags(fd::STDIN, stdin_flags);
        return Err(error);
    }
    if want_pty {
        set_terminal_attributes(fd::STDIN as u64, 0, mode_flags::RAW_MODE_ENABLE);
    }
    let result = pump(
        &mut conn,
        &cfg.host,
        remote_channel,
        send_window,
        send_max_packet,
    );
    if want_pty {
        set_terminal_attributes(fd::STDIN as u64, 0, mode_flags::RAW_MODE_DISABLE);
    }
    set_fd_status_flags(fd::STDOUT, stdout_flags);
    set_fd_status_flags(fd::STDIN, stdin_flags);
    if want_pty { result } else { result.map_err(command_lost) }
}

/// The connection was lost after a command was sent. `Fatal`, so that `run` does not run it again.
fn command_lost(e: ClientError) -> ClientError {
    match e {
        ClientError::Fatal(_) => e,
        e => ClientError::Fatal(format!(
            "connection lost: {e}. The command may have run or still be running; it was not sent again."
        )),
    }
}

fn verify_initial_host(cfg: &ClientConfig, host_key: &VerifyingKey) -> Result<(), ClientError> {
    let host_spec = format!("{}:{}", cfg.host, cfg.port);
    match keys::lookup_known_host(&host_spec, host_key) {
        keys::HostKeyStatus::Known => {}
        keys::HostKeyStatus::Mismatch => {
            return Err(ClientError::Fatal(format!(
                "REMOTE HOST IDENTIFICATION HAS CHANGED for {host_spec}!\n\
                 Someone could be eavesdropping (man-in-the-middle attack), or the host key was legitimately regenerated.\n\
                 Fingerprint offered: {}\n\
                 Refusing to connect. Remove the old entry from {} first if this change is expected.",
                keys::fingerprint_sha256(host_key),
                keys::known_hosts_path()
            )));
        }
        keys::HostKeyStatus::New => {
            if cfg.accept_new_hostkey || env_u64("SSH_ACCEPT_NEW_HOSTKEY").is_some_and(|v| v != 0) {
                eprintln(&format!(
                    "Warning: permanently added '{host_spec}' (ED25519 {}) to the list of known hosts.",
                    keys::fingerprint_sha256(host_key)
                ));
            } else {
                eprintln(&format!(
                    "The authenticity of host '{host_spec}' can't be established."
                ));
                eprintln(&format!(
                    "ED25519 key fingerprint is {}.",
                    keys::fingerprint_sha256(host_key)
                ));
                if !prompt_yes_no("Are you sure you want to continue connecting (yes/no)? ") {
                    return Err(ClientError::Fatal(String::from(
                        "host key verification failed (not accepted)",
                    )));
                }
            }
            keys::add_known_host(&host_spec, host_key);
        }
    }

    Ok(())
}

struct DirectionKeys {
    cipher: Aes128Ctr,
    mac: [u8; MAC_KEY_SIZE],
}

impl DirectionKeys {
    fn derive(secret: &[u8], hash: &[u8; 32], session_id: &[u8; 32], iv_letter: u8) -> Self {
        use ctr::cipher::KeyIvInit;
        let iv = derive_key(secret, hash, iv_letter, session_id, AES_IV_SIZE);
        let key = derive_key(secret, hash, iv_letter + 2, session_id, AES_KEY_SIZE);
        let mac = derive_key(secret, hash, iv_letter + 4, session_id, MAC_KEY_SIZE);
        Self {
            cipher: Aes128Ctr::new(key.as_slice().into(), iv.as_slice().into()),
            mac: mac.as_slice().try_into().expect("fixed MAC key length"),
        }
    }
}

struct PeerExchange {
    init: Vec<u8>,
    secret: StaticSecret,
}

enum PacketRead {
    Packet(u8, Vec<u8>),
    Partial,
    Pending,
    Closed,
}

struct Connection {
    stream: TcpStream,
    rng: SimpleRng,
    crypto: CryptoState,
    rekey: Rekey,
    server_version: Vec<u8>,
    client_kexinit: Vec<u8>,
    peer_exchange: Option<PeerExchange>,
    next_incoming: Option<DirectionKeys>,
    session_id: Option<[u8; 32]>,
    host_key: Option<VerifyingKey>,
    input_buffer: Vec<u8>,
    wire_out: VecDeque<u8>,
    last_write_progress: u64,
    deferred_global_replies: usize,
    handshake_deadline: u64,
}

impl Connection {
    fn queue_wire(&mut self, bytes: &[u8]) -> Result<(), ClientError> {
        if bytes.len() > MAX_WIRE_QUEUED.saturating_sub(self.wire_out.len()) {
            return Err(ClientError::Msg(String::from(
                "SSH transport send queue full",
            )));
        }
        if self.wire_out.is_empty() {
            self.last_write_progress = now_ms();
        }
        self.wire_out.extend(bytes);
        Ok(())
    }

    fn send_payload(&mut self, payload: &[u8]) -> Result<(), ClientError> {
        let packet = if let Some(cipher) = self.crypto.encrypt_cipher.as_mut() {
            build_encrypted_packet(
                payload,
                cipher,
                &self.crypto.encrypt_mac_key,
                self.crypto.encrypt_seq,
                &mut self.rng,
            )
        } else {
            build_packet(payload)
        };
        self.queue_wire(&packet)?;
        self.crypto.encrypt_seq = self.crypto.encrypt_seq.wrapping_add(1);
        self.rekey.sent(packet.len());
        Ok(())
    }

    fn flush_wire(&mut self, now: u64) -> Result<bool, ClientError> {
        if self.wire_out.is_empty() {
            return Ok(false);
        }
        if now.saturating_sub(self.last_write_progress) >= WRITE_IDLE_TIMEOUT_MS {
            return Err(ClientError::Msg(String::from(
                "SSH transport write timed out",
            )));
        }
        let (front, _) = self.wire_out.as_slices();
        match self.stream.write(front) {
            Ok(0) => Err(protocol_error("SSH transport write made no progress")),
            Ok(n) => {
                self.wire_out.drain(..n);
                self.last_write_progress = now;
                Ok(true)
            }
            Err(e) if transient_io(&e) => Ok(false),
            Err(e) => Err(e.into()),
        }
    }

    fn try_take_packet(&mut self) -> Result<Option<(u8, Vec<u8>)>, ClientError> {
        let before = self.input_buffer.len();
        let outcome = if self.crypto.decrypt_cipher.is_some() {
            client_wire::take_encrypted_packet(&mut self.input_buffer, &mut self.crypto)
        } else {
            client_wire::take_unencrypted_packet(&mut self.input_buffer, &mut self.crypto)
        };
        match outcome {
            client_wire::TakePacket::Ready(msg_type, payload) => {
                self.rekey.received(before - self.input_buffer.len());
                Ok(Some((msg_type, payload)))
            }
            client_wire::TakePacket::Incomplete => Ok(None),
            client_wire::TakePacket::Malformed => Err(ClientError::Msg(String::from(
                "peer sent a malformed SSH packet",
            ))),
        }
    }

    fn poll_packet(&mut self) -> Result<PacketRead, ClientError> {
        if let Some((msg, payload)) = self.try_take_packet()? {
            return Ok(PacketRead::Packet(msg, payload));
        }
        let mut buf = [0; IO_CHUNK];
        match self.stream.read(&mut buf) {
            Ok(0) => Ok(PacketRead::Closed),
            Ok(n) => {
                self.input_buffer.extend_from_slice(&buf[..n]);
                Ok(match self.try_take_packet()? {
                    Some((msg, payload)) => PacketRead::Packet(msg, payload),
                    None => PacketRead::Partial,
                })
            }
            Err(e) if transient_io(&e) => Ok(PacketRead::Pending),
            Err(e) => Err(e.into()),
        }
    }

    fn start_kex(&mut self, now: u64) -> Result<(), ClientError> {
        self.rekey.start(now);
        // KEXINIT is retained for the exchange hash.
        let init = client_wire::build_kexinit(&mut self.rng, self.rekey.initial());
        self.send_payload(&init)?;
        self.client_kexinit = init;
        Ok(())
    }

    fn receive_kexinit(&mut self, payload: &[u8], now: u64) -> Result<(), ClientError> {
        let peer = client_wire::parse_peer_kexinit(payload)
            .ok_or_else(|| protocol_error("malformed KEXINIT"))?;
        for (list, want, label) in [
            (peer.kex, client_wire::KEX_ALGO, "key exchange"),
            (peer.host_key, client_wire::HOST_KEY_ALGO, "host key"),
            (
                peer.enc_c2s,
                client_wire::CIPHER_ALGO,
                "client-to-server cipher",
            ),
            (
                peer.enc_s2c,
                client_wire::CIPHER_ALGO,
                "server-to-client cipher",
            ),
            (peer.mac_c2s, client_wire::MAC_ALGO, "client-to-server MAC"),
            (peer.mac_s2c, client_wire::MAC_ALGO, "server-to-client MAC"),
            (
                peer.comp_c2s,
                client_wire::COMPRESS_ALGO,
                "client-to-server compression",
            ),
            (
                peer.comp_s2c,
                client_wire::COMPRESS_ALGO,
                "server-to-client compression",
            ),
        ] {
            require_algo(list, want, label)?;
        }

        if !self.rekey.active() {
            self.start_kex(now)?;
        }
        let strict = client_wire::namelist_has(peer.kex, client_wire::STRICT_SERVER);
        if !self.rekey.peer_init(
            strict,
            self.crypto.decrypt_seq.wrapping_sub(1),
            peer.discard_guess(),
        ) {
            return Err(protocol_error(
                "strict KEX: peer KEXINIT was not the first packet",
            ));
        }

        // The padding RNG cannot provide an ephemeral secret.
        let mut secret_bytes = [0; 32];
        if getrandom(&mut secret_bytes) != Ok(secret_bytes.len()) {
            return Err(protocol_error(
                "couldn't obtain secure random bytes for key exchange",
            ));
        }
        let secret = StaticSecret::from(secret_bytes);
        let mut ecdh = vec![SSH_MSG_KEX_ECDH_INIT];
        write_string(&mut ecdh, X25519PublicKey::from(&secret).as_bytes());
        self.send_payload(&ecdh)?;

        let mut init = vec![SSH_MSG_KEXINIT];
        init.extend_from_slice(payload);
        self.peer_exchange = Some(PeerExchange { init, secret });
        Ok(())
    }

    fn receive_kex_reply(&mut self, payload: &[u8]) -> Result<(), ClientError> {
        let peer = self
            .peer_exchange
            .take()
            .expect("KEXINIT established exchange");
        let mut off = 0;
        let host_blob = req_string(payload, &mut off, "KEX_ECDH_REPLY host key")?;
        let server_pub: [u8; 32] = req_string(payload, &mut off, "KEX_ECDH_REPLY server pubkey")?
            .try_into()
            .map_err(|_| protocol_error("server ephemeral key has the wrong length"))?;
        let sig_blob = req_string(payload, &mut off, "KEX_ECDH_REPLY signature")?;
        if off != payload.len() {
            return Err(protocol_error("trailing bytes in KEX_ECDH_REPLY"));
        }
        let host_key = parse_key_blob(host_blob)
            .ok_or_else(|| protocol_error("host key is not a valid ssh-ed25519 key"))?;
        let shared = peer
            .secret
            .diffie_hellman(&X25519PublicKey::from(server_pub));
        if !shared.was_contributory() {
            return Err(protocol_error("invalid server ephemeral key"));
        }
        let hash = client_wire::kex_exchange_hash(
            &CLIENT_VERSION[..CLIENT_VERSION.len() - 2],
            &self.server_version,
            &self.client_kexinit,
            &peer.init,
            host_blob,
            X25519PublicKey::from(&peer.secret).as_bytes(),
            &server_pub,
            shared.as_bytes(),
        );
        let signature = parse_signature_blob(sig_blob)
            .ok_or_else(|| protocol_error("malformed host key signature"))?;
        if host_key.verify_strict(&hash, &signature).is_err() {
            return Err(ClientError::Fatal(String::from(
                "host key signature verification failed",
            )));
        }
        if let Some(pinned) = &self.host_key {
            if pinned != &host_key {
                return Err(ClientError::Fatal(String::from(
                    "REMOTE HOST IDENTIFICATION HAS CHANGED during SSH rekey",
                )));
            }
        } else {
            self.host_key = Some(host_key);
        }
        self.check_kex_deadline(now_ms())?;
        let session_id = self.session_id.get_or_insert(hash);
        let outgoing = DirectionKeys::derive(shared.as_bytes(), &hash, session_id, b'A');
        self.next_incoming = Some(DirectionKeys::derive(
            shared.as_bytes(),
            &hash,
            session_id,
            b'B',
        ));

        // Frame NEWKEYS with the old keys. The ordered wire queue retains
        // every unsent suffix ahead of packets framed with the new keys.
        self.send_payload(&[SSH_MSG_NEWKEYS])?;
        self.crypto.encrypt_cipher = Some(outgoing.cipher);
        self.crypto.encrypt_mac_key = outgoing.mac;
        self.rekey.sent_newkeys(&mut self.crypto.encrypt_seq);
        Ok(())
    }

    /// Returns true for transport messages, which never reach the channel code.
    fn handle_transport(&mut self, msg: u8, payload: &[u8], now: u64) -> Result<bool, ClientError> {
        self.check_kex_deadline(now)?;
        match self.rekey.incoming(msg) {
            Incoming::Application => return Ok(false),
            Incoming::Ignore => {}
            Incoming::Init => self.receive_kexinit(payload, now)?,
            Incoming::Reply => self.receive_kex_reply(payload)?,
            Incoming::NewKeys => {
                if !payload.is_empty() {
                    return Err(protocol_error("malformed NEWKEYS"));
                }
                let keys = self
                    .next_incoming
                    .take()
                    .expect("KEX reply derived incoming keys");
                self.crypto.decrypt_cipher = Some(keys.cipher);
                self.crypto.decrypt_mac_key = keys.mac;
                self.rekey
                    .received_newkeys(now, &mut self.crypto.decrypt_seq);
            }
            Incoming::Disconnect => {
                let mut off = 4; // reason code
                let description = read_string(payload, &mut off).unwrap_or(b"no description");
                return Err(ClientError::Msg(format!(
                    "disconnected by peer: {}",
                    String::from_utf8_lossy(description),
                )));
            }
            Incoming::Unexpected => {
                return Err(ClientError::Msg(format!(
                    "unexpected SSH transport message {msg}"
                )));
            }
        }
        Ok(true)
    }

    fn check_kex_deadline(&self, now: u64) -> Result<(), ClientError> {
        if self.rekey.expired(now) {
            let exchange = if self.rekey.initial() {
                "key exchange"
            } else {
                "rekey"
            };
            return Err(ClientError::Msg(format!("SSH {exchange} timed out")));
        }
        Ok(())
    }

    fn reply_to_global(&mut self, payload: &[u8]) -> Result<(), ClientError> {
        let mut off = 0;
        if read_string(payload, &mut off).is_some() && payload.get(off).is_some_and(|&b| b != 0) {
            // Global requests sent before the peer saw our KEXINIT may
            // arrive during the exchange. Their replies must wait.
            if self.deferred_global_replies >= MAX_WIRE_QUEUED / 64 {
                return Err(protocol_error(
                    "too many pending SSH global request replies",
                ));
            }
            self.deferred_global_replies += 1;
        }
        Ok(())
    }

    fn send_global_reply(&mut self) -> Result<bool, ClientError> {
        if self.rekey.active() || self.deferred_global_replies == 0 || !self.wire_out.is_empty() {
            return Ok(false);
        }
        self.send_payload(&[SSH_MSG_REQUEST_FAILURE])?;
        self.deferred_global_replies -= 1;
        Ok(true)
    }

    /// Setup waits for one non-transport message. Rekey packets still use
    /// the same dispatcher as the interactive pump.
    fn recv_packet(&mut self) -> Result<(u8, Vec<u8>), ClientError> {
        Ok(self
            .recv_setup(false)?
            .expect("application packet requested"))
    }

    fn recv_setup(&mut self, initial_kex_only: bool) -> Result<Option<(u8, Vec<u8>)>, ClientError> {
        let mut last_activity = now_ms();
        loop {
            if initial_kex_only && !self.rekey.active() {
                return Ok(None);
            }
            let now = now_ms();
            self.check_handshake_deadline(now, last_activity)?;
            self.send_global_reply()?;
            self.flush_wire(now)?;
            match self.poll_packet()? {
                PacketRead::Packet(msg, payload) => {
                    if !self.handle_transport(msg, &payload, now)? {
                        return Ok(Some((msg, payload)));
                    }
                    last_activity = now_ms();
                }
                PacketRead::Partial => last_activity = now_ms(),
                PacketRead::Pending => wait_for_io(self, true, false, false),
                PacketRead::Closed => {
                    return Err(protocol_error("connection closed during SSH setup"));
                }
            }
        }
    }

    fn check_handshake_deadline(&self, now: u64, last_activity: u64) -> Result<(), ClientError> {
        self.check_kex_deadline(now)?;
        if now >= self.handshake_deadline {
            return Err(protocol_error("SSH handshake timed out"));
        }
        if now.saturating_sub(last_activity) >= HANDSHAKE_IDLE_TIMEOUT_MS {
            return Err(protocol_error("connection stalled during SSH handshake"));
        }
        Ok(())
    }
}

fn transient_io(err: &NetError) -> bool {
    matches!(
        err.kind(),
        NetErrorKind::WouldBlock | NetErrorKind::Interrupted | NetErrorKind::TimedOut
    )
}

fn protocol_error(message: &str) -> ClientError {
    ClientError::Msg(String::from(message))
}

fn nonblocking_flags(fd: i32) -> Result<u32, ClientError> {
    let flags = fd_status_flags(fd);
    if flags < 0 {
        return Err(ClientError::Fatal(format!(
            "ssh: reading fd {fd} flags failed (errno {})",
            -flags
        )));
    }
    Ok(flags as u32)
}

fn enable_nonblocking(fd: i32, flags: u32) -> Result<(), ClientError> {
    let result = set_fd_status_flags(fd, flags | open_flags::O_NONBLOCK);
    if result < 0 {
        return Err(ClientError::Fatal(format!(
            "ssh: setting fd {fd} nonblocking failed (errno {})",
            -result
        )));
    }
    Ok(())
}

// ============================================================================
// KEXINIT algorithm negotiation
//
// The actual byte-layout logic (`build_kexinit`, `parse_peer_kexinit`,
// `namelist_has`) lives in `sshd::client_wire`, which is host-tested.
// ============================================================================

fn require_algo(list: &[u8], want: &str, label: &str) -> Result<(), ClientError> {
    if client_wire::namelist_has(list, want) {
        Ok(())
    } else {
        Err(ClientError::Msg(format!(
            "server does not support {label} algorithm '{want}' \u{2014} this client only speaks \
             curve25519-sha256 / ssh-ed25519 / aes128-ctr / hmac-sha2-256"
        )))
    }
}

fn req_string<'a>(data: &'a [u8], off: &mut usize, what: &str) -> Result<&'a [u8], ClientError> {
    read_string(data, off).ok_or_else(|| ClientError::Msg(format!("malformed {what}")))
}

// ============================================================================
// Auth
// ============================================================================

fn authenticate(
    conn: &mut Connection,
    session_id: &[u8; 32],
    username: &str,
    identity: &SigningKey,
) -> Result<(), ClientError> {
    // Query with "none" first, like a real client, so a server that doesn't
    // offer publickey at all is reported clearly instead of us just trying
    // to sign against it and getting a generic failure back.
    let mut none_req = vec![SSH_MSG_USERAUTH_REQUEST];
    write_string(&mut none_req, username.as_bytes());
    write_string(&mut none_req, b"ssh-connection");
    write_string(&mut none_req, b"none");
    conn.send_payload(&none_req)?;

    loop {
        let (msg_type, payload) = conn.recv_packet()?;
        match msg_type {
            SSH_MSG_USERAUTH_SUCCESS => return Ok(()), // server accepts anyone (disable_key_verification-style)
            SSH_MSG_USERAUTH_FAILURE => {
                let mut off = 0;
                let methods = read_string(&payload, &mut off).unwrap_or(b"");
                let methods_str = core::str::from_utf8(methods).unwrap_or("");
                if !methods_str.split(',').any(|m| m == "publickey") {
                    return Err(ClientError::Msg(format!(
                        "server does not offer publickey authentication (offers: {methods_str})"
                    )));
                }
                break;
            }
            SSH_MSG_USERAUTH_BANNER => print_auth_banner(&payload),
            other => {
                return Err(ClientError::Msg(format!(
                    "unexpected reply to auth query (message type {other})"
                )));
            }
        }
    }

    let verifying_key = identity.verifying_key();
    let mut key_blob = Vec::new();
    write_string(&mut key_blob, b"ssh-ed25519");
    write_string(&mut key_blob, verifying_key.as_bytes());

    let signed_data = build_signed_data(
        session_id,
        username.as_bytes(),
        b"ssh-connection",
        b"ssh-ed25519",
        &key_blob,
    );
    let signature = identity.sign(&signed_data);
    let mut sig_blob = Vec::new();
    write_string(&mut sig_blob, b"ssh-ed25519");
    write_string(&mut sig_blob, signature.to_bytes().as_slice());

    let mut req = vec![SSH_MSG_USERAUTH_REQUEST];
    write_string(&mut req, username.as_bytes());
    write_string(&mut req, b"ssh-connection");
    write_string(&mut req, b"publickey");
    req.push(1); // has_signature = true
    write_string(&mut req, b"ssh-ed25519");
    write_string(&mut req, &key_blob);
    write_string(&mut req, &sig_blob);
    conn.send_payload(&req)?;

    loop {
        let (msg_type, payload) = conn.recv_packet()?;
        match msg_type {
            SSH_MSG_USERAUTH_SUCCESS => return Ok(()),
            SSH_MSG_USERAUTH_FAILURE => {
                let mut off = 0;
                let methods = read_string(&payload, &mut off).unwrap_or(b"");
                return Err(ClientError::Fatal(format!(
                    "publickey authentication failed for user '{username}' (server offers: {})",
                    core::str::from_utf8(methods).unwrap_or("")
                )));
            }
            SSH_MSG_USERAUTH_BANNER => print_auth_banner(&payload),
            other => {
                return Err(ClientError::Msg(format!(
                    "unexpected reply to publickey auth (message type {other})"
                )));
            }
        }
    }
}

/// `SSH_MSG_USERAUTH_BANNER` (RFC 4252 §5.4): a server may send this at any
/// point during authentication (a login-of-the-day / legal notice), and it
/// is *not* a reply to anything the client asked — a real client displays it
/// and keeps waiting for the actual auth response, exactly like `late.sh`
/// does on every connection.
fn print_auth_banner(payload: &[u8]) {
    let mut off = 0;
    if let Some(text) = read_string(payload, &mut off) {
        eprint(core::str::from_utf8(text).unwrap_or(""));
    }
}

/// Waits for the `CHANNEL_SUCCESS`/`CHANNEL_FAILURE` reply to a channel
/// request, discarding two kinds of message a real server can legitimately
/// interleave before that reply arrives: `SSH_MSG_GLOBAL_REQUEST` (RFC 4254
/// permits these at any time once the connection service is running — see
/// the matching comment at the `CHANNEL_OPEN` call site above) and
/// `SSH_MSG_CHANNEL_WINDOW_ADJUST` for our channel (the server growing our
/// send window before it's even replied to the request). The latter still
/// has to be applied to `send_window`, not just dropped, or the client
/// starts the interactive phase with a stale, too-small window.
fn expect_channel_reply(
    conn: &mut Connection,
    what: &str,
    send_window: &mut u32,
) -> Result<(), ClientError> {
    loop {
        let (msg_type, payload) = conn.recv_packet()?;
        match msg_type {
            SSH_MSG_CHANNEL_SUCCESS => return Ok(()),
            SSH_MSG_CHANNEL_FAILURE => {
                return Err(ClientError::Msg(format!(
                    "server rejected '{what}' request"
                )));
            }
            SSH_MSG_CHANNEL_WINDOW_ADJUST => update_send_window(&payload, send_window)?,
            SSH_MSG_GLOBAL_REQUEST => conn.reply_to_global(&payload)?,
            other => {
                return Err(ClientError::Msg(format!(
                    "expected a reply to '{what}', got message type {other}"
                )));
            }
        }
    }
}

// ============================================================================
// Interactive pump
// ============================================================================

/// Drive both directions without waiting inside a read, write or rekey.
fn pump(
    conn: &mut Connection,
    host: &str,
    remote_channel: u32,
    mut send_window: u32,
    send_max_packet: u32,
) -> Result<i32, ClientError> {
    let (alive_interval_ms, alive_count_max) = alive_config();
    let mut keepalive = Keepalive::new(alive_interval_ms, alive_count_max);
    let mut last_alive = now_ms();

    let mut stdin_pending = VecDeque::new();
    let mut stdout_pending = VecDeque::new();
    let mut local_input_done = false;
    let mut channel_eof_sent = false;
    let mut receive_window = INITIAL_WINDOW;
    let mut recv_credit = 0;
    let mut exit_code = None;
    let mut peer_close = false;
    let mut socket_eof = false;
    let mut close_sent = false;
    let mut exit_signal = None;

    loop {
        let now = now_ms();
        conn.check_kex_deadline(now)?;
        let mut did_io = false;
        if !socket_eof {
            did_io |= conn.flush_wire(now)?;
        }
        if !socket_eof && (!peer_close || conn.rekey.active()) {
            match conn.poll_packet()? {
                PacketRead::Packet(msg, payload) => {
                    did_io = true;
                    last_alive = now;
                    keepalive.on_packet();
                    if !conn.handle_transport(msg, &payload, now)? {
                        let mut off = 0;
                        let for_channel =
                            payload.get(..4) == Some(LOCAL_CHANNEL.to_be_bytes().as_slice());
                        match msg {
                            SSH_MSG_CHANNEL_DATA | SSH_MSG_CHANNEL_EXTENDED_DATA if for_channel => {
                                off += 4;
                                if msg == SSH_MSG_CHANNEL_EXTENDED_DATA {
                                    read_u32(&payload, &mut off).ok_or_else(|| {
                                        protocol_error("malformed CHANNEL_EXTENDED_DATA")
                                    })?;
                                }
                                let data = req_string(&payload, &mut off, "channel data")?;
                                if data.len() > receive_window as usize
                                    || data.len() > MAX_PACKET as usize
                                {
                                    return Err(protocol_error(
                                        "peer exceeded SSH channel receive limits",
                                    ));
                                }
                                receive_window -= data.len() as u32;
                                stdout_pending.extend(data);
                            }
                            SSH_MSG_CHANNEL_WINDOW_ADJUST => {
                                update_send_window(&payload, &mut send_window)?
                            }
                            SSH_MSG_CHANNEL_REQUEST if for_channel => {
                                off += 4;
                                let kind = req_string(&payload, &mut off, "channel request")?;
                                off += 1; // want_reply
                                match kind {
                                    b"exit-status" => {
                                        exit_code = read_u32(&payload, &mut off)
                                            .map(|code| (code & 0xff) as i32);
                                    }
                                    b"exit-signal" => {
                                        exit_signal = read_string(&payload, &mut off)
                                            .map(|name| String::from_utf8_lossy(name).into_owned());
                                        exit_code = Some(255);
                                    }
                                    _ => {}
                                }
                            }
                            SSH_MSG_GLOBAL_REQUEST => conn.reply_to_global(&payload)?,
                            SSH_MSG_CHANNEL_CLOSE if for_channel => peer_close = true,
                            _ => {}
                        }
                    }
                }
                PacketRead::Partial => did_io = true,
                PacketRead::Pending => {}
                PacketRead::Closed => {
                    socket_eof = true;
                    conn.wire_out.clear();
                }
            }
        }

        if !stdout_pending.is_empty() {
            let (front, _) = stdout_pending.as_slices();
            let n = write(fd::STDOUT, &front[..front.len().min(64 * 1024)]);
            match n {
                n if n > 0 => {
                    stdout_pending.drain(..n as usize);
                    recv_credit += n as u32;
                    did_io = true;
                }
                n if n < 0 && transient_io(&NetError::from_errno(-n as i32)) => {}
                _ => {
                    return Err(ClientError::Fatal(format!(
                        "ssh: stdout write failed ({n})"
                    )));
                }
            }
        }

        if socket_eof {
            if stdout_pending.is_empty() {
                return Err(protocol_error("SSH connection closed before channel close"));
            }
            if !did_io {
                wait_for_io(conn, false, false, true);
            }
            continue;
        }

        if !peer_close && !local_input_done && stdin_pending.len() < MAX_STDIN_PENDING {
            let mut buf = [0; IO_CHUNK];
            let room = buf.len().min(MAX_STDIN_PENDING - stdin_pending.len());
            match read(fd::STDIN, &mut buf[..room]) {
                n if n > 0 => {
                    stdin_pending.extend(&buf[..n as usize]);
                    did_io = true;
                }
                0 => local_input_done = true,
                n if transient_io(&NetError::from_errno(-n as i32)) => {}
                n => return Err(ClientError::Fatal(format!("ssh: stdin read failed ({n})"))),
            }
        }

        if !peer_close && conn.rekey.due(now) {
            conn.start_kex(now)?;
            did_io = true;
        }
        if !conn.rekey.active() {
            if peer_close {
                if !close_sent && conn.wire_out.is_empty() {
                    let mut close = vec![SSH_MSG_CHANNEL_CLOSE];
                    write_u32(&mut close, remote_channel);
                    conn.send_payload(&close)?;
                    close_sent = true;
                    did_io = true;
                } else if close_sent && conn.wire_out.is_empty() && stdout_pending.is_empty() {
                    if let Some(signal) = exit_signal {
                        eprintln(&format!(
                            "ssh: remote process terminated by signal {signal}"
                        ));
                    }
                    return Ok(exit_code.unwrap_or(255));
                }
            } else {
                if keepalive.due(now, last_alive) {
                    if keepalive.on_probe_sent() == ProbeOutcome::Dead {
                        return Err(ClientError::Msg(format!(
                            "Timeout, server {host} not responding.",
                        )));
                    }
                    let mut probe = vec![SSH_MSG_GLOBAL_REQUEST];
                    write_string(&mut probe, b"keepalive@openssh.com");
                    probe.push(1);
                    conn.send_payload(&probe)?;
                    last_alive = now;
                    did_io = true;
                }
                did_io |= conn.send_global_reply()?;
                if conn.wire_out.is_empty() {
                    if recv_credit >= WINDOW_ADJUST_THRESHOLD
                        || (receive_window == 0 && recv_credit > 0)
                    {
                        let mut adjust = vec![SSH_MSG_CHANNEL_WINDOW_ADJUST];
                        write_u32(&mut adjust, remote_channel);
                        write_u32(&mut adjust, recv_credit);
                        conn.send_payload(&adjust)?;
                        receive_window += recv_credit;
                        recv_credit = 0;
                        did_io = true;
                    } else if !stdin_pending.is_empty() && send_window > 0 {
                        let (front, _) = stdin_pending.as_slices();
                        let len = front
                            .len()
                            .min(send_max_packet.min(MAX_PACKET).min(send_window) as usize);
                        let mut payload = vec![SSH_MSG_CHANNEL_DATA];
                        write_u32(&mut payload, remote_channel);
                        write_string(&mut payload, &front[..len]);
                        conn.send_payload(&payload)?;
                        stdin_pending.drain(..len);
                        send_window -= len as u32;
                        did_io = true;
                    } else if local_input_done && stdin_pending.is_empty() && !channel_eof_sent {
                        let mut eof = vec![SSH_MSG_CHANNEL_EOF];
                        write_u32(&mut eof, remote_channel);
                        conn.send_payload(&eof)?;
                        channel_eof_sent = true;
                        did_io = true;
                    }
                }
            }
        }

        if !did_io {
            wait_for_io(
                conn,
                !peer_close || conn.rekey.active(),
                !peer_close && !local_input_done && stdin_pending.len() < MAX_STDIN_PENDING,
                !stdout_pending.is_empty(),
            );
        }
    }
}

fn update_send_window(payload: &[u8], window: &mut u32) -> Result<(), ClientError> {
    let mut off = 0;
    if read_u32(payload, &mut off) == Some(LOCAL_CHANNEL) {
        let add =
            read_u32(payload, &mut off).ok_or_else(|| protocol_error("malformed WINDOW_ADJUST"))?;
        *window = window
            .checked_add(add)
            .ok_or_else(|| protocol_error("SSH channel window overflow"))?;
    }
    Ok(())
}

/// Level-triggered readiness plus a finite wait for timers and retryable errors.
fn wait_for_io(conn: &Connection, socket_read: bool, stdin: bool, stdout: bool) {
    let socket_write = !conn.wire_out.is_empty();
    let mut fds = [
        PollFd {
            fd: if socket_read || socket_write {
                conn.stream.as_raw_fd()
            } else {
                -1
            },
            events: (if socket_read { POLLIN } else { 0 })
                | (if socket_write { POLLOUT } else { 0 }),
            revents: 0,
        },
        PollFd {
            fd: if stdin { fd::STDIN } else { -1 },
            events: POLLIN,
            revents: 0,
        },
        PollFd {
            fd: if stdout { fd::STDOUT } else { -1 },
            events: POLLOUT,
            revents: 0,
        },
    ];
    if poll(&mut fds, IDLE_POLL_MS) < 0 {
        sleep_ms(10);
    }
}

const IDLE_POLL_MS: i32 = 250;

// ============================================================================
// Small local helpers
// ============================================================================

/// Monotonic milliseconds since boot. `libakuma::uptime()` is µs; all the
/// deadline/keepalive logic keys off this rather than `time()` because
/// monotonic time can't jump when the RTC changes.
fn now_ms() -> u64 {
    let mut ts = Timespec::default();
    if clock_gettime(CLOCK_BOOTTIME, &mut ts) == 0 {
        ts.tv_sec as u64 * 1000 + ts.tv_nsec as u64 / 1_000_000
    } else {
        uptime() / 1000
    }
}

fn rekey_limit(name: &str, default: u64) -> u64 {
    env_u64(name)
        .filter(|&value| value > 0)
        .unwrap_or(default)
        .min(default)
}

fn env_u64(name: &str) -> Option<u64> {
    libakuma::env(name)?.parse::<u64>().ok()
}

/// `(keepalive interval ms, give-up-after-missed-probes)` — runtime-tunable
/// via `SSH_ALIVE_INTERVAL` (seconds, 0 = keepalive disabled) and
/// `SSH_ALIVE_COUNT_MAX`, falling back to the `DEFAULT_ALIVE_*` constants.
/// Interval 0 means the caller should skip keepalive entirely.
fn alive_config() -> (u64, u32) {
    let interval_ms = env_u64("SSH_ALIVE_INTERVAL")
        .map(|s| s.saturating_mul(1000))
        .unwrap_or(DEFAULT_ALIVE_INTERVAL_MS);
    let count_max = env_u64("SSH_ALIVE_COUNT_MAX")
        .map(|c| c.min(u32::MAX as u64) as u32)
        .unwrap_or(DEFAULT_ALIVE_COUNT_MAX);
    (interval_ms, count_max)
}

/// `TcpStream::connect` with retries and a short linear backoff: on a lossy
/// link a single dropped SYN shouldn't end the session before it starts.
/// The kernel's `connect()` blocks internally (SYN retransmits included), so
/// each attempt here already carries the kernel's own timeout; this layers
/// whole-attempt retries on top for the "attempt itself failed fast" case.
fn connect_with_retry(addr: &str) -> Result<TcpStream, ClientError> {
    let mut last_err: Option<NetError> = None;
    for attempt in 1..=CONNECT_ATTEMPTS {
        match TcpStream::connect(addr) {
            Ok(stream) => return Ok(stream),
            Err(e) => {
                if attempt < CONNECT_ATTEMPTS {
                    eprintln(&format!(
                        "[ssh] connect attempt {attempt} failed ({}) — retrying",
                        e.message
                    ));
                    sleep_ms(500 * u64::from(attempt));
                }
                last_err = Some(e);
            }
        }
    }
    Err(ClientError::Net(last_err.unwrap()))
}

fn resolve_target(host: &str) -> Result<[u8; 4], ClientError> {
    if let Some(ip) = SocketAddrV4::parse_ip(host) {
        return Ok(ip);
    }
    resolve_host(host)
        .map_err(|errno| ClientError::Msg(format!("cannot resolve host '{host}' (errno {errno})")))
}

fn read_version_line(conn: &mut Connection) -> Result<Vec<u8>, ClientError> {
    const MAX_BANNER_LINES: u32 = 100;
    let mut banner_lines = 0u32;
    let mut line: Vec<u8> = Vec::new();
    let mut last_activity = now_ms();
    loop {
        let now = now_ms();
        conn.check_handshake_deadline(now, last_activity)?;
        conn.flush_wire(now)?;
        // Drain what we already have before touching the socket: a server
        // that pipelines its banner/version line (or its version line and
        // first packet) into one write leaves bytes in `input_buffer`, and
        // they must survive into `recv_packet` — consume only up to the
        // first newline here.
        while !conn.input_buffer.is_empty() {
            let b = conn.input_buffer.remove(0);
            if b == b'\n' {
                let mut l = core::mem::take(&mut line);
                if l.last() == Some(&b'\r') {
                    l.pop();
                }
                if l.starts_with(b"SSH-") {
                    return Ok(l);
                }
                banner_lines += 1;
                if banner_lines > MAX_BANNER_LINES {
                    return Err(ClientError::Msg(String::from(
                        "too many lines before the SSH version string \u{2014} giving up",
                    )));
                }
                // RFC 4253 §4.2: a server may send other lines (e.g. a
                // banner) before its version line — print and keep reading.
                eprintln(&String::from_utf8_lossy(&l));
            } else {
                line.push(b);
                if line.len() > 1024 {
                    return Err(ClientError::Msg(String::from("version line too long")));
                }
            }
        }
        let mut buf = [0u8; 4096];
        match conn.stream.read(&mut buf) {
            Ok(0) => {
                return Err(ClientError::Msg(String::from(
                    "connection closed during version exchange",
                )));
            }
            Ok(n) => {
                conn.input_buffer.extend_from_slice(&buf[..n]);
                last_activity = now_ms();
            }
            Err(e) if transient_io(&e) => wait_for_io(conn, true, false, false),
            Err(e) => return Err(ClientError::from(e)),
        }
    }
}

/// Read a yes/no answer from stdin.
///
/// # `\r` is a line terminator here, and that is the whole of a real bug
///
/// This loop used to break **only** on `\n` and explicitly *discard* `\r`, and
/// the effect was that the TOFU prompt hung forever for every interactive user
/// — typing `yes` and pressing Enter did nothing at all, which reads as a dead
/// terminal rather than as a prompt waiting for a terminator it will never get.
///
/// A terminal in **raw mode sends CR for Enter**, and nothing on the path from
/// an ssh session to this process converts it:
///
/// - On the **serial console** stdin is a `FileDescriptor::Stdin` and the
///   kernel's `read_console` runs the line discipline, whose `map_cr_to_nl`
///   turns Enter into `\n`. So the console always worked, which is what made
///   this look like it worked everywhere.
/// - Over an **ssh session** stdin is a *pipe*. There is no line discipline on
///   a pipe on either kernel, so the `\r` arrived as a `\r`, was thrown away
///   by the old `!= b'\r'` guard, and the loop kept waiting for an `\n` that
///   the terminal was never going to send.
///
/// It also explains why `vi` over the same session was fine while this was not:
/// `vi` reads raw keys and interprets them itself; this wanted one specific
/// byte.
///
/// A CRLF pair leaves its `\n` unread, which the shell then sees as an empty
/// command line — one spurious prompt, and cheaper than a non-blocking peek to
/// consume it.
///
/// # The echo is not decoration
///
/// Nothing else echoes here. Real `ssh` relies on the local tty having `ECHO`
/// set, but an interactive session reaches this process as a raw pipe with the
/// *user's own* terminal in raw mode, so without echoing here the operator
/// types blind and cannot tell a working prompt from a wedged one — which is
/// exactly how the bug above was reported. Backspace is deliberately not
/// handled: the answers are three characters long and a wrong one is safe (it
/// declines).
fn prompt_yes_no(prompt: &str) -> bool {
    eprint(prompt);
    let mut line = Vec::new();
    loop {
        let mut byte = [0u8; 1];
        let n = read(fd::STDIN, &mut byte);
        if n <= 0 {
            return false; // EOF or error on the prompt: fail safe, don't trust the host
        }
        // Either terminator ends the answer. See the header: raw-mode Enter is
        // `\r`, cooked-mode Enter is `\n`, and this prompt is reached both ways.
        if byte[0] == b'\n' || byte[0] == b'\r' {
            eprint("\r\n");
            break;
        }
        if line.len() < 16 {
            line.push(byte[0]);
            // Echo the character, so the operator can see what they typed.
            eprint(core::str::from_utf8(&byte).unwrap_or(""));
        }
    }
    let answer = core::str::from_utf8(&line)
        .unwrap_or("")
        .trim()
        .to_lowercase();
    answer == "yes" || answer == "y"
}

fn get_local_winsize() -> (u16, u16) {
    const TIOCGWINSZ: u64 = 0x5413;
    let mut winsz: [u16; 4] = [0; 4]; // ws_row, ws_col, ws_xpixel, ws_ypixel
    let ret = syscall(
        syscall::IOCTL,
        fd::STDIN as u64,
        TIOCGWINSZ,
        winsz.as_mut_ptr() as u64,
        0,
        0,
        0,
    );
    if (ret as i64) < 0 || winsz[1] == 0 {
        return (80, 24);
    }
    (winsz[1], winsz[0]) // (cols, rows)
}
