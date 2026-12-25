# Wifi throughput theories (Astra, 2026-12-25)

A read-only source review by Codex (Astra, high reasoning), run because Akuma on the yoga7 moved
605 MB over ssh at ~0.8 MB/s. Measured the same day from the workstation: HTTP download to the yoga
0.86 MB/s, `nc` upload from it 1.2 MB/s. Theories, not findings: nothing below was run. Kept verbatim.

---


## Executive summary

**The most important finding is that Akuma is operating the Wi-Fi 7 card as a legacy 802.11a/g station, with a 20 MHz channel and no negotiated high-throughput aggregation.** There is also a compelling second bottleneck in the interaction between TCP's 16 KiB transmit buffer, the polled Wi-Fi driver, and sshd's 1 KiB writes.

I would investigate both before spending time optimizing cryptography or filesystem performance.

More importantly, **this exact performance level has already been observed in the repository's own experiments.**

### Previous measurements on the same laptop

`docs/archive/SMOLTCP_0_14_UPGRADE.md:189-211` records a particularly useful experiment on the Yoga 7, MT7925, home AP, channel 56, signal −50 to −51 dBm, transferring 16 MB of random data over SSH in both directions.

| TCP stack | Workstation → Yoga | Yoga → workstation |
|---|---:|---:|
| smoltcp 0.12 | 0.56, 0.53 MB/s | 0.31, 0.30 MB/s |
| smoltcp 0.14 | 0.54, 0.54 MB/s | **0.78, 0.81 MB/s** |
| Your observation | — | **~0.83 MB/s** |

The archived experiment also reported:

- Ping RTT of 5.0–14.1 ms.
- `tx_failed=0`.
- `rxq_dropped=0`.
- `txq_dropped=0`.
- Correct checksums in both directions.

Source: `docs/archive/SMOLTCP_0_14_UPGRADE.md:193-211`.

That is unusually good evidence. It substantially reduces the likelihood that the particular tar workload, NVMe performance, directory traversal, or a transient queue overflow explains your result. It also establishes that changing the TCP implementation alone previously improved TX throughput by **2.6×** on this hardware.

A separate investigation reports approximately 0.7 MB/s transferring 1 GiB disk images over the Yoga's Wi-Fi. (`docs/archive/YOGA7_VM_BOXES.md:99-100`)

### My ranking

| Rank | Theory | Classification | Confidence it contributes |
|---:|---|---|---|
| 1 | Legacy 802.11a/g, 20 MHz, no negotiated A-MPDU/BlockAck | Supported by source | Very high |
| 2 | 16 KiB TCP TX buffer interacting with effective ACK latency | Supported by source | High |
| 3 | Polled radio, scheduler latency and ACK-processing cadence | Supported by source | High |
| 4 | Actual firmware-selected legacy TX rate is low, or retries are excessive | Speculative | Medium-high |
| 5 | sshd's 1 KiB packets, nonblocking retry strategy and extra syscalls | Supported by source | Medium-high |
| 6 | TCP packetization, loss recovery and missing congestion control | Supported by source | Medium |
| 7 | Queue drops, TX token exhaustion, insufficient backpressure | Supported by source | Medium-low for this transfer |
| 8 | BKL contention, global stack locking and per-packet processing | Supported by source | Medium-low |
| 9 | SSH AES-CTR/HMAC CPU cost | Speculative | Low |
| 10 | ext2 read path, tar and pipe throughput | Speculative | Low |

Software CCMP, a one-frame-at-a-time TX ring, a hard-coded 6 Mbps unicast rate, and interrupt coalescing are specifically addressed below. The current source gives good reasons to deprioritize all four.

I performed a read-only source review. No builds, benchmarks, target commands, network access or file changes were performed. I used the Akuma tree and its documentation, without consulting GPL/LGPL source. The tree pins smoltcp 0.14.0 as an external dependency, so my conclusions about its internals use Akuma's integration and its archived upgrade investigation. (`Cargo.lock:2133-2135`)

---

# 1. Transmit path

For readability, source citations below use these directory abbreviations. All line numbers refer to the supplied checkout.

| Prefix | Directory |
|---|---|
| `K/` | `crates/akuma-kernel-amd64/src/` |
| `D/` | `crates/akuma-drivers-amd64/src/` |
| `M/` | `crates/akuma-mt7925/src/` |
| `W/` | `crates/akuma-ieee80211/src/` |
| `N/` | `crates/akuma-net/src/` |
| `NIC/` | `crates/akuma-net-nic/src/` |
| `G/` | `crates/akuma-syscalls-glue/src/` |
| `S/` | `userspace/sshd/src/` |
| `C/` | `userspace/akuma-ssh-crypto/src/` |
| `U/` | `userspace/libakuma/src/` |

## 1.1 Overall architecture

The default Yoga overlay boots with `mt7925wifi`, and the amd64 driver feature pulls in the Wi-Fi, MT7925, IEEE 802.11, WPA and DMA crates. The hardware driver adopts the card, registers the Wi-Fi backend and installs its TX wake callback. The kernel supplies its frame queues to `ExternalDevice::Queued`, wrapped by `LoopbackAwareDevice`.

Sources: `overlays/yoga7/grub.cfg:31-36`, `crates/akuma-drivers-amd64/Cargo.toml:37-43`, `D/mt7925.rs:390-394,506-508`, `D/mt7925_sta.rs:173-188`, `D/wifi.rs:320-347`, `K/net.rs:1053-1071`, `N/smoltcp_net/init.rs:71-98`.

The resulting bulk data path is:

```text
ext2 / NVMe
    ↓ read()
tar
    ↓ write(stdout)
kernel pipe
    ↓ read(), at most 1024 bytes
sshd session process
    ↓ SSH channel framing, AES-128-CTR, HMAC-SHA256
sendto() — nonblocking
    ↓
Akuma socket layer
    ↓ 16 KiB TCP TX buffer
smoltcp
    ↓ IPv4/TCP/Ethernet
QueuedDevice
    ↓ 128-frame software TX queue
MT7925 station daemon on CPU 0
    ↓ Ethernet → QoS 802.11 + LLC/SNAP
WFDMA TX ring 0
    ↓ hardware CCMP, rate selection, MAC retries
radio → AP → workstation
```

The reverse path carries TCP ACKs, and independently SSH channel window adjustments.

## 1.2 File reading and tar

One qualification concerning tar itself. The in-tree `userspace/tar` executable supports extraction only. Its library contains archive-writing helpers, but the CLI rejects creation. Consequently, I cannot identify the exact `tar cf` implementation or its write block size from that executable. I assume the command resolved to another installed tar implementation. I did not inspect its source.

Sources: `userspace/tar/src/main.rs:1-4,80-83`, `userspace/tar/src/write.rs:124-174`.

For ordinary file reads, the relevant Akuma path is clear.

| Stage | Work, copies and synchronization | Source |
|---|---|---|
| `read()` | amd64 chunks large regular-file reads into requests of up to 64 KiB. | `crates/akuma-syscalls-glue-amd64/src/lib.rs:54,203-233` |
| FD lookup | IRQ-masked descriptor-table lock, descriptor clone. | `G/fs.rs:443-451`, `crates/akuma-exec/src/process/fd.rs:327-330` |
| VFS | Regular-file BKL carve-out, allocate and zero a temporary buffer of up to 64 KiB. | `G/fs.rs:750-769` |
| Mount lookup | Resolve the open inode through namespace override and mount locks, with a global mount-table fallback. | `crates/akuma-vfs-glue/src/lib.rs:981-1001,1015-1028` |
| ext2 | Take filesystem state read lock, read inode, resolve logical blocks into a temporary vector. | `crates/akuma-ext2/src/ext2.rs:1763-1766,3750-3758,3791-3799` |
| Cache hit | Acquire block-cache lock, memcpy the required part of each block into the read buffer. | `crates/akuma-ext2/src/ext2.rs:3817-3836` |
| Cache miss | Collect physically contiguous uncached blocks, allocate a run buffer, read that run, copy to output and populate cache. | `crates/akuma-ext2/src/ext2.rs:3847-3884` |
| Return | Copy kernel buffer to tar's userspace buffer and update the FD position. | `G/fs.rs:765-789` |

An important distinction regarding your cache observation is that this ordinary read path explicitly reaches the ext2 **block cache**. A warm file-page cache used for mappings does not, by itself, establish that every ordinary read hits this particular cache.

## 1.3 tar stdout → sshd

The default sshd enables `fork-sessions` and libakuma's `linux-abi`. An ordinary non-PTY SSH exec uses a pipe. The spawn implementation creates stdout and stdin pipes, forks and duplicates the output pipe onto both stdout and stderr.

Sources: `userspace/sshd/Cargo.toml:20-24,84-88`, `S/protocol.rs:475-488`, `U/lib.rs:2305-2345`.

This matters because there is a kernel pipe between the producing process and sshd.

| Stage | Work and limits | Source |
|---|---|---|
| tar `write()` | Syscall enters with BKL. Non-console write reaches shared glue. | `K/usermode.rs:555-559,1123-1128`, `crates/akuma-syscalls-glue-amd64/src/lib.rs:249-253` |
| Kernel bounce | Allocate and zero up to 64 KiB. Copy from tar's userspace buffer. | `G/fs.rs:1415-1421,1551-1564` |
| Pipe insertion | IRQ-masked global `PIPES` lock. Copy into pipe's byte deque. Default capacity **64 KiB**. Wake readers after unlocking. | `G/pipe.rs:55-65,202-221`, `crates/akuma-pipe/src/lib.rs:42,140-146` |
| Full pipe | Short write if some progress was made. Otherwise register writer and park until space becomes available. amd64 has a one-second safety backstop for untimed parks. | `G/fs.rs:1779-1821`, `K/sched.rs:686-704`, `K/boot.rs:247` |
| sshd `read()` | Nonblocking read. Allocate another bounce buffer, lock pipe, remove bytes, wake writers and copy to sshd userspace. Empty pipe returns `EAGAIN`. | `G/fs.rs:896-928,944-958`, `G/pipe.rs:281-285` |
| Pipe extraction | The pipe implementation removes bytes with a `pop_front()` loop. | `crates/akuma-pipe/src/lib.rs:155-164` |

