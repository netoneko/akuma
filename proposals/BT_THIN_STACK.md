# The thinnest Bluetooth host stack for A2DP headphones

Status: proposal for discussion (2026-12-17). Author: research agent "Astra". No code yet.

**Bottom line:** we can replace bt-classic-rs (~38.6k lines including bt-core) with about **2,500 production
lines** of our own: seven modules inside `userspace/bt`, sans-IO, with no allocation after start-up and no
dependency except `akuma-sbc`. That is about half the 5-6k budget. We get there by building only what is
needed to be an A2DP source on one link to one pair of headphones. Everything else is a canned constant or
is left out.

Sources: Bluetooth Core 5.4, AVDTP 1.3 and A2DP 1.4 only. GAVDP 1.3 could not be fetched (the SIG page
returned 404), so every GAVDP-level choice below, such as the signal timeout value, is marked as an
assumption. Facts about real headsets come only from `docs/archive/AKUMA_BLUETOOTH.md`. Anything else is
marked **[unverified: hardware]**.

---

## 0. What the job really is

| Must | Means at the protocol level |
|---|---|
| Pair a new headset by address, or one found by a scan | Inquiry with EIR parsing, then page, SSP Just Works, then store the link key |
| Reuse the key, reconnect after a reboot or when the headset powers on | Answer Link Key Request from the bond. Page with backoff. Accept an incoming ACL link from a bonded address |
| Stream SBC | One local SEP (SBC source). AVDTP setup as INT or ACP. RTP media packets paced against a clock |
| Survive suspend and resume | AVDTP Suspend and Start in both directions |
| Notice disconnects | Disconnection Complete, an L2CAP channel closed by the peer, a signal timeout |

Everything outside this table is a candidate for cutting. Each candidate is decided in §4.

---

## 1. Architecture

```
main.rs (unchanged loop: poll HCI fd / ctl socket / PCM fd, deadline-driven)
   │ ingest(now, h4) · step(now, send) · handle_timeout(now) · next_deadline() · poll_notice()
headset.rs   policy: target, keep, page backoff, peer-initiate grace, idle-suspend, Notice queue
   │
   ├── link.rs     controller bring-up, command credits, ACL credits, ONE ACL link, security
   │                 └── hci.rs   H4 encode/decode (commands out, events in, ACL header)
   ├── l2cap.rs    ACL reassembly, ≤4 channels, signalling responder/initiator
   │     ├── sdp.rs     SDP *server* over canned records (no client)
   │     └── avdtp.rs   signalling INT+ACP, ONE local SEP state machine
   └── media.rs    PCM ring → akuma-sbc Encoder → RTP/SBC packets, paced clock
```

### Principles

- **Sans-IO and allocation-free after `new`.** The outbound H4 packets go into a fixed ring of about 8 × 1,026
  bytes. `step` drains it into `send`. Inbound packets are parsed in place.
- **One of everything.** One controller, one ACL link, one signalling channel, one media channel, one SDP
  channel, one local SEP, one remote SEP. Fixed arrays replace maps.
- **No layering tax.** Modules call each other's functions directly. There are no events between layers,
  no owners and no routing. `headset.rs` is the only place that holds policy.
- **Keep the `Headset` API.** The current surface (`new`, `add_bond`, `clear_bonds`, `connect`,
  `disconnect`, `scan`, `poll_notice`, `ready`, `link`, `target`, `streaming`, `format`, `pcm_wanted`,
  `write_pcm`, `ingest`, `handle_timeout`, `next_deadline`, `step`, and `Notice`) is already clean and
  sans-IO. Keeping it means `main.rs`, `ctl.rs`, `bond.rs` and `pcm.rs` stay as they are. The only change
  there is `bt_core::Instant` → a local `Instant(u64 µs)`, one import line in `main.rs`. It also means the
  existing `tests.rs` scenarios carry over and act as the regression oracle. This is a choice for
  convenience, not compatibility. Nothing below follows bt-classic's internals.

### State machines

**Controller** (`link.rs`): `Init(step i of the canned table)` → `Ready` | `Failed(status)`. On a Hardware
Error event (0x10), go back to `Init(0)`.

**Link** (`link.rs`, one slot):

```
Idle ──page──▶ Paging ──Conn Complete ok──▶ Connected ──Auth Requested──▶ Authenticating
  ▲   ◀─fail/timeout─┘                        ▲ incoming accept                 │ Auth Complete ok
  │                                           │                                 ▼
  └────────── Disconnection Complete ◀──── any state                    Encrypting ──Encryption Change on──▶ Secure
```

