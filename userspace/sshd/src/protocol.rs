//! SSH-2 Protocol Implementation (Userspace)

use alloc::format;
use alloc::string::String;
use alloc::vec;
use alloc::vec::Vec;
use core::convert::TryInto;
use core::future::poll_fn;
use core::task::{Context, Poll};

use ed25519_dalek::{SigningKey, Signer};
use hmac::Mac;
use sha2::{Digest, Sha256};
use x25519_dalek::PublicKey as X25519PublicKey;

use super::auth::{self, AuthResult};
use super::config::SshdConfig;
use super::crypto::{
    AES_IV_SIZE, AES_KEY_SIZE, Aes128Ctr, CryptoState, HmacSha256, MAC_KEY_SIZE, MAC_SIZE,
    SimpleRng, build_encrypted_packet, build_packet, derive_key, read_string, read_u32,
    write_namelist, write_string, write_u32,
};
use super::keys;
// Channel-message byte layout lives in the crate's lib target so it can be
// unit-tested on the host — see `wire.rs`.
use sshd::session_policy::{self, SessionWatch};
use sshd::transport::{self, Phase, PacketError};
use sshd::wire;
use crate::SshStream;
use libakuma::*;
use libakuma::net::Error as NetError;
use libakuma::net::ErrorKind as NetErrorKind;

// ============================================================================
// SSH Constants
// ============================================================================

const SSH_VERSION: &[u8] = b"SSH-2.0-Akuma_0.1\r\n";

const SSH_MSG_DISCONNECT: u8 = 1;
const SSH_MSG_SERVICE_REQUEST: u8 = 5;
const SSH_MSG_SERVICE_ACCEPT: u8 = 6;
const SSH_MSG_KEXINIT: u8 = 20;
const SSH_MSG_NEWKEYS: u8 = 21;
const SSH_MSG_KEX_ECDH_INIT: u8 = 30;
const SSH_MSG_KEX_ECDH_REPLY: u8 = 31;
const SSH_MSG_USERAUTH_REQUEST: u8 = 50;
const SSH_MSG_GLOBAL_REQUEST: u8 = 80;
const SSH_MSG_REQUEST_FAILURE: u8 = 82;
const SSH_MSG_CHANNEL_OPEN: u8 = 90;
const SSH_MSG_CHANNEL_OPEN_CONFIRMATION: u8 = 91;
const SSH_MSG_CHANNEL_OPEN_FAILURE: u8 = 92;
const SSH_MSG_CHANNEL_WINDOW_ADJUST: u8 = 93;
const SSH_MSG_CHANNEL_DATA: u8 = 94;
const SSH_MSG_CHANNEL_EOF: u8 = 96;
const SSH_MSG_CHANNEL_CLOSE: u8 = 97;
const SSH_MSG_CHANNEL_REQUEST: u8 = 98;
const SSH_MSG_CHANNEL_SUCCESS: u8 = 99;
const SSH_MSG_CHANNEL_FAILURE: u8 = 100;

const KEX_ALGO: &str = "curve25519-sha256";
const HOST_KEY_ALGO: &str = "ssh-ed25519";
const CIPHER_ALGO: &str = "aes128-ctr";
const MAC_ALGO: &str = "hmac-sha2-256";
const COMPRESS_ALGO: &str = "none";

// ============================================================================
// SSH Session
// ============================================================================

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum SshState {
    AwaitingVersion,
    AwaitingKexInit,
    AwaitingKexEcdhInit,
    AwaitingNewKeys,
    AwaitingServiceRequest,
    AwaitingUserAuth,
    Authenticated,
}

impl SshState {
    /// The same state in `sshd::transport`'s vocabulary, where the rule for
    /// which message may arrive when is host-tested.
    const fn phase(self) -> Phase {
        match self {
            Self::AwaitingVersion => Phase::Version,
            Self::AwaitingKexInit => Phase::KexInit,
            Self::AwaitingKexEcdhInit => Phase::KexEcdhInit,
            Self::AwaitingNewKeys => Phase::NewKeys,
            Self::AwaitingServiceRequest => Phase::ServiceRequest,
            Self::AwaitingUserAuth => Phase::UserAuth,
            Self::Authenticated => Phase::Authenticated,
        }
    }
}

struct SshSession {
    state: SshState,
    rng: SimpleRng,
    client_version: Vec<u8>,
    server_version: Vec<u8>,
    client_kexinit: Vec<u8>,
    server_kexinit: Vec<u8>,
    session_id: [u8; 32],
    host_key: Option<SigningKey>,
    crypto: CryptoState,
    input_buffer: Vec<u8>,
    channel_open: bool,
    client_channel: u32,
    /// Bytes the client will still accept on the channel (RFC 4254 §5.2): set
    /// from its `CHANNEL_OPEN`'s initial window, grown by its
    /// `WINDOW_ADJUST`s, spent by every `CHANNEL_DATA` we send. The bridge
    /// reads the child's stdout only as far as this allows. It used to be
    /// ignored, so a client that drained slowly (`ssh host cmd | slow`) was
    /// sent past its window and OpenSSH dropped the excess with
    /// `channel 0: rcvd too much data`.
    remote_window: u32,
    config: SshdConfig,
    /// PTY dimensions from the client's `pty-req` (columns / rows). Applied to
    /// the spawned login shell via `TIOCSWINSZ` after `spawn_pty` — without
    /// this, full-screen apps (vi, less) read 80x24 from `TIOCGWINSZ` and
    /// ignore the real terminal size. Defaults to 80x24.
    term_width: u32,
    term_height: u32,
    /// The client's terminal type, from the same `pty-req`'s first field —
    /// `xterm-256color` for a default OpenSSH client. Handed to the session's
    /// child as `TERM`.
    ///
    /// It was read only to advance the parse offset and discarded until
    /// `docs/archive/AMD64_SSH_TERM_SIZE_NOT_PASSED.md` break 6, so no kernel
    /// here ever learned the client's terminal type and every program under a
    /// session ran with `TERM` empty — which is what makes `less`, `vi` and
    /// coloured `ls` fall back to their dumbest mode.
    ///
    /// **Client-controlled**, so it is filtered before it becomes an
    /// environment variable: see `wire::sanitize_term`.
    term_type: String,
    /// Whether the client asked for a pty (`ssh -t`/`-tt`, i.e. a `pty-req`
    /// ahead of its `shell` or `exec` request).
    ///
    /// Tracked because the `exec` path needs it: `ssh -tt host 'cmd'` sends
    /// `pty-req` and then `exec`, and that path spawned a plain pipe with no
    /// size and no `TERM` — so a command run that way saw 80x24 however the
    /// window was set, which is exactly what the documented reproduction of
    /// this bug measures. A client that sends no `pty-req` still gets a pipe,
    /// which is what `ssh host 'cmd' < file` depends on.
    pty_requested: bool,
    /// Session-lifetime watch: the stamps behind the pre-auth grace timer and
    /// the established-session idle timer (`sshd::session_policy`). This is
    /// the state the 2026-10-15 boot-120 lockout turned on its head: ~24
    /// half-open sessions — clients whose TCP died mid-key-exchange — each
    /// held a slot that no transition in the lifecycle ever retired. The
    /// watch adds three fields (two stamps and a probe bit) to this struct
    /// and nothing else: no allocation, per the 4 MB-image sizing rule.
    watch: SessionWatch,
}

impl SshSession {
    fn new(config: SshdConfig) -> Self {
        Self {
            state: SshState::AwaitingVersion,
            rng: super::crypto::new_padding_rng(),
            client_version: Vec::new(),
            server_version: SSH_VERSION[..SSH_VERSION.len() - 2].to_vec(),
            client_kexinit: Vec::new(),
            server_kexinit: Vec::new(),
            session_id: [0u8; 32],
            host_key: keys::get_host_key(),
            crypto: CryptoState::new(),
            input_buffer: Vec::new(),
            channel_open: false,
            client_channel: 0,
            remote_window: 0,
            config,
            term_width: 80,
            term_height: 24,
            term_type: String::new(),
            pty_requested: false,
            // The clock starts at accept, not at the first byte: a client
            // that connects and sends nothing is precisely the leak shape
            // (`wifi-ssh.py` retries dying mid-kex on boot 120).
            watch: SessionWatch::new(now_ms()),
        }
    }
}

// ============================================================================
// Session Lifetime (grace + idle watch)
// ============================================================================

/// Monotonic milliseconds since boot. `libakuma::uptime()` is µs; every
/// session-lifetime stamp is ms — the client (`client/protocol.rs`
/// `now_ms`) normalizes the same value the same way, so the two ends'
/// constants stay comparable when reading logs side by side.
fn now_ms() -> u64 {
    uptime() / 1000
}

/// The lifetime decision this tick produced for a session.
///
/// Pure decisions live in `sshd::session_policy` (host-tested); this enum is
/// the one place the daemon turns a decision into an effect. Composed fresh
/// by [`lifetime_check`] at every suspend point — the read path (every
/// executor tick while a session waits on its socket), the write path (while
/// a packet drains), and the bridge loop.
enum Lifetime {
    /// Carry on as before.
    CarryOn,
    /// Pre-auth and past the grace deadline: tear down.
    GraceExpired,
    /// Established, silent past the idle window, no probe outstanding:
    /// send one.
    SendIdleProbe,
    /// Established and silent past the idle window *plus* the unanswered
    /// probe grace: tear down.
    IdleDead,
}

/// Which lifetime decision applies to `session` right now?
///
/// Pre-auth sessions are grace-managed only (a mid-kex client gets no probe:
/// its replies would be unencrypted protocol gibberish to the idle watch's
/// purposes, and the grace already bounds it); authenticated sessions are
/// idle-managed only (the grace stops applying the instant auth succeeds).
/// `idle_dead` is evaluated before `idle_probe_due` so a session that
/// crossed both in one tick dies instead of sending one more probe.
fn lifetime_check(session: &SshSession, now: u64) -> Lifetime {
    let authenticated = matches!(session.state, SshState::Authenticated);
    // Config is in whole seconds (the units `sshd.conf` and the CLI speak);
    // the policy works in ms. `saturating_mul` so a huge config value wraps
    // to "very late" instead of "already expired".
    let grace_ms = session.config.login_grace_secs.saturating_mul(1_000);
    let idle_ms = session.config.idle_timeout_secs.saturating_mul(1_000);

    if session_policy::grace_expired(authenticated, session.watch.connected_ms, now, grace_ms) {
        return Lifetime::GraceExpired;
    }
    if !authenticated {
        return Lifetime::CarryOn;
    }
    if session_policy::idle_dead(
        session.watch.last_activity_ms,
        now,
        idle_ms,
        session_policy::DEFAULT_IDLE_PROBE_GRACE_MS,
    ) {
        return Lifetime::IdleDead;
    }
    if session_policy::idle_probe_due(
        session.watch.last_activity_ms,
        now,
        idle_ms,
        session.watch.probe_outstanding,
    ) {
        return Lifetime::SendIdleProbe;
    }
    Lifetime::CarryOn
}

fn lifetime_expired_error(message: &'static str) -> NetError {
    NetError::new(NetErrorKind::TimedOut, message)
}