The VFS BKL carve-out on `write()` is restricted to real files and block devices. A pipe write retains the normal kernel locking regime. (`G/fs.rs:1514-1519`)

There is also edge-triggered epoll bookkeeping after pipe reads and short writes. With `sc-epoll`, this takes the IRQ-masked `EPOLL_TABLE` lock and walks registered instances to reset the relevant edge, even though this sshd loop uses ordinary polling. (`G/fs.rs:948-957,1795-1797,1817-1819`, `G/poll.rs:295-335,363-366`)

## 1.4 sshd's output loop

**The stdout buffer is only 1,024 bytes.** (`S/protocol.rs:959`)

The session sets all three endpoints nonblocking. Every iteration of the live bridge:

1. Checks child exit with nonblocking `wait4`.
2. Checks session lifetime.
3. Computes the permitted stdout read size from the client's SSH channel window.
4. Reads up to 1,024 bytes.
5. Copies and encrypts that data and writes the whole SSH packet, retrying partial writes.
6. Attempts a socket read of up to 512 bytes for incoming SSH messages.
7. Explicitly yields only if neither direction made progress.

Sources: `S/protocol.rs:985-1004,1034-1094,1226-1249,1307-1312`, `U/lib.rs:2755-2768`.

### SSH flow control

The remote client's initial channel window is recorded from `CHANNEL_OPEN`. The server decrements it by application bytes sent. Incoming `WINDOW_ADJUST` messages replenish it.

The server advertises its own 1 MiB inbound window and 16 KiB maximum packet size. Those are relevant to the reverse transfer. The client's window controls this outbound transfer.

Sources: `S/protocol.rs:1507-1530,1603-1608,1796-1804`, `S/transport.rs:174-183`.

### Encryption and copies

The selected algorithms are:

| Property | Value |
|---|---|
| Cipher | AES-128-CTR |
| MAC | HMAC-SHA2-256 |
| MAC size | 32 bytes |
| Compression | None |
| Cipher block size used for framing | 16 bytes |

Sources: `S/protocol.rs:61-65,1668-1679,1733-1737`, `S/crypto.rs:10-14`, `C/crypto.rs:13-32,171-205`.

For each 1 KiB stdout read:

- `cook_output()` allocates a vector and copies the input even in the non-PTY case.
- `send_channel_data()` creates a new vector and copies the data again into a length-prefixed SSH channel message.
- `build_encrypted_packet()` allocates another vector and copies that message into the packet.
- It writes randomized padding, computes HMAC over the sequence number and plaintext packet, encrypts the packet in place and appends the MAC.

Sources: `S/protocol.rs:832-844,1746-1759,1796-1804`, `C/crypto.rs:110-118,171-205`.

For a full read, the exact framing calculation is:

| Component | Bytes |
|---|---:|
| Application data | 1,024 |
| SSH channel message fields | 9 |
| SSH packet length and padding-length fields | 5 |
| Padding | 18 |
| MAC | 32 |
| **Total TCP payload submitted** | **1,088** |

That represents 6.25% overhead before TCP/IP, Wi-Fi framing and radio airtime.

At your observed rate, sshd must process approximately **814 full output iterations per second**. Smaller reads increase that number.

### A particularly interesting wait behavior

The write loop repeatedly calls `poll_write()` until the whole encrypted packet is accepted. On `WouldBlock`, the future returns `Pending`. (`S/protocol.rs:376-384`, `S/main.rs:72-80`)

The default forked session executor then waits using `poll()` on its registered FDs.

**Every registered FD requests `POLLIN` only.**

The connection and child stdout are registered. There is no corresponding `POLLOUT` request when the TCP send buffer is full. The timeout starts at 1 ms and increases by 1 ms per consecutive unsuccessful poll, reaching 50 ms.

Sources: `S/main.rs:409-433,527-590`, `S/protocol.rs:926-936`.

This creates two different possible performance problems:

- If tar has already filled the pipe, stdout remains readable. The poll can return immediately, causing the blocked socket write to be retried repeatedly.
- If stdout is empty and the client has no inbound SSH data, a newly writable TCP socket does not satisfy the requested readiness condition. Progress can become timeout-dependent.

The kernel does register socket wakers, but its TCP readiness calculation only checks `can_send` when requested. (`G/poll.rs:602-605,632-642`)

This is a strong candidate for improvement regardless of how much of the current throughput it explains.

---

## 1.5 sshd → kernel TCP

The SSH stream ultimately invokes `libakuma::send()`, which issues `SENDTO` without a destination, using the established socket.

Sources: `U/net.rs:293-300`, `U/lib.rs:1218-1226`, `K/usermode/dispatch.rs:862-870`.

### Locks and copies

| Operation | Behavior | Source |
|---|---|---|
| Kernel entry | Acquire BKL. | `K/usermode.rs:555-559` |
| Network carve-out | `NetBklGuard` drops BKL around native network syscall body and reacquires it on return. amd64 explicitly enables `bkl-smp`. | `G/net.rs:64-106,626-640`, `crates/akuma-kernel-amd64/Cargo.toml:485`, `crates/akuma-syscalls-glue/build.rs:13-16` |
| Network bounce buffer | Allocate zeroed vector, maximum 64 KiB, with a one-page fallback. Copy userspace encrypted bytes into it. | `G/net.rs:10-15,41-62,640-649` |
| FD lookup | IRQ-masked FD-table lock. Nonblocking check takes the table, cloexec and nonblock locks together. | `G/net.rs:1746-1749,1766-1769`, `crates/akuma-exec/src/process/fd.rs:28-42,327-330,406-408` |
| Socket lookup | Preemption guard and global `SOCKET_TABLE` spinlock to obtain TCP handle. | `N/socket.rs:384-391,1590-1597` |
| Check space | Separate preemption guard and `NETWORK` spinlock around `can_send`. A full nonblocking socket returns `EAGAIN` here. | `N/socket.rs:1599-1604`, `N/smoltcp_net/poll.rs:413-425` |
| Enqueue | Acquire `NETWORK` again, recheck `can_send`, use `send_slice` to copy into TCP TX buffer. Short writes possible. | `N/socket.rs:1612-1617` |
| Wake | Reacquire socket table, take per-socket waker lock and drain registered wakers. | `N/socket.rs:1619-1625,333-347` |
| Push traffic | Synchronously call `smoltcp_net::poll()` before returning. | `N/socket.rs:1627-1629` |
| Short write or EAGAIN | Rearm epoll output readiness when enabled. | `G/net.rs:705-720`, `G/poll.rs:295-325,363-366` |

There is additional socket lookup overhead because the guarded TCP accessors validate a handle by iterating the socket set before accessing it. (`N/smoltcp_net/stream.rs:38-40,68-83`)

A detail worth measuring is that the network bounce allocation and user copy happen **before** the socket discovers that it cannot send. A failed retry can therefore repeat the allocation, zeroing and copy of the same ciphertext.

### TCP configuration

| Setting | Current implementation |
|---|---|
| smoltcp | 0.14.0 |
| TCP TX buffer | **16,384 bytes** |
| TCP RX buffer | **16,384 bytes** |
| Nagle | Disabled |
| Local delayed ACK timer | 10 ms |
| Congestion controller | None |
| Socket set initial limit | 128 |
| Socket set ceiling | 256 |
| Queued NIC Ethernet MTU | 1,514 bytes |
| IPv4 MTU | 1,500 bytes |
| Expected ordinary IPv4 TCP MSS | 1,460 bytes before TCP options, subject to peer MSS |
| Default peer MSS when unspecified | 536 bytes |

Sources: `N/smoltcp_net/consts.rs:8-33`, `N/smoltcp_net/sockets.rs:152-177`, `NIC/queued.rs:283-287`, `crates/akuma-net/Cargo.toml:61`, `docs/archive/SMOLTCP_0_14_UPGRADE.md:33-42,85-90`.

The accepted connections use the same socket creation routine as the listener pool. (`N/socket.rs:294-305,1320-1334`)

**There is a misleading socket-option implementation.**

`SO_SNDBUF` and `SO_RCVBUF` setters accept the request and return success without resizing anything. Their getters return 131,072 bytes.

Sources: `G/net.rs:938-940,1116-1117`.

Consequently, using a transfer program's socket-buffer option cannot actually enlarge these buffers in this checkout.

---

## 1.6 smoltcp → Wi-Fi software queue

### Stack polling

`smoltcp_net::poll()` disables preemption, takes the global `NETWORK` spinlock, reads the current time, checks link generation and invokes `iface.poll()`.

It also handles DHCP state, garbage collection and socket lifecycle maintenance. It releases the network lock before ringing the queued NIC's deferred TX doorbell. When smoltcp reports socket state changes, it walks the socket table and wakes registered waiters.

Sources: `N/smoltcp_net/poll.rs:24-70,144-163,210-243,280-293`.

The upgrade investigation notes that smoltcp 0.14 repeats egress processing until no socket changes state. Multiple queued segments can therefore leave during one interface poll. (`docs/archive/SMOLTCP_0_14_UPGRADE.md:33`)

This matters when interpreting the kernel's outer poll budget. A `poll()` call is not synonymous with one transmitted TCP segment.

### Frame production and queueing