Security sub-replies are stateless reactions to controller events:

| Event | Reply |
|---|---|
| Link Key Request | Key from the bond, or Negative Reply |
| IO Capability Request | Reply, if the address is a bond or the pairing target. Otherwise Negative Reply |
| User Confirmation Request | Reply |
| Link Key Notification | `Notice::Paired` |
| Auth Complete 0x05 or 0x06 | `Notice::KeyRejected` |

**L2CAP channel** (per slot): `WaitConnRsp` → `Config{ours_done, theirs_done}` → `Open` → `WaitDiscRsp`. An
incoming request can also be `Pending(security)`. We send the pending answer while the link is not yet
`Secure`, then the success answer once it is (§2.3).

**AVDTP local SEP** (AVDTP 1.3 §9.1): `Idle` → `Configured` → `Open` → `Streaming` ⇄ `Open`, plus `Closing`
and `Aborting`. One extra INT cursor walks `Discover` → `GetCapabilities(seid_k)` → `SetConfiguration` →
`Open` → (media channel) → `Start`. It allows one outstanding command, with a transaction label counter.

**Media** (`media.rs`): `Off` → `Streaming{t0, frames_sent, seq, ts}`. It is driven by the clock and by ACL
credits.

### Plugging into the HCI socket

Nothing changes. One H4 packet per `read` goes to `ingest`. `step` hands complete H4 packets to `send`, and
`main.rs` `write`s each one. Outbound ACL never exceeds `min(Read_Buffer_Size.ACL_Data_Packet_Length,
1021)`, the kernel's `EMSGSIZE` limit. Because media packets are sized to fit (§2.6), **we never fragment
on transmit**.

---

## 2. Message inventory

### 2.1 HCI commands sent (Core 5.4 Vol 4 Part E §7)

| Opcode | Command | § | When / parameters |
|---|---|---|---|
| 0x0C03 | Reset | 7.3.2 | Bring-up step 1. Harmless, because the kernel already resets on release |
| 0x1005 | Read_Buffer_Size | 7.4.5 | ACL length and count. Required by §4.1.1 ("the Host shall issue") |
| 0x1009 | Read_BD_ADDR | 7.4.6 | `Notice::Ready` |
| 0x0C01 | Set_Event_Mask | 7.3.1 | **Required.** The default (bits 0-44) leaves out EIR (46) and every SSP event (48-53). Value `0x0025_DFFF_FFFF_FFFF`: the default plus bits 46, 47, 48, 50 and 53 |
| 0x0C56 | Write_Simple_Pairing_Mode | 7.3.59 | `1` |
| 0x0C45 | Write_Inquiry_Mode | 7.3.50 | `2` (EIR) |
| 0x0C24 | Write_Class_Of_Device | 7.3.26 | Canned. A2DP 1.4 §5.5.1 makes the *Capturing* service bit mandatory for a SRC |
| 0x0C13 | Write_Local_Name | 7.3.11 | Canned "Akuma". The headset may read our name with a remote name request |
| 0x0C18 | Write_Page_Timeout | 7.3.16 | `0x4000` (10.24 s), as today |
| 0x0C1A | Write_Scan_Enable | 7.3.18 | `0x02`: connectable, not discoverable |
| 0x0C7A | Write_Secure_Connections_Host_Support | 7.3.92 | **Conditional, see §4 (SC)** |
| 0x0401 | Inquiry | 7.1.1 | GIAC `0x9E8B33`, length = secs / 1.28, unlimited responses |
| 0x0405 | Create_Connection | 7.1.5 | All ACL packet types, R2, clock offset 0, allow role switch = 1 |
| 0x0406 | Disconnect | 7.1.6 | Reason 0x13 |
| 0x0409 | Accept_Connection_Request | 7.1.8 | From a known address. Role 0x01, remain Peripheral (§4) |
| 0x040A | Reject_Connection_Request | 7.1.9 | From an unknown address. Reason 0x0F |
| 0x040B / 0x040C | Link_Key_Request_Reply / Negative_Reply | 7.1.10-11 | |
| 0x040E | PIN_Code_Request_Negative_Reply | 7.1.13 | No legacy pairing (§4) |
| 0x0411 | Authentication_Requested | 7.1.15 | After every Connection Complete |
| 0x0413 | Set_Connection_Encryption | 7.1.16 | After Auth Complete succeeds, unless the link is already encrypted |
| 0x042B | IO_Capability_Request_Reply | 7.1.29 | NoInputNoOutput (0x03), OOB 0, auth req 0x04 (general bonding, no MITM) |
| 0x0434 | IO_Capability_Request_Negative_Reply | 7.1.36 | Pairing attempt by a stranger |
| 0x042C | User_Confirmation_Request_Reply | 7.1.30 | Just Works |