/// Send the client-alive probe for a session gone quiet
/// (`Lifetime::SendIdleProbe`).
///
/// A global request with `want_reply` — any RFC 4254 §4 client answers an
/// unrecognized one with `REQUEST_FAILURE`, and *that reply* is the inbound
/// byte [`SessionWatch::note_activity`] needs to prove the peer is alive.
/// Failures are logged, not propagated: the very next lifetime check reaps
/// the session if the probe could not go out, so an error here never needs
/// to race the reaper.
async fn send_idle_probe(stream: &mut SshStream, session: &mut SshSession) {
    // No console line per probe: with a 30 s interval every quiet session would
    // print one every half minute. A failed send is still logged below, and a
    // teardown names itself.
    session.watch.note_probe_sent();
    let payload = wire::global_request_payload(b"keepalive@openssh.com");
    if let Err(e) = send_packet(stream, &payload, session).await {
        eprintln(&format!("[SSH] idle: probe send failed: {:?}", e));
    }
}

/// One step of a lifetime-aware socket read.
enum ReadStep {
    /// `n` fresh bytes (inbound activity has already been noted).
    Bytes(usize),
    /// The peer closed its side (`read` returned 0).
    PeerClosed,
    /// Nothing to read yet, and the idle watch wants a probe out first.
    ProbeDue,
}

/// One poll of the socket read, with the lifetime check ahead of it.
///
/// The check runs on *every* poll — including ticks where data is waiting —
/// because the grace deadline is a property of time-since-accept, not of
/// silence: a pre-auth client dribbling KEX garbage for minutes must still
/// hit `LoginGraceTime`. Cost is one `uptime()` syscall per executor tick
/// per idle session (~1 kHz at the 1 ms tick); against `syscalls-glue`'s
/// counter read that is noise, and it is what makes the timers fire even
/// though every read below suspends on `WouldBlock` rather than returning.
fn poll_read_with_lifetime(
    stream: &mut SshStream,
    session: &mut SshSession,
    buf: &mut [u8],
    cx: &mut Context<'_>,
) -> Poll<Result<ReadStep, NetError>> {
    match lifetime_check(session, now_ms()) {
        Lifetime::GraceExpired => {
            return Poll::Ready(Err(lifetime_expired_error(
                "login grace expired (no auth within the window)",
            )));
        }
        Lifetime::IdleDead => {
            return Poll::Ready(Err(lifetime_expired_error(
                "idle timeout (silence outlasted the client-alive probe)",
            )));
        }
        Lifetime::SendIdleProbe => return Poll::Ready(Ok(ReadStep::ProbeDue)),
        Lifetime::CarryOn => {}
    }
    match stream.poll_read(cx, buf) {
        Poll::Ready(Ok(0)) => Poll::Ready(Ok(ReadStep::PeerClosed)),
        Poll::Ready(Ok(n)) => {
            session.watch.note_activity(now_ms());
            Poll::Ready(Ok(ReadStep::Bytes(n)))
        }
        Poll::Ready(Err(e)) => Poll::Ready(Err(e)),
        Poll::Pending => Poll::Pending,
    }
}

/// Await one lifetime-aware read step. Suspends like `SshStream::read`, but
/// the suspension is re-entered every executor tick, so the lifetime check
/// above keeps running while the session waits.
async fn read_with_lifetime(
    stream: &mut SshStream,
    session: &mut SshSession,
    buf: &mut [u8],
) -> Result<ReadStep, NetError> {
    poll_fn(|cx| poll_read_with_lifetime(stream, session, buf, cx)).await
}

/// `write_all`, with the lifetime check before every chunk.
///
/// `embedded_io_async`'s `write_all` alone would be the hole the timers can't
/// see: a write to a peer that stopped ACKing suspends in `Poll::Pending`
/// once the send buffer fills, and a future suspended there never reaches
/// any loop-level check. Checking ahead of each chunk means the session
/// errors out at the next tick instead of parking for the lifetime of the
/// leaked slot — the exact shape that pinned boot 120's `/bin/cat` channel
/// open, one layer up from the cap.
async fn write_all_with_lifetime(
    stream: &mut SshStream,
    session: &mut SshSession,
    mut buf: &[u8],
) -> Result<(), NetError> {
    while !buf.is_empty() {
        match lifetime_check(session, now_ms()) {
            Lifetime::GraceExpired => {
                return Err(lifetime_expired_error(
                    "login grace expired (no auth within the window)",
                ));
            }
            Lifetime::IdleDead => {
                return Err(lifetime_expired_error(
                    "idle timeout (silence outlasted the client-alive probe)",
                ));
            }
            // A probe is never sent from inside a write; the loop-level code
            // owns that effect.
            Lifetime::SendIdleProbe | Lifetime::CarryOn => {}
        }
        let n = poll_fn(|cx| stream.poll_write(cx, buf)).await?;
        if n == 0 {
            return Err(NetError::new(
                NetErrorKind::WriteZero,
                "socket write made no progress",
            ));
        }
        buf = &buf[n..];
    }
    Ok(())
}

// ============================================================================
// Shell Handling
// ============================================================================

/// One-shot `ssh host <cmd>` (SSH `exec` channel request, as opposed to an
/// interactive `shell` request). Spawns the configured shell with `-c <cmd>`
/// and pumps it through the same `bridge_process` used for interactive
/// sessions, so exit-on-child-exit / stdin-forwarding / stdout-draining
/// behave identically. If the configured shell can't be spawned at all,
/// [`try_emergency_shell`] retries against the built-in `paws` (see
/// `emergency-paws` in `Cargo.toml`); only if that also fails does the
/// session end with an error message ([`fail_spawn`]).
/// The environment a session's child is spawned with, as `KEY=VALUE` strings.
///
/// `TERM` only for a client that asked for a pty — the same rule OpenSSH
/// follows, and for the same reason: `TERM` describes a terminal, and a child
/// whose stdout is a pipe does not have one.
///
/// `HOME`/`USER`/`LOGNAME` always, as OpenSSH sets them from the passwd entry.
/// Every session here is root. Leaving them to "the shell's default" left
/// `HOME` unset (busybox ash invents none), and with no `/etc/passwd` on the
/// box nothing could recover it: Claude Code (Bun) died at start with
/// `ENOENT: uv_os_homedir` (2026-10-17).
///
/// Returned owned because the strings must outlive the `spawn` call that
/// borrows them.
fn session_env(session: &SshSession) -> Vec<String> {
    let mut env = Vec::new();
    env.push(String::from("HOME=/root"));
    env.push(String::from("USER=root"));
    env.push(String::from("LOGNAME=root"));
    // PATH always, as OpenSSH sets it (Alpine's `/etc/profile` value). busybox
    // ash searches a built-in default but does not export it, so without this
    // every program the session runs saw no PATH at all: gcc could not find
    // its own directory (libiberty's `make_relative_prefix` searches
    // `getenv("PATH")`), fell back to the relative prefix `../`, and
    // `posix_spawnp("cc1")` failed with ENOENT (2026-11-03).
    env.push(String::from("PATH=/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin"));
    if session.pty_requested && !session.term_type.is_empty() {
        env.push(format!("TERM={}", session.term_type));
    }
    // ENV: busybox ash expands $ENV for INTERACTIVE shells — this is the only
    // way /etc/profile (Tokyo Night theme, LS_COLORS, profile.d drop-ins)
    // gets read here, since this daemon spawns /bin/sh as a NON-login shell
    // (no leading '-' on argv[0]) and this env list is composed from scratch,
    // so the kernel DEFAULT_ENV's ENV entry does not reach the session shell.
    // Non-interactive `sh -c` sessions ignore $ENV entirely.
    env.push(String::from("ENV=/etc/profile"));
    env
}

/// How much of an `exec` command the console log shows.
const EXEC_LOG_MAX: usize = 120;

async fn run_exec_session(
    stream: &mut SshStream,
    session: &mut SshSession,
    command: &[u8],
) -> Result<(), NetError> {
    // A command that is not UTF-8 used to become `""`, so `sh -c ""` ran and
    // the client saw exit 0 for a command that never ran. Say so instead,
    // with the shell's "could not run" status.
    let Ok(cmd_str) = core::str::from_utf8(command) else {
        let msg = "sshd: the command is not valid UTF-8; not running it\r\n";
        println("[SSH] Exec refused: command is not valid UTF-8");
        send_channel_data(stream, session, msg.as_bytes()).await?;
        return send_exit_report(stream, session, WaitStatus { pid: 0, raw: 127 << 8 }).await;
    };
    let shell_path = session.config.shell.clone();
    let mut arg_refs: Vec<&str> = session.config.shell_args.iter().map(|s| s.as_str()).collect();
    arg_refs.push("-c");
    arg_refs.push(cmd_str);
    // The command is logged to the console and herd's log, so only its head:
    // a heredoc'd script is kilobytes, and a command line can carry a token.
    println(&format!(
        "[SSH] Exec: {} -c {:?}{}",
        shell_path,
        wire::log_prefix(cmd_str, EXEC_LOG_MAX),
        if cmd_str.len() > EXEC_LOG_MAX { " (truncated)" } else { "" }
    ));
    // `ssh -tt host 'cmd'` sends `pty-req` and *then* `exec`, and a client that
    // asked for a terminal expects the command to get one: `TERM` set, and
    // `TIOCGWINSZ` answering the real window rather than 80x24. This path
    // always spawned a plain pipe and never called `set_terminal_size`, which
    // is why `ssh -tt akuma 'busybox stty size'` reported `24 80` from a 132x50
    // window (`AMD64_SSH_TERM_SIZE_NOT_PASSED.md` § 6's own reproduction).
    //
    // Without a `pty-req` this stays exactly as it was — a pipe — because a
    // non-interactive `ssh host 'cmd'` must not have its output cooked.
    let env = session_env(session);
    let env_refs: Vec<&str> = env.iter().map(String::as_str).collect();
    let res = spawn_shell(&shell_path, Some(&arg_refs), &env_refs, session.pty_requested);
    if let Some(res) = res {
        if session.pty_requested {
            set_terminal_size(
                res.stdout_fd as i32,
                session.term_width as u16,
                session.term_height as u16,
            );
        }
        return bridge_process(stream, session, res.pid, res.stdout_fd, res.stdin_fd, session.pty_requested && !res.terminal).await;
    }

    // Same emergency fallback as the interactive path, with paws's own `-c`
    // handling (not `shell_args` — those select an applet in the *configured*
    // multicall shell, which has nothing to do with paws).
    let emergency_args = ["-c", cmd_str];
    if let Some((res, used_path)) =
        try_emergency_shell(&shell_path, Some(&emergency_args), &env_refs, session.pty_requested)
    {
        if session.pty_requested {
            set_terminal_size(
                res.stdout_fd as i32,
                session.term_width as u16,
                session.term_height as u16,
            );
        }
        println(&format!("[SSH] Spawned emergency shell: {}", used_path));
        return bridge_process(stream, session, res.pid, res.stdout_fd, res.stdin_fd, session.pty_requested && !res.terminal).await;
    }

    // Neither could be spawned — exec itself is what is broken. Last resort:
    // paws in this process, which needs no exec (`builtin-paws`).
    #[cfg(feature = "builtin-paws")]
    return run_builtin_paws(stream, session, &shell_path, Some(cmd_str)).await;
    #[cfg(not(feature = "builtin-paws"))]
    fail_spawn(stream, session, &shell_path, "exec").await
}