| Stage | Behavior | Source |
|---|---|---|
| TX token | `LoopbackAwareDevice::transmit()` always offers a token. | `NIC/loopback.rs:452-461` |
| Frame assembly | smoltcp produces the Ethernet frame in the queued device's 1,536-byte TX scratch buffer. | `NIC/queued.rs:258-269,295-303` |
| Loopback check | Frames addressed to loopback are diverted. Normal LAN traffic continues to the external device. | `NIC/loopback.rs:503-525` |
| Queue insertion | Try TX spinlock up to 1,024 times, then copy scratch frame into FIFO slot. | `NIC/queued.rs:62-76,96-104,306-312` |
| Queue capacity | 128 frames per direction by default. Boot-configurable from 1 to 256 with `wifiq=N`. | `NIC/queued.rs:50-60,165-181`, `D/wifi.rs:294-303` |
| Notification | Set atomic pending flag, release `NETWORK`, try-lock active queue and doorbell, call station's wake function. | `NIC/queued.rs:194-206,248-256`, `N/smoltcp_net/poll.rs:235-238`, `D/mt7925_sta.rs:173-177,273-278` |

**There is no effective downstream TX backpressure at this boundary.**

If the software queue is full or its lock cannot be obtained, the frame is counted as dropped, but the device returns the result of the frame-generation closure anyway. smoltcp has already emitted the packet from its perspective. TCP has to recover the loss later.

Source: `NIC/queued.rs:295-314`.

---

## 1.7 Station daemon → WFDMA → radio

The MT7925 station is a dedicated kernel daemon pinned to CPU 0. It holds the card's `Spinlock` for its lifetime. No other normal network context directly operates the card. (`D/mt7925_sta.rs:198-209,507-519`)

Each connected lap:

1. Takes the command-request lock briefly.
2. Drains incoming data and event rings.
3. Checks liveness, link state and rekey traffic.
4. Wakes netpoll if it delivered incoming Ethernet frames.
5. Removes up to `LINK.capacity()` outbound frames.
6. Publishes statistics under the status lock, including DMA ring snapshots.
7. Parks for **2 ms** when associated, or 50 ms when disconnected.

A pending TX doorbell can end that park early.

Sources: `D/mt7925_sta.rs:72-77,285-289,319-321,532-575,1228-1246,1310-1329`, `K/sched.rs:798-827`.

### Per transmitted frame

| Step | Work and limits | Source |
|---|---|---|
| Dequeue | Bounded TX spinlock acquisition. Copy FIFO slot into local Ethernet buffer. | `NIC/queued.rs:107-115,231-234`, `D/mt7925_sta.rs:1313-1325` |
| Encapsulation | Construct a new QoS ToDS data frame in a 1,600-byte local buffer. TID 0, 26-byte MAC header, 8-byte LLC/SNAP. Copy Ethernet payload. | `D/mt7925_sta.rs:1428-1439`, `W/sta.rs:228-248` |
| Protection | Set Protected bit and TX descriptor protect flag. Use AP WTBL entry. | `D/mt7925_sta.rs:1429-1440` |
| Reap | Read TX0 DMA index through MMIO and advance descriptor tail. | `M/bringup.rs:780-785`, `M/dma.rs:175-185` |
| Token | Allocate a free frame-buffer token from bitmap. Fail synchronously if unavailable. | `M/bringup.rs:780-796`, `M/tokens.rs:28-65` |
| TX descriptor | Build 32-byte TXD plus 32-byte TXP. BE queue, one MSDU, retry-count field set to 15. | `M/tx.rs:16-29,55-109` |
| DMA submission | Copy TXWI and frame into DMA slot. Write four descriptor words, fence and write CPU index to ring doorbell. | `M/dma.rs:241-267`, `D/mt7925.rs:144-156,170-188` |
| Device | WFDMA consumes descriptor and TXWI. MAC subsequently fetches frame, assigns sequence number and performs CCMP. | `M/tx.rs:1-14` |

The DMA memory accessors also use atomic runtime borrow guards around descriptor cells and buffer accesses. (`crates/akuma-dma/src/lib.rs:178-218,259-261,291-293`)

### Actual ring sizes

| Resource | Descriptors | Usable buffer slots | Slot size |
|---|---:|---:|---:|
| TX0 data | 2,048 | **256** | 2,048 B |
| WM command | 256 | 8 | 4,096 B |
| Firmware download | 128 | 16 | 4,096 B |
| RX0 events | 512 | 32 | 2,048 B |
| RX2 data | 1,536 | 128 | 2,048 B |

Source: `M/dma.rs:60-115`.

TX0 additionally reserves one descriptor to distinguish full from empty. The effective frame limit is the token pool, with `wifitx=N` configurable between 1 and 256. The maximum frame inside a DMA slot is 1,984 bytes after the TXWI.

Sources: `M/dma.rs:249-257`, `M/tokens.rs:10-38`, `D/mt7925.rs:462-466`.

The driver does **not** synchronously wait for each ordinary data frame to be acknowledged. It submits multiple frames using separate tokens. The wait of up to 200 ms for EAPOL message 4 belongs to key installation and rekey handling. (`D/mt7925_sta.rs:1118-1139,1313-1325,1346-1356`)

### Copy inventory

For an ordinary successful tar-to-radio transfer, I count approximately **13 payload transfers or materializations between tar's existing user buffer and the DMA frame**, including two inside the TCP stack boundary.

| # | Copy |
|---:|---|
| 1 | tar userspace → kernel write bounce |
| 2 | Write bounce → pipe |
| 3 | Pipe → read bounce |
| 4 | Read bounce → sshd userspace |
| 5 | sshd buffer → `cook_output` vector |
| 6 | Cooked vector → SSH channel payload |
| 7 | Channel payload → encrypted packet buffer |
| 8 | Encrypted userspace packet → network syscall bounce |
| 9 | Bounce → TCP TX storage |
| 10 | TCP storage → serialized Ethernet scratch frame |
| 11 | Ethernet scratch → software TX queue |
| 12 | Software TX queue → station Ethernet buffer |
| 13 | Ethernet payload → 802.11 local frame |
| 14 | 802.11 frame → DMA slot |

That is **14 logical copies/materializations** when counting both TCP buffer insertion and serialization separately. The corresponding source sites are in sections 1.2–1.7 above. The exact machine-level count inside external smoltcp and allocator reallocations cannot be established from this tree alone.

There are additionally the filesystem read copies, vector zeroing and growth, cipher and MAC passes, and possible repeated copies on partial writes and `EAGAIN`.

At 0.83 MB/s, even fourteen full payload copies represent only about 12 MB/s of logical copying. I would investigate the per-operation overhead, allocation cost and synchronization well before treating raw memory bandwidth as the limiting resource.

---

# 2. ACK and completion path

There are three independent feedback mechanisms here.

| Feedback | Purpose |
|---|---|
| 802.11 MAC ACK | Confirms reception of a wireless frame by the AP. |
| TX-free notification | Returns the host's DMA frame-buffer token. |
| TCP ACK | Advances the TCP send window and allows reuse of TCP TX storage. |

SSH `WINDOW_ADJUST` provides a fourth, application-level flow-control mechanism.

Confusing these leads to several plausible but incorrect diagnoses.

## 2.1 MAC ACK and TX-free

The hardware handles normal MAC acknowledgement and retry behavior.

Normal IP data uses `pid=None` and `fixed_rate=None`. The descriptor requests no per-frame TX status. TX-free notifications return tokens independently of ordinary host TX-status requests.

Sources: `D/mt7925_sta.rs:1322-1325,1433-1440`, `M/tx.rs:28-42,81-108,201-211`.

The station eventually polls the RX data and event rings. Both paths process TX-free messages and TX status records. `note_tx()` releases tokens and stores the most recent reported status. (`M/bringup.rs:688-726,729-741`)

One particularly useful detail is that the TX-free parser explicitly **skips headers containing retry counts**. (`M/tx.rs:122-148`)

Therefore, a report of zero `tx_failed` cannot establish that the radio is successfully delivering every frame without retries. That counter measures host-side enqueue failure.

## 2.2 Workstation TCP ACK → smoltcp

The workstation sends a TCP ACK, the AP forwards it wirelessly, and the MT7925 receives it.

| Stage | Work and synchronization | Source |
|---|---|---|
| DMA arrival | Device fills RX2 buffer or event entry and sets DMA-done. | `M/dma.rs:310-334` |
| Discovery | Station polls descriptors. No host NIC interrupt wakes it directly. | `M/bringup.rs:7-17`, `D/mt7925.rs:454-460` |
| Drain | Up to 64 data-ring buffers and 64 event-ring buffers per lap. | `D/mt7925_sta.rs:76-77,438-456` |
| RX copy | Copy up to 2,048 bytes from DMA to card RX/event buffer, rearm descriptor, fence and update RX CPU index. | `M/bringup.rs:125,688-697,732-741`, `M/dma.rs:337-345` |
| Descriptor parsing | Reject unsuitable frames, FCS/security errors and encrypted frames lacking replay information. | `M/scan.rs:371-413` |
| Plain frame | Copy into another 2,048-byte local buffer and clear Protected bit after hardware decryption. | `D/mt7925_sta.rs:458-468` |
| Replay check | Track packet number by key and TID, reject non-increasing values. | `D/mt7925_sta.rs:470-486`, `W/ccmp.rs:92-106` |
| Ethernet reconstruction | Extract data, allocate local Ethernet frame, copy addresses, ethertype and payload. | `W/sta.rs:269-306`, `D/mt7925_sta.rs:489-505` |
| RX FIFO | Bounded RX spinlock acquisition, copy into software queue, count failures. | `NIC/queued.rs:96-104,221-228` |
| Notification | Call `wake_netpoll()` after delivering frames. | `D/mt7925_sta.rs:1310-1312` |
| Stack RX | Copy queue entry to 2,048-byte scratch, check loopback/martian and ingress policy, pass borrowed bytes to smoltcp. | `NIC/device.rs:60-61`, `NIC/queued.rs:289-293`, `NIC/loopback.rs:396-449,486-495` |
| TCP ACK handling | Interface poll under `NETWORK` updates TCP state. Productive polls increment `POLL_COUNT` and wake socket waiters after unlocking. | `N/smoltcp_net/poll.rs:33-65,221-243,280-293` |
| Sender resumes | Next sshd send checks `can_send` and copies more bytes into available TX space. | `N/socket.rs:1599-1629` |

