# A cancelled download hung the server for good

2026-12-28. Found because eight `tcpbench serve` processes were still in `write` minutes after their clients had ended.

**Symptom.** A client that closes with unread data leaves the other end's `write` blocked for ever. `httpd` serves one connection at a time, so 40 cancelled downloads ended it: every later connection was reset, until a restart.

**Causes**, both needed for the hang:

1. **The reset was never sent.** A closed socket waits in `pending_removal`. After 30 s the sweep called `abort()` and removed the socket in the same step, but smoltcp sends the reset on the *next* poll. The peer kept
   probing a window that nobody would open.
2. **`socket_send` waited for `can_send`**, which is false on a dead connection too. So a peer that did send a reset had the same effect; a non-blocking send returned `EAGAIN` for ever.

**Fix.** The sweep aborts a closed socket that has unread data once its own data is acknowledged (Linux resets at once), and removes a socket only when it has forgotten its peer, so after the reset has left, or a second past the
30 s. `send_would_not_wait` answers for a connection that can never send again, and the send returns `EPIPE`.

**`httpd` also changed.** A silent client or a large file held up everyone: 42 s for a 6-byte file beside a 40 MB download over wifi. A request that has not come after 20 ms, a CGI script and a file above 64 KiB now go to a forked
child, at most 32. A small file is still answered without a fork. Sockets from `accept` had 16 KiB buffers whatever `tcp_wmem` said; a listener's pool now gets up to 256 KiB each, 1/64 of the remaining budget at most.

**Verified.** `crates/akuma-net/tests/close_unread.rs` fails without either half. In QEMU, small file of 6 bytes:

| | before | after |
|---|---|---|
| beside a 1 MB/s download and three silent clients | 3.5 s | 0.37 s, then 0.02 |
| after 40 cancelled downloads | connection reset, for good | 0.14 s |
| one after another | 104-108 a second | 105-108 a second |

On the yoga7 over wifi: a 40 MB file at 7.8-8.5 MB/s (2.1-2.3 before, by the larger send buffer), and a 6-byte file beside it in 0.03-0.04 s (42 s before).

**Open.** The last row is the 10 ms network poll: amd64 has no NIC interrupt (`NETPOLL_IDLE_PARK_US`), so a request waits for the next lap. The same wait limits a download in QEMU to 2 MB/s. `FUTURE_WORK.md` NT4.