/// The whole login banner exactly as a client sees it — the art, the dividers and the text — one
/// line per line, in `banner.txt` beside this file, so the layout can be read and edited as plain
/// text. (It began as a copy of the in-kernel SSH server's banner, `src/ssh/protocol.rs`, minus the
/// "Type 'help'..." line: the spawned shell prints its own prompt.)
const BANNER: &str = include_str!("banner.txt");

/// The banner text sent on login: `banner.txt` with CRLF line endings, as a terminal expects.
fn build_banner() -> String {
    let mut welcome = String::with_capacity(BANNER.len() + 64);
    for line in BANNER.lines() {
        welcome.push_str(line);
        welcome.push_str("\r\n");
    }
    welcome
}

/// Interactive `shell` channel request. A spawn failure retries against the
/// built-in emergency shell ([`try_emergency_shell`]) before the session ends
/// with an error message.
async fn run_shell_session(
    stream: &mut SshStream,
    session: &mut SshSession,
) -> Result<(), NetError> {
    if session.config.banner {
        let banner = build_banner();
        send_channel_data(stream, session, banner.as_bytes()).await?;
    }
    let shell_path = session.config.shell.clone();
    // Extra argv for multicall shells (busybox/toybox): the kernel sets
    // argv[0] = shell_path, then these follow (e.g. ["sh"]).
    let arg_refs: Vec<&str> = session.config.shell_args.iter().map(|s| s.as_str()).collect();
    let args = if arg_refs.is_empty() { None } else { Some(arg_refs.as_slice()) };
    println(&format!("[SSH] Spawning shell: {} {:?}", shell_path, session.config.shell_args));
    // Interactive login shell: request a pty so the kernel runs its canonical
    // line discipline (ICRNL CR->NL, echo, line editing) on the shell's
    // stdin. `ssh -tt` sends a `pty-req` ahead of this `shell` request; the
    // shell is cooked like a real terminal instead of a raw pipe. (A future
    // refinement could gate this on a tracked `pty-req` flag so a
    // no-pty client gets a pipe.)
    let env = session_env(session);
    let env_refs: Vec<&str> = env.iter().map(String::as_str).collect();
    if let Some(res) = spawn_pty(&shell_path, args, &env_refs) {
        // Push the client's pty-req dimensions into the child's TerminalState
        // so TIOCGWINSZ (vi, less, `stty size`) sees the real size, not 80x24.
        // Must happen before the first full-screen redraw. The child got a
        // fresh TerminalState from the pty spawn, so its fd (ChildStdout) is
        // the handle the kernel resolves to that state.
        set_terminal_size(res.stdout_fd as i32, session.term_width as u16, session.term_height as u16);
        return bridge_process(stream, session, res.pid, res.stdout_fd, res.stdin_fd, !res.terminal).await;
    }

    // The configured shell couldn't be spawned at all — try the built-in
    // emergency shell (paws) before giving up. No-op (returns None) with
    // `emergency-paws` off, or when `shell_path` already was `/bin/paws`.
    if let Some((res, used_path)) = try_emergency_shell(&shell_path, None, &env_refs, true) {
        set_terminal_size(res.stdout_fd as i32, session.term_width as u16, session.term_height as u16);
        println(&format!("[SSH] Spawned emergency shell: {}", used_path));
        return bridge_process(stream, session, res.pid, res.stdout_fd, res.stdin_fd, !res.terminal).await;
    }

    // Neither could be spawned — exec itself is what is broken. Last resort:
    // paws in this process, which needs no exec (`builtin-paws`).
    #[cfg(feature = "builtin-paws")]
    return run_builtin_paws(stream, session, &shell_path, None).await;
    #[cfg(not(feature = "builtin-paws"))]
    fail_spawn(stream, session, &shell_path, "shell").await
}

/// Spawn `path` as the session's shell, choosing the pty or plain-pipe path
/// the same way `run_shell_session`/`run_exec_session` already did inline —
/// factored out so [`try_emergency_shell`] can retry with a different path
/// without duplicating the pty/no-pty branch.
fn spawn_shell(path: &str, args: Option<&[&str]>, env_refs: &[&str], pty: bool) -> Option<SpawnResult> {
    if pty {
        spawn_pty(path, args, env_refs)
    } else {
        spawn_with_env(path, args, None, env_refs)
    }
}

/// Emergency fallback for when the *configured* shell can't be spawned at
/// all — a missing `/bin/sh`, a corrupted binary, a `--shell` override that
/// points nowhere. Retries once against `/bin/paws`, Akuma's own minimal
/// built-in shell (`docs/reference/userspace-layout.md`), so a session that
/// would otherwise dead-end at `fail_spawn`'s "no built-in shell to fall back
/// to" gets a working prompt instead — including `paws`'s `reboot` builtin,
/// which needs no further exec if the disk really is the problem.
///
/// Gated on the `emergency-paws` feature (default on); skips the retry when
/// the configured shell already *was* `/bin/paws`, since `spawn_shell` above
/// already tried exactly that path and failed for the same reason a second
/// attempt would.
#[cfg(feature = "emergency-paws")]
fn try_emergency_shell(
    configured_shell: &str,
    args: Option<&[&str]>,
    env_refs: &[&str],
    pty: bool,
) -> Option<(SpawnResult, &'static str)> {
    const EMERGENCY_SHELL: &str = "/bin/paws";
    if configured_shell == EMERGENCY_SHELL {
        return None;
    }
    eprintln(&format!(
        "[SSH] '{}' failed to spawn — retrying with the built-in emergency shell {}",
        configured_shell, EMERGENCY_SHELL
    ));
    spawn_shell(EMERGENCY_SHELL, args, env_refs, pty).map(|res| (res, EMERGENCY_SHELL))
}

#[cfg(not(feature = "emergency-paws"))]
fn try_emergency_shell(
    _configured_shell: &str,
    _args: Option<&[&str]>,
    _env_refs: &[&str],
    _pty: bool,
) -> Option<(SpawnResult, &'static str)> {
    None
}

/// Report a shell-spawn failure to both the log and the client, then end the
/// session cleanly. Reached only after [`try_emergency_shell`] has also
/// failed (or is compiled out). With `builtin-paws` there is always a
/// session to fall back to, so this is compiled out too.
#[cfg(not(feature = "builtin-paws"))]
async fn fail_spawn(
    stream: &mut SshStream,
    session: &mut SshSession,
    shell_path: &str,
    kind: &str,
) -> Result<(), NetError> {
    let msg = format!("sshd: failed to spawn '{shell_path}' for {kind}\r\n");
    println(&format!("[SSH] {}", msg.trim_end()));
    send_channel_data(stream, session, msg.as_bytes()).await?;
    // 127 — the shell convention for "command not found". Without an explicit
    // status the client would report 255 (see `send_exit_report`), which reads
    // as a connection failure rather than "your command could not be run".
    // Synthesised as a clean exit: nothing was ever spawned, so there is no
    // signal to report.
    send_exit_report(stream, session, WaitStatus { pid: 0, raw: (127 << 8) }).await
}

/// Last-resort session: the paws shell run **inside this process**
/// (`builtin-paws`), for when neither the configured shell nor `/bin/paws`
/// could be spawned — i.e. exec itself is what broke, so any fallback that is
/// one more spawn fails for the same reason. The point is a prompt that can
/// still diagnose and, above all, `reboot`: that is `reboot(2)` issued from
/// here, with nothing exec'd (`paws::Flow::Reboot`).
///
/// Builtins only, and nothing in it may block: on amd64 this is the
/// single-process cooperative executor, so a stalled command stalls every
/// session (see `paws::Mode::Embedded`). `command` is `Some` for an `exec`
/// request (`ssh host 'reboot'` works too) and `None` for an interactive shell.
#[cfg(feature = "builtin-paws")]
async fn run_builtin_paws(
    stream: &mut SshStream,
    session: &mut SshSession,
    shell_path: &str,
    command: Option<&str>,
) -> Result<(), NetError> {
    use paws::{Buf, Edit, Flow, LineEditor, Mode, Out};

    eprintln(&format!(
        "[SSH] '{}' and the emergency shell both failed to spawn — running built-in paws in-process",
        shell_path
    ));
    // An interactive session is cooked like the spawned-shell path, which
    // always takes a pty; an exec is cooked only if the client asked for one.
    let pty = command.is_none() || session.pty_requested;
    let mut out = Buf::new(pty);

    if let Some(cmd) = command {
        let flow = paws::execute_line(cmd, Mode::Embedded, &mut out);
        send_paws_output(stream, session, &mut out, pty).await?;
        let code = match flow {
            Flow::Continue(s) | Flow::Exit(s) => s,
            Flow::Reboot => paws_reboot(stream, session, pty).await?,
        };
        return send_exit_report(stream, session, WaitStatus { pid: 0, raw: ((code as u32) & 0xff) << 8 }).await;
    }

    out.line(&format!(
        "sshd: '{shell_path}' and /bin/paws could not be spawned; this is paws running inside sshd."
    ));
    out.line("Builtins only, nothing is exec'd. `reboot` reboots directly.");
    paws::banner(&mut out);
    paws::prompt(&mut out);
    send_paws_output(stream, session, &mut out, pty).await?;

    set_nonblocking(stream.as_raw_fd(), true);
    let mut editor = LineEditor::new();
    let mut window_credit: u32 = 0;
    const WINDOW_ADJUST_THRESHOLD: u32 = 64 * 1024;

    let code = 'session: loop {
        let mut did_io = false;
        let mut ssh_buf = [0u8; 512];
        // Lifetime watch: no child to strand here, but the connection and
        // its slot are held exactly as hard — idle-dead ends the session.
        match lifetime_check(session, now_ms()) {
            Lifetime::CarryOn => {}
            Lifetime::SendIdleProbe => send_idle_probe(stream, session).await,
            Lifetime::GraceExpired | Lifetime::IdleDead => {
                eprintln("[SSHD] built-in paws session torn down by the idle watch");
                break 'session 0;
            }
        }
        match stream.try_read(&mut ssh_buf) {
            Ok(0) => break 0, // peer closed its write side
            Ok(n) => {
                did_io = true;
                session.watch.note_activity(now_ms());
                session.input_buffer.extend_from_slice(&ssh_buf[..n]);
            }
            Err(e) if e.kind() == NetErrorKind::WouldBlock
                || e.kind() == NetErrorKind::Interrupted => {}
            Err(_) => break 0, // real read error: the peer cannot recover us
        }

        // Drained every iteration, not only after a fresh read — the same
        // reason as in `bridge_process`: data can already be buffered.
        loop {
            let (msg_type, payload) = match next_packet(session) {
                Ok(Some(p)) => p,
                Ok(None) => break,
                Err(e) => return Err(bad_packet(e)),
            };
            did_io = true;
            if msg_type == SSH_MSG_CHANNEL_WINDOW_ADJUST {
                apply_window_adjust(session, &payload);
            } else if msg_type == SSH_MSG_CHANNEL_DATA {
                let mut offset = 0;
                let _recipient = read_u32(&payload, &mut offset);
                let Some(data) = read_string(&payload, &mut offset) else { continue };
                window_credit += data.len() as u32;
                for &byte in data {
                    match editor.feed(byte, &mut out) {
                        Edit::Pending => continue,
                        Edit::Eof => {
                            send_paws_output(stream, session, &mut out, pty).await?;
                            break 'session 0;
                        }
                        Edit::Interrupt => {}
                        Edit::Line(line) => match paws::execute_line(line.trim(), Mode::Embedded, &mut out) {
                            Flow::Continue(_) => {}
                            Flow::Exit(code) => {
                                send_paws_output(stream, session, &mut out, pty).await?;
                                break 'session code;
                            }
                            Flow::Reboot => {
                                send_paws_output(stream, session, &mut out, pty).await?;
                                paws_reboot(stream, session, pty).await?;
                            }
                        },
                    }
                    paws::prompt(&mut out);
                }
                send_paws_output(stream, session, &mut out, pty).await?;
            } else if msg_type == SSH_MSG_CHANNEL_EOF || msg_type == SSH_MSG_CHANNEL_CLOSE {
                break 'session 0;
            }
            // window-change: nothing to resize — the builtins don't ask.
        }

        if window_credit >= WINDOW_ADJUST_THRESHOLD {
            send_window_adjust(stream, session, window_credit).await?;
            window_credit = 0;
        }
        if !did_io {
            crate::yield_now().await;
        }
    };
    send_exit_report(stream, session, WaitStatus { pid: 0, raw: ((code as u32) & 0xff) << 8 }).await
}

