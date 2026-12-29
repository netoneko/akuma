# SSH client resilience

## Connect and setup

A failed TCP connect is retried up to three times with linear 500 ms backoff.
Once connected, the client uses a nonblocking socket. Version exchange, key
exchange, authentication and channel setup have a 120 s overall deadline
and a 30 s receive-idle deadline. During setup, partial reads reset the idle
deadline. The overall deadline still applies to a peer that sends fragments.
The client uses a boot-relative clock that includes suspend where the kernel
supports it, with monotonic uptime as a fallback.

## Key exchange

The same transport dispatcher handles the initial exchange, server-initiated
rekey during setup or the session, and client-initiated rekey. The client
initiates a new exchange after one hour or 1 GiB of SSH packet bytes in either
direction under the current keys. Positive `SSH_REKEY_SECONDS` and
`SSH_REKEY_BYTES` can lower those limits for testing. The rekey deadline is 30 s
from the start of the exchange and applies even when keepalive is off or the
peer keeps sending valid packets.

The first exchange hash remains the session ID. Each reply is signature
verified and must use the host key established for the connection. Each
direction switches independently after its own `NEWKEYS`. Base SSH sequence
numbers continue across exchanges. If the initial exchange negotiated
OpenSSH strict KEX, each direction resets its sequence at `NEWKEYS`, and
unexpected initial-KEX packets are rejected. The client processes messages
already in flight from before the peer's `KEXINIT`. It holds outgoing channel
data, window adjustments and global replies while rekeying, with local input
retained under the same bound as normal channel flow control.

## I/O and keepalive

The pump polls for the operations it can make progress on. It keeps partially
written SSH ciphertext queued in order with a 64 KiB limit. If queued wire
bytes make no write progress for 30 s, the client reports a transport write
timeout. Stdin buffering stops at 64 KiB while the peer's window is exhausted
or transport sending is backpressured. Remote output stays queued until local
stdout accepts it. The client returns channel window credit for bytes
actually written, so the receive window bounds queued output to 1 MiB.
The pump restores the original stdio status flags and the terminal mode
after it exits.

A complete, MAC-verified inbound SSH packet resets liveness, including a
`REQUEST_FAILURE` reply to `keepalive@openssh.com`. A TCP ACK or partial SSH
packet cannot reset the timer. Liveness tracks transport responsiveness.
A server that keeps answering probes with a zero channel window can still
apply backpressure to stdin.

After 5 s of inbound silence, the client sends a probe. After two unanswered
probes it reports `Timeout, server <host> not responding.` at the next interval
boundary, about 15 s after the last complete packet at the defaults. Use
`SSH_ALIVE_INTERVAL` in seconds (0 disables probes) and `SSH_ALIVE_COUNT_MAX`
to change the policy. The pump pauses probes during rekey and checks the
exchange deadline every pass.

## Reconnect

A transient error starts fresh TCP, key exchange, authentication and a
channel. That opens a fresh shell. A command is never sent twice: once `exec` was sent, a lost connection is an error. The default is
ten total attempts with linear backoff from 2 s, capped at 30 s.
`SSH_AUTO_RECONNECT=0` disables this, and `SSH_RECONNECT_ATTEMPTS` changes the
count. A clean remote exit or a fatal error such as a changed host key ends
the invocation.

## Verify

`sshd::client_kex`, `sshd::client_resilience` and `sshd::client_wire` contain the
host-tested transport decisions and framing.

```bash
cd userspace
cargo test -p sshd --lib --no-default-features --target x86_64-unknown-linux-gnu
```

Run the loopback integration suite from the repository root. It uses OpenSSH
and Python's `cryptography` package for its scripted peer. An unprivileged
OpenSSH daemon uses Bubblewrap for a private `/run`, devpts and home directory.

```bash
python3 scripts/ssh_client_suite.py sol-out/ssh --old-client /path/to/old/ssh
```

The suite also accepts an installed Akuma guest client and a local SSH
forward to the guest. Pass a throwaway management key already authorized in
the guest and a known-hosts file pinning that guest daemon. The suite stages
and removes its own short-lived identity and captures remote diagnostics
separately. Local stdout backpressure and failure fixtures run directly on
Linux, since the guest management connection adds its own I/O buffers.

```bash
python3 scripts/ssh_client_suite.py /bin/ssh --guest-port 2222 \
    --guest-key /path/to/test-key --guest-known-hosts /path/to/test-known-hosts
```

Use `--target-host` when the guest reaches the test listener through an
address other than QEMU user networking's `10.0.2.2`. Use `--case` to select
individual fixtures.

## Background

[SSH client rekey freeze](../../../docs/archive/SSH_CLIENT_REKEY_FREEZE.md) ·
[Client usage](SSH_CLIENT.md)