That is approximately five host-side frame copies for an ordinary incoming ACK before parsing by the TCP stack. The ACK is small, so processing latency is much more interesting than the copied byte count.

## 2.3 Which poll interval actually matters?

There are several distinct clocks.

| Component | Current behavior | Source |
|---|---|---|
| MT7925 associated station | 2 ms nominal polling park, interruptible by software TX wake | `D/mt7925_sta.rs:72-77,273-277,563-567` |
| MT7925 disconnected | 50 ms | `D/mt7925_sta.rs:72-73,567` |
| Kernel network daemon | Up to 64 productive polls, yield when productive, park only when idle | `K/net.rs:549-566,683-695` |
| Kernel network idle park | Default 10 ms, configurable maximum 10–1,000 ms | `K/net.rs:489-519`, `crates/akuma-power/src/ctl.rs:35,336-339` |
| TCP delayed ACK | 10 ms maximum, with immediate-ACK conditions | `N/smoltcp_net/sockets.rs:155-176` |
| Default blocking socket wait | 64-poll drain, four fruitless rounds, epoch guard, promiscuous wait | `crates/akuma-net-yarn/src/lib.rs:66-84,205-218,416-437`, `N/socket.rs:703-729,771-796` |
| sshd pending future | `POLLIN` wait, 1–50 ms adaptive timeout | `S/main.rs:550-590` |
| Kernel `ppoll` | One stack poll per lap, waiter registration, deadline-limited park | `G/poll.rs:1827-1897,1928-1941`, `crates/akuma-net-yarn/src/lib.rs:235-245,458-465` |
| amd64 periodic tick | 10 ms | `crates/akuma-lapic-amd64/src/lib.rs:52` |
| amd64 parked deadline | One-shot timer on halted cores. Busy userspace can defer service until a tick. | `K/sched.rs:798-810`, `K/lapic.rs:458-509` |

Several subtleties matter.

**The station's 2 ms is a requested sleep deadline.** It can wake earlier because of a software TX notification, or later because the scheduler has not run it.

**The network daemon's 10 ms is an idle maximum under the default configuration.** Incoming Wi-Fi frames explicitly wake it. Send and nonblocking receive syscalls also call the stack themselves. (`K/net.rs:683-709`, `N/socket.rs:1627,1671-1678,1726`)

**The blocking socket wait policy is largely bypassed by sshd.** Its stream is nonblocking. A different benchmark using blocking TCP will exercise different scheduling behavior.

For a blocking application, the default `WaitMachine` computes a 3 ms backstop, but the promiscuous park dispatches to `blocking_relax()` without using that deadline. amd64 yields first on wireless and may then halt until an interrupt or scheduled deadline.

Sources: `N/socket.rs:771-796`, `N/wait_hooks.rs:22-34,55-69`, `K/net.rs:214-233`, `K/sched.rs:2121-2153`.

Finally, the current `ppoll` code gives input-only wake-capable sockets and pipes a 100 ms safety backstop, with the caller's shorter timeout taking precedence. This is relevant to sshd's adaptive timeout. (`G/poll.rs:112-150,1845-1859`, `crates/akuma-net-yarn/src/lib.rs:458-465`)

---

# 3. Ranked theories and proposed experiments

## 1. Legacy 802.11a/g and absence of high-throughput aggregation

**Classification: supported by source. Confidence: very high.**

This is the largest architectural performance limitation.

The MT7925 association request explicitly selects either:

- `ASSOC_TAIL_5G_LEGACY`
- `ASSOC_TAIL_2G_LEGACY`

The 5 GHz request advertises the eight legacy OFDM rates, RSN and WMM. There are no HT, VHT or HE capabilities. The 2.4 GHz request advertises legacy b/g rates.

Sources: `D/mt7925_sta.rs:1038-1045`, `W/sta.rs:41-62`.

The firmware receives consistent configuration:

- Legacy PHY mode.
- Legacy rate-adaptation bitmap.
- Legacy peer record.
- 20 MHz channel width.
- WMM enabled.
- Receive header translation disabled.

Sources: `M/join.rs:52-94,168-194,209-218,273-316`.

The station counts received action and BAR frames but has no corresponding host BA negotiation or reorder implementation in this path. The existing RX investigation independently records the absence of ADDBA negotiation, BA records and per-TID reorder queues.

Sources: `D/mt7925_sta.rs:1254-1257`, `docs/archive/WIFI_RX_STALL.md:70-81`.

The TX descriptor submits one MSDU. (`M/tx.rs:95-108`)

### Expected effect

Legacy 802.11a/g tops out at 54 Mbps PHY rate, or 6.75 MB/s before any overhead. Even ideal legacy operation cannot reach your Linux throughput of tens of MB/s.

For unaggregated 1–1.5 KiB packets, each successful transmission pays for contention, preamble, interframe spacing and MAC acknowledgement. Reverse TCP ACK traffic consumes additional airtime.

My approximate engineering estimates for reasonably clean conditions are:

| Actual PHY rate | Plausible application throughput |
|---:|---:|
| 6 Mbps | 0.45–0.65 MB/s |
| 12 Mbps | 0.8–1.1 MB/s |
| 24 Mbps | 1.3–2.0 MB/s |
| 54 Mbps | 2.0–3.5 MB/s |

These are estimates based on legacy airtime, with substantial variation from contention, frame length, retries and reverse ACK behavior. Your result is consistent with a roughly 12 Mbps effective legacy link, or a faster link that spends much of its time waiting.

Legacy mode explains the missing order of magnitude. It does not independently establish why this transfer settles at 0.8 MB/s.

### Cheap experiment

Inspect the AP's associated-client details during a large transfer. If available, record:

- Negotiated station mode.
- Channel width.
- Actual receive rate at the AP from the Yoga.
- Packet retries.
- Aggregation and BA statistics.

A separate monitor-mode capture of association and data frames would be even more useful. Look for HT/VHT/HE capabilities, ADDBA exchanges, aggregation and actual radiotap rates.

Compare the same AP, location and workstation with the laptop running Linux.

### Change if confirmed

I would make this the main driver development project.

| File | Change |
|---|---|
| `W/sta.rs` | Implement HT capability and subsequent VHT/HE capability advertisement, plus BA action-frame construction and parsing. |
| `crates/akuma-ieee80211/src/beacon.rs` | Parse AP capabilities and operating parameters needed for negotiation. |
| `M/join.rs` | Program matching HT/VHT/HE station capability records, MCS/rate masks, channel width and firmware BA state. |
| `D/mt7925_sta.rs` | Negotiate BA sessions, manage their lifecycle, handle ADDBA/DELBA/BAR and reconfiguration. |
| `M/tx.rs` | Support aggregation-compatible descriptor settings and expose aggregate/retry statistics. |
| `M/scan.rs`, `M/dma.rs` | Support the required receive formats and buffer sizes. |

Start with **HT20 plus working BlockAck and A-MPDU**. Then add VHT or HE and wider channels. Introducing every Wi-Fi 7 feature at once would make fault isolation unnecessarily difficult.

---

## 2. The 16 KiB TCP transmit buffer and effective ACK latency

**Classification: supported by source. Confidence: high.**

The source explicitly records a reduction from 64 KiB to 16 KiB in each direction to save memory. (`N/smoltcp_net/consts.rs:28-33`)

A sender has to retain unacknowledged TCP data. Its sustainable throughput is bounded approximately by:

**Throughput ≤ usable bytes in flight / effective ACK round-trip time**

For a 16,384-byte send buffer:

| Effective ACK RTT | Maximum throughput from that buffer |
|---:|---:|
| 1 ms | 16.38 MB/s |
| 2 ms | 8.19 MB/s |
| 5 ms | 3.28 MB/s |
| 10 ms | 1.64 MB/s |
| 15 ms | 1.09 MB/s |
| **20 ms** | **0.819 MB/s** |
| 30 ms | 0.546 MB/s |
| 50 ms | 0.328 MB/s |

The match between your observation and the 20 ms row is striking.

Accounting for SSH's 1,088-byte encrypted packets, the TX buffer holds almost exactly 15 complete SSH packets. That represents 15,360 bytes of application data. Turning the window over every 18–19 ms produces approximately your observed rate.

The earlier Yoga ping measurement of 5–14 ms makes this credible, especially once ACK scheduling, radio contention, socket polling and userspace resumption are included. (`docs/archive/SMOLTCP_0_14_UPGRADE.md:193-197`)

It remains a hypothesis until measured under load.

### Cheap experiment

Run one, two and four concurrent large transfers from the Yoga, using independent SSH connections.

| Result | Interpretation |
|---|---|
| One flow 0.8, two flows 1.5, four flows 2–3 MB/s | Strong evidence for a per-connection window, scheduling or application limit. |
| Aggregate stays near 0.8 MB/s | Shared radio, driver or CPU bottleneck becomes more likely. |
| Aggregate falls and retransmissions rise | Queueing, loss or contention becomes more likely. |

Also capture TCP on the workstation during a single transfer. Measure the number of unacknowledged bytes, data burst sizes, advertised receive window, ACK spacing and idle gaps.

A repeating pattern of approximately 16 KiB of new sequence space followed by a wait would strongly support this theory.

Do not rely on `SO_SNDBUF` for the experiment, given the no-op setter and misleading getter. (`G/net.rs:938-940,1116-1117`)