/// `reboot` from the built-in shell. Only returns if `reboot(2)` failed (e.g.
/// `EPERM` outside box 0), with the status to report.
#[cfg(feature = "builtin-paws")]
async fn paws_reboot(stream: &mut SshStream, session: &mut SshSession, pty: bool) -> Result<i32, NetError> {
    println("[SSH] built-in paws: reboot requested");
    send_channel_data(stream, session, &cook_output(b"paws: rebooting...\n", pty)).await?;
    let rc = reboot();
    // Only reachable on failure — a successful reboot(2) never returns.
    let msg = format!("paws: reboot failed, errno {}\n", -rc);
    send_channel_data(stream, session, &cook_output(msg.as_bytes(), pty)).await?;
    Ok(1)
}

/// Send and clear what the built-in shell has written, in packets well under
/// the 32 KiB maximum a client must accept (RFC 4254 §5.1 via RFC 4253 §6.1).
#[cfg(feature = "builtin-paws")]
async fn send_paws_output(
    stream: &mut SshStream,
    session: &mut SshSession,
    out: &mut paws::Buf,
    pty: bool,
) -> Result<(), NetError> {
    let truncated = out.truncated;
    let bytes = out.take();
    for chunk in bytes.chunks(16 * 1024) {
        send_channel_data(stream, session, &cook_output(chunk, pty)).await?;
    }
    if truncated {
        send_channel_data(stream, session, &cook_output(b"\n[paws: output truncated at 1 MiB]\n", pty)).await?;
    }
    Ok(())
}

/// `\n` → `\r\n` for a client PTY whose child sits on a pipe,
/// byte-identical passthrough otherwise. A pipe has no line discipline to cook
/// it for us (mirrors the in-kernel sshd's cooked-mode output); a child on a
/// real `/dev/pts/N` (`SpawnResult::terminal`) is already cooked by its
/// pty's `ONLCR`, and cooking again sends `\r\r\n`. An exec channel's stdout is a raw byte stream, not terminal
/// text — translating it corrupts any binary or digest-checked output. See
/// `EXEC_CHANNEL_LARGE_OUTPUT_TRUNCATION.md` root cause B.
fn cook_output(data: &[u8], pty: bool) -> Vec<u8> {
    if !pty {
        return data.to_vec();
    }
    let mut out = Vec::with_capacity(data.len() + 8);
    for &byte in data {
        if byte == b'\n' {
            out.push(b'\r');
        }
        out.push(byte);
    }
    out
}

/// Kill the session's child and release the bridge's fds, for a teardown
/// where the *client* is the side that ended the session (idle watch fired,
/// or a fatal socket error).
///
/// This is the "one layer up" fix the boot-120 entry recorded: a session
/// whose client vanished used to strand its child forever — the stuck
/// `/bin/cat` PID 904 outlived its session by hours, held open by a
/// never-closed sshd channel. Ending the bridge without this would leave the
/// next session's `cat` in exactly that state: the child keeps its process
/// slot, its pty, and a stdin nobody will ever write again. `SIGKILL`, not a
/// polite signal — the shell may be blocked on a read that no teardown of
/// ours will interrupt.
fn teardown_child(pid: u32, stdout_fd: u32, stdin_fd: i32) {
    kill_signal(pid, SIGKILL);
    // The shell's own group too (`kill(-pgid)`, served by the amd64 kernel):
    // a `sleep` or `tail -f` it started would otherwise outlive the session.
    // ESRCH when the child is not a group leader, EPERM on kernels without
    // group kill — both fine, the direct kill above already went out.
    let _ = kill_signal(session_policy::group_signal_target(pid), SIGKILL);
    // sshd does not setsid its children, so the shell is rarely a group leader and
    // the group kill above finds nothing: take the shell's descendants down by
    // walking /proc (best effort: a box without /proc mounted simply has none to find).
    kill_descendants(pid);
    // Closing a pty master also hangs the terminal up (SIGHUP + SIGCONT to the
    // session and foreground group), which is what OpenSSH relies on.
    close(stdout_fd as i32);
    if stdin_fd >= 0 {
        close(stdin_fd);
    }
    reap_child(pid);
}

/// SIGKILL every transitive child of `root`, found through `/proc/<pid>/stat`'s ppid.
fn kill_descendants(root: u32) {
    let Some(dir) = read_dir("/proc") else { return };
    let mut procs: Vec<(u32, u32)> = Vec::new();
    for e in dir {
        let Ok(pid) = e.name.parse::<u32>() else { continue };
        let fd = open(&format!("/proc/{}/stat", pid), open_flags::O_RDONLY);
        if fd < 0 {
            continue;
        }
        let mut buf = [0u8; 256];
        let n = read_fd(fd, &mut buf);
        close(fd);
        if n > 0
            && let Some(ppid) = session_policy::parse_ppid(&buf[..n as usize])
        {
            procs.push((pid, ppid));
        }
    }
    let mut kids = [0u32; 128];
    let n = session_policy::descendants(root, &procs, &mut kids);
    if n > 0 {
        eprintln(&format!("[SSHD] killing {} descendant(s) of pid {}", n, root));
    }
    for &k in &kids[..n] {
        kill_signal(k, SIGKILL);
    }
}

/// Wait (bounded) for a SIGKILLed child and reap it, as OpenSSH's SIGCHLD
/// handler does, so a torn-down session never leaves a zombie behind.
/// `SIGKILL` delivery is asynchronous, so a single `waitpid` right after the
/// kill usually sees "still running"; poll briefly. Blocking `sleep_ms` is fine
/// here: each session is its own forked process, not a shared executor.
fn reap_child(pid: u32) {
    const REAP_POLLS: u32 = 500;
    for _ in 0..REAP_POLLS {
        if waitpid_status(pid).is_some() {
            return;
        }
        sleep_ms(2);
    }
    eprintln(&format!("[SSHD] child pid {} did not exit after SIGKILL; not reaped", pid));
}

/// Runs the bridge; if it ends in an error (a send to a client that is gone —
/// every `?` inside means that) the child has not been reaped, so kill and reap
/// it here rather than orphaning it when the session process exits.
async fn bridge_process(
    stream: &mut SshStream,
    session: &mut SshSession,
    pid: u32,
    stdout_fd: u32,
    child_stdin: Option<u32>,
    cook: bool,
) -> Result<(), NetError> {
    crate::add_wait_fd(stdout_fd as i32);
    let result = bridge_process_inner(stream, session, pid, stdout_fd, child_stdin, cook).await;
    crate::remove_wait_fd(stdout_fd as i32);
    match result {
        Ok(report) => report,
        Err(e) => {
            eprintln(&format!(
                "[SSHD] Session pid {}: bridge ended with {:?} ({}) - killing and reaping the child",
                pid, e.kind(), e.message
            ));
            // stdin fd (if the bridge opened it) is closed by process exit.
            teardown_child(pid, stdout_fd, -1);
            Err(e)
        }
    }
}