That is 23 commands. Each is a function about three lines long that writes into a buffer. **Command flow**
(§4.4): one outstanding command at a time. That rule is always legal, and it makes Num_HCI_Command_Packets
a "may send" bit. A fixed queue of 8 holds the rest.

### 2.2 HCI events parsed (§7.7)

| Code | Event | § | Action |
|---|---|---|---|
| 0x0E / 0x0F | Command Complete / Status | 7.7.14-15 | Credit. Bring-up returns. A failed Create_Connection status is treated as a page failure |
| 0x01 | Inquiry Complete | 7.7.1 | `ScanDone` |
| 0x22 | Inquiry Result with RSSI | 7.7.33 | `Found` with no name. Devices without EIR are reported this way in mode 2 |
| 0x2F | Extended Inquiry Result | 7.7.38 | `Found` with the name from EIR types 0x08/0x09 |
| 0x04 | Connection Request | 7.7.4 | Accept or reject by address |
| 0x03 | Connection Complete | 7.7.3 | Link up, or page failed |
| 0x05 | Disconnection Complete | 7.7.5 | Tear everything down |
| 0x17 | Link Key Request | 7.7.23 | |
| 0x18 | Link Key Notification | 7.7.24 | `Paired{key, type}` |
| 0x31 | IO Capability Request | 7.7.40 | |
| 0x33 | User Confirmation Request | 7.7.42 | |
| 0x16 | PIN Code Request | 7.7.22 | Negative reply |
| 0x06 | Authentication Complete | 7.7.6 | Encrypt, or report `KeyRejected` |
| 0x08 | Encryption Change (v1) | 7.7.8 | `Secure` when enabled. If it goes off, disconnect |
| 0x30 | Encryption Key Refresh Complete | 7.7.39 | Same as Encryption Change on |
| 0x13 | Number Of Completed Packets | 7.7.19 | ACL credits |
| 0x10 | Hardware Error | 7.7.16 | Re-init |

Every other event is **ignored by default**: IO Capability Response, Simple Pairing Complete, Role Change,
Mode Change, Max Slots, Page Scan Repetition Mode, Link Supervision Timeout Changed, Remote Host Supported
Features. Authentication Complete already covers what Simple Pairing Complete would tell us.

**ACL flow** (Vol 4 Part E §4.1.1): the credit count starts at Total_Num_ACL_Data_Packets. Each ACL packet
sent spends one credit, and Number Of Completed Packets returns them. PB flag `00` (first,
non-automatically-flushable) goes on everything we send, which AVDTP §9.11 note 2 recommends for signalling.
Inbound packets are reassembled from `10` (first) and `01` (continuing) fragments into one 1,024-byte
buffer, using the L2CAP length (§5.4.2).

### 2.3 L2CAP (Core 5.4 Vol 3 Part A)

Fixed CID 0x0001 is signalling. Dynamic CIDs start at 0x0040. Basic mode only.

| Code | Signal | § | Send | Parse/answer |
|---|---|---|---|---|
| 0x01 | Command Reject | 4.1 | For unknown codes; for a C-frame over 48 bytes, with "MTUsig" | Treat as failure of the pending request |
| 0x02 | Connection Req | 4.2 | To PSM 0x0019 (signalling, then media) | PSM 0x0001 (SDP): accept at once. PSM 0x0019: accept if `Secure`, else answer Pending (status 0x0001, authentication pending) and send success once Secure (Vol 3 Part C §5.2.2.2). Any other PSM, including AVCTP 0x0017: result 0x0002 "PSM not supported" |
| 0x03 | Connection Rsp | 4.3 | Result 0/1/2/3/4 | Success, or pending (wait for ERTX), or failure |
| 0x04 | Configuration Req | 4.4 | Empty: we accept the default MTU of 672 inbound, which is above A2DP's minimum of 335 (A2DP §5.2.1) | Read MTU (0x01) as our send limit. Accept flush timeout (0x02) and QoS (0x03). Accept RFC (0x04) only for Basic mode, else answer "unacceptable" with Basic. Skip unknown hint options. An unknown non-hint option gets result 0x0003 |
| 0x05 | Configuration Rsp | 4.5 | | Success, or disconnect the channel |
| 0x06/0x07 | Disconnection Req/Rsp | 4.6-4.7 | Both | Both |
| 0x08/0x09 | Echo Req/Rsp | 4.8-4.9 | — | Answer with the same data |
| 0x0A/0x0B | Information Req/Rsp | 4.10-4.11 | **Never sent** | Type 0x0002: extended feature mask `0x00000000`, so the peer stays in Basic mode. Other types: result 0x0001 "not supported" |

