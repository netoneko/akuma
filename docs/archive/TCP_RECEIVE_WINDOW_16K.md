# One download at 0.22 MB/s: a 16 KiB receive window

2026-12-28, yoga7 (amd64, MT7925). Found because `apk add` in a `box build` took over 20 minutes.

**Symptom.** A 2.5 MB file from a CDN at 58-62 ms came at 218-220 kB/s. Four at once each got the same 204-218 kB/s. The same file through a proxy on the LAN: 0.75-1.1 MB/s. No loss, no driver drops, CPU idle.
`apk` spent 97 % of its time in `poll`.

**Cause.** `TCP_RX_BUFFER_SIZE` was 16 KiB for every socket. A sender may have one receive window in flight a round trip: 16384 / 0.058 = 282 kB/s at best. The constant had been cut from 64 KiB to save heap, which a server's
listener pool needs and a download pays for.

**Fix.** A socket made by `socket(2)` gets `TCP_RX_BUFFER_LARGE` (128 KiB) while a budget lasts; the kernel sets the budget (`set_large_rx_budget`, 1/64 of the heap on amd64). The allocation can fail, and then the socket has
16 KiB as before. `sockets::remove_tcp` is the one place a TCP socket leaves the set, and it returns the buffer to the budget. Listener pools keep 16 KiB.

**Result**, same file and server: 1.66 and 1.70 MB/s (7.7 times); four at once 1.51-1.57 MB/s each, 6.2 in all.

## The same day: sizes as settings, and uploads

128 KiB is still 2.2 MB/s at 58 ms, so the constants became settings (`akuma_net::tcp_mem`): `/proc/sys/net/ipv4/tcp_rmem` and `tcp_wmem`, and `SO_RCVBUF`/`SO_SNDBUF` until the socket connects. The budget is 1/8 of the heap on
amd64, and one buffer takes at most 1/8 of what is left.

**A larger send buffer made uploads slower**: 8 MB/s with 128 KiB, 0.4 MB/s with 512 KiB, pauses of 2-4 s. Two queues dropped what did not fit. The link's transmit queue holds 128 frames, and TCP offers a whole window in one poll
(`txq_dropped` 15330). Behind it the radio has 256 tokens, and the driver took a frame off the queue before it knew of a free one (`tx_failed` 67). A full queue now refuses the stack a transmit token, and the driver leaves frames
queued until it has a token. Both counters stay 0. Sockets with a send buffer above 16 KiB run smoltcp's Reno.

Yoga7, MB/s, LAN = to a workstation on the same access point, internet = Cloudflare's speed test, two runs each:

| | 16 KiB | 128 KiB | 512 KiB | 1 MiB | 2 MiB | 4 MiB | Linux, same laptop |
|---|---|---|---|---|---|---|---|
| LAN down | 0.7-2.2 | 7.0-8.3 | 10.3-10.5 | | 10.3-10.8 | 10.4-10.5 | 22.8-28.2 |
| LAN up, before | 0.5-0.9 | 7.8-8.0 | 0.4 | | 0.4 | | 20.1-22.3 |
| LAN up, after | | 6.4-7.1 | 9.2-9.4 | | 9.8-9.9 | | |
| internet down | | 9.0-9.5 | | 13.1-13.4 | | 12.8-13.2 | |
| internet up | 2.4-2.5 | 6.2 | 6.2-6.3 | | 4.7 | | |

Hence 4 MiB to receive (the round trip there was 6 ms; at 60 ms 4 MiB is what a 400 Mbit/s line needs) and 512 KiB to send. The line does 418 Mbit/s down and 53 up by a phone's speed test: uploads fill it, downloads get a quarter,
and the radio's HT20 (144 Mbit/s) is the likely limit.

## The same day: traffic inside the machine

Benched with `userspace/probes/forktest/c_stress/tcpbench.c` (`tcpbench serve PORT` at the other end), MB/s on the yoga7:

| | before | after |
|---|---|---|
| host over 127.0.0.1, one connection | 770-900 | 620-660 |
| four at once, upload | 371, 351, 1.7, 0.7 (pauses of 1 s) | 158-173 each |
| four at once, download | not measured | 193-201 each |
| host to its own LAN address | refused or timed out | 625-769 |
| box to host by that address | not measured | 597-673 |
| host to box | not measured | 498-754 |
| box to box | not measured | 484-676 |
| box to the workstation over wifi | not measured | 9.2 up, 10.6 down, as from the host |

- **Two of four connections stalled.** The loopback ring holds 32 frames and dropped the rest, like the link's queue. It now refuses a transmit token at 28.
- **The machine could not reach its own address.** The frame, and before it the ARP question, went to the access point, which sends neither back. Both now go round the ring, as Linux sends them over `lo`.
- Four uploads over wifi share it at 2.3-2.9 MB/s each. A download over loopback keeps 617 MB/s while an upload fills the wifi queue.
- One connection over loopback is slower than before; the runs vary by 20 % and the reason was not looked for.

**Open**

- 2 MiB sends slower than 512 KiB over the internet; the cause was not looked for.
- In QEMU a download gets 2 MB/s whatever the buffer, with 11 ms pauses: amd64 has no NIC interrupt, and the network thread sleeps 10 ms when idle.
- AArch64 and the tokio kernels set no budget and keep 16 KiB.
- The old rate was 218, not 282 kB/s: about 17 ms a round trip unexplained (ACK and window-update timing suspected).
- The station joins as HT20, so at most 144 Mbit/s on the air.

The analysis was cross-checked by a second reviewer (Codex) from the code and the measurements.