async fn bridge_process_inner(
    stream: &mut SshStream,
    session: &mut SshSession,
    pid: u32,
    stdout_fd: u32,
    child_stdin: Option<u32>,
    cook: bool,
) -> Result<Result<(), NetError>, NetError> {
    let mut buf = [0u8; 1024];

    // The child's stdin, two ways. A `linux-abi` spawn hands us the write end
    // of the child's stdin pipe (`child_stdin`): ours to write, and closing it
    // is the EOF. A native spawn leaves the stdin channel with the kernel, so
    // open it ONCE through procfs and reuse it for the whole session, instead
    // of open()+write()+close() per keystroke (a full procfs path resolution
    // — parse "/proc/<pid>/fd/0", look up the process, build a fresh
    // FileDescriptor — on every single character forwarded). Interactive
    // typing was paying 2 extra syscalls per keystroke for no reason; the
    // channel this resolves to doesn't change for the life of the session.
    //
    // Opening `/proc/<pid>/fd/0` of a forked child names whatever fd 0 the
    // child has, and `close_child_stdin` is a native syscall: before
    // `spawn_full` gave `linux-abi` children a pipe, this pump fed a stdin the
    // child was not reading and sent an EOF nothing delivered
    // (`docs/archive/TAOXICHUAN_SSH_STDIN_PUMP.md`).
    let owns_stdin = child_stdin.is_some();
    let mut stdin_fd = match child_stdin {
        Some(fd) => fd as i32,
        None => open(&format!("/proc/{}/fd/0", pid), open_flags::O_WRONLY),
    };
    if stdin_fd < 0 {
        eprintln(&format!("[SSHD] bridge_process: couldn't open stdin for pid {}", pid));
    }

    // CRITICAL: make ALL THREE ends non-blocking before the bridge loop. The
    // child's stdout fd (ChildStdout), the child's stdin fd and the SSH socket
    // all block by default. Without this, the loop parks in `read_fd(stdout_fd)`
    // — busybox is waiting in ppoll on its stdin and emits no output — and never
    // reaches the keystroke forwarding below, so the shell never receives input:
    // a deadlock (bridge waits on stdout, shell waits on stdin). Non-blocking
    // lets the loop poll every direction; `read_fd`/`write_fd` return EAGAIN (<0)
    // and `stream.read` surfaces it as Err, all of which the loop tolerates.
    //
    // `stdin_fd` joined this list on 2026-08-13, when the kernel's stdin buffer
    // stopped silently dropping its oldest bytes on overflow and started
    // reporting short writes instead. A client piping more than the buffer holds
    // past a slow-reading child now gets backpressure, and backpressure on THIS
    // fd is the one thing this loop must never wait on: it is also the only
    // thing draining the child's stdout, which is what frees the space.
    set_nonblocking(stdout_fd as i32, true);
    set_nonblocking(stream.as_raw_fd(), true);
    if stdin_fd >= 0 {
        set_nonblocking(stdin_fd, true);
    }

    // The session ends when the SHELL exits, not when the client stops sending.
    // A non-interactive client (`echo cmd | ssh`, or anything that closes its
    // stdin) sends CHANNEL_EOF right after the command bytes; tearing down then
    // would drop the shell's output. So after EOF we stop reading input but keep
    // pumping stdout until waitpid(pid) reports the shell has exited.
    let mut client_done = false;

    // Client bytes accepted by this bridge but not yet accepted by the child's
    // stdin. Non-empty only when the child is behind; carried across iterations
    // and retried, because a short write whose residue is dropped is the same
    // data loss the kernel-side fix was made to stop.
    let mut stdin_pending: Vec<u8> = Vec::new();
    // The client sent EOF while `stdin_pending` still held data. Deliver the EOF
    // only once the residue has drained — closing stdin first would make the
    // shell see end-of-input ahead of its own last bytes.
    let mut stdin_eof_pending = false;
    // Inbound bytes the child has consumed but the client has not yet been
    // granted back (see `send_window_adjust`). Batched so a keystroke session
    // doesn't emit an adjust packet per character; 64 KiB against the 1 MiB
    // initial window leaves an ample margin for the round trip.
    let mut window_credit: u32 = 0;
    const WINDOW_ADJUST_THRESHOLD: u32 = 64 * 1024;

    // Evaluates to how the child ended, which `send_exit_report` below relays to
    // the client. `waitpid_status`, not `waitpid`: the latter returns only
    // WEXITSTATUS, which is 0 for a signal death and so cannot be told apart
    // from a clean success. The only way out of this loop other than the reap is
    // a `?`, and those all mean the client is already gone.
    let status = loop {
        // 1. Shell exited → drain remaining stdout, then stop. Must apply the
        //    same cook_output() gating as the live loop below — this drain
        //    used to send raw bytes unconditionally, so which bytes of a PTY
        //    session's output got \r\n-translated depended on whether the
        //    bridge happened to read them before or after the child exited.
        if let Some(status) = waitpid_status(pid) {
            loop {
                let budget = await_window(stream, session, buf.len(), cook).await?;
                let n = read_fd(stdout_fd as i32, &mut buf[..budget]);
                if n > 0 {
                    let out = cook_output(&buf[..n as usize], cook);
                    send_channel_data(stream, session, &out).await?;
                } else {
                    break;
                }
            }
            break status;
        }

        // 1.5. Session lifetime. The child-exit check above deliberately
        //      runs first: a child that exited still wins the race, so its
        //      output drains no matter what the timer thinks. Everything
        //      below assumes the session is alive and the client may not be.
        match lifetime_check(session, now_ms()) {
            Lifetime::CarryOn => {}
            Lifetime::SendIdleProbe => send_idle_probe(stream, session).await,
            Lifetime::GraceExpired | Lifetime::IdleDead => {
                eprintln(&format!(
                    "[SSHD] Session pid {} torn down by the idle watch: no inbound bytes for {}s (probe {}answered)",
                    pid,
                    now_ms().saturating_sub(session.watch.last_activity_ms) / 1000,
                    if session.watch.probe_outstanding { "un" } else { "" },
                ));
                teardown_child(pid, stdout_fd, stdin_fd);
                return Ok(Ok(()));
            }
        }

        let mut did_io = false;

        // 2. Output from process to SSH (non-blocking). See cook_output().
        //    Only as much as the client's window still takes (RFC 4254 §5.2);
        //    with the window spent the child's output waits in its channel,
        //    which is the backpressure, until a WINDOW_ADJUST arrives below.
        let budget = transport::stdout_read_budget(session.remote_window, buf.len(), cook);
        let n = if budget > 0 { read_fd(stdout_fd as i32, &mut buf[..budget]) } else { 0 };
        if n > 0 {
            let out = cook_output(&buf[..n as usize], cook);
            send_channel_data(stream, session, &out).await?;
            did_io = true;
        }

        // 3. Input from SSH to process (non-blocking; EAGAIN surfaces as Err).
        //    Skip once the client has signalled it is done sending.
        if !client_done {
            let mut ssh_buf = [0u8; 512];
            // Non-suspending: this loop must also keep draining the child's
            // stdout in the same tick, so it can't await a would-block read
            // (see `SshStream::try_read`).
            match stream.try_read(&mut ssh_buf) {
                // TCP EOF. Not "done sending": an SSH client says that with
                // CHANNEL_EOF (handled below) and OpenSSH treats a bare TCP EOF as
                // the peer being gone and ends the session - so do we. Waiting on
                // it left a dead client's shell running until the idle watch's
                // probe grace ran out (up to 2 minutes at the defaults).
                Ok(0) => {
                    eprintln(&format!("[SSHD] Session pid {}: client closed the connection - tearing down", pid));
                    teardown_child(pid, stdout_fd, stdin_fd);
                    return Ok(Ok(()));
                }
                Ok(n) => {
                    did_io = true;
                    // Any inbound byte — even one belonging to a packet the
                    // parser will drop — is proof of life for the idle watch.
                    session.watch.note_activity(now_ms());
                    session.input_buffer.extend_from_slice(&ssh_buf[..n]);
                }
                // EAGAIN and EINTR are "nothing right now", not death.
                Err(e) if e.kind() == NetErrorKind::WouldBlock
                    || e.kind() == NetErrorKind::Interrupted => {}
                Err(e) => {
                    // Anything else (RST from a client that died loudly,
                    // invalid fd, …) can never become readable bytes. This
                    // arm used to swallow every error as EAGAIN, so a reset
                    // client's session spun — pump, fail to send, repeat —
                    // until the idle watch got around to it. Tearing down
                    // now frees the slot and the child immediately.
                    eprintln(&format!(
                        "[SSHD] Session pid {}: socket read failed ({:?}) — tearing down",
                        pid, e
                    ));
                    teardown_child(pid, stdout_fd, stdin_fd);
                    return Ok(Ok(()));
                }
            }

            // ALWAYS drain buffered SSH packets — not just when the read above
            // returned new bytes. The client's CHANNEL_DATA can already sit in
            // `input_buffer` (buffered while the handshake completed, before this
            // bridge took over); if we only processed on a fresh read, that data
            // would never be forwarded and the shell would hang waiting for input.
            loop {
                let (msg_type, payload) = match next_packet(session) {
                    Ok(Some(p)) => p,
                    Ok(None) => break,
                    Err(e) => {
                        let err = bad_packet(e);
                        teardown_child(pid, stdout_fd, stdin_fd);
                        return Ok(Err(err));
                    }
                };
                did_io = true;
                if msg_type == SSH_MSG_CHANNEL_WINDOW_ADJUST {
                    apply_window_adjust(session, &payload);
                } else if msg_type == SSH_MSG_CHANNEL_OPEN {
                    // `ssh -L` forwards and multiplexed sessions arrive here,
                    // mid-session. Unanswered, the client waited on them for ever.
                    let mut offset = 0;
                    let _type = read_string(&payload, &mut offset);
                    let sender = read_u32(&payload, &mut offset).unwrap_or(0);
                    send_packet(stream, &channel_open_failure(sender, transport::OPEN_RESOURCE_SHORTAGE), session).await?;
                } else if !transport::message_allowed(session.state.phase(), msg_type) {
                    // A re-key (KEXINIT) or anything else out of phase: the
                    // client's next packets would be unreadable, so end here
                    // with the reason rather than spin on garbage.
                    eprintln(&format!(
                        "[SSHD] Session pid {}: message {} not allowed mid-session (re-key is unsupported) - tearing down",
                        pid, msg_type
                    ));
                    teardown_child(pid, stdout_fd, stdin_fd);
                    return Ok(Ok(()));
                } else if msg_type == SSH_MSG_CHANNEL_DATA {
                    let mut offset = 0;
                    let _recipient = read_u32(&payload, &mut offset);
                    if let Some(data) = read_string(&payload, &mut offset) {
                        // Ctrl-C (0x03) is handled kernel-side now: on a pty
                        // session, `write_to_process_stdin` (the function
                        // behind the `/proc/<pid>/fd/0` write below) consumes
                        // the INTR byte itself and raises SIGINT on the
                        // terminal's foreground process group instead of
                        // handing it to the child — see
                        // `docs/archive/CTRL_C_SIGINT_DELIVERY.md`. sshd just
                        // forwards bytes.
                        //
                        // Queue for the child's stdin (opened once above). Queued
                        // rather than written straight through: the write is
                        // non-blocking and may be short, and whatever the child
                        // cannot take right now has to survive to the next
                        // attempt. Step 4 below flushes this in the same
                        // iteration, so there is no added latency per keystroke.
                        if stdin_fd >= 0 {
                            stdin_pending.extend_from_slice(data);
                        }
                    }
                } else if msg_type == SSH_MSG_CHANNEL_EOF || msg_type == SSH_MSG_CHANNEL_CLOSE {
                    // Client is done sending input (`ssh -tt` with piped stdin
                    // EOFs — and may CLOSE — right after the command bytes).
                    // Deliver EOF to the shell's stdin so a shell reading a piped
                    // script (busybox `sh`) stops waiting for more input and runs
                    // to completion, then keep draining its output until the shell
                    // ITSELF exits. Tearing down here would drop the command
                    // output; if the client has truly gone, send_channel_data
                    // above fails and the `?` unwinds the loop.
                    //
                    // Deferred through `stdin_eof_pending` so the EOF lands
                    // AFTER the queued input it follows — step 4 closes stdin
                    // once `stdin_pending` is empty.
                    stdin_eof_pending = true;
                    client_done = true;
                } else if msg_type == SSH_MSG_CHANNEL_REQUEST {
                    // A live resize: forward new columns/rows to the child so
                    // full-screen apps (vi, less) reflow. Format after the
                    // recipient channel: string req_type, boolean want_reply,
                    // u32 width, u32 height, u32 pixel_w, u32 pixel_h.
                    let mut offset = 0;
                    let _recipient = read_u32(&payload, &mut offset);
                    if read_string(&payload, &mut offset) == Some(b"window-change") {
                        let _want_reply = payload.get(offset).copied().unwrap_or(0);
                        offset += 1;
                        if let (Some(w), Some(h)) = (read_u32(&payload, &mut offset), read_u32(&payload, &mut offset)) {
                            session.term_width = w;
                            session.term_height = h;
                            set_terminal_size(stdout_fd as i32, w as u16, h as u16);
                        }
                    }
                }
            }
        } else {
            // The client has finished SENDING (CHANNEL_EOF, or a TCP FIN) but the
            // socket still has to be watched. Without this, a client that died
            // after its FIN was never noticed (its RST, provoked by our probe,
            // sat unread) and a live one's keepalive replies never counted as
            // life, so the idle watch could only fire after the full probe
            // grace (up to 2 minutes at the defaults) - or kill a healthy
            // `ssh host longcmd </dev/null` that was answering every probe.
            let mut drain = [0u8; 512];
            match stream.try_read(&mut drain) {
                // TCP EOF after the client's CHANNEL_EOF: it hung up for good.
                Ok(0) => {
                    eprintln(&format!("[SSHD] Session pid {}: client closed the connection - tearing down", pid));
                    teardown_child(pid, stdout_fd, stdin_fd);
                    return Ok(Ok(()));
                }
                Ok(n) => {
                    did_io = true;
                    session.watch.note_activity(now_ms());
                    session.input_buffer.extend_from_slice(&drain[..n]);
                    // Keep the cipher's sequence numbers in step. Window
                    // adjusts still matter - output keeps flowing after the
                    // client's EOF; probe replies need no action.
                    loop {
                        match next_packet(session) {
                            Ok(Some((SSH_MSG_CHANNEL_WINDOW_ADJUST, payload))) => apply_window_adjust(session, &payload),
                            Ok(Some(_)) => {}
                            Ok(None) => break,
                            Err(e) => {
                                let err = bad_packet(e);
                                teardown_child(pid, stdout_fd, stdin_fd);
                                return Ok(Err(err));
                            }
                        }
                    }
                }
                Err(e) if e.kind() == NetErrorKind::WouldBlock
                    || e.kind() == NetErrorKind::Interrupted => {}
                Err(e) => {
                    eprintln(&format!(
                        "[SSHD] Session pid {}: socket failed after client EOF ({:?}) — tearing down",
                        pid, e
                    ));
                    teardown_child(pid, stdout_fd, stdin_fd);
                    return Ok(Ok(()));
                }
            }
        }

        // 4. Push queued input at the child's stdin. Non-blocking, so this can
        //    accept only part of the queue (or nothing at all) when the child is
        //    behind; keep the remainder and try again next iteration rather than
        //    dropping it. Outside the `!client_done` guard on purpose: a queue
        //    left over at EOF still has to be delivered.
        if stdin_fd >= 0 && !stdin_pending.is_empty() {
            let n = write_fd(stdin_fd, &stdin_pending);
            if n > 0 {
                stdin_pending.drain(..n as usize);
                window_credit += n as u32;
                did_io = true;
            }
            // n <= 0 is EAGAIN (child's buffer full) — nothing to do but come
            // back after the stdout drain above has made room.
        }
        if stdin_eof_pending && stdin_pending.is_empty() {
            if owns_stdin {
                if stdin_fd >= 0 {
                    close(stdin_fd);
                    stdin_fd = -1;
                }
            } else {
                close_child_stdin(pid);
            }
            stdin_eof_pending = false;
        }

        // 5. Give the consumed window back, so the client may send more. Issued
        //    here — after the bytes reached the child — rather than on arrival,
        //    which is what makes the SSH window carry the child's backpressure
        //    all the way to the client instead of just authorising an overrun.
        if window_credit >= WINDOW_ADJUST_THRESHOLD {
            send_window_adjust(stream, session, window_credit).await?;
            window_credit = 0;
        }

        // Only yield when both directions were idle, to keep latency low while busy.
        // `yield_now` (not `sleep_ms`) so this suspends *this session's* future
        // instead of blocking sshd's whole executor thread — see its doc comment.
        if !did_io {
            crate::yield_now().await;
        }
    };
    // Close our read end of the child's stdout. The kernel keeps the child's
    // ProcessChannel alive past waitpid while output is still buffered (so the
    // drain above doesn't lose it); closing the ChildStdout fd here is what frees
    // that channel now. Without it, sshd (which handles connections serially in
    // one long-lived process) would leak one channel per login.
    close(stdout_fd as i32);
    if stdin_fd >= 0 {
        close(stdin_fd);
    }

    // Only now that the fds are released (so a write error can't leak them via
    // `?`) tell the client how the command ended.
    // Child already reaped: a failure here must not trigger teardown.
    Ok(send_exit_report(stream, session, status).await)
}