### Change if confirmed

In `N/smoltcp_net/consts.rs`, test:

- TX 64 KiB, RX unchanged.
- TX 128 KiB, RX unchanged.
- TX 256 KiB for a separate experiment.

At 20 ms effective RTT, these give theoretical per-flow ceilings of 3.28, 6.55 and 13.1 MB/s respectively.

I would eventually implement tunable or workload-dependent allocation in `N/smoltcp_net/sockets.rs` and truthful socket-buffer options in `G/net.rs`.

Memory is a legitimate constraint. A blanket increase to 128 KiB in both directions across 256 sockets would consume 64 MiB just for TCP buffers. Listener pools also preallocate sockets. (`N/smoltcp_net/consts.rs:8-33`, `N/socket.rs:294-305`)

I would test TX growth first and watch queue drops closely. A larger TCP buffer increases the amount of traffic one poll can hand to the Wi-Fi queue.

---

## 3. Polled MT7925 and scheduler-induced ACK latency

**Classification: supported by source. Confidence: high.**

The radio's host interrupt is disabled throughout operation. PCI INTx is masked. The driver polls descriptors and acknowledges interrupt-status bits manually.

Sources: `M/bringup.rs:7-17,290-313,361-372`, `D/mt7925.rs:454-460`.

This means:

- Incoming TCP ACKs can sit in the hardware RX ring until the station daemon runs.
- TX-free notifications can sit there too.
- The station must then hand incoming frames to another scheduling context.
- That context must advance TCP.
- sshd must subsequently resume and refill TX space.

The station has a dedicated 2 ms park and runs on CPU 0. (`D/mt7925_sta.rs:198-209,319-321,563-567`)

There is a history of this daemon having scheduling problems on all-core Yoga boots. CPU 0 pinning was introduced as a mitigation. (`docs/archive/YOGA_WIFI_ALL_CORES.md:13-32,44-53`)

### Expected effect

At one packet per 2 ms, throughput for full 1,460-byte TCP segments would be about 0.73 MB/s.

That numerical coincidence is interesting, but the source explicitly supports batching, so a one-packet-per-lap model is unjustified. The TX loop can drain 128 frames, and incoming frames can wake netpoll immediately. (`D/mt7925_sta.rs:1310-1325`)

The more plausible failure mode is repeated latency between bursts, amplified by the small TCP send buffer.

For example, 10 ms waiting for an ACK-processing opportunity and another 10 ms of general scheduling or refill latency can produce the observed 16 KiB-per-20-ms behavior.

### Cheap experiments

First, inspect `/proc/power` and `/dev/wifi0` during a sustained transfer.

Then compare, one setting at a time:

| Setting | Experiment |
|---|---|
| `netpark_ms` | Compare 10 against 50 or 100. |
| `deadline_bsp` | Compare 0 and 1. |
| `idlesleep` | Compare the existing value against 0. |
| Power source | Compare plugged-in and battery operation while recording the actual settings. |

The power control accepts `netpark_ms=10` through `1000`. **It rejects `netpark_ms=1` and `netpark_ms=2`.** The idle calculation also clamps the result to at least one tick.

Sources: `crates/akuma-power/src/ctl.rs:35,228,336-339`, `K/power.rs:592-598`, `K/net.rs:507-519`.

The `deadline_bsp` setting changes which cores arm timers for parked threads. (`K/lapic.rs:420-453`)

The Yoga overlay enables `powersaved` with `policy=auto`. Both the adaptive and maximum-performance policies select a 10 ms netpark value. The daemon may overwrite manual changes, so verify the effective settings during every run.

Sources: `overlays/yoga7/rootfs/etc/herd/enabled/powersave.conf:1-12`, `userspace/powersaved/src/policy.rs:15-40`, `userspace/powersaved/src/main.rs:160-177`.

A substantial regression when increasing `netpark_ms` would indicate dependence on timeout-driven progress. No change would mostly exonerate that particular timer. It would leave the independent station polling interval untested.

### Change if confirmed

1. In `D/mt7925_sta.rs`, introduce an adaptive station polling schedule. Test 100–250 µs while busy or awaiting completions, followed by backoff to the existing idle behavior.
2. Add a runtime station-polling knob, independent of netpoll.
3. In `M/bringup.rs` and `D/mt7925.rs`, implement interrupt-driven RX and TX completion notification, with bounded deferred polling under load.
4. In `K/net.rs` and `crates/akuma-power/src/ctl.rs`, allow sub-tick network parks for experiments.
5. Add timestamps for queue insertion, station dequeue, DMA submission, ACK reception and stack processing.

Preserve the deferred wake after releasing `NETWORK`. The queued NIC documentation records a real whole-machine wedge when waking the station from inside that critical section. (`NIC/queued.rs:126-136`)

---

## 4. Firmware rate adaptation is selecting a low rate, or retries are expensive

**Classification: speculative. Confidence: medium-high.**

There is a significant distinction here between the association being legacy and the actual data rate being fixed.

The ordinary data path uses:

- AP WCID.
- Protection enabled.
- No PID.
- A fixed rate only for EAPOL.

Source: `D/mt7925_sta.rs:1414-1440`.

The TX-word builder forces fixed-rate behavior for explicit fixed-rate requests, management frames and multicast. The ordinary protected unicast test verifies a descriptor without the fixed-rate bit. (`M/tx.rs:66-100,201-211`)

The firmware station record receives a legacy rate-adaptation bitmap of `0x3fc0` on 5 GHz and `0x3fcf` on 2.4 GHz. (`M/join.rs:88-94,295-303`)

**The source does not establish a hard-coded 6 Mbps unicast data rate.**

It does establish that the firmware is given a limited legacy rate set, without the more advanced modulation modes.

### Expected effect

An actual 12 Mbps legacy rate could explain most of the observation directly. A nominal 54 Mbps rate with heavy MAC retries, excessive contention or poor firmware selection could produce similar application throughput.

The existing diagnostic coverage is insufficient to distinguish them. TX-free retry headers are skipped, and the TX-status representation retains only PID, WCID and ACK success. (`M/tx.rs:122-174`)

### Cheap experiment

Use the AP's live per-station **RX rate**, since the Yoga is transmitting. Compare:

- Very close to the AP.
- Normal laptop location.
- Confirmed 5 GHz association.
- Confirmed 2.4 GHz association, if available.
- Bluetooth disabled if the current link uses 2.4 GHz.
- Workstation connected by Ethernet if it is currently wireless.

The existing driver exposes BSSID, channel and signal, and supports selection of a BSSID and band preference. (`docs/reference/subsystems/wifi.md:65-76,90-101`)

If the AP reports sustained reception at 48–54 Mbps with few retries and the workstation sees large TCP idle gaps, rate selection becomes a much weaker explanation.

### Change if confirmed

- `M/tx.rs` — decode TX-free retry information and extend sampled TX-status data to report actual PHY rates and retry outcomes.
- `M/join.rs` — verify firmware rate configuration against the negotiated supported rates.
- `D/mt7925_sta.rs` — export rate and retry histograms through diagnostics.
- `crates/akuma-wifi/src/status.rs` — expose those counters in `/dev/wifi0`.

For diagnosis, I would add a controlled fixed-unicast-rate experiment across several legacy rates. A substantial improvement with a fixed 24 or 54 Mbps rate would implicate automatic rate selection.

---

## 5. sshd packet size, copies and write-readiness handling

**Classification: supported by source. Confidence: medium-high.**

The 1,024-byte stdout buffer, three outgoing vector copies, synchronous packet construction, `wait4` check, incoming socket probe and `POLLIN`-only retry loop are all concrete inefficiencies.

Sources: `S/protocol.rs:832-844,959,1034-1094,1746-1759,1796-1804`, `S/main.rs:550-590`, `C/crypto.rs:171-205`.

There is an additional interaction with TCP. Because Nagle is disabled and every successful send immediately polls the stack, sshd can generate many approximately 1,088-byte TCP segments instead of filling the 1,460-byte MSS.

Sources: `N/smoltcp_net/sockets.rs:152-155`, `N/socket.rs:1612-1629`.

### Expected effect

With a full SSH read, TCP carries 1,088 bytes. To move the same amount of data as full-sized 1,460-byte segments, this requires roughly 34% more TCP packets.

That increases:

- Legacy Wi-Fi contention and acknowledgement overhead.
- DMA descriptor submissions.
- Queue locking.
- TCP processing.
- Syscall and allocation counts.

The 1 ms timeout is also numerically interesting. One 1,024-byte SSH output packet per millisecond would be about 1.02 MB/s. The active bridge does not unconditionally sleep after each packet, so this would require repeated blocking to become the effective behavior.

### Cheap experiment

Compare three transfers of equivalent size, with the workstation discarding the output:

1. Existing tar command over SSH.
2. A single large file or generated zero stream over SSH.
3. A single large file through a plain TCP transfer, using `nc` if installed or Akuma's `httpd`.

The in-tree HTTP server uses a reusable **64 KiB** static-file buffer followed by `write_all()`. (`userspace/httpd/src/main.rs:33,86-89,268-281`)

A useful variation is a local SSH transfer over loopback on the Yoga, if the installed SSH client and credentials permit it. This exercises much of the same SSH and socket processing while bypassing radio airtime.

Interpretation:

| Observation | Likely implication |
|---|---|
| HTTP or raw TCP several times faster | Investigate sshd framing, readiness, crypto and packet size. |
| HTTP and SSH both near 0.8 MB/s | Investigate radio and TCP first. |
| Loopback SSH easily reaches tens of MB/s | Crypto and general userspace processing have substantial headroom. |
| Loopback SSH also approximately 1 MB/s | Strong evidence for sshd or kernel scheduling overhead. |

HTTP versus SSH is not a pure crypto benchmark because their socket usage and write sizes differ.

