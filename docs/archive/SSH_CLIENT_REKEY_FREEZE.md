# Akuma SSH client freeze during key re-exchange

## 2026-12-28 investigation

An interactive SSH session from an Akuma laptop could go quiet on both
directions while TCP stayed connected. A private OpenSSH 9.6p1 listener with
`RekeyLimit 16K 1s` reproduced the symptom with the unchanged static Akuma
client on Linux. The exec fixture printed `before`, slept, then printed
`after`. OpenSSH logged two `SSH2_MSG_KEXINIT sent` lines but only one
`SSH2_MSG_NEWKEYS received`. It queued the command's exit status during the
second exchange. With keepalives off the client still had only `before` when
the nine-second test deadline killed it. With one-second probes enabled it
instead reported a peer timeout after about four seconds. The PTY fixture
also printed its first marker and stalled across the next exchange.

## Causes and fixes

| Observation | Evidence and resolution |
| --- | --- |
| Rekey got no answer | Before the fix, `userspace/sshd/src/client/protocol.rs:983` dropped message 20 in `pump`. At line 785, channel setup reported it as an unexpected reply. The initial exchange and rekeys now share a transport dispatcher and exchange implementation. Either peer can initiate. The client holds application sends during the exchange, retains stdin, pins the first exchange hash and host key, and gives each direction its own NEWKEYS boundary. Strict KEX is negotiated initially and applies its sequence reset at every NEWKEYS. |
| A full TCP send buffer could stall every other operation | Old `send_payload` called `TcpStream::write_all` at line 536. Its EAGAIN and ETIMEDOUT branches retried immediately without a bound. The fake peer's full-buffer test could send a marker but the old client could not display it while blocked in the writer. An ordinary hard error after a partial send ended the old connection. An ignored global-reply send error at line 961 could leave that connection in use with a truncated packet and advanced crypto state. The new driver retains each ciphertext suffix, polls for writability and errors after 30 s of no write progress. |
| Local stdout could stall or lose output | The writes at old lines 906 and 917 ignored short writes and errors, and reported receive-window credit regardless of delivery. A delayed reader stalled the old client during a rekey. A failed output sink received no diagnostic. The new pump retains output, sends credit for bytes actually written, and reports terminal output failures. |
| Zero peer window let queued stdin grow | The old pump still drained a 512 KiB producer while the peer advertised zero. The new pump stops at 64 KiB. The fake peer reopens the window after a rekey and verifies the full input. |
| Partial traffic could defeat liveness | Old line 882 reset keepalive on any TCP read. A dripped partial SSH packet postponed the old timeout through the test. The client now requires a full authenticated packet. A live peer may still apply channel backpressure. An absolute 30 s exchange deadline ends rekey even if the peer keeps sending valid transport traffic. The client uses boot time where suspend-aware timing is available. |
| Lost wakeup | No client-side lost wakeup was found. The old `wait_for_io` used level-triggered readiness and a 250 ms retry, and the pump drained complete buffered packets before waiting. The new loop polls for pending writes and retries on a finite tick. Fragmentation and both kinds of backpressure exercised readiness on Linux. |
| Channel adjustment during setup | `expect_channel_reply` tested the recipient against the server's channel ID. A server using a different ID could leave the pump with a stale window. Setup and the pump now apply the same recipient and overflow checks. |
| Noncanonical X25519 mpint | Shared secrets beginning with redundant zero octets were hashed with those octets intact. This could produce an OpenSSH signature mismatch in the initial exchange or a later rekey. The common crypto code encodes the mpint canonically. Both Akuma binaries use the same exchange hash code. |

The Akuma daemon's `transport::message_allowed` still excludes KEXINIT in
the authenticated phase. Its bridge logs the phase error and tears down
the session. With OpenSSH's stdin held open in QEMU, an OpenSSH-initiated timed rekey
triggered the daemon's `message 20 not allowed mid-session` log. OpenSSH
exited 255 after printing only `before`. With stdin already at EOF the
bridge stopped reading incoming transport packets and the command could
finish despite the unanswered KEXINIT. Supporting server rekey requires
changes to that bridge and the server-side exchange state. The server
changes here are the shared exchange hash and canonical mpint.

## Verification

- The unmodified and modified amd64 static ELFs ran directly on Linux.
  The old client failed all 18 Linux integration cases, and the new client
  passed all 18. The suite covers timed exec and PTY rekey, OpenSSH bulk
  transfer, KEXINIT and window adjustment before an exec reply, strict and ordinary sequence
  handling, byte-fragmented and consecutive exchanges, zero channel window,
  TCP and stdout backpressure, stdout errors, client byte/time triggers,
  wrong host key on rekey, stalled rekey and partial-packet keepalive.
- The fixed Linux client completed 194 exchanges in an OpenSSH `cat` session
  and matched 3 MiB in each direction. The scripted stalled exchange stopped
  at 30.2 s despite valid transport traffic. The partial-packet fixture timed
  out at 2.2 s with one-second probes.
- The `sshd` host library passed 79 tests and `akuma-ssh-crypto` passed 53.
  Both amd64 and AArch64 static builds and amd64 Clippy completed.
- The suite also ran the amd64 client in a QEMU Akuma guest with no network
  route beyond the host loopback. Its OpenSSH bulk test matched the Linux
  transfer size and exchange count. All 15 guest cases passed. Guest mode skips the three direct
  stdout fixtures because its management SSH connection adds buffering.
  Use the [resilience test commands](../../userspace/sshd/docs/SSH_CLIENT_RESILIENCE.md#verify)
  to rerun the suite.

## Open

The loopback failure matches the reported symptom. A capture from the public
server, the laptop's actual Wi-Fi behavior, and a real suspend/resume were
outside the verification. Akuma sshd rekey remains open. Reconnect creates
a new shell or runs the remote command again.