/// RFC 4254 §6.10: report how the command ended, then tear the channel down
/// (`CHANNEL_EOF` + `CHANNEL_CLOSE`).
///
/// This is what makes `ssh host cmd; echo $?` print the command's real status.
/// OpenSSH's client seeds its own exit status with **255** and only overwrites
/// it when one of these requests arrives; a server that just closes the
/// connection leaves that 255 in place, so *every* remote command — including
/// a perfectly successful one — looked like a connection failure. Reporting is
/// the server's job, not something the client can infer.
///
/// §6.10 defines two mutually exclusive reports, and which one applies is
/// exactly the distinction `WEXITSTATUS` alone cannot make:
///
/// - clean exit → `exit-status` with the code.
/// - killed by a signal → `exit-signal` naming the signal. Its exit code is 0,
///   so sending `exit-status` here would report a crash as a success.
///
/// Never both, per the spec.
async fn send_exit_report(
    stream: &mut SshStream,
    session: &mut SshSession,
    status: WaitStatus,
) -> Result<(), NetError> {
    if !session.channel_open {
        return Ok(());
    }

    let channel = session.client_channel;
    let payload = match status.term_signal() {
        Some(sig) => {
            println(&format!(
                "[SSH] Killed by signal {} ({})",
                sig,
                wire::signal_name(sig)
            ));
            let msg = format!("terminated by signal {sig}");
            wire::exit_signal_payload(channel, sig, &msg)
        }
        None => {
            println(&format!("[SSH] Exit status: {}", status.exit_code()));
            wire::exit_status_payload(channel, status.exit_code())
        }
    };
    send_packet(stream, &payload, session).await?;

    // The client returns once the channel closes, using the status recorded
    // above. EOF first, then CLOSE, so it knows no more data is coming.
    send_packet(stream, &wire::channel_eof_payload(channel), session).await?;
    send_packet(stream, &wire::channel_close_payload(channel), session).await?;

    // Guard against a second send on a channel we've already closed.
    session.channel_open = false;

    // Then wait for the client to close the channel back before returning —
    // because returning drops `SshStream`, which closes the socket, and
    // `write_all` above only *queued* those three packets in the TCP stack. A
    // close that races the flush discards them, and the client falls back to its
    // 255 placeholder: observed as a signal-killed command intermittently
    // reporting no exit request at all (~1 in 10), with sshd's own log showing
    // it had sent one. Reading until the peer hangs up keeps the socket open
    // until the report has actually gone out.
    //
    // Bounded, because a client that holds the connection open would otherwise
    // pin this session forever. `yield_now` (not `sleep_ms`) so the wait costs
    // other sessions nothing — see its doc comment.
    const CLOSE_WAIT_TICKS: u32 = 500;
    let mut scratch = [0u8; 512];
    for _ in 0..CLOSE_WAIT_TICKS {
        match stream.try_read(&mut scratch) {
            // Peer hung up: the report necessarily reached it first (TCP is
            // ordered), so there is nothing left to flush.
            Ok(0) => break,
            Ok(n) => {
                // Its CHANNEL_CLOSE may be in here; decrypt so we can stop as
                // soon as it arrives instead of spinning to the bound.
                session.input_buffer.extend_from_slice(&scratch[..n]);
                let mut saw_close = false;
                while let Ok(Some((msg_type, _))) = next_packet(session) {
                    if msg_type == SSH_MSG_CHANNEL_CLOSE {
                        saw_close = true;
                    }
                }
                if saw_close {
                    break;
                }
            }
            Err(_) => {} // EAGAIN — nothing yet
        }
        crate::yield_now().await;
    }

    Ok(())
}

// ============================================================================
// Message Handlers
// ============================================================================

enum MessageResult { Continue, StartShell, StartExec(Vec<u8>), Disconnect }