### Change if confirmed

In `S/protocol.rs`:

- Increase stdout buffer to 16 KiB initially.
- Parse and retain the client's SSH channel maximum packet size, alongside its initial window.
- Coalesce available stdout data within the negotiated limits.
- Avoid allocating `cook_output()` for non-PTY transfers.
- Reuse packet storage.
- Reduce redundant socket probes while output is continuously available, without starving incoming window adjustments.

In `S/main.rs`:

- Request `POLLOUT` while blocked on an unfinished socket write.
- Avoid registering already-readable stdout as the sole reason to wake while forwarding a previous packet is stalled.
- Reset the timeout based on actual progress.

In `C/crypto.rs`, provide a reusable output-buffer packet builder and construct channel framing directly into that buffer.

I would expect this work to improve CPU efficiency substantially. Its throughput effect could range from modest to several-fold depending on the observed retry pattern.

---

## 6. TCP MSS, ACK behavior, retransmissions and congestion control

**Classification: supported by source. Confidence: medium.**

### MSS

The Wi-Fi device advertises a perfectly ordinary Ethernet MTU of 1,514. (`NIC/queued.rs:283-287`)

The natural IPv4 TCP MSS is therefore 1,460 bytes absent options and a smaller peer MSS. Akuma's upgrade investigation records that the default unspecified peer MSS remains 536 and that 0.14 corrected handling of MSS, TCP options and fast retransmission. (`docs/archive/SMOLTCP_0_14_UPGRADE.md:37-42,89-90`)

A connection using 536-byte segments would be particularly costly over unaggregated Wi-Fi.

### ACK policy

Akuma explicitly sets a 10 ms delayed ACK. Its source comments document immediate ACK conditions for bulk data and receive-window growth. (`N/smoltcp_net/sockets.rs:155-176`)

For your outbound transfer, the workstation determines the TCP ACK policy for the transferred data. Akuma's own delayed-ACK timer primarily affects incoming application data and reverse-direction transfers.

The older investigation attributing severe throughput problems to unconditional delayed ACK behavior concerned smoltcp 0.12. (`docs/archive/NETWORKING_POLLING_AND_ACK_FIXES.md:14-18`)

I would avoid applying that historical diagnosis directly to this checkout.

### Congestion and retransmission behavior

The current selected smoltcp features leave Reno and CUBIC disabled. The upgrade investigation identifies the controller as `None`.

It also records an initial/minimum/maximum RTO of 1,000/1,000/60,000 ms in 0.14, with retransmission and backoff fixes.

Sources: `crates/akuma-net/Cargo.toml:61`, `docs/archive/SMOLTCP_0_14_UPGRADE.md:37-42,85-90`.

The absence of a congestion controller does not establish a small congestion-window ceiling. It does raise concern about bursts, queue buildup and loss recovery, particularly with the queued NIC's lack of TX backpressure.

A lost packet that fails to trigger fast retransmission can have an outsized effect when timeout recovery takes roughly a second.

### Cheap experiment

Capture the TCP connection at the workstation and examine:

- SYN and SYN-ACK MSS options.
- Actual TCP payload length distribution.
- ACK spacing.
- Outstanding sequence bytes.
- Duplicate ACKs.
- Retransmissions.
- Zero-window or very small advertised-window events.
- Approximately one-second holes in the sequence timeline.

A histogram showing mostly 1,088-byte segments supports the sshd packetization theory. A histogram clustered around 536 bytes calls for investigation of MSS negotiation. Frequent long holes point toward loss recovery.

### Change if confirmed

- `N/smoltcp_net/sockets.rs` — experiment with ACK policy for receive-heavy workloads and a separately tested congestion controller.
- `crates/akuma-net/Cargo.toml` — enable the chosen smoltcp congestion-control feature for comparison.
- `N/socket.rs` — instrument per-socket queue occupancy and bytes acknowledged.
- `G/net.rs` and `crates/akuma-vfs-glue/src/proc.rs` — expose effective MSS, window and retransmission diagnostics where the underlying APIs permit.
- `S/protocol.rs` — increase write sizes to permit full-MSS segmentation.

The historical 2.6× improvement from a TCP dependency upgrade makes this area worth measuring even after fixing the radio.

---

## 7. Software queue overflow and TX token exhaustion

**Classification: supported by source. Confidence: medium-low for this particular sustained TX result.**

This problem is already documented on the Yoga.

`docs/archive/WIFI_QUEUE_SIZES.md:5-25` records:

- Throughput falling from approximately 700 KiB/s to 250 KiB/s.
- 2,349 TX failures in bursts.
- 4,324 RX queue drops.
- All 64 previous TX tokens briefly occupied.

The current checkout contains the resulting increases:

| Resource | Previous | Current default | Boot maximum |
|---|---:|---:|---:|
| Software RX queue | 16 | 128 | 256 |
| Software TX queue | 16 | 128 | 256 |
| TX frame tokens | 64 | 256 | 256 |

Sources: `NIC/queued.rs:50-60`, `M/dma.rs:65-77`, `M/tokens.rs:28-38`.

The archive explicitly leaves the post-change throughput measurement open. (`docs/archive/WIFI_QUEUE_SIZES.md:42-46`)

### Expected effect

For a clean single connection with a 16 KiB TX buffer, approximately 12–16 large TCP frames can be outstanding. A 128-frame FIFO and 256-frame token pool should ordinarily provide substantial headroom.

The earlier controlled SSH test also reported zero queue drops at 0.8 MB/s. (`docs/archive/SMOLTCP_0_14_UPGRADE.md:193-206`)

This makes simple ring exhaustion a weak explanation for the baseline, although it is a proven cause of worse performance and particularly relevant to RX.

### Cheap experiment

Sample `/dev/wifi0` before, during and after a transfer. Use several samples during the transfer to catch temporary token saturation.

Watch:

- `tx_failed`
- `txq_dropped`
- `rxq_dropped`
- `tokens_held`
- `tokens_freed`
- `tx`
- `rx_delivered`

These fields are populated by `D/mt7925_sta.rs:590-617` and exposed by `crates/akuma-wifi/src/status.rs:170`.

Compare the default with `wifiq=256 wifitx=256` on a later boot. `wifitx=256` is already the default, but specifying it establishes a known experimental configuration. (`D/wifi.rs:294-303`, `D/mt7925.rs:462-466`)

The one-minute driver link report includes both effective queue and token capacities. (`D/mt7925_sta.rs:83,1327-1330,1453-1476`)

### Change if confirmed

- `NIC/queued.rs` — add queue occupancy, high-water marks and separate lock-contention versus full-queue counters.
- `NIC/loopback.rs` — implement meaningful TX availability before granting ordinary egress tokens.
- `D/mt7925_sta.rs` — retain pending frames when submission fails because tokens are temporarily unavailable.
- `M/bringup.rs` — process completion notifications before declaring resource exhaustion.
- `M/tokens.rs` — add token exhaustion and lifetime measurements.

Increasing capacity alone may hide the immediate symptom while adding latency. Proper backpressure is the more useful long-term change.

---

## 8. BKL contention, global locks and per-packet processing

**Classification: supported by source. Confidence: medium-low.**

The BKL is a plausible secondary contributor, but the current source already contains substantial networking carve-outs.

- Every syscall acquires the BKL at entry. (`K/usermode.rs:555-559`)
- Native `sendto` and `recvfrom` bodies drop it. (`G/net.rs:64-106,639,739`)
- The network daemon drops it around its drain. (`K/net.rs:626-653`)
- `ppoll` drops it around the stack poll. (`G/poll.rs:1865-1880`)
- The pipe path still has global locking and normal kernel-entry serialization. (`G/fs.rs:1514-1519`, `G/pipe.rs:55-65`)

Other shared costs remain:

- Global `NETWORK` lock.
- Global `SOCKET_TABLE` lock.
- Per-socket waker locks.
- Handle validation using a socket-set scan.
- Productive polls walking all socket-table entries.
- Queue spinlocks.
- Per-frame MMIO reads and writes.
- Station statistics snapshots on every lap.

Sources: `N/smoltcp_net/poll.rs:33-65,280-293`, `N/smoltcp_net/stream.rs:38-40`, `N/socket.rs:333-347,384-391`, `M/dma.rs:175-185,256-266,296-298`, `D/mt7925_sta.rs:563-575`.

### Expected effect

At roughly 800 SSH payload packets per second, packet processing would have to consume an unusually large amount of time to limit the machine to 0.8 MB/s solely through execution cost.

Repeated `EAGAIN` retries, gratuitous wakeups and contention could produce that situation. In particular, the readable-stdout retry behavior described earlier could multiply the number of socket syscalls considerably.

### Cheap experiment

Use the existing process and kernel statistics.

- Compare the forked sshd session's `/proc/<pid>/stat` CPU time against elapsed wall time.
- Inspect `[PSTATS]` records for `sendto`, `recvfrom`, `ppoll`, `read`, `write` and `wait4`.
- Compare an ordinary all-core boot against the existing `nosmp` Wi-Fi boot configuration if convenient.

The kernel collects per-process syscall counts and TSC durations and schedules a statistics sweep every 30 seconds. (`K/usermode.rs:578-604,724-731`, `K/sched.rs:1136-1150`, `crates/akuma-exec/src/process/stats.rs:86-143`)

`/proc/<pid>/stat` reports CPU time in 10 ms jiffies, with user and kernel execution combined. (`crates/akuma-vfs-glue/src/proc.rs:465-466`, `crates/akuma-procfs/src/lib.rs:45-52,131-133,171-175`)

A session spending little CPU time while throughput remains low suggests waiting or airtime limitations. A session consuming an entire core with unusually high `sendto` and `ppoll` counts suggests retry spinning or excessive processing.

### Change if confirmed