We parse several commands per C-frame (§4 says "shall be able to"). The continuation flag on configuration
is supported by answering each part. Timers: RTX of 5 s on our requests and ERTX of 60 s after a pending
answer (§6.2). On expiry, drop the channel.

**Which PSM 0x0019 channel is which** (AVDTP §5.4.6): the first one is signalling. The next one, opened
after an `Open` was accepted in either direction, is media. A third gets "no resources" (0x0004).

**Collision:** if the peer's signalling request arrives while ours is pending, we accept theirs. When ours
completes, we disconnect it.

### 2.4 SDP (Core 5.4 Vol 3 Part B) — server only

| PDU | ID | § | Handling |
|---|---|---|---|
| SDP_ERROR_RSP | 0x01 | 4.4 | Sent for malformed requests (0x0003), a bad handle (0x0002) or bad continuation (0x0005) |
| SDP_SERVICE_SEARCH_REQ/RSP | 0x02/0x03 | 4.5 | Handles of records containing every UUID in the pattern |
| SDP_SERVICE_ATTR_REQ/RSP | 0x04/0x05 | 4.6 | Filter by attribute ID and range list |
| SDP_SERVICE_SEARCH_ATTR_REQ/RSP | 0x06/0x07 | 4.7 | Both of the above |

**Records are canned bytes.** Each record is a `static` list of `(attr_id, &[u8] pre-encoded data
element)` plus the list of 16-bit UUIDs it contains, so the server never parses its own data. There are two
records:

1. **Audio Source** (A2DP §5.3, Figure 5.1, all mandatory rows):
   - 0x0000 handle
   - 0x0001 {0x110A}
   - 0x0004 {{0x0100, PSM 0x0019}, {0x0019, 0x0103}}
   - 0x0005 {0x1002}
   - 0x0009 {{0x110D, 0x0103}}
2. **PnP / Device ID** (0x1200), copied from today's record: about 40 bytes of data and no code. Today's
   comment says "some headphones read it first", but that comes from a bt-classic example, not our
   evidence. **[unverified: hardware]** We keep it because it costs nothing.

The pattern parser accepts UUID16, UUID32 and UUID128-on-the-base (§2.5, §3.2). The attribute list accepts
uint16 IDs and uint32 ranges. **Continuation** (§4.3): the response bytes are built into a 512-byte scratch
buffer and cut at MaximumAttributeByteCount, with a 2-byte offset as the continuation state.

No SDP client. See §4.

### 2.5 AVDTP 1.3 (signals §8.5; headers §8.4; capabilities §8.21)

We send only single packets (§8.4.2). Inbound start, continue and end packets are reassembled into a
256-byte buffer, because the peer's capability answers may be fragmented when its MTU is small. That costs
about 25 lines, so we keep it.

| ID | Signal | As INT (we send) | As ACP (we answer) |
|---|---|---|---|
| 0x01 | Discover §8.6 | Yes | One SEP: SEID 1, in-use bit, audio, TSEP = SRC |
| 0x02 | Get Capabilities §8.7 | Yes, per remote SNK audio SEP until one has SBC | Media Transport (cat 1, LOSC 0) and Media Codec (cat 7: audio, SBC, our 4-byte `Capabilities`) |
| 0x0C | Get All Capabilities §8.8 | **No**: the remote's version is unknown and 0x02 works on every version | The same bytes as 0x02 (we have no other capabilities) |
| 0x03 | Set Configuration §8.9 | Media Transport and SBC, chosen by `Capabilities::intersect/select` | Validate with `akuma-sbc`. Reject with A2DP §5.1.3 codes (0xC1-0xDD) or AVDTP 0x13 SEP_IN_USE / 0x29 |
| 0x04 | Get Configuration §8.10 | No | Echo the stored configuration |
| 0x05 | Reconfigure §8.11 | No | Reject with 0x19 NOT_SUPPORTED_COMMAND, or 0x14 if the SEP is not open |
| 0x06 | Open §8.12 | Yes, then we open the media channel (§9.4) | Accept, then wait for the peer's media channel |
| 0x07 | Start §8.13 | Yes | Accept (Open → Streaming) |
| 0x08 | Close §8.14 | Yes (on `disconnect`) | Accept, then expect the peer to release media (§9.6) |
| 0x09 | Suspend §8.15 | Yes (idle timeout) | Accept |
| 0x0A | Abort §8.16 | Yes (on error or timeout) | Accept, go to Idle, drop media |
| 0x0B | Security Control §8.17 | No | Reject 0x19 |
| 0x0D | Delay Report §8.19 | Never configured | Answer *accept* anyway; it is free |
| other | — | — | General Reject §8.18 |