async fn handle_message(
    stream: &mut SshStream,
    msg_type: u8,
    payload: &[u8],
    session: &mut SshSession,
) -> Result<MessageResult, NetError> {
    // The gate. Every arm below assumes the connection is in the phase that
    // message belongs to; until 2026-11-16 nothing checked, and a client that
    // completed the key exchange could send CHANNEL_OPEN + `exec` and have the
    // command run as root without authenticating
    // (`docs/ISSUES_2026_11_16.md` S1). Out-of-phase means close: there is no
    // benign client that does it, and replying would only help a probe.
    if !transport::message_allowed(session.state.phase(), msg_type) {
        if msg_type == SSH_MSG_KEXINIT {
            eprintln("[SSHD] Closing connection: client asked to re-key, which this server does not support");
        } else {
            eprintln(&format!(
                "[SSHD] Closing connection: message {} is not allowed in state {:?}",
                msg_type, session.state
            ));
        }
        return Ok(MessageResult::Disconnect);
    }
    match msg_type {
        SSH_MSG_KEXINIT => {
            let mut full = vec![SSH_MSG_KEXINIT];
            full.extend_from_slice(payload);
            session.client_kexinit = full;
            // The cookie comes straight from the kernel, never from `session.rng`.
            let mut cookie = [0u8; 16];
            if !super::crypto::secure_random(&mut cookie) {
                return Err(kex_failed());
            }
            let kexinit = build_kexinit(&cookie);
            session.server_kexinit = kexinit.clone();
            send_unencrypted_packet(stream, &kexinit, session).await?;
            session.state = SshState::AwaitingKexEcdhInit;
        }
        SSH_MSG_KEX_ECDH_INIT => {
            let mut offset = 0;
            if let Some(client_pubkey) = read_string(payload, &mut offset) {
                // A key exchange that cannot complete (no entropy, no host key, a
                // malformed client key) ends the connection instead of leaving it
                // parked until the grace timer.
                let Some(reply) = handle_kex_ecdh_init(session, client_pubkey) else {
                    return Err(kex_failed());
                };
                send_unencrypted_packet(stream, &reply, session).await?;
                let newkeys = vec![SSH_MSG_NEWKEYS];
                send_unencrypted_packet(stream, &newkeys, session).await?;
                session.state = SshState::AwaitingNewKeys;
            }
        }
        SSH_MSG_NEWKEYS => { session.state = SshState::AwaitingServiceRequest; }
        SSH_MSG_SERVICE_REQUEST => {
            let mut offset = 0;
            if let Some(service) = read_string(payload, &mut offset) {
                // Only `ssh-userauth` may be requested before authentication
                // (RFC 4252 §3); any other name used to be echoed back as
                // accepted.
                if service != transport::USERAUTH_SERVICE {
                    eprintln("[SSHD] Closing connection: service request for something other than ssh-userauth");
                    return Ok(MessageResult::Disconnect);
                }
                let mut reply = vec![SSH_MSG_SERVICE_ACCEPT];
                write_string(&mut reply, service);
                send_packet(stream, &reply, session).await?;
                session.state = SshState::AwaitingUserAuth;
            }
        }
        SSH_MSG_USERAUTH_REQUEST => {
            let (result, reply) = auth::handle_userauth_request(payload, &session.session_id, &session.config).await;
            send_packet(stream, &reply, session).await?;
            if let AuthResult::Success = result { session.state = SshState::Authenticated; }
        }
        SSH_MSG_CHANNEL_OPEN => {
            let mut offset = 0;
            let channel_type = read_string(payload, &mut offset).unwrap_or(b"");
            let sender = read_u32(payload, &mut offset).unwrap_or(0);
            let initial_window = read_u32(payload, &mut offset).unwrap_or(0);
            // One `session` channel per connection is what this server serves.
            // A `direct-tcpip` (`ssh -L`) or a second session used to be
            // confirmed as if it were the first, overwriting its channel id.
            if channel_type != transport::SESSION_CHANNEL || session.channel_open {
                let reason = if session.channel_open {
                    transport::OPEN_RESOURCE_SHORTAGE
                } else {
                    transport::OPEN_UNKNOWN_CHANNEL_TYPE
                };
                send_packet(stream, &channel_open_failure(sender, reason), session).await?;
                return Ok(MessageResult::Continue);
            }
            session.client_channel = sender;
            session.channel_open = true;
            session.remote_window = initial_window;
            let mut reply = vec![SSH_MSG_CHANNEL_OPEN_CONFIRMATION];
            write_u32(&mut reply, sender);
            write_u32(&mut reply, 0);
            write_u32(&mut reply, 0x100000);
            write_u32(&mut reply, 0x4000);
            send_packet(stream, &reply, session).await?;
        }
        SSH_MSG_CHANNEL_REQUEST => {
            let mut offset = 0;
            let _recipient = read_u32(payload, &mut offset);
            let req_type = read_string(payload, &mut offset).unwrap_or(b"");
            let want_reply = if offset < payload.len() { payload[offset] != 0 } else { false };
            if want_reply {
                // FAILURE for what is not served (`subsystem sftp`, `x11-req`,
                // agent forwarding): a SUCCESS here used to leave `scp`
                // waiting for an SFTP server that was never started.
                let supported = session.channel_open && transport::channel_request_supported(req_type);
                let tag = if supported { SSH_MSG_CHANNEL_SUCCESS } else { SSH_MSG_CHANNEL_FAILURE };
                let mut full_reply = vec![tag];
                write_u32(&mut full_reply, session.client_channel);
                send_packet(stream, &full_reply, session).await?;
            }
            if !session.channel_open {
                return Ok(MessageResult::Continue);
            }
            if req_type == b"shell" { return Ok(MessageResult::StartShell); }
            if req_type == b"exec" {
                // The want_reply byte (already peeked above, not yet consumed)
                // precedes the exec command string.
                let mut cmd_offset = offset + 1;
                if let Some(command) = read_string(payload, &mut cmd_offset) {
                    return Ok(MessageResult::StartExec(command.to_vec()));
                }
            }
            if req_type == b"pty-req" {
                // Format after want_reply: string TERM, u32 width, u32 height,
                // u32 pixel_width, u32 pixel_height, string modes. Stash the
                // terminal type and the dimensions; the session start applies
                // the dimensions to the spawned child via TIOCSWINSZ once it
                // has the child fd, and passes the type as `TERM` in its
                // environment.
                let mut off = offset + 1; // skip want_reply
                session.pty_requested = true;
                if let Some(term) = read_string(payload, &mut off) {
                    session.term_type = wire::sanitize_term(term);
                }
                if let (Some(w), Some(h)) = (read_u32(payload, &mut off), read_u32(payload, &mut off)) {
                    session.term_width = w;
                    session.term_height = h;
                }
            }
        }
        SSH_MSG_GLOBAL_REQUEST => {
            // RFC 4254 §4: unrecognized global requests (e.g. OpenSSH's
            // `keepalive@openssh.com`, sent every ServerAliveInterval seconds)
            // must get SSH_MSG_REQUEST_FAILURE when want_reply is set, or the
            // client has no way to tell the server is still alive. sshd
            // implements no global requests, so every one gets this reply.
            // Before this arm existed, an unhandled SSH_MSG_GLOBAL_REQUEST
            // fell into the `_ => {}` catch-all below and got no reply at
            // all — after ServerAliveCountMax missed probes the client gave
            // up with "Timeout, server <host> not responding."
            let mut offset = 0;
            let _request_name = read_string(payload, &mut offset);
            let want_reply = payload.get(offset).copied().unwrap_or(0) != 0;
            if want_reply {
                send_packet(stream, &[SSH_MSG_REQUEST_FAILURE], session).await?;
            }
        }
        SSH_MSG_CHANNEL_WINDOW_ADJUST => apply_window_adjust(session, payload),
        SSH_MSG_DISCONNECT => return Ok(MessageResult::Disconnect),
        _ => {}
    }
    Ok(MessageResult::Continue)
}

/// RFC 4254 §5.1 `SSH_MSG_CHANNEL_OPEN_FAILURE` for the client's channel
/// `sender`.
fn apply_window_adjust(session: &mut SshSession, payload: &[u8]) {
    let mut offset = 0;
    let _recipient = read_u32(payload, &mut offset);
    if let Some(add) = read_u32(payload, &mut offset) {
        session.remote_window = session.remote_window.saturating_add(add);
    }
}

/// Wait until the client's window takes at least one more read of the child's
/// stdout, and return how many bytes that read may be (see
/// `transport::stdout_read_budget`). Only the drain after the child exited
/// needs this: the live loop simply skips the read while the window is shut.
/// Everything except WINDOW_ADJUST is discarded - stdin is no longer wanted.
/// Bounded by the session-lifetime watch like every other wait.
async fn await_window(
    stream: &mut SshStream,
    session: &mut SshSession,
    buf_len: usize,
    cook: bool,
) -> Result<usize, NetError> {
    loop {
        let budget = transport::stdout_read_budget(session.remote_window, buf_len, cook);
        if budget > 0 {
            return Ok(budget);
        }
        let mut scratch = [0u8; 512];
        match read_with_lifetime(stream, session, &mut scratch).await? {
            ReadStep::Bytes(n) => {
                session.input_buffer.extend_from_slice(&scratch[..n]);
                loop {
                    match next_packet(session) {
                        Ok(Some((SSH_MSG_CHANNEL_WINDOW_ADJUST, payload))) => apply_window_adjust(session, &payload),
                        Ok(Some(_)) => {}
                        Ok(None) => break,
                        Err(e) => return Err(bad_packet(e)),
                    }
                }
            }
            ReadStep::PeerClosed => {
                return Err(NetError::new(NetErrorKind::ConnectionReset, "client closed with output pending"));
            }
            ReadStep::ProbeDue => send_idle_probe(stream, session).await,
        }
    }
}

fn channel_open_failure(sender: u32, reason: u32) -> Vec<u8> {
    let mut reply = vec![SSH_MSG_CHANNEL_OPEN_FAILURE];
    write_u32(&mut reply, sender);
    write_u32(&mut reply, reason);
    write_string(&mut reply, b"only one session channel per connection is served");
    write_string(&mut reply, b"");
    reply
}

// ============================================================================
// Packet Helpers
// ============================================================================

/// The error that ends a connection whose key exchange could not be completed.
fn kex_failed() -> NetError {
    println("[SSHD] Closing connection: key exchange failed (no entropy, no host key, or a bad client key)");
    NetError::new(NetErrorKind::Other, "key exchange failed")
}

fn build_kexinit(cookie: &[u8; 16]) -> Vec<u8> {
    let mut payload = Vec::new();
    payload.push(SSH_MSG_KEXINIT);
    payload.extend_from_slice(cookie);
    write_namelist(&mut payload, &[KEX_ALGO]);
    write_namelist(&mut payload, &[HOST_KEY_ALGO]);
    write_namelist(&mut payload, &[CIPHER_ALGO]);
    write_namelist(&mut payload, &[CIPHER_ALGO]);
    write_namelist(&mut payload, &[MAC_ALGO]);
    write_namelist(&mut payload, &[MAC_ALGO]);
    write_namelist(&mut payload, &[COMPRESS_ALGO]);
    write_namelist(&mut payload, &[COMPRESS_ALGO]);
    write_namelist(&mut payload, &[]);
    write_namelist(&mut payload, &[]);
    payload.push(0);
    write_u32(&mut payload, 0);
    payload
}

fn handle_kex_ecdh_init(session: &mut SshSession, client_pubkey: &[u8]) -> Option<Vec<u8>> {
    // 32 bytes from the kernel, or no key exchange at all: `None` makes the
    // caller end the connection. Never `session.rng` — see `new_padding_rng`.
    let mut secret_bytes = [0u8; 32];
    if !super::crypto::secure_random(&mut secret_bytes) {
        return None;
    }
    let server_secret = x25519_dalek::StaticSecret::from(secret_bytes);
    let server_public = X25519PublicKey::from(&server_secret);
    let server_pubkey = server_public.as_bytes();
    let client_pubkey_bytes: [u8; 32] = client_pubkey.try_into().ok()?;
    let client_public = X25519PublicKey::from(client_pubkey_bytes);
    let shared_secret = server_secret.diffie_hellman(&client_public).as_bytes().to_vec();
    let host_key = session.host_key.as_ref()?;
    let mut host_key_blob = Vec::new();
    write_string(&mut host_key_blob, b"ssh-ed25519");
    write_string(&mut host_key_blob, host_key.verifying_key().as_bytes());
    let mut hash_data = Vec::new();
    write_string(&mut hash_data, &session.client_version);
    write_string(&mut hash_data, &session.server_version);
    write_string(&mut hash_data, &session.client_kexinit);
    write_string(&mut hash_data, &session.server_kexinit);
    write_string(&mut hash_data, &host_key_blob);
    write_string(&mut hash_data, client_pubkey);
    write_string(&mut hash_data, server_pubkey);
    if !shared_secret.is_empty() && shared_secret[0] & 0x80 != 0 {
        write_u32(&mut hash_data, (shared_secret.len() + 1) as u32);
        hash_data.push(0);
    } else {
        write_u32(&mut hash_data, shared_secret.len() as u32);
    }
    hash_data.extend_from_slice(&shared_secret);
    let mut hasher = Sha256::new();
    hasher.update(&hash_data);
    let exchange_hash: [u8; 32] = hasher.finalize().into();
    if session.session_id == [0u8; 32] { session.session_id = exchange_hash; }
    let signature = host_key.sign(&exchange_hash);
    let mut sig_blob = Vec::new();
    write_string(&mut sig_blob, b"ssh-ed25519");
    write_string(&mut sig_blob, signature.to_bytes().as_slice());
    let iv_c2s = derive_key(&shared_secret, &exchange_hash, b'A', &session.session_id, AES_IV_SIZE);
    let iv_s2c = derive_key(&shared_secret, &exchange_hash, b'B', &session.session_id, AES_IV_SIZE);
    let key_c2s = derive_key(&shared_secret, &exchange_hash, b'C', &session.session_id, AES_KEY_SIZE);
    let key_s2c = derive_key(&shared_secret, &exchange_hash, b'D', &session.session_id, AES_KEY_SIZE);
    let mac_c2s = derive_key(&shared_secret, &exchange_hash, b'E', &session.session_id, MAC_KEY_SIZE);
    let mac_s2c = derive_key(&shared_secret, &exchange_hash, b'F', &session.session_id, MAC_KEY_SIZE);
    use ctr::cipher::KeyIvInit;
    session.crypto.decrypt_cipher = Some(Aes128Ctr::new(key_c2s[..AES_KEY_SIZE].into(), iv_c2s[..AES_IV_SIZE].into()));
    session.crypto.decrypt_mac_key.copy_from_slice(&mac_c2s[..MAC_KEY_SIZE]);
    session.crypto.encrypt_cipher = Some(Aes128Ctr::new(key_s2c[..AES_KEY_SIZE].into(), iv_s2c[..AES_IV_SIZE].into()));
    session.crypto.encrypt_mac_key.copy_from_slice(&mac_s2c[..MAC_KEY_SIZE]);
    let mut reply = Vec::new();
    reply.push(SSH_MSG_KEX_ECDH_REPLY);
    write_string(&mut reply, &host_key_blob);
    write_string(&mut reply, server_pubkey);
    write_string(&mut reply, &sig_blob);
    Some(reply)
}