- `N/smoltcp_net/poll.rs` — wake only affected sockets, subject to preserving readiness correctness.
- `N/smoltcp_net/stream.rs` — replace linear handle validation with efficient generation-checked lookup if feasible.
- `N/socket.rs` — reduce duplicated `NETWORK` lock acquisitions on the send fast path.
- `G/net.rs` — avoid repeatedly allocating and copying the full userspace buffer when no TX space is available.
- `crates/akuma-pipe/src/lib.rs` — use bulk operations over contiguous deque slices.
- `D/mt7925_sta.rs` and `M/dma.rs` — reduce statistics MMIO frequency and batch doorbell writes where the hardware permits.

Akuma already has separate timing hooks for stack-lock waits and wake passes. Their useful implementation is gated by `net-profile`, so a default snapshot may contain zeros. (`NIC/nicstat.rs:171,374-394,404-412`)

I would enable and expose those measurements before undertaking a large locking redesign.

---

## 9. SSH crypto performance

**Classification: speculative. Confidence: low.**

The SSH encryption cost is real. Every outbound byte passes through HMAC-SHA256 and AES-128-CTR. Each packet initializes a fresh HMAC context, and the implementation allocates packet storage. (`C/crypto.rs:171-205`)

The dependencies are RustCrypto `aes` 0.8 and `sha2` 0.10 with default features disabled. (`userspace/akuma-ssh-crypto/Cargo.toml:25-27`)

I cannot establish whether the installed bare-metal userspace binary is actually using accelerated AES or SHA instructions, or its measured cycles per byte.

For perspective, at an assumed 3 GHz, saturating one core at 0.83 MB/s would imply approximately **3,600 cycles per application byte**. Even allowing for substantial implementation overhead, that would be surprisingly expensive for bulk symmetric cryptography alone.

### Cheap experiment

Compare:

- Raw TCP throughput.
- SSH loopback throughput.
- sshd session CPU utilization during Wi-Fi TX.
- SSH transmitting generated zeros versus random data.

Because SSH compression is disabled, the last comparison should produce similar encryption work per byte. A large discrepancy would point toward the producer or another part of the pipeline.

Sources: `S/protocol.rs:63-65,1674-1679`.

There is little value in trying to select a faster alternative via the workstation's SSH cipher command-line options. This server advertises one cipher and one MAC.

### Change if confirmed

- Benchmark the existing `C/crypto.rs:171-205` packet builder independently on the target.
- Verify that the target's RustCrypto configuration selects supported accelerated implementations.
- Reuse packet buffers and precomputed keyed HMAC state where the library API supports it.
- Consider an additional modern authenticated-encryption SSH suite after measuring the current one.

I would preserve authentication and encryption throughout throughput testing.

---

## 10. ext2, NVMe, tar and pipe overhead

**Classification: speculative. Confidence: low.**

The ordinary ext2 read path involves filesystem locking, block mapping, per-block cache locking and several memory copies. The pipe implementation adds synchronization, a fixed-capacity queue and byte-wise removal.

Sources: `crates/akuma-ext2/src/ext2.rs:3750-3758,3791-3826,3847-3884`, `G/fs.rs:750-789`, `crates/akuma-pipe/src/lib.rs:140-164`.

Small-file workloads can also incur substantial directory and metadata costs.

However, the archived 16 MB random-data SSH measurement reproduces almost exactly the reported TX speed, independently of your 605 MB archive workload. (`docs/archive/SMOLTCP_0_14_UPGRADE.md:200-211`)

### Cheap experiment

Compare:

- `tar cf - ...` with output discarded locally on the Yoga.
- A single large cached file read locally to `/dev/null`.
- A generated stream sent over SSH to `/dev/null` on the workstation.
- The same large file sent over SSH.
- Your original archive transfer with the workstation discarding the stream instead of extracting it.

This separates archive production, file reads, remote extraction and network forwarding.

### Change if confirmed

- `crates/akuma-ext2/src/ext2.rs` — reduce repeated block-mapping work for sequential reads and improve cache access batching.
- `G/fs.rs` — reuse read bounce storage and measure the existing read-stage profiling hooks.
- `crates/akuma-pipe/src/lib.rs` — bulk-copy pipe contents.
- `S/protocol.rs` — increase the consumer read size so the producer can discharge its 64 KiB pipe in fewer operations.

---

# 4. Theories that the source largely rules out

## Software CCMP is consuming the CPU

**Classification: supported by source. Confidence: very high that this is not the bulk-data bottleneck.**

The WPA crate implements EAPOL, key derivation and handshake/rekey processing. (`crates/akuma-wpa/src/eapol.rs:106-146,250-306,355-406`)

Once the handshake completes, the station installs pairwise and group keys in the firmware using `STA_REC_KEY_V3`, with AES-CCMP and 16-byte keys.

Sources: `D/mt7925_sta.rs:1118-1142,1393-1401`, `M/join.rs:369-395`.

Outgoing data is constructed without the CCMP header. The driver marks it protected, and the hardware adds the CCMP header and MIC and encrypts it. Incoming data is already decrypted, with host replay checking.

Sources: `D/mt7925_sta.rs:458-486,1403-1440`, `M/tx.rs:11-14`, `M/scan.rs:379-398`.

The active implementation is WPA2-PSK/CCMP. It does not provide a WPA3 SAE data path in this station implementation. (`D/mt7925_sta.rs:334-344`, `docs/reference/subsystems/wifi.md:327`)

**Experiment:** Inspect `rx_undecrypted`, `rx_replayed`, rekey and EAPOL failure counters during transfer. Unexpected activity warrants diagnosing key installation or replay handling.

**Change:** No software AES optimization in `akuma-wpa` for bulk throughput. Preserve hardware protection and instrument key-state failures.

## Only one TX frame can be in flight

**Classification: supported by source. Confidence: very high that the general claim is false.**

There are 256 frame tokens, a 2,048-descriptor TX ring, and a loop capable of dequeuing up to 128 frames per normal lap. (`M/dma.rs:65-77`, `M/tokens.rs:28-65`, `D/mt7925_sta.rs:1313-1325`)

**Experiment:** Watch `tokens_held` under load. A value above one directly demonstrates concurrent outstanding frames. A consistently small sampled value alone would not disprove concurrency because returns can occur between samples.

**Change:** Add maximum simultaneous occupancy and token lifetime histograms.

## Interrupt coalescing is delaying packets

**Classification: supported by source. Confidence: very high that conventional host-interrupt coalescing is not the immediate cause.**

The current device path is polled, with host interrupts disabled and delayed-interrupt configuration written as zero. (`M/bringup.rs:7-17,290-296`, `D/mt7925.rs:454-460`)

**Experiment:** Compare packet-arrival spacing against station lap counts and scheduler settings.

**Change:** Implement working interrupt notification and adaptive software polling before optimizing interrupt moderation.

## Akuma's local 10 ms delayed ACK is throttling TX directly

**Classification: supported by source. Confidence: high that this is the wrong direction for the primary explanation.**

The TCP ACKs that free Akuma's outbound data are generated by the workstation. The local 10 ms ACK policy applies to data arriving at Akuma. (`N/smoltcp_net/sockets.rs:155-176`)

**Experiment:** Capture the workstation's actual transmitted ACK timing and compare against Akuma receiving a large stream.

**Change:** Experiment with local ACK policy only if reverse-direction measurements or incoming application traffic justify it.

---

# 5. RX-specific findings

The archived Yoga measurement obtained approximately **0.54 MB/s receiving**, essentially unchanged across the smoltcp upgrade. The transmit direction improved significantly. (`docs/archive/SMOLTCP_0_14_UPGRADE.md:200-211`)

That suggests at least partly distinct bottlenecks.

## 5.1 RX aggregation and replay handling

**Classification: supported by source.**

There is an A-MSDU receive parser and the station iterates its subframes, but this is separate from negotiated A-MPDU and BlockAck operation.

Sources: `D/mt7925_sta.rs:1280-1295`, `docs/archive/WIFI_RX_STALL.md:70-81`.

Replay checking accepts only a strictly increasing packet number for each key/TID. (`W/ccmp.rs:92-106`)

This is important for future aggregation development. Proper sequence reordering must be integrated with replay protection so that legitimate out-of-order traffic is handled correctly.

I would also review the 2,048-byte RX buffer and `plain()` limits before enabling larger aggregate formats. (`M/dma.rs:98-115`, `D/mt7925_sta.rs:458-468`)

## 5.2 RX burst handling

**Classification: supported by source.**

The data ring has 1,536 descriptors but only 128 armed buffers. The event ring has 512 descriptors and 32 buffers. The station drains at most 64 entries from each ring per pass, then eventually parks. (`M/dma.rs:98-115,310-319`, `D/mt7925_sta.rs:72-77,438-456,563-567`)

If the data ring is consistently busy:

- 64 frames every 2 ms is a theoretical processing budget of 32,000 frames/s.
- 64 frames every 10 ms is 6,400 frames/s.

Those are approximately 47 and 9.3 MB/s respectively for full TCP segments, before other processing and radio overhead.

These limits alone do not explain 0.54 MB/s. Burst drops or scheduling gaps could.

**Experiment:** During a download to Akuma, correlate `rx_dma_packets`, `rx_data`, `rx_delivered`, `rxq_dropped`, `rx_refused`, `rx_undecrypted` and `rx_replayed`.

**Change:** In `D/mt7925_sta.rs`, continue draining immediately when the budget was exhausted, subject to a CPU-time budget and fair yielding. Increase physical RX buffer coverage only if ring occupancy measurements justify it.

## 5.3 TCP receive window

**Classification: supported by source.**

A 16 KiB TCP receive buffer limits how much the workstation can send before Akuma must acknowledge or advertise more space. (`N/smoltcp_net/consts.rs:32-33`)

