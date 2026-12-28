# One download at 0.22 MB/s: a 16 KiB receive window

2026-12-28, yoga7 (amd64, MT7925). Found because `apk add` in a `box build` took over 20 minutes.

**Symptom.** A 2.5 MB file from a CDN at 58-62 ms came at 218-220 kB/s. Four at once each got the same 204-218 kB/s. The same file through a proxy on the LAN: 0.75-1.1 MB/s. No loss, no driver drops, CPU idle.
`apk` spent 97 % of its time in `poll`.

**Cause.** `TCP_RX_BUFFER_SIZE` was 16 KiB for every socket. A sender may have one receive window in flight a round trip: 16384 / 0.058 = 282 kB/s at best. The constant had been cut from 64 KiB to save heap, which a server's
listener pool needs and a download pays for.

**Fix.** A socket made by `socket(2)` gets `TCP_RX_BUFFER_LARGE` (128 KiB) while a budget lasts; the kernel sets the budget (`set_large_rx_budget`, 1/64 of the heap on amd64). The allocation can fail, and then the socket has
16 KiB as before. `sockets::remove_tcp` is the one place a TCP socket leaves the set, and it returns the buffer to the budget. Listener pools keep 16 KiB.

**Result**, same file and server: 1.66 and 1.70 MB/s (7.7 times); four at once 1.51-1.57 MB/s each, 6.2 in all.

**Open**

- Uploads have the same ceiling: `TCP_TX_BUFFER_SIZE` is 16 KiB. Not measured.
- AArch64 and the tokio kernels set no budget and keep 16 KiB.
- `setsockopt(SO_RCVBUF/SO_SNDBUF)` succeeds and does nothing; `getsockopt` always says 128 KiB.
- The old rate was 218, not 282 kB/s: about 17 ms a round trip unexplained (ACK and window-update timing suspected).
- The station joins as HT20, so at most 144 Mbit/s on the air.
- smoltcp's reassembler keeps four gaps; losses on a longer window may hit it.

The analysis was cross-checked by a second reviewer (Codex) from the code and the measurements.