A bad length gets 0x11, a bad SEID 0x12, a bad state 0x31.

**Signal timeout:** 4 s per command, after which we Abort and then drop the signalling channel. The value
is our choice, because GAVDP's RTX_SIG_TIMER was not consulted. **[assumption]**

**Who initiates** (A2DP §5.1.1.1: a SRC must support both INT and ACP): after the link is `Secure`, wait 1 s
for the peer to open signalling, then start ourselves. That is the current policy. Many sinks starting
AVDTP themselves is folklore here, not our evidence. **[unverified: hardware]**

### 2.6 Media (AVDTP §7.2.1; A2DP §4.3.3-4.3.4)

Each packet is the 12-byte RTP header, then the 1-byte SBC header, then N whole frames:

- RTP header: V=2, P=0, X=0, CC=0, M=0, PT=96 (dynamic), seq+1, TS = sample index of the first frame at
  the sample rate, SSRC=1.
- SBC header: F=S=L=0, N in 1..15.

**N** = min(15, ⌊(peerMTU − 13)/frame_len⌋, ⌊(ACL_len − 4 − 13)/frame_len⌋). At 44.1 kHz, joint stereo,
bitpool 35, a frame is 83 B (A2DP Table 4.7). The default MTU of 672 gives N = 7: a 594-byte packet, one
ACL packet every 20.3 ms, about 229 kb/s. We never fragment SBC frames (format (b)). If a peer MTU is
smaller than one frame plus 13, the stream is refused. That is unrealistic, because the MTU minimum is 335.

**Pacing.** `due = (now − t0) · rate / 128 − frames_sent`, where 128 is samples per frame per channel at 16
blocks × 8 subbands.

- Send while `due ≥ N` and there is an ACL credit.
- Prime the stream with 2 packets at Start.
- If `due` grows past 200 ms (a stalled link or no credits), skip forward. Drop the backlog and advance
  `ts` instead of bursting.
- A PCM underrun encodes silence and counts toward `Notice::Underrun`. That is today's behaviour.
- Idle-suspend: after 5 s with no PCM source, send Suspend. When PCM arrives, send Start.

`next_deadline` reports the next packet time, so `main.rs`'s `poll` wakes on time. Today it caps its sleep
at 5 ms while PCM is wanted.

---

## 3. Size estimate

| Module | Responsibility | Lines (production) |
|---|---|---|
| `hci.rs` | H4 framing, 23 command encoders, decoder for 17 events, EIR name/CoD extraction | 320 |
| `link.rs` | Canned init table, command queue and credits, ACL credits, page/accept/inquiry, the security reactions, the link state machine | 420 |
| `l2cap.rs` | ACL reassembly, 4 channel slots, signalling (8 codes), config options, RTX/ERTX, pending-for-security | 400 |
| `sdp.rs` | 3 request types, pattern/attribute filters, continuation, 2 canned records (~60 lines of bytes) | 230 |
| `avdtp.rs` | Header codec, fragment reassembly, INT walk, ACP handlers, SEP state machine, timeout | 520 |
| `media.rs` | PCM ring, encoder use, RTP/SBC packetizer, clock pacing, skip/underrun | 220 |
| `headset.rs` | Public API (kept), Notice queue, target/keep/backoff/grace/idle policy | 330 |
| `time.rs` | `Instant`, `earliest` | 40 |
| **Total** | | **≈ 2,480** (range 2.0-3.0k) |

Compared with the budget of 5-6k, this is about 45%. Compared with bt-classic-rs and bt-core at about
38.6k, it is about 6.5%. `headset.rs`'s current 632 lines are replaced, not added to. Host tests are extra,
at an estimated 1.5-2k lines. `akuma-sbc` (1,082) is reused as it is.

