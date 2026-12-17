# How little Bluetooth does Akuma need for headphones?

**Build a 2,300-line experiment first.** One MT7925, one selected BR/EDR address, one encrypted ACL link, two Basic L2CAP channels, one SBC source endpoint. Akuma pages and opens both channels. Try AVDTP directly on PSM 0x0019. Let the headphones suspend, restart and tear down the stream. Keep the service, bond files, PCM conversion and native encoder. Delete the production dependency on both external host crates and their time types.

This is a **deliberately nonconforming, testable minimum**. There is no evidence yet that the Sony will accept all these cuts together. Budget about **3,250 lines** if both SDP directions and headset-led setup prove necessary. Make unattended power-on and audible resume release gates, even if that costs the extra lines.

**Scope note.** The working tree changed during research. The [archive decision](../docs/archive/AKUMA_BLUETOOTH.md#open) now retains the current stack and removes the native codec. This report evaluates the requested alternative against the codec available at Akuma commit `02a7b4c4`. Reusing that revision’s codec is a prerequisite for the estimates and listening tests below.

## What we actually know

[Akuma's yoga7 log](../docs/archive/AKUMA_BLUETOOTH.md#evidence) records 40 unsuccessful ten-second inquiries for this already-bonded Sony, then first-try paging by address, an authenticated and encrypted link, audible SBC at 44.1 kHz and bitpool 35, and bond reuse in about three seconds after both service restart and reboot. Other devices appeared with EIR names. Eleven minutes of playback produced 15 underruns and three rejected packets. The native codec swap still awaited listening tests in that log.

[Today's manager](../userspace/bt/src/headset.rs) enables page scan, advertises Audio Source and Device ID, and gives the peer a head start. Those choices do **not** establish which side paged, which side opened either channel, what the Sony queried, whether it requires AVRCP, or whether it ever sent Suspend. The archive says stereo, without a packet trace identifying the mode. Use the supplied joint-stereo target and verify it. **Every prediction about a headset below beyond that log is an unverified hardware hypothesis.** An emulated peer can disprove a parser, but cannot establish what this headset needs.

References below abbreviate Core 5.4 Vol 4 Part E as **H**, Vol 3 Parts A/B/C as **L/S/G** respectively, AVDTP 1.3 as **T**, A2DP 1.4 as **P**, and GAVDP 1.3 as **V**. Wire numbers are hexadecimal unless marked otherwise. Mandatory means required for the applicable role or procedure, not that every packet occurs on every connection.

## The cuts

| Decision | Specification boundary | Minimum and consequence |
|---|---|---|
| **Keep inquiry, drop names** | P §§5.5, 6.1 and V §7.2 require source inquiry support. Name discovery is optional. Inquiry scan means answering other devices. | Standard GIAC inquiry, deduplicate addresses, show class and user alias. Pick an address from that list or supply it directly. No RSSI, EIR, remote name, device filtering or local name write. Similar devices are hard to distinguish. |
| **Page out only** | P §§5.5–5.5.1, 6.1 require inquiry scan support, a discoverable mode, connectability, bonding and Capturing in the class. G §§4, 6.1, 6.5 distinguish these procedures. | Leave both scans off after reset. Keep a canned laptop class with Capturing. No incoming ACL. Retry pages even with no player. Slower power-on reconnect, possible repeated crossed pages or a peer that never listens. |
| **Drop both SDP roles initially** | G §15.3 requires at least one here. P §3.1 requires querying an unknown AVDTP version before setup. P §5.3 defines the source record. | Assume a modern sink, probe the assigned PSM directly. A successful channel proves neither role nor version. Risk of peer refusal, especially after clearing caches. See fallback below. |
| **Initiate setup, accept runtime control** | P §§5, 5.1.1 and V §§3.1.1, 3.1.9, 4.2 require both initiator and acceptor for a source. A sink need only accept streaming setup. Roles can change per procedure. | Refuse inbound channel creation, including on our outbound ACL. No peer-selected configuration or inbound media setup. Keep Start, Suspend, Close and Abort in both directions on the existing signaling channel. |
| **Keep SSP and encryption** | G §§5.2.2–5.2.2.8 and P §6.2 require at least an unauthenticated key and encryption for this SSP service. SDP can be exempt. | Just Works, explicit pair window, host bonds, controller crypto. No PIN, passkey, OOB or MITM protection. Enable Secure Connections support. SC Only would require authenticated Level 4 and rules out Just Works. |
| **Drop link tuning** | H §§7.1.5, 7.2.12, 7.3.42 and V §6.1. No A2DP need to request role switch or sniff. | Stay central, deny setup role switch, leave default link policy zero and default supervision timeout. No sniff, hold, keepalive, role or timeout writes. Measure battery, loss detection and peer refusal. |
| **Drop AVRCP entirely** | P §§1.1–1.2, 2.1, 3 and V Table 3.3 do not require it to send audio. | Refuse AVCTP. No buttons, metadata or absolute volume. A button need not send AVDTP Suspend. Test initial loudness, local volume and whether rejection ends audio. Start tests at low PCM amplitude. |
| **Drop other services** | P §§4.2, 5.1.1.2, 5.1.2 require SBC and Basic transport. Delay Reporting is optional for SRC, mandatory for SNK. | No LE, headset microphone, SCO, multipoint, extra codecs, content protection, reporting, recovery, multiplexing or header compression. No measured sink delay or protected playback. |

## One owner and three small state machines

Replace [headset.rs](../userspace/bt/src/headset.rs) with one value owned by [Service::run](../userspace/bt/src/main.rs). No profile registry, generic channel API, futures, background thread or compatibility shim. Use monotonic uptime in microseconds. Inputs are a manager request, one whole H4 packet, available PCM, or an expired deadline. Outputs are a pending packet, notices, PCM demand and the earliest deadline. Keep bounded storage and checked length readers. Never log raw security packets.

1. **Target and link.** Initialize once per bind → idle → inquiry **or** page → authenticate → encrypt → verify key size → secure → disconnect/backoff. Serialize inquiry and paging. Queue a scan behind the current page, pause retries during inquiry and decline scans while streaming. Preserve the last eligible bond or sole eligible target at boot. Explicit disconnect/forget clears intent before teardown. Retry absence and link loss after 2, 5, 10, then at most 15 seconds plus small jitter. Reset backoff on stable streaming. A rejected bond blocks automatic pairing. Expire a new pairing attempt with its client. Ignore late success for a cancelled target and disconnect it.
2. **Two channel slots.** Fixed local CIDs 0040 signaling and 0041 media, each with remote CID, peer receive MTU, request ID, deadline and two configuration-complete flags. Closed → connecting → configuring → usable → disconnecting. Reuse only after teardown. The same PSM serves both. Open media only after Open acceptance (T §§5.4.6, 6.11).
3. **One stream.** Idle → Discover → inspect free audio sinks → SetConfiguration accepted → configured → Open accepted → wait for usable media → open → Start accepted → streaming. Suspend returns to open with both channels and codec intact. Close/Abort releases media and returns to idle. Losing signaling invalidates media. Losing media stops transmission and resets the SEP via Abort if possible. Retry setup once on healthy signaling, then rebuild the ACL with backoff. Link loss cancels every transaction, partial packet, queued sample and deadline for that link.

Keep the control socket, private bond storage, WAV/FIFO conversion and poll loop. Split the current common connect path into **pair** and **use bond** intents. Only report “saved” after storage succeeds. Keep secure and streaming notices distinct. On resume at the same format preserve the current player and FIFO converter. Today's Streaming handler closes the player. Let a new play/tone request reach the open state *before* waiting for streaming, so it can request Start. Suspend stops PCM consumption and applies backpressure. Resume on peer Start or explicit new local play intent, never immediately because old PCM remains queued.

Drain HCI in bounded batches before pumping output. Give security replies and signaling priority over the next media packet. Poll to the earliest transaction, retry or sample deadline. The [socket contract](../docs/reference/subsystems/bluetooth.md#rules) is one nonblocking user-channel fd for adapter 0, one H4 packet per call. Use a read buffer large enough for the transport maximum (a short read buffer discards the tail). Validate type, declared length, handle and current state. Replace stream-style write-all on HCI with one atomic write. Retain on EAGAIN, commit counters only on full success. Short write, lost command completion, impossible credit accounting or stalled outstanding data → close/rebind and reinitialize. Last close resets this controller. The polled 32 KiB kernel queue can drop packets.

## Exact baseline wire inventory

### HCI

Core Vol 4 Part A §2 Table 2.1 and H §§5.4.1–2, 5.4.4. H4 indicators 01 command out, 04 event in, 02 ACL both ways. Little-endian fields. The kernel already resets and identifies the controller. Assume the documented fresh bind on yoga7. No userspace reset, firmware sequence, address/version enumeration, general feature probing or LE initialization. Remove the ready-address display. The following is the complete command list. **CC** means Command Complete. **CS** means Command Status followed on success by the indicated asynchronous outcome.

| Opcode | Send | Completion | H § |
|---|---|---|---|
| 0C01 | Set Event Mask, enable the maskable events below including SSP and v1 encryption | CC | 7.3.1 |
| 1005 | Read Buffer Size, retain BR/EDR ACL length and count | CC | 7.4.5 |
| 0C56, 0C7A | Write Simple Pairing Mode 1, then Write Secure Connections Host Support 1 before paging | CC each | 7.3.59, 7.3.92 |
| 0C24 | Write Class of Device 28010C, existing audio laptop plus Capturing bit 19 | CC | 7.3.26 |
| 0401 | Inquiry, GIAC 9E8B33, round duration up in 1.28 s units, unlimited results | CS → Inquiry Complete | 7.1.1 |
| 0405 | Create Connection, address, CC18 allowing multi-slot DM/DH and EDR, R2 if unknown, reserved and unknown clock offset zero, role switch off | CS → Connection Complete | 7.1.5, P §5.5 |
| 0406 | Disconnect by handle, reason 13 for local departure or 05 for auth failure | CS → Disconnection Complete | 7.1.6 |
| 0411, 0413 | Authentication Requested, then Set Connection Encryption on if needed | CS → Authentication Complete, CS → Encryption Change | 7.1.15–16 |
| 1408 | Read Encryption Key Size after encryption | CC | 7.5.7 |
| 040B, 040C | Link Key Request Reply or Negative Reply | CC | 7.1.10–11 |
| 040E | PIN Code Request Negative Reply | CC | 7.1.13 |
| 042B, 0434 | IO Capability Request Reply or Negative Reply | CC | 7.1.29, 7.1.36 |
| 042C, 042D | User Confirmation Request Reply or Negative Reply | CC | 7.1.30–31 |
| 042F, 0433 | User Passkey Request Negative Reply, Remote OOB Data Request Negative Reply | CC | 7.1.33, 7.1.35 |

| Event | Receive and act | H § |
|---|---|---|
| 0E, 0F | Command Complete, Command Status. Match opcode, check status and update command allowance even on errors. | 7.7.14–15 |
| 01, 02 | Inquiry Complete, Inquiry Result. Validate count and all address, repetition, reserved, class and clock fields. | 7.7.1–2 |
| 03, 05 | Connection Complete, Disconnection Complete. Check status, address/link type or handle, record reason and reclaim credits. | 7.7.3, 7.7.5 |
| 06, 08, 30 | Authentication Complete, Encryption Change v1, Encryption Key Refresh Complete. Gate traffic, fail closed on loss or failure. | 7.7.6, 7.7.8, 7.7.39 |
| 10, 1A | Hardware Error, Data Buffer Overflow → recover controller | 7.7.16, 7.7.26 |
| 13 | Number Of Completed Packets, all handle/count pairs | 7.7.19 |
| 16, 17, 18 | PIN Code Request, Link Key Request, Link Key Notification | 7.7.22–24 |
| 31, 32, 33 | IO Capability Request, IO Capability Response, User Confirmation Request | 7.7.40–42 |
| 34, 35, 36 | User Passkey Request, Remote OOB Data Request, Simple Pairing Complete | 7.7.43–45 |

Leave event mask page 2 at reset default. CC, CS and packet completions need no mask bits. Ignore unrelated well-framed events. No Inquiry Cancel or Create Connection Cancel required if requests run to controller completion and obsolete results are discarded. Use a watchdog beyond each controller procedure and a short independent command-response watchdog.

**Two independent budgets** (H §§4.1.1, 4.2, 4.4). Start with one command credit. Serialize commands, decrement on send, replace with Num_HCI_Command_Packets on CC/CS, including opcode 0000 allowance updates. Zero means wait. A successful CS frees the command slot subject to credits, even while authentication awaits a host reply. Never block those replies behind procedure completion. ACL consumes one controller buffer per HCI packet, including signaling. USB write completion returns no Bluetooth credits. Track outstanding by handle, subtract completions, free the balance on successful disconnection. Leave optional controller-to-host flow control off.

**Avoid outbound ACL fragmentation by construction** (H §5.4.2, L §3.1). Require at least 100 bytes of ACL data and one buffer, cap every outgoing L2CAP PDU including its four-byte header to the lesser of controller and socket limits. Keep control replies small. Send BC 00, PB 10 with default infinite flush. Receive PB 10 first and 01 continuation into one bounded reassembler per link, even if the L2CAP header is split. Finish at length + 4. Discard orphan continuations, overruns and stale partials on new starts. If hardware cannot fit one frame, add a single transmit cursor with PB 01 continuations, one credit each and no interleaving on that handle. This is independent of SBC and AVDTP fragmentation.

**Security policy.** Only an explicit pair request for the current address permits a negative key lookup followed by SSP. Return the matching stored key on reconnect. Reject unexpected pairing even after a failed lookup. Reply NoInputNoOutput 03, no OOB 00, general bonding without MITM 04. Check peer IO policy, auto-confirm only that authorized Just Works transaction. A pairing success event alone grants no access. Stage the notified 16-byte key and type, require successful authentication, encryption and size check before saving privately. Accept new Just Works types 04 (P-192) or 07 (P-256), reject debug, legacy and unexpected replacements. Preserve existing typed bonds, reject downgrades. Require AES-CCM (02) for SC keys, allow E0 (01) for legacy SSP, require 16 encryption octets as local policy (stricter than G §5.2.2.8's Level 2 recommendation). Never silently weaken after failure. SC negotiation and cryptography live in the controller. Verify SC host enablement on this adapter and the existing bond's reported type without printing keys. No host-side remote feature walk in this fixed-device trial. This assumes SSP instead of checking its remote host feature bit as G §5.2.2.8 specifies.

### Basic L2CAP only

L §§2.1, 3.1, 4, 6.2, 7.1.4 and V §4. Little-endian payload length excluding header, then destination CID. CID 0001 carries one or more commands. Walk code, nonzero identifier and length for each. Echo the request identifier, match responses by outstanding ID, kind and CIDs. Replay duplicate requests without allocating twice. Use 672-byte receive limits for signaling and dynamic channels, keep individual outgoing signaling commands within 48 bytes. RTX 3 s, ERTX 60 s on Pending, terminate on expiry without retransmission (L §§6.2.1–2).

| Code | Direction and action | L § |
|---|---|---|
| 01 Command Reject | Both. Unknown command, exceeded signaling MTU or invalid CID with corresponding reason/data. A matching rejection fails our request. | 4.1 |
| 02/03 Connection Request/Response | Send PSM 0019 and local SCID twice in sequence. Parse Pending 0001, Success 0000 with unique dynamic DCID, or failure. Answer inbound requests with unsupported PSM 0002 for absent services, security block 0003 if insecure or no resources 0004 for occupied/refused AVDTP slots. | 4.2–3 |
| 04/05 Configuration Request/Response | Both directions on each channel. Send empty for defaults. Track our request accepted and peer request accepted independently, in either order. Pending 0004 extends timer. Reject or fail unsupported negotiations cleanly. | 4.4–5 |
| 06/07 Disconnection Request/Response | Both. Match and echo the original DCID/SCID pair, release the correct slot, handle crossed teardown. | 4.6–7 |
| 08/09 Echo Request/Response | Receive request, send empty response. Never initiate. | 4.8–9 |
| 0A/0B Information Request/Response | Receive request, send response. Type 0002 → 32-bit feature mask 00000080, 0003 → 64-bit bitmap with only bit 1. Unsupported connectionless MTU and unknown types → result 0001. Sending requests is optional, answering mandatory. | 4.10–13 |

**Configuration** (L §§5.1–5.5, 7.1, P §5.2.1). Peer MTU option 01 limits our payload, default 672 decimal. Accept any value ≥335, cap what we send independently. Counter smaller values with Unacceptable Parameters 0001 and 335. Understand asymmetric Flush Timeout 02, leave ours infinite. Accept Basic mode 04, counter other modes with Basic, skip unknown hints, return Unknown Options 0003 with offending mandatory TLVs. No QoS, ERTM, FCS or extended features beyond fixed-channel discovery. Bound option storage. Acknowledge continued request fragments with C set, finalize only on last, solicit further response fragments with empty requests. Fail oversized negotiations rather than opening half-configured channels. No generic renegotiation during playback.

### SDP — zero packets unless the experiment fails

L §4.2 Table 4.5 permits assuming a fixed PSM. That does **not** waive P §3.1. The baseline refuses PSM 0001 at L2CAP and sends/parses **no SDP PDU**. Count incoming requests. To find out what was sought, temporarily enable the responder in a hardware trial. A refused connection alone cannot reveal a search UUID.

* **Client fallback, +180 lines.** Open a temporary SDP channel before AVDTP. Send ServiceSearchAttributeRequest 06 for AudioSink 110B and attribute 0004, parse ServiceSearchAttributeResponse 07 or ErrorResponse 01. Follow continuation, extract the AVDTP descriptor version, distinguish it from the profile version, close channel. Select GetAllCapabilities for ≥1.3, GetCapabilities otherwise. Cache only known results by bond, invalidate on failure or re-pair.
* **Server fallback, +340 lines.** Accept a separate incoming SDP slot, including before encryption for public discovery only (G §5.2.2.8). Receive ServiceSearchRequest 02, ServiceAttributeRequest 04 and ServiceSearchAttributeRequest 06, return 03, 05 and 07 respectively or ErrorResponse 01. S §§3, 4.1–4.7 cover data elements, big-endian headers, transaction ID, lengths, continuation and each pair. Search by all requested UUIDs, support equivalent UUID widths, filter attribute IDs/ranges, return empty matches correctly, honor byte/count and MTU limits, validate continuation offsets. Never blindly repeat one reply.
* **One static record is enough for the source role.** S §§2.2, 5.1.1–2, 5.1.5, 5.1.7, 5.1.11, 5.2 and P §5.3 Fig. 5.1. Pre-encode attribute values and index their spans. Use 0000 handle 00010000, 0001 AudioSource 110A, 0004 L2CAP UUID 0100 with PSM 0019 then AVDTP UUID 0019 version 0103, 0009 AdvancedAudioDistribution 110D version **0103** as printed even in P 1.4. Include 0005 PublicBrowseRoot 1002 for browsing. Omit names and optional SupportedFeatures. The SDP server's own handle-zero record is optional. Device ID is separate. The current manager includes it, but there is no Sony evidence requiring it. Test a no-match reply before considering a truthful Device ID record.

### AVDTP

T §§6.1–6.5, 8.2–8.5, 8.20–21, 9 and V Table 3.3. One local audio SRC SEID 1. Encode SEIDs in bits 7..2. One local transaction at a time, still answer peer commands. Match four-bit label **and** six-bit signal ID. Parse command 0, General Reject 1, accept 2 and reject 3. Return the peer label. Send only Single packets. Receive Single or bounded Start/Continue/End with packet count, label, message type and expiry. A peer may fragment even small signals (T §8.3). Use 2 s for state-changing procedures (V §8, TGAVDP100), a local 3 s watchdog for discovery/capabilities. Abort or rebuild on timeout. Reject crossed identical transactions with BAD_STATE and jitter a retry (T §9.11).

In the table, **send** includes parsing accept/reject, **answer** includes validating the command and forming its response. V §3.1.9 makes discovery, capability exchange, configuration, establishment, start, release, abort and fragmentation mandatory for the applicable roles. Suspend, reconfigure, security control and delay are optional there. P overrides delay by role.

| ID and signal | Minimum | T procedure / format |
|---|---|---|
| 01 Discover | Send, walk two-byte entries, skip busy, non-audio and source SEPs. Answer with our single SEP and live in-use bit. | 6.6 / 8.6 |
| 0C GetAllCapabilities, 02 GetCapabilities | Send 0C for each candidate, fall back once to 02 on explicit unsupported/general reject. Answer either with identical basic capabilities. V §3.1.1 requires version-based choice. Blind probing is a shortcut. | 6.7–8 / 8.7–8 |
| 03 SetConfiguration | Send remote ACP then local INT SEID, Media Transport and SBC only. Parse failing category and error, try next candidate on rejection. Reject peer setup in baseline. | 6.9 / 8.9 |
| 04 GetConfiguration | Answer from saved selected TLVs when configured. No local query. Defined by T, absent from V's mandatory list. | 6.10 / 8.10 |
| 05 Reconfigure | Reject unsupported. New parameters need teardown. | 6.15 / 8.11 |
| 06 Open | Send in configured state, then initiate second channel. Reject unsolicited setup. | 6.11 / 8.12 |
| 07 Start | Send or answer in open, including restart. Transmit only after successful transition. | 6.12 / 8.13 |
| 09 Suspend | Answer in streaming, stop queued media immediately. Send for local pause, e.g. after an active writer drains and stays idle. Keep open on acceptance, continue if refused. | 6.14 / 8.15 |
| 08 Close | Send or answer from open/streaming. Initiator disconnects media after acceptance. As responder wait up to 3 s, then Abort. | 6.13 / 8.14 |
| 0A Abort | Send on inconsistent setup, answer valid local SEID even idle, ignore invalid SEID. Cancel pending work and release transport. | 6.17 / 8.16, 9.9 |
| 0B SecurityControl, 0D DelayReport | Never negotiate or send. Reject unsupported. Ignore optional delay capability during selection. If enabled later, accept the initial report before Open and later updates in tenths of ms. | 6.16, 6.19 / 8.17, 8.19 |
| Unknown ID | General Reject with offending ID. Known unsupported commands get signal-specific reject 19. | 6.18 / 8.18 |

Use the specified reject layout, including failed SEID for Start/Suspend and category for SetConfiguration/Reconfigure. Distinguish bad length 11, bad ACP SEID 12, SEP in use 13 and bad state 31 (T §8.20.6). Never interpret a command as a reply merely because its label matches.

**If the headset leads (+430 lines total).** First add page scan only (Write Scan Enable 0C1A value 02, H §7.3.18), Connection Request 04 (§7.7.4), Accept/Reject Connection Request 0409/040A (§§7.1.8–9, CS then Connection Complete). Accept only the selected bonded ACL peer while idle, remain peripheral, serialize crossed pages and apply the same security gate. Separately accept the first secure inbound 0019 as signaling, irrespective of ACL direction. Give it a short grace period, then run our discovery if idle. Reuse the same SEP responses, accept valid peer SetConfiguration and Open, and only then expect one incoming media channel from that initiator. Reject duplicate signaling, never classify a racing connection as media by order alone. The three decisions are independent. Enable only what tests justify.

### Media and time

* P §§4.2–4.3.2, Table 4.7 and Appendix B. Require Media Transport category 01 length zero and Media Codec 07 length six, audio 00, SBC 00 and four capability bytes. Skip unrelated well-formed TLVs. Use `Capabilities` to decode and intersect with the chosen preset. Select 44.1 kHz, joint stereo, 16 blocks, 8 subbands, loudness, bitpool 35 within the peer range. Selected codec bytes **0x21 0x15 0x23 0x23** fix min=max=35. Reject incompatible candidates. A compliant sink supports this preset. A compliant source also supports mono and every block length. Our single preset narrows that requirement even though the codec can do more.
* T §7.2.1, P §§3.2, 4.3.3–4. On the media CID send a 12-byte network-order RTP header, version 2, no padding, extension, CSRCs or marker, dynamic PT 96, random stable SSRC per session, sequence +1 per packet modulo 2¹⁶, timestamp of first sample modulo 2³². Then one SBC payload byte with high nibble zero and low nibble frame count, then whole frames. No signaling header, RTCP or per-frame length prefix.
* `Encoder` consumes 256 interleaved i16 samples per frame, producing 83 bytes and advancing time by **128** samples per channel. Limit frames to the smallest of 8, floor((peer MTU − 13)/83) and floor((ACL data limit − 17)/83), checking subtraction first. MTU 335 fits three, 672 fits seven, eight require MTU 677 and ACL data 681. No SBC splitting needed at the profile minimum. If a frame cannot fit the media MTU, fail this preset (P §4.3.4 otherwise requires fragmentation).
* Pace by absolute monotonic origin plus cumulative samples divided by 44,100, retaining fractions. Eight frames take 23.22 ms. Credits limit bursts but do not clock playback. Keep a bounded PCM ring, one unsent media packet and a small controller lead. Use silence on short starvation, count it, discard stale backlog and rebase after long stalls. Advance timestamps for skipped samples. Freeze the sample cursor on suspend, rebase wall time on restart, preserve sequence and SSRC. Already submitted audio may drain. Never spin on an expired media deadline while waiting for credits.

## Size and order of work

Estimates are rounded production Rust lines excluding blanks, comments, tests, unchanged service code, kernel and existing codec. They include replacement manager logic and integration edits. No generated protocol catalog. Allow roughly ±30% until measured.

| Responsibility | Lines |
|---|---:|
| Checked wire reads/writes, H4 validation and bounded output | 150 |
| HCI init, command/event dispatch, inquiry, credits and ACL receive assembly | 400 |
| Target, paging, SSP, bond handoff and recovery | 330 |
| Basic L2CAP signaling and two channel slots | 430 |
| AVDTP transactions, endpoint selection, responses and lifecycle | 530 |
| PCM ring, encoder, RTP and pacing | 300 |
| Service integration, deadlines, notices and diagnostics | 160 |
| **Baseline** | **2,300** |
| Both SDP roles plus peer-led setup if needed | +950 |
| **Expanded estimate** | **3,250** |

The baseline uses 38–46% of the 5–6k budget. Even counting the archive's 1,082 existing codec lines gives 3,382 or 4,332 respectively. These figures exclude a general AVRCP implementation and qualification work.

### Implementation and acceptance gates

1. **Establish the control first.** On yoga7 with the existing host and the native codec from `02a7b4c4`, verify tone and FIFO. Record only direction, opcode/event, status, PSM, CID, signal ID, MTU, buffer counts and timing. No raw H4 dumps, keys or confirmation values. Determine who pages and opens each channel. Compare with the archive before attributing an audio issue to the new stack.
2. **Bind and scan.** Host fixtures from Core Vol 4 Part A Table 2.1 and H §§5.4, 7.7.1–2, 7.7.14–15. Exercise malformed lengths, multiple results, credit zero, opcode zero, errors and deadline expiry. Verify addresses from a scan feed the same pair path as manual input.
3. **Secure one link.** Script new SSP, stored-key reconnect, wrong address, rejected bond, write failure, weak encryption, cancellation and stale events. Assert no AVDTP before encryption, no automatic re-pair, no false save. Exercise both P-192 and P-256 reporting.
4. **Open two channels.** Feed L §§4–7 examples and field layouts, split every receive boundary, coalesce commands, reverse configuration order, vary CIDs and MTUs, inject Pending, duplicate IDs, disconnect and exhausted ACL credits. Confirm no reuse of controller buffers until completion or link loss.
5. **Negotiate with an independent peer.** Keep [air.rs](../userspace/bt/src/air.rs) and its external A2dpSink dev-only. Adapt the emulated controller for standard inquiry, SC reporting, small buffers, delayed credits, peer commands and loss. Its present 1021-byte/eight-packet fixture is no measurement of yoga7. Use P Appendix C and V §§3.1.1–4 as transaction oracles. Test multiple SEPs, fragmented capabilities, unsupported 0C, crossed Start, suspend/resume, Close and Abort. If the peer insists on SDP, also use a scripted direct-PSM peer. For SDP additions use S §3.4 and Appendix B including continuation.
6. **Prove media under a fake clock.** Verify Table 4.7 sizes, packet boundaries, timestamp/sequence wrap, no drift over an hour, slow writes, PCM starvation and backpressure. Decode received tone and count samples. The codec-swapped air sink at `02a7b4c4` shares Akuma's codec, so retain SIG codec vectors as the independent audio check. Confirm no production host dependency remains.
7. **Run the Sony matrix locally.** At low gain, use WH-CH720N 88:92:CC:29:08:EB. First reuse the existing bond. Test service restart, unattended cold boot with headphones on, boot with them off then power on, walk out of range and return, explicit disconnect with no retry. Repeat power cycles ten times and record time to secure, streaming and audible sound separately. Aim for reconnect within two page/retry cycles once reachable. Then with a deliberately fresh pairing on both sides, try scan selection and direct address separately. A cached service record can mask an SDP dependency. If the Sony remains invisible, verify scan pairing with a discoverable second headset and report the Sony limitation.
8. **Decide the cuts on hardware.** Compare direct 0019 with the client query, then add the source responder, then Device ID only if evidence warrants. Isolate incoming ACL, signaling and peer setup one at a time. Count AVCTP refusals and test power-on, volume, pause and restart. Verify actual Suspend/Start IDs separately from button behavior. Run tone, FIFO video and an hour of playback with repeated local and peer pauses. Require audible recovery without restarting the service, no unauthorized pairing, credit leaks or unclassified packet drops. Compare underruns, A/V sync, write latency and loss detection against the control. If an operation cannot be induced on the Sony, retain the air test and label hardware coverage open.

## Sources

* **Bluetooth SIG proprietary specifications**, copyright Bluetooth SIG, subject to the SIG specification notices and applicable Bluetooth agreements. No open-source implementation licence implied. Supplied local texts used throughout are **Bluetooth Core Specification 5.4** (`core54.txt`, Vol 3 Parts A/B/C and Vol 4 Parts A/E), **Audio/Video Distribution Transport Protocol 1.3** (`avdtp13.txt`) and **Advanced Audio Distribution Profile 1.4** (`a2dp14.txt`). Section references above use these editions.
* **Bluetooth SIG proprietary**, same specification terms for [Generic A/V Distribution Profile 1.3 PDF](https://www.bluetooth.org/docman/handlers/downloaddoc.ashx?doc_id=260865) and [Assigned Numbers](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/Assigned_Numbers/out/en/index-en.html) (GIAC, classes, PSMs and UUIDs). The [GAVDP publication page](https://www.bluetooth.com/specifications/specs/generic-a-v-distribution-profile-1-3/) and its [HTML viewer](https://www.bluetooth.com/specifications/specs/html/?src=gavdp-v1-3_1755720183%2FGAVDP_v1.3%2Fout%2Fen%2Findex-en.html) are copyrighted SIG website material under SIG site terms. The adopted PDF supplied the procedure tables.
* **Akuma, [BSD-2-Clause](../LICENSE)**. [Bluetooth subsystem](../docs/reference/subsystems/bluetooth.md) for transport, [hardware archive](../docs/archive/AKUMA_BLUETOOTH.md) for all observations and codec size, [main.rs](../userspace/bt/src/main.rs), [headset.rs](../userspace/bt/src/headset.rs) and [air.rs](../userspace/bt/src/air.rs) for service, policy and test seams, `userspace/akuma-sbc/src/{lib,capabilities,encoder}.rs` at `02a7b4c4` for the native codec interface. No external stack implementation used.