async fn send_packet(stream: &mut SshStream, payload: &[u8], session: &mut SshSession) -> Result<(), NetError> {
    if session.state != SshState::AwaitingNewKeys
        && let Some(cipher) = session.crypto.encrypt_cipher.as_mut()
    {
        let seq = session.crypto.encrypt_seq;
        session.crypto.encrypt_seq = seq.wrapping_add(1);
        let packet = build_encrypted_packet(
            payload,
            cipher,
            &session.crypto.encrypt_mac_key,
            seq,
            &mut session.rng,
        );
        write_all_with_lifetime(stream, session, &packet).await
    } else {
        let packet = build_packet(payload);
        session.crypto.encrypt_seq = session.crypto.encrypt_seq.wrapping_add(1);
        write_all_with_lifetime(stream, session, &packet).await
    }
}

async fn send_unencrypted_packet(stream: &mut SshStream, payload: &[u8], session: &mut SshSession) -> Result<(), NetError> {
    let packet = build_packet(payload);
    session.crypto.encrypt_seq = session.crypto.encrypt_seq.wrapping_add(1);
    write_all_with_lifetime(stream, session, &packet).await
}

/// RFC 4254 §5.2 flow control: grant the client `bytes` more of inbound window.
///
/// The channel-open confirmation advertises a 1 MiB initial window
/// (`0x100000`), and until 2026-08-13 nothing ever replenished it — so a client
/// piping more than 1 MiB of stdin sent exactly the window, then waited forever
/// for an adjust that never came. `ssh host 'cat > f' < 4MiB-file` hung with
/// precisely 1048576 bytes delivered. Note the coincidence that hid this: the
/// window happened to equal the kernel's `MAX_BUFFER_SIZE`, so the missing
/// adjust also capped how much stdin could ever be queued, which is why the
/// drop-oldest overflow inside `ProcessChannel::write_stdin` was never observed
/// from a real session.
///
/// The grant is issued as the child *consumes* bytes, not as they arrive, so
/// the client's window is genuine end-to-end backpressure rather than a
/// permission to overrun a buffer.
async fn send_window_adjust(stream: &mut SshStream, session: &mut SshSession, bytes: u32) -> Result<(), NetError> {
    if !session.channel_open || bytes == 0 { return Ok(()); }
    let mut payload = vec![SSH_MSG_CHANNEL_WINDOW_ADJUST];
    write_u32(&mut payload, session.client_channel);
    write_u32(&mut payload, bytes);
    send_packet(stream, &payload, session).await
}

async fn send_channel_data(stream: &mut SshStream, session: &mut SshSession, data: &[u8]) -> Result<(), NetError> {
    if !session.channel_open { return Ok(()); }
    // Spend the client's window. The bridge sizes its reads to fit; the
    // banner and the built-in paws output are small enough not to bother.
    session.remote_window = session.remote_window.saturating_sub(data.len() as u32);
    let mut payload = vec![SSH_MSG_CHANNEL_DATA];
    write_u32(&mut payload, session.client_channel);
    write_string(&mut payload, data);
    send_packet(stream, &payload, session).await
}

/// The next complete packet in `session.input_buffer`, decrypted when keys are
/// in place: `Ok(None)` when more bytes are needed, `Err` when what arrived
/// can never become a valid packet and the connection must be closed.
///
/// Both the length and the padding are checked before anything is buffered or
/// sliced (`sshd::transport`): the length field used to be trusted outright,
/// and a padding length one short of the packet length made the payload slice
/// panic. A bad MAC used to read as "need more bytes", which parked the
/// connection on a packet that could never complete.
type Packet = Option<(u8, Vec<u8>)>;

fn next_packet(session: &mut SshSession) -> Result<Packet, PacketError> {
    if matches!(
        session.state,
        SshState::AwaitingNewKeys | SshState::AwaitingKexInit | SshState::AwaitingKexEcdhInit
    ) {
        process_unencrypted_packet(session)
    } else {
        process_encrypted_packet(session)
    }
}

fn process_encrypted_packet(session: &mut SshSession) -> Result<Packet, PacketError> {
    if session.input_buffer.len() < 4 { return Ok(None); }
    let Some(cipher) = session.crypto.decrypt_cipher.as_mut() else { return Ok(None) };
    use ctr::cipher::StreamCipher;
    let mut peek_cipher = cipher.clone();
    let mut len_buf = [0u8; 4];
    len_buf.copy_from_slice(&session.input_buffer[..4]);
    peek_cipher.apply_keystream(&mut len_buf);
    let packet_len = u32::from_be_bytes(len_buf) as usize;
    transport::check_packet_len(packet_len)?;
    let total_needed = 4 + packet_len + MAC_SIZE;
    if session.input_buffer.len() < total_needed { return Ok(None); }
    let encrypted_data = &session.input_buffer[..4 + packet_len];
    let received_mac = &session.input_buffer[4 + packet_len..total_needed];
    let mut decrypted = encrypted_data.to_vec();
    cipher.apply_keystream(&mut decrypted);
    let seq = session.crypto.decrypt_seq;
    let mut mac = <HmacSha256 as Mac>::new_from_slice(&session.crypto.decrypt_mac_key)
        .map_err(|_| PacketError::BadMac)?;
    mac.update(&seq.to_be_bytes());
    mac.update(&decrypted);
    if mac.verify_slice(received_mac).is_err() { return Err(PacketError::BadMac); }
    session.crypto.decrypt_seq = seq.wrapping_add(1);
    // padding_len is client-controlled; see `transport::payload_len` for the
    // two ways it used to take the process down.
    let payload_len = transport::payload_len(packet_len, decrypted[4] as usize)?;
    let msg_type = decrypted[5];
    let payload = decrypted[6..5 + payload_len].to_vec();
    session.input_buffer.drain(..total_needed);
    Ok(Some((msg_type, payload)))
}

fn process_unencrypted_packet(session: &mut SshSession) -> Result<Packet, PacketError> {
    if session.input_buffer.len() < 5 { return Ok(None); }
    let mut len_buf = [0u8; 4];
    len_buf.copy_from_slice(&session.input_buffer[..4]);
    let packet_len = u32::from_be_bytes(len_buf) as usize;
    // Pre-auth and unauthenticated by a MAC: the easiest place to ask the
    // server to buffer gigabytes, so the bound is checked before waiting.
    transport::check_packet_len(packet_len)?;
    let total_len = 4 + packet_len;
    if session.input_buffer.len() < total_len { return Ok(None); }
    let payload_len = transport::payload_len(packet_len, session.input_buffer[4] as usize)?;
    let msg_type = session.input_buffer[5];
    let payload = session.input_buffer[6..5 + payload_len].to_vec();
    session.crypto.decrypt_seq = session.crypto.decrypt_seq.wrapping_add(1);
    session.input_buffer.drain(..total_len);
    Ok(Some((msg_type, payload)))
}

/// The error that closes a connection over a malformed packet, logged once.
fn bad_packet(e: PacketError) -> NetError {
    eprintln(&format!("[SSHD] Closing connection: {}", e.describe()));
    NetError::new(NetErrorKind::InvalidData, e.describe())
}

pub async fn handle_connection(mut stream: SshStream, config: SshdConfig) {
    let mut session = SshSession::new(config);
    let _ = write_all_with_lifetime(&mut stream, &mut session, SSH_VERSION).await;

    let mut buf = [0u8; 1024];
    loop {
        // Lifetime-aware read: every suspension point re-enters the grace /
        // idle checks, so a session can no longer wait on its socket forever
        // — the two transitions with no timer before the boot-120 lockout.
        match read_with_lifetime(&mut stream, &mut session, &mut buf).await {
            Ok(ReadStep::Bytes(n)) => {
                session.input_buffer.extend_from_slice(&buf[..n]);
                if session.state == SshState::AwaitingVersion {
                    if let Some(pos) = session.input_buffer.iter().position(|&b| b == b'\n') {
                        let line = session.input_buffer[..pos].to_vec();
                        session.input_buffer.drain(..pos + 1);
                        session.client_version = if line.ends_with(b"\r") { line[..line.len()-1].to_vec() } else { line };
                        session.state = SshState::AwaitingKexInit;
                        // Bytes after the newline are the client's KEXINIT: fall
                        // through and parse them now rather than on the next read,
                        // which may never come if the client sent both at once.
                    } else {
                        // RFC 4253 §4.2 caps the line at 255 bytes. Without a
                        // cap a client that never sends `\n` grows this buffer
                        // until the login grace runs out.
                        if session.input_buffer.len() > transport::MAX_VERSION_LINE {
                            eprintln("[SSHD] Closing connection: identification line over 255 bytes");
                            return;
                        }
                        continue;
                    }
                }

                loop {
                    let (msg_type, payload) = match next_packet(&mut session) {
                        Ok(Some(p)) => p,
                        Ok(None) => break,
                        Err(e) => {
                            let _ = bad_packet(e);
                            return;
                        }
                    };
                    match handle_message(&mut stream, msg_type, &payload, &mut session).await {
                        Ok(MessageResult::Continue) => {}
                        Ok(MessageResult::StartShell) => {
                            let _ = run_shell_session(&mut stream, &mut session).await;
                            return;
                        }
                        Ok(MessageResult::StartExec(cmd)) => {
                            let _ = run_exec_session(&mut stream, &mut session, &cmd).await;
                            return;
                        }
                        Ok(MessageResult::Disconnect) => return,
                        Err(_) => return,
                    }
                }
            }
            Ok(ReadStep::PeerClosed) => break,
            Ok(ReadStep::ProbeDue) => {
                send_idle_probe(&mut stream, &mut session).await;
            }
            Err(e) => {
                // Timeout deaths get their own log line: on a box whose only
                // remote way in is this daemon, "why did my slot free up" has
                // to be answerable from `/var/log/herd/sshd.log` alone — that
                // log is what diagnosed boot 120.
                if e.kind() == NetErrorKind::TimedOut {
                    eprintln(&format!("[SSHD] Closing connection: {}", e.message));
                }
                break;
            }
        }
    }
}