---

## 4. Decisions, feature by feature

"M/O" is what the spec makes mandatory. The "Real headsets" column has two values only: our evidence, or
**[unverified: hardware]**.

| Feature | Spec | Real headsets | Decision |
|---|---|---|---|
| **Inquiry + EIR** | A2DP Table 6.2: general inquiry M for SRC | `bt scan` found six devices with names from EIR on yoga7 | **Minimal**: Inquiry + 0x22 + 0x2F |
| Remote Name Request | A2DP Table 6.2: name discovery O | Six of six names came from EIR | **Drop**. A device with no EIR name shows as "(no name)". +30 lines if missed |
| Inquiry Cancel | O | — | **Drop**: the inquiry runs out on its own |
| Discoverable (inquiry scan) | A2DP 6.1: C2, support one discoverable mode; Table 5.6: inquiry scan M | Nothing needs to find us | **Drop** (scan enable is a constant). Deviation from the profile table, no practical effect |
| **SDP client** | A2DP §3.1: *shall* query the remote AVDTP version if unknown | Not needed to learn the PSM (0x0019 is fixed) or the role (Discover gives TSEP) | **Drop.** We only use version-independent signals (GetCapabilities, no delay reporting). This is a **spec deviation**. If it matters: about 120 lines, query once at pairing and store `avdtp=` in the bond file |
| **SDP server** | A2DP §5.3: Audio Source record M | Whether the WH-CH720N queries us is unknown **[unverified: hardware]** | **Canned records + tiny filter.** Answering a filtered query with the whole blob would be smaller, but it is non-conformant and risky; the filter costs about 60 lines |
| Incoming ACL | GAP connectable mode M (A2DP 6.1) | Reconnects on yoga7 were always *our* page. Headset-initiated reconnect is **[unverified: hardware]** | **Keep** (about 30 lines). It is what makes "headset turns on → connects" instant instead of waiting for the next page, up to 60 s |
| Incoming L2CAP/AVDTP (ACP role) | A2DP §5.1.1.1: ACP **M** for SRC | Unknown whether the WH-CH720N initiates | **Keep, minimal** (the ACP column above) |
| L2CAP Information Req (send) | O | — | **Drop**. Answer only, with feature mask 0, so peers stay in Basic mode |
| L2CAP ERTM/streaming, FCS, ext. flow spec | O | — | **Drop.** Basic mode only. AVDTP §9.11 lets non-flushable PB stand in for ERTM |
| L2CAP Echo | answer required | — | Answer (5 lines) |
| Config options | MTU M; unknown non-hint must be refused | — | MTU / flush timeout / QoS accepted, RFC Basic only, rest per §2.3 |
| ACL fragmentation on transmit | Required if PDU > ACL length | — | **Avoided by sizing.** Every PDU we send is at most the ACL length. Inbound reassembly is kept, because the peer and controller decide that |
| Get All Capabilities as INT | AVDTP 1.3 | — | **Drop**. Answer it as ACP with the same bytes |
| Delay Report | SRC ACP **O** (A2DP Table 5.3) | — | **Drop**: never offered, but answered with accept if sent |
| Reconfigure, Security Control, content protection | O | — | **Reject** |
| Suspend/Start both ways | Needed for the brief | — | **Keep** |
| **SSP Just Works** | SSP M since 2.1 (Vol 3 Part C §5.2.2) | WH-CH720N paired with SSP, link encrypted | **Only association model.** NoInputNoOutput, no MITM |
| Legacy PIN pairing | Pre-2.1 devices only | — | **Drop**: negative reply. A pre-2.1 headset cannot pair (a canned "0000" reply is 5 lines if ever needed) |
| Passkey / numeric comparison UI | O | — | **Drop**. NoInputNoOutput means the controller never asks for it |
| **Encryption** | Mandatory for every non-SDP channel when both support SSP (Vol 3 Part C §5.2.2.3 and Table 5.8 note 1) | Link authenticated and encrypted on yoga7 | **Keep**: Set_Connection_Encryption plus pending-for-security on PSM 0x19 |
| Encryption key size check | *should* (Part C after Table 5.8) | — | **Drop** |
| **Secure Connections** | O | Key type of the existing `/etc/bt/wh-ch720n` unknown | **Decide on hardware**: read the bond's `type =` line, not the key. Type 4 (P-192): leave SC off and send nothing. Type 7/8 (P-256): send Write_SC_Host_Support = 1, one canned command with no host logic, or re-pair once after migrating. Off is the thinner default |
| Role switch | O | — | **Do nothing**: allow it at page (a parameter), remain Peripheral when accepting (no role switch at setup), ignore Role Change. Today's code accepts as Central, so this differs **[unverified: hardware]**. The flip is one byte |
| Sniff / link policy | O | — | **Drop**. The default link policy is 0, so the link manager refuses sniff requests. The headset uses a little more battery while suspended |
| Link supervision timeout | O (default 20 s) | Not measured | **Drop.** A headset switched off sends a detach (Disconnection Complete at once). Out-of-range is noticed after 20 s instead of 5 s. +1 command if wanted |
| **AVRCP** (incl. absolute volume) | Not required by A2DP | Today's stack advertises **no** AVRCP record and opens no AVCTP. The WH-CH720N played for 11 minutes and reconnected fine. Buttons and volume behaviour were not recorded **[unverified: hardware]** | **Drop.** AVCTP (PSM 0x17) is refused with "PSM not supported". Consequence: headset play/pause/skip do nothing, and volume is the headset's own |
| Codec | SBC M; others O | SBC 44.1 kHz JS bitpool 35 worked | **SBC only**, via `akuma-sbc` |
| Multiple links / SEPs / HFP | — | — | **Drop** |