At 30 ms effective turnover, 16 KiB corresponds to 0.546 MB/s, remarkably close to the archived reverse-direction rate.

Again, this is a numerical match rather than proof.

**Experiment:** Capture the Yoga's advertised receive window and window updates during a download. Look for recurring periods with zero or little receive space.

**Change:** Test RX buffer increases separately from TX buffer increases.

## 5.4 SSH receiving has its own bottlenecks

**Classification: supported by source.**

The bridge receives network data in 512-byte chunks and appends it to an input vector. The encrypted parser clones the cipher to inspect packet length, copies complete encrypted packets for decryption, verifies HMAC, copies payload into another vector and drains the input buffer.

Sources: `S/protocol.rs:1087-1110,1829-1858`.

Incoming channel data is placed in `stdin_pending`, written to the child's pipe, and removed from the vector as writes complete. Channel credits are replenished in 64 KiB batches. (`S/protocol.rs:1013-1027,1186,1271-1304`)

That is a potentially expensive implementation for bulk SSH uploads.

**Experiment:** Compare receiving a large HTTP or raw TCP stream with receiving the equivalent data through SSH stdin.

**Change:** Increase socket read size, use reusable packet storage, avoid repeated vector-front removal and keep the child-pipe credit mechanism intact.

## 5.5 RX silence and reconnects

**Classification: supported by source.**

There is a 30-second receive-liveness recovery policy for continued TX demand without incoming data. It records retained ring information and initiates a rejoin. (`D/mt7925_sta.rs:1373-1389`, `docs/reference/subsystems/wifi.md:235-238`)

This is relevant if the transfer freezes for tens of seconds, or counters indicate a rejoin. It is less convincing as an explanation for a smooth 0.8 MB/s plateau.

---

# 6. The experiment plan I would run first

All of the following are proposed laptop experiments. I have not executed them.

## Step 1 — establish a controlled baseline

Keep the laptop position, AP, channel, power source and workstation connection constant. Use at least 60 seconds of steady-state traffic for each measurement.

| Test | Workload | What it isolates |
|---|---|---|
| A | Existing tar over SSH, discard output at workstation | Removes workstation extraction cost |
| B | Single large cached file over SSH | Removes most directory and archive work |
| C | Generated zero stream over SSH | Removes filesystem reads |
| D | Same large file through HTTP or raw TCP | Removes SSH framing, encryption and session bridge |
| E | Two independent simultaneous SSH downloads | Tests per-flow throughput limitation |
| F | Four independent simultaneous SSH downloads | Tests shared capacity |
| G | Large transfer to Yoga | Tests reverse-direction asymmetry |
| H | Local SSH over loopback, if available | Removes radio and Wi-Fi driver |

A generated-stream example, assuming the installed `dd` supports these options, would be `ssh -p 2222 root@<yoga> 'dd if=/dev/zero bs=65536 count=2048 2>/dev/null' > /dev/null`.

Keep the workstation-side sink consistent. For plain HTTP, use a disposable, non-sensitive file on a trusted LAN.

## Step 2 — collect the existing counters

I would repeatedly read `/dev/wifi0` during the transfer, and compare before/after values.

The diagnostic interface and its fields are documented at `docs/reference/subsystems/wifi.md:90-117,138-173`, implemented in `D/mt7925_sta.rs:213-243,572-619` and serialized by `crates/akuma-wifi/src/status.rs:170`.

| Counter | What I would look for |
|---|---|
| `daemon_laps` | Actual station service frequency |
| `daemon_last_lap_us` | Long scheduling gaps |
| `daemon_parked` | Whether the daemon is asleep during apparent stalls |
| `net_polls` | Progress-producing stack polls |
| `tx` | Driver TX attempts per second |
| `tx_failed` | Synchronous enqueue failures |
| `txq_dropped` | Software TX queue failures |
| `tokens_held` | Instantaneous outstanding hardware buffers |
| `tokens_freed` | Completion rate |
| `rx_dma_packets` | RX data-ring processing |
| `evt_dma_packets` | Event-ring processing |
| `rx_data` | Parsed incoming data |
| `rx_delivered` | Ethernet frames successfully queued |
| `rxq_dropped` | Software RX queue pressure |
| `rx_refused` | Descriptor/frame rejection |
| `rx_replayed` | Replay rejection |
| `rx_undecrypted` | Hardware decryption/key problems |
| `rx_stalls` | Receive-liveness failures |
| `rx_bar`, `rx_actions`, `rx_amsdu` | Evidence of incoming control or aggregation-related traffic |

Three useful derived measurements:

- **Average daemon lap duration** = elapsed time divided by change in `daemon_laps`.
- **TX attempts per lap** = change in `tx` divided by change in `daemon_laps`.
- **Approximate useful bytes per driver TX attempt** = transferred application bytes divided by change in `tx`.

For the third measurement, keep unrelated network traffic low.

`net_polls` counts stack progress, not every call to `poll()`. (`N/smoltcp_net/poll.rs:221-226`)

`/proc/net/dev` can supply packet and byte counts, but its wire TX counters record handoff to the device. They cannot establish successful over-the-air delivery. The software Wi-Fi queue has its own separate drop counters. (`crates/akuma-vfs-glue/src/proc.rs:1711-1722`, `NIC/ifstats.rs:12-14,72-84`, `NIC/loopback.rs:522-525`)

`/proc/net/tcp` currently exposes endpoint, state, box and listener backlog. It does not expose the established connection's outstanding byte count, RTT or retransmission count. (`crates/akuma-vfs-glue/src/proc.rs:1599-1620`)

## Step 3 — capture traffic at the workstation

This is probably the highest-value measurement available without changing Akuma.

Capture the TCP connection from before the handshake through steady-state transfer, ideally without receive coalescing obscuring packet lengths.

| Capture pattern | Diagnosis to prioritize |
|---|---|
| Approximately 15–16 KiB bursts followed by 10–20 ms gaps | TCP buffer turnover and ACK processing |
| Mostly 1,088-byte TCP payloads | SSH packetization |
| Mostly 536-byte TCP payloads | MSS negotiation |
| Long periods with a large advertised window and no incoming data despite prompt ACKs | Yoga application, scheduler or driver |
| Frequent duplicate ACKs and retransmissions | Packet loss, queue drops or radio retries |
| Repeated approximately one-second gaps | TCP timeout recovery |
| Smooth packet stream at low throughput | Low radio rate or airtime limitation |
| Zero-window events at workstation | Workstation receive/extraction bottleneck |

A workstation TCP capture cannot reveal the actual MT7925 PHY rate or MAC retry count. Obtain those separately from the AP or an independent wireless capture.

## Step 4 — interpret the result before modifying code

| Result | First change I would make |
|---|---|
| Multiple flows scale substantially | Increase TCP TX buffer and measure effective ACK latency |
| Raw TCP dramatically outperforms SSH | Fix sshd buffer sizes and write-readiness waits |
| AP reports 6–12 Mbps legacy operation | Investigate firmware rate selection |
| AP reports 54 Mbps with little loss, but TCP has periodic gaps | Instrument and reduce station/stack wake latency |
| Queue drops grow | Implement queue backpressure and completion-aware retry |
| sshd consumes a full core | Profile packet builder and syscall retry behavior |
| One and four flows saturate at the same rate, with continuous radio traffic | Implement HT and aggregation |

---

# 7. Recommended development order

If I were planning the next few changes to Akuma, I would use the following sequence.

| Priority | Work | Effort | Potential benefit |
|---|---|---|---|
| P0 | Add TX rate, MAC retries, queue high-water marks and TCP occupancy diagnostics | Small–medium | Resolves the major remaining uncertainty |
| P1 | Test 64/128 KiB TCP TX buffers | Small | Up to 4–8× improvement in the window-limited component |
| P1 | Increase sshd stdout buffer to 16 KiB, reuse buffers, fix `POLLOUT` waits | Small–medium | Fewer packets, allocations and syscall retries |
| P1 | Make station busy polling adaptive and measurable | Small–medium | Lower ACK latency and better buffer utilization |
| P2 | Add queue backpressure and retain temporarily unsendable frames | Medium | Better recovery under bursts and parallel traffic |
| P2 | Implement MT7925 interrupt-driven wakeups with bounded polling | Medium–large | Lower latency and improved power efficiency |
| P3 | HT20, BlockAck and A-MPDU support | Large | Major improvement in radio efficiency |
| P4 | VHT/HE capability negotiation and wider channels | Large | Necessary for performance approaching modern Linux Wi-Fi |
| P5 | Further copy reduction, DMA batching and lock optimization | Medium–large | Improves scaling after earlier limits are removed |

These potential benefits overlap and should not be multiplied together.

## Bottom line

My working diagnosis is a combination of **legacy unaggregated radio operation, a very small TCP send buffer, and excessive effective ACK latency**, with sshd's 1 KiB forwarding loop making all three more expensive.

The strongest pieces of evidence are the explicit legacy association, the 16 KiB socket buffers, the polled radio, and the previously measured **0.78–0.81 MB/s on this exact laptop**. (`W/sta.rs:41-62`, `M/join.rs:209-218,273-316`, `N/smoltcp_net/consts.rs:28-33`, `M/bringup.rs:7-17`, `docs/archive/SMOLTCP_0_14_UPGRADE.md:189-211`)

The source alone cannot identify the actual over-the-air rate, airtime utilization, MAC retries, TCP bytes in flight, scheduler latency distribution or accelerated encryption performance during your transfer.

**My first two measurements would be plain HTTP versus SSH, and one versus four concurrent TCP connections, accompanied by a workstation TCP capture and the AP's live station statistics.** Those should distinguish the most likely causes with very little engineering work.

I would expect improvements within the existing legacy implementation to be possible. Reaching tens of MB/s will ultimately require implementing modern Wi-Fi capability negotiation and aggregation.