### What is left out, and the consequence

- **No SDP client.** We break A2DP §3.1's "shall". It has no practical effect unless a sink rejects a 1.0-style
  setup, which is unlikely, because GetCapabilities is valid on every version.
- **No AVRCP.** Headset buttons are dead, and there is no absolute-volume sync.
- **No legacy PIN pairing.** Pre-2.1 headsets cannot pair.
- **No remote name request.** A device without an EIR name has no name in the scan.
- **No Reconfigure.** Changing format means Close, then Set Configuration again. We never need it, because
  `pcm.rs` resamples to the negotiated rate.
- **Never discoverable.** Phones cannot find the laptop. We are not a sink, so that does not matter.
- **No sniff, no supervision-timeout tuning.** The headset uses slightly more battery while idle. Walking out
  of range is detected after 20 s, not 5 s.
- **No encryption key size check.** We trust the controller's default.

---

## 5. Test plan

### 5.1 Host tests from the specs (per module)

- **hci:** Encode every command and compare with hand-built bytes from §7 tables. Decode each event from
  bytes. EIR parsing covers complete and shortened names and truncated structures.
- **l2cap:** Signalling byte vectors built from Vol 3 Part A §4 figures. Several commands in one C-frame.
  Unknown code → Command Reject. An over-48-byte C-frame. Config with hint/non-hint unknown options. RFC
  ERTM → unacceptable(Basic). Pending → success once Secure. Reassembly across `10`/`01` fragments.
- **sdp:** Data-element examples from Vol 3 Part B §3.4. Pattern match with UUID16/32/128 forms. Attribute
  ranges. Continuation with MaximumAttributeByteCount = 7. Bad continuation → 0x0005.
- **avdtp:** Each table row in §2.5 as a command → response byte test. Fragmented inbound capability
  response (start/continue/end, NOSP mismatch discarded per §8.4.6). A2DP §5.1.3 error codes for bad
  configurations.
- **media:** Packet layout against AVDTP Fig. 7.2 / A2DP Fig. 4.3. The TS step is N·128. N chosen against
  MTU and ACL length. Pacing over 10 simulated seconds stays within one packet of real time. The skip on a
  200 ms stall. The frame length for bitpool 35 is 83 B (A2DP Table 4.7).

### 5.2 Scripted controller (`sim.rs`): keep

It already speaks Core §7 event sequences in H4. The `tests.rs` session scenarios keep running unchanged
against the new `Headset`: pairing, stored key, refused key, absent headset, stranger rejected, scan. That
is the regression net for the swap.

### 5.3 Emulated air (`air.rs`): keep bt-classic's `A2dpSink` as an independent oracle

**Recommendation: keep it as a dev-dependency.** It is the only independent implementation we can run
without hardware: different authors, different reading of the same specs. It catches our misreadings in
both directions, which our own tests (written by the same mind as the code) cannot. It costs nothing at
runtime. Today's `[patch]` shim keeps it on `akuma-sbc`, so its decoder is already ours.

Add three air scenarios:

1. The sink initiates AVDTP (exercises our ACP role).
2. The sink issues SDP queries for 0x110A and 0x1200 (our server).
3. Both sides open signalling at once (collision).

Drop it only once the WH-CH720N has passed §5.4 and a second headset has been tried.

### 5.4 Hardware on yoga7 (WH-CH720N, entry 13, `bt` on the command line)

1. Before switching: read the existing bond's `type =` value. Do not print the key. This decides SC (§4).
2. Bring-up: `bt auto` logs `controller ready` with the BD_ADDR (44:f7:9f:ca:e2:76). Log Read_Buffer_Size
   (ACL length and count, not yet recorded anywhere).
3. Reconnect from the bond (we page): `Secure`, then `Streaming 44100/2/35` within 5 s. `bt tone 5` is
   heard.
4. **Log every peer-initiated thing** for one session: L2CAP Connection Requests with PSM, SDP requests and
   their patterns, AVDTP commands received, L2CAP Info Requests. This settles the open items: whether the
   headset initiates AVDTP, whether it queries SDP or PnP, whether it asks for AVCTP.
5. Headset-initiated reconnect: stop paging (`bt` with `keep` off), power the headset off and on. Does it
   page us? Accept as Peripheral works?
6. Fresh pairing: put the headset in pairing mode (clear its pairing list first). `bt scan` should show it,
   then `bt pair` from the scan result. Then by address.
7. Suspend/resume: stop the PCM source. A Suspend after 5 s. Start mpv through `/run/bt.pcm` → Start →
   sound. Also press pause and play on the headset and record what it sends (AVRCP refused).
8. Disconnects: power off the headset (Disconnection Complete at once), walk out of range (≤ 20 s), reboot
   the laptop → reconnect unattended.
9. Endurance (the M5 item): 60 min of the Khorne video, counting underruns and rejected packets. Today's
   baseline is 15 underruns and 3 rejected packets in 11 min.

Only hardware can settle 4-7: AVDTP initiator, SDP/PnP need, AVCTP need, incoming role, pairing-mode
discoverability.

---

## 6. Implementation plan (each step lands green: clippy and host tests)

1. **`time.rs` + `hci.rs`**, with byte tests. No behaviour change.
2. **`link.rs` bring-up and security** behind the existing `Headset` API, with L2CAP stubbed. `sim.rs`
   scenarios for ready/pair/key/reject/scan pass. bt-classic is still the runtime path, behind a cargo
   feature `thin` that is off.
3. **`l2cap.rs`**, with spec-vector tests and the sim answering Connection Req/Config.
4. **`sdp.rs`**, with tests. Air scenario 2 runs: the bt-classic sink queries our server.
5. **`avdtp.rs` INT path + `media.rs`.** Air test "pair, stream, play what we send" passes on `thin`.
6. **`avdtp.rs` ACP path** + air scenarios 1 and 3.
7. **Hardware step:** build `bt` with `thin` and run §5.4 steps 1-5. Fix what it finds.
8. **Make `thin` the default.** Move bt-core, bt-classic-core and bt-classic-a2dp to `[dev-dependencies]`
   (air only). Delete the old `headset.rs` body. Run §5.4 steps 6-9.
9. **Docs:** `docs/reference/subsystems/bluetooth.md` (the stack is ours) and the archive entry with the
   hardware findings.

---

## 7. Top interoperability risks

1. **Headset-initiated AVDTP and the collision path** (§2.3, §2.5). Our ACP code is exercised only by the
   bt-classic peer until hardware step 4.
2. **The SC / key-type mismatch with the existing bond.** If the stored key is P-256 and SC is off,
   reconnect fails. This is settled before switching (§5.4 step 1).
3. **Hidden SDP or AVCTP expectations.** Some headset might refuse to stream when it cannot query PnP, or
   when AVCTP is refused. The current stack is evidence that the WH-CH720N tolerates no AVRCP. The PnP
   question is open.
4. **Incoming connection as Peripheral** rather than Central. This changes today's choice and is unverified.
5. **Pacing against the controller's buffers.** The MT7925's ACL buffer count and length are not recorded
   yet. Underruns and stalls need measuring (§5.4 step 9).
6. **GAVDP not consulted.** The signal timeout (4 s) and any GAVDP-only requirement are assumptions.

## Background

- `docs/archive/AKUMA_BLUETOOTH.md`: the hardware evidence used above.
- `docs/reference/subsystems/bluetooth.md`: the kernel transport this stack sits on.
- `userspace/akuma-sbc/`: the codec, already ours.
