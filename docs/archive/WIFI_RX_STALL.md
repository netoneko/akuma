# Yoga7 Wi-Fi receive stall — boot 79 (2026-12-13)

Written offline from this repository and boot-79 logs only. No GPL/LGPL source
was read. Changes remain uncommitted. **Confirmed** means demonstrated code
behaviour; **suspected** means an explanation requiring metal evidence. No host
test proves RF reliability, firmware dwell execution, or the physical root cause.

## Evidence

`mt7925-boot79.log` records three passive scans before the channel-1 association,
DHCP 192.168.1.183/24, then 1030 data / 27 group / 43 replay refusals. The 85 s
capture's four status samples keep `rx_data=1038`, `rx_group=35`, `rx_replayed=43`,
zero enqueue failures, queue drops and firmware beacon losses while TX advances
once per second. SSH reported receive silence before the DNS timeouts. Link state
remains connected. `daemon_laps` advances 34634 to 35974, `net_polls` 1496 to
1499, `tokens_freed` 989 to 992, and `tokens_held` remains zero. This is not
a stopped daemon or a persistent TX-token leak: completion feedback is still
being consumed. TX-free notifications can arrive on either ring, so these old
counters cannot identify which receive ring was alive. The later local
disconnect/reconnect finds channel 60 after
rescans; the 121 s capture and boot log show receiving again, with no additional
replay refusals. Status counters are cumulative across joins.

This is a receive-path outage with transmit demand. It does not prove successful
TX on air, AP buffering, a firmware crash, a ring wedge, a rekey, or an AP leave.
The debug captures contain console output interleaved with real kernel messages;
filtering at collection time cannot recover messages already evicted from the ring.

## Findings

| Item | Grade | Trigger and conclusion | Change / test |
|---|---|---|---|
| Receive silence ignored | **Confirmed** | Connected idle only checked AP goodbye/firmware loss, so absent data with continuing TX had no bounded recovery | 30 s liveness policy, source 5, retained rings, direct rejoin; `boot79_dns_retries_recover_but_idle_and_rx_activity_do_not`, `sporadic_transmits_and_counter_wrap_are_safe` |
| One global QoS PN | **Confirmed ruled out** | Receive metadata selects key and TID; independent spaces already exist | Existing `tids_and_keys_are_independent`, extended to inspect exact previous PN |
| A software BA reorder window stuck | **Confirmed ruled out** | No ADDBA response/session/reorder storage exists in this station | Legacy association tests; action/BAR counters diagnose unexpected AP behaviour |
| DMA/firmware/RF receive stop | **Suspected** | Raw RX and event-ring progress were absent from boot-79 status | Raw counters, ring snapshots, MCU interrupt history and event ID |
| Passive scan timing omission | **Confirmed**, RF impact **suspected** | Channels 56/60 exist, but request left minimum/nominal dwell and timeout zero, delegating timing to firmware defaults | Explicit 120 ms dwell/5680 ms timeout; encoded-plan test fails on old builder |
| Daemon 5113 ms warning | **Confirmed diagnostic bug** | Scan exceeds stale threshold within one outer lap despite inner progress | Inner heartbeat and `scan_progress_prevents_false_daemon_stall` |
| Local leave called AP deauth | **Confirmed** | Local disconnect queues deauth, waits, prints misleading sentence; counters already source 1 | Log and counters share source mapping; `disconnect_log_names_match_wire_sources` |
| Terminal-heavy debug filter | **Confirmed** | Real tag embedded after huge CSI/OSC console prefix caused the entire noisy physical line to be printed; `dns:` missing | Clean before filter and render, start at tag; boot-79 fixture fails on actual old filter |
| Wi-Fi route called eth0 | **Confirmed** | Shared formatter hardcoded eth0 regardless of chosen NIC | Named formatter, amd64 NIC selection, route-driven debug heading; named route test, default route tests unchanged |

### Receive path and replay checks

`crates/akuma-drivers-amd64/src/mt7925_sta.rs:1205`: `drain` services data and event rings, `plain` removes the
protected bit only for hardware-decrypted frames, `Data::parse` checks BSSID,
then `rx_data` increments **before** PN refusal. Group data also increments
`rx_group`; it is a subset, not an additional number of data MPDUs. A-MSDU has a
separate branch and previously only counted delivered subframes; `rx_amsdu`
now exposes its pre-replay MPDU activity. Thus early replay refusals cannot
account for `rx_data` itself freezing, and a continuing A-MSDU path can now be
distinguished without assuming it contributes to `rx_data`.

`crates/akuma-drivers-amd64/src/mt7925_sta.rs:453` constructs `ccmp::Rx` from QoS control TID, descriptor PN,
group address and key ID. `crates/akuma-ieee80211/src/ccmp.rs:66` holds 16 pairwise and
4 × 16 group spaces; `crates/akuma-ieee80211/src/ccmp.rs:94` accepts only strictly higher
PNs. `tids_and_keys_are_independent` rules out cross-TID contamination. A lower
PN arriving after a higher PN **in the same TID** is dropped, including legitimate
out-of-order delivery; no reorder stage precedes this check. Equal PN duplicates
are correctly rejected. Do not loosen replay protection to fix loss.

43 early rejections could be duplicates, same-TID reordering, or incorrect
firmware metadata; boot 79 cannot distinguish these. They stop growing before
the receive silence, and receiving resumes without further refusals on channel
60. A replay counter poisoned by bogus high metadata would still see incoming
data and count refusals; that is not the observed four-sample pattern. The new
last-replay PN/previous PN/key/TID/sequence and TID masks give a bounded summary,
not a packet trace or all per-TID PN values. Compare changes between samples.

### BA / aggregation

`crates/akuma-ieee80211/src/sta.rs:46`, its 2.4 GHz counterpart and
`crates/akuma-drivers-amd64/src/mt7925_sta.rs:1019` advertise legacy rates, RSN and WMM, without HT/VHT/HE.
`crates/akuma-mt7925/src/join.rs:276` programs a legacy peer,
not a BA session. Searches of `akuma-mt7925`, `akuma-ieee80211` and the station
find no ADDBA response, negotiated BA records, per-TID sequence reorder queue,
held-frame release, BAR handler, or reorder timer. Ignoring ADDBA cannot create
an agreed BA session in the host; there is no host-held frame to become stuck.
Unexpected AP aggregation/firmware BA state remains **suspected**, not disproved
by legacy capability advertisement. A metal trace should inspect ADDBA request
and response, TID, starting sequence, BAR and data retry sequence numbers. A rise
in `rx_actions`/`rx_bar` is a reason to get that trace, not proof of ADDBA.

### DMA, interrupts and firmware

`crates/akuma-mt7925/src/dma.rs:310`, `crates/akuma-mt7925/src/dma.rs:322`,
`crates/akuma-mt7925/src/dma.rs:337`: a bounded buffer window is armed; dequeue checks
oldest descriptor DMA_DONE; release advances modulo ring size, arms the next
buffer, fences memory and writes CPU index. No per-refill allocation. The ring
wrap regression now consumes 2048 descriptors (four event-ring wraps), checks
buffer reuse, snapshots and doorbells. This rules out the exercised arithmetic
and wrap path, not real device visibility/order or a lost doorbell.

`crates/akuma-mt7925/src/bringup.rs:736` and `crates/akuma-mt7925/src/bringup.rs:688` poll descriptors
on each station lap. `crates/akuma-mt7925/src/bringup.rs:361` acknowledges interrupts but
completion draining is not gated on receiving an interrupt. A missed interrupt
alone therefore does not explain a permanent stall while the daemon runs.
`mcu_intr_seen` retains software-interrupt bits previously acknowledged without
retention. `firmware_last_eid` identifies the last event handled, but can be
overwritten and has no event timestamp; capture a firmware/AP trace if it changes.
There is no RX-pause/resume handler or firmware reset inferred from these logs.
No firmware pause event is established by boot 79.

If both raw ring counts freeze with active daemon progress, suspect RF/AP silence,
firmware RX, or DMA. A tail DMA_DONE bit left set across progressing laps suggests
host drain starvation or a blocked consuming path. A moving device index with a
fixed host tail suggests a descriptor/completion visibility problem. A hardware
CPU-index value different from the host head suggests a lost doorbell or reset
register state; matching values still do not prove the chip acted on the write. Moving raw
counts with `rx_refused` rising implicates descriptor parsing; moving decoded
data with replay/undecrypted/clear counts rising implicates security metadata or
keys. Ring indices are modulo and can return to the same value: use counts too.

### Power save and keys

`crates/akuma-ieee80211/src/sta.rs:218` sets ToDS and optional Protected; the PM bit is
clear. The WMM information element in the legacy tails has U-APSD bits clear.
No station PS transition, PS-Poll transmission, TIM/DTIM buffering state machine,
or power-save command runs on the connected path. Host ownership changes occur
in bring-up, not a recurring sleep policy. Therefore **confirmed ruled out**:
the host intentionally declaring doze or a stuck host TIM fetch state. Firmware
sleep/desynchronization remains **suspected**, requiring an on-air PM-bit and
beacon/TIM capture; absence of host beacons alone is insufficient with firmware
beacon filtering. `rx_beacons` counts only AP beacons that reach the host.

`crates/akuma-drivers-amd64/src/mt7925_sta.rs:1372` installs pairwise and group keys; group rekey uses
`Key::Group` and resets group replay state only after successful installation.
Pairwise rekey resets both spaces. The prior investigation's nontransactional
rekey/send/install failure gap remains: supplicant state may advance before
hardware commit. No rekey log/counter growth in boot 79 ties it to this stall.
A group-only key failure should preferentially affect group traffic; complete
unicast+group raw receive silence is not evidence of it. Watch `group_rekeys`,
`pairwise_rekeys`, `eapol_drops`, `rx_undecrypted`, `rx_refused` and key-install
errors in the cleaned log; obtain an AP EAPOL trace before changing key policy.

### Liveness and recovery

`crates/akuma-mt7925/src/station.rs:154`, `crates/akuma-drivers-amd64/src/mt7925_sta.rs:1350`:
while connected, observe AP data/A-MSDU before replay checking or queue
acceptance. Beacons are counted (`rx_beacons`) but are not receive activity.
Thirty seconds of no receive activity plus TX demand spanning thirty
seconds, with no TX gap exceeding five seconds, fires once, increments `rx_stalls`,
records source 5/reason 0, and retains ring control/cursors and silence age. It
logs through `safe_print!`, queues a leaving frame without replacing the loss
source, clears the peer, bumps link generation/DHCP recovery, and uses the existing
last-AP direct rejoin then scan/backoff. It does not reset firmware or DMA.

Thirty seconds tolerates loss/backoff beyond SSH's 15-second symptom threshold
while bounding the observed one-DNS-attempt-per-second failure. The first TX
observation arms demand; detection is about 30 seconds after that, plus daemon
scheduling. Idle links and sporadic TX never expire. Sol's draft counted AP
beacons as activity; review (2026-12-13) dropped that, because boot 79 froze
`rx_data` with `beacon_losses=0`, so beacons were most likely still arriving
and the watchdog would never have fired on the one failure it exists for. It
still cannot distinguish an AP that legitimately does not respond to TX.
A failed direct rejoin can extend the outage; existing backoff still applies.

### Missed 5 GHz and scan heartbeat

`crates/akuma-mt7925/src/scan.rs:49`, `crates/akuma-mt7925/src/scan.rs:203`: all 39 channels
are passive, including DFS 56 and 60. No active probe can solicit a response there.
The previous builder zero-filled timing fields, rather than setting a dwell
longer than a beacon interval. The W2 metal record in `AKUMA_WIFI_MT7925.md:284`
reports a whole 39-channel passive sweep completing in 1060 ms: that cannot
provide a full 102.4 ms on every channel, although it does not establish the
individual DFS dwell or the exact boot-79 schedule. Under a firmware default shorter than 102.4 ms,
a 100-TU AP can beacon outside every visit; repeating deterministic scans can
repeat the miss. **Suspected RF cause**: boot 79 has neither channel dwell telemetry
nor an AP-side trace, so no specific old dwell duration or probability is claimed.

The builder now requests 120 ms minimum and nominal dwell and a channel-count
budget plus 1000 ms margin (5680 ms for 39), below the station's 8-second host
completion wait. It remains passive; channel flags/list are unchanged. The
`passive_plan_covers_dfs_for_a_whole_beacon_interval` test checks channel coverage,
mode, timing fields and total budget and fails with the actual HEAD builder
(`0 != 120`). RF loss or firmware ignoring/splitting the request can still miss
beacons. Compare `scan_elapsed_us`, `scan_beacons`, fresh/unverified completion
and channel-60 presence over repeated boots; a completed sweep far shorter than
4680 ms warrants checking firmware timing semantics with a channel trace.

`crates/akuma-drivers-amd64/src/mt7925_sta.rs:240`, `crates/akuma-drivers-amd64/src/mt7925_sta.rs:300`: the old warning measured
only an outer lap, unchanged throughout synchronous scans/joins. A scan taking
5113 ms is sufficient to trigger it on the next explicit request. Boot 79 then
finishes scanning and joins, so this warning does not demonstrate daemon death.
`daemon_progress_us` now advances within bounded work and naps, and the warning
requires stale inner **and** outer progress. MCU waits remain synchronous and
can age progress up to their bounded timeout; the warning names stale progress,
not proven scheduler starvation. No scheduler change is justified by this evidence.

### Source log, cleaner, interface names

`crates/akuma-drivers-amd64/src/mt7925_sta.rs:277`, `crates/akuma-wifi/src/status.rs:142`:
local leave, received deauth/disassoc, firmware loss and RX timeout use one shared
source-name mapping at the point counters are recorded. The misleading post-TX
`deauthenticated from the access point` sentence is removed. Source 1 means a
local request with a peer, not proof of AP acknowledgement.

`userspace/wifi/src/debug.rs:72`, `userspace/wifi/src/debug.rs:115`:
CSI and OSC (BEL or ST) strings and other control bytes are removed before
filtering and both sections' output. Truncated strings are discarded through EOF.
The existing 128 KiB source-tail bound remains. A mixed physical line is sliced
at its earliest recognized tag so it cannot drag a terminal prefix into the
filtered section. `dns:` is included. This is not screen emulation or origin
authentication; ordinary console text containing a matching tag can still match.
The fixture is one verbatim noisy line from `wifi-debug-85.txt` ending in the
real `[mt7925] link: rx data 1030 ...` line, without credentials. Running the new
regression with the actual old `log_sections` fails on retained escape controls.

`crates/akuma-syscalls-net/src/proc_net.rs:31`, `crates/akuma-net/src/smoltcp_net/init.rs:77`,
`userspace/wifi/src/debug.rs:131`: preserve the default eth0 formatter;
on amd64 derive the route name from the queued NIC actually supplied to stack
initialization. Merely detecting a radio cannot rename an Ethernet stack.
AArch64 explicitly retains eth0. Debug reads the route heading for its name,
or reports unavailable for no usable routes. The existing ioctl and proc-dev
ABI still use eth0; the address query uses that legacy name, documented rather
than pretending those unrelated ABI surfaces were renamed. No change to
AArch64 output is intended; the default route formatter's existing byte tests
and full premerge builds check compatibility.

## Boot 80 (2026-12-13): the scan table hid 5 GHz

The round-2 kernel (`6aef005b`) on yoga7, entry 0, 03:10–04:18. Evidence:
`klog-80.all` and `/var/log/wifi-debug-4101.txt` on p5.

What happened, in order:

1. Every scan, from boot onwards, reported exactly **24 networks** and "only
   2.4 GHz seen; rescanning for 5 GHz". The 120 ms dwell did take effect:
   `scan_elapsed_us=5291697` (W2's sweep was about 1 s).
2. Joined ch 1. About two minutes in, the firmware reported beacon loss
   (source 4, reason 10). The direct rejoin on ch 1 got no ack at all, so that
   access point had most likely moved channel.
3. The scan then chose a ch 11 BSS of the same network. Its auth frames were
   acked and never answered, for about 25 minutes and roughly 90 attempts.
   `Reconnect::select_ap` excludes tried candidates, but no other candidate of
   the network was in the table, so it reset the list and chose ch 11 again.
4. One scan finally listed ch 60 (51 beacons that time, fewer than usual). The
   join succeeded at once and the link held for the remaining ~40 minutes:
   `rx_stalls=0`, `curl ifconfig.me` worked, 4 replays.

**Cause (confirmed by reading the code against the log):** `MAX_BSS` is 24 and
the scan loop admitted access points first-come. The channel plan sweeps
2.4 GHz first, and this neighbourhood has at least 24 named 2.4 GHz BSSes, so
the table was full before any 5 GHz channel. Every 5 GHz access point was
dropped, not missed. The rescans for 5 GHz could never help, and the dwell
change, though real, was not what hid channel 60. Round 2's "missed 5 GHz"
finding above was graded as a suspected RF cause; boot 80 shows the table was
the bigger cause.

**Fix:** `akuma_wifi::status::admit`, one rule for both drivers. Below the cap
an access point is appended. A full table gives up its weakest entry that is
not of the wanted network, to an access point of the wanted network or to a
stronger stranger. An entry of the wanted network is never evicted. A plain
`wifi scan` (nothing wanted) keeps the strongest 24. rtw89 measures no signal
(all 0), so there it only makes room for the wanted network. Test:
`a_full_scan_table_makes_room_for_the_wanted_network`.

The same day the table itself went from 24 to 256 entries (`MAX_BSS`), so a
plain `wifi scan` lists the 5 GHz networks too. 24 had been sized to fit an
8 KiB read snapshot on 2026-10-06, not to a real scan. At 256 the table is about
11 KiB against 32 KiB kernel stacks, so the status, the scan tables and the
beacon facts moved to statics, `write_status` renders in place, and the
snapshot slots grew to 48 KiB (`STATUS_TEXT_MAX`, tested against the worst case).
Two whole-`Slot` assignments in `wifi.rs`, already an 8 KiB stack temporary
each, became field resets.

Still open from boot 80: why the ch 11 access point acked auth and never
answered. With the table fixed, rotation moves on to the 5 GHz candidates
instead, so this no longer pins the station.

## Conditional follow-up fixes

These are proposed only if the corresponding metal evidence appears; they are
not counted as fixed bugs in this round.

- A successful BA agreement despite the legacy configuration calls for disabling
  that firmware negotiation with a verified interface, or implementing BA with
  fixed per-TID reorder storage, BAR advancement and expiry before PN checking.
  Host tests must cover loss, duplicates, sequence wrap and release/timeout. Do
  not replace the replay check with acceptance of old PNs.
- A host-head / hardware-CPU-index mismatch calls for reproducing a lost write or
  reset transition in the Bus model, then correcting publication/reset ordering.
  Correct doorbells with unresponsive DMA require a separately tested bounded
  firmware/DMA reinitialization path if ordinary rejoin cannot recover it.
- An on-air PM bit set despite the host's clear bit calls for a verified firmware
  power-save configuration fix. A host TIM/PS-Poll state machine is appropriate
  only when the station deliberately supports doze; it is not a remedy for the
  currently awake host policy.
- A failed rekey response/key installation calls for failing the joined link into
  recovery, or a prepare/commit API spanning supplicant and hardware key epochs.
  Fault-inject response TX, pairwise/group installation failure and retransmitted
  EAPOL counters before changing that boundary. The existing success counters
  and cleaned key-install errors are not proof of an atomic commit.

## Next capture: key by key

Install the new kernel and CLI through the normal yoga7 procedure. Confirm these
keys exist, then run `wifi debug --seconds 10` during a failure **before** manual
reconnect. Retained `stall_*` values survive autonomous recovery. Compare samples
with their report uptime; a local command overwrites last disconnect source.

| Key | What to look for |
|---|---|
| `rx_stalls` | Receive-liveness timeouts scheduling recovery; retained across joins. |
| `last_rx_us` | Last AP data/A-MSDU activity, or initial connected observation, boot microseconds; zero when monitor is reset. |
| `rx_silence_us` | Age of last receive activity while connected; zero without a peer. |
| `rx_beacons` | AP beacon/probe-response frames parsed in the connected idle path, cumulative. |
| `rx_amsdu` | AP A-MSDU MPDUs parsed before replay checking, cumulative (subframes counted in rx_delivered). |
| `rx_actions` | Management action frames whose transmitter is the AP, cumulative; category/action are not decoded. |
| `rx_bar` | BAR control frames whose transmitter is the AP, cumulative; no negotiated BA session. |
| `rx_tid_seen` | Bitmask of TIDs submitted to CCMP replay checking (0–15), cumulative. A growing refusal count with lower/equal PN in one key/TID differs from all receive counts freezing. |
| `rx_replay_tids` | Bitmask of TIDs with replay refusals, cumulative. A growing refusal count with lower/equal PN in one key/TID differs from all receive counts freezing. |
| `rx_last_replay_tid` | TID of last CCMP refusal; meaningful only when rx_replayed > 0. A growing refusal count with lower/equal PN in one key/TID differs from all receive counts freezing. |
| `rx_last_replay_pn` | 48-bit PN from descriptor of last CCMP refusal. A growing refusal count with lower/equal PN in one key/TID differs from all receive counts freezing. |
| `rx_last_replay_prev_pn` | Highest accepted PN in that exact key/TID space before the last refusal. A growing refusal count with lower/equal PN in one key/TID differs from all receive counts freezing. |
| `rx_last_replay_key` | Last refusal: low two bits key ID, bit 2 group key (pairwise otherwise). A growing refusal count with lower/equal PN in one key/TID differs from all receive counts freezing. |
| `rx_last_replay_seq` | Last refusal: raw IEEE sequence-control field (sequence = value >> 4, fragment = value & 15). A growing refusal count with lower/equal PN in one key/TID differs from all receive counts freezing. |
| `rx_ring_head` | Data ring host head: next descriptor to arm, modulo 1536. Compare against raw counts and inner progress; unchanged indices alone can mean wrap. |
| `rx_ring_tail` | Data ring host tail: oldest outstanding descriptor, modulo 1536. Compare against raw counts and inner progress; unchanged indices alone can mean wrap. |
| `rx_ring_dma` | Data ring device DMA index register, raw. Compare against raw counts and inner progress; unchanged indices alone can mean wrap. |
| `rx_ring_ctrl` | Data ring oldest descriptor control word, raw; bit 31 DMA_DONE. Compare against raw counts and inner progress; unchanged indices alone can mean wrap. |
| `evt_ring_head` | Event ring host head: next descriptor to arm, modulo 512. Compare against raw counts and inner progress; unchanged indices alone can mean wrap. |
| `evt_ring_tail` | Event ring host tail: oldest outstanding descriptor, modulo 512. Compare against raw counts and inner progress; unchanged indices alone can mean wrap. |
| `evt_ring_dma` | Event ring device DMA index register, raw. Compare against raw counts and inner progress; unchanged indices alone can mean wrap. |
| `evt_ring_ctrl` | Event ring oldest descriptor control word, raw; bit 31 DMA_DONE. Compare against raw counts and inner progress; unchanged indices alone can mean wrap. |
| `rx_dma_packets` | Data DMA buffers consumed before frame decoding, cumulative wrapping u64. |
| `evt_dma_packets` | Event DMA buffers consumed, including synchronous command waits, cumulative wrapping u64. |
| `daemon_progress_us` | Inner progress timestamp before bounded drains, scan laps and deadline naps; unlike the outer heartbeat it advances within scans. |
| `scan_elapsed_us` | Last completed scan operation duration in boot microseconds, excluding initial filter/command preparation. Correlate with scan_result and DFS BSS rows; this is not measured per-channel dwell. |
| `scan_beacons` | Beacon/probe-response frames parsed during the last scan, including repeated BSSIDs. Correlate with scan_result and DFS BSS rows; this is not measured per-channel dwell. |
| `mcu_intr_seen` | OR of MCU software-interrupt words acknowledged since bring-up; raw, not an error count. |
| `firmware_last_eid` | Last unsolicited MCU event ID, excluding ordinary frames on the event ring; not a complete event history. |
| `stall_rx_ring_indices` | Retained at last timeout; inspect even after successful recovery. Retained data ring host head in bits 0–15, tail in bits 16–31, and DMA index in bits 32–63 at last liveness timeout. |
| `stall_rx_ring_ctrl` | Retained at last timeout; inspect even after successful recovery. Retained data ring oldest descriptor control word at last timeout. |
| `stall_evt_ring_indices` | Retained at last timeout; inspect even after successful recovery. Retained event ring host head in bits 0–15, tail in bits 16–31, and DMA index in bits 32–63 at last timeout. |
| `stall_evt_ring_ctrl` | Retained at last timeout; inspect even after successful recovery. Retained event ring oldest descriptor control word at last timeout. |
| `rx_ring_cpu` | Data ring hardware CPU-index (doorbell) register; compare with host rx_ring_head. |
| `evt_ring_cpu` | Event ring hardware CPU-index (doorbell) register; compare with host evt_ring_head. |
| `stall_rx_ring_cpu` | Retained data ring CPU doorbell register at last timeout; a mismatch with packed host head suggests a lost doorbell/register state. |
| `stall_evt_ring_cpu` | Retained event ring CPU doorbell register at last timeout; compare with packed host head. |
| `stall_rx_silence_us` | Retained at last timeout; inspect even after successful recovery. Retained receive-silence duration at last timeout. Retained stall fields are zero until rx_stalls > 0. |

Also compare `rx_data`, `rx_group`, `rx_delivered`, `rx_refused`, `rx_replayed`,
`rx_clear`, `rx_undecrypted`, `tx`, `tx_failed`, `tokens_held`, `tokens_freed`,
`rxq_dropped`, `txq_dropped`, `firmware_events`, `daemon_laps`,
`daemon_last_lap_us`, `daemon_parked`, `net_polls` and DHCP generation/event
counters. Source 5 with `rx_stalls` advancing and a later connected state is
watchdog recovery; sources 2/3/4 establish a different reported trigger.
`tx_failed=0` still proves enqueue only. If data/beacons keep advancing but
numeric IP works while DNS fails, investigate resolver reachability separately.

For BA/PM/key hypotheses capture the AP side: agreement exchange and TID/sequence,
PM bits/TIM, and EAPOL key epochs. The added host summaries cannot replace that.
Repeat unpinned joins and a pinned DFS join; compare active 2.4 GHz traffic, 5 GHz,
AP power cut/return, an idle connected link, sporadic TX and group/pairwise rekeys.
Confirm a timeout attempts leaving and rejoins without a userspace connect, and
that an idle 30-second interval does not trigger it.

## Verification and allocation audit

The requested yoga7 `no-tests,vfat,ext4,sound` release image passed, including
a final build after all source changes. The full offline premerge matrix passed:
17 builds, zero failures. Host tests
and `-D warnings` host clippy passed for every touched crate and the CLI library;
the required CLI bare-metal release build passed. The default host bundle left
four pre-existing slow tests ignored, as its normal Cargo configuration requests.
The unsafe budget passes with no increase; the mut/copy gate passes after the
explicit mut-budget update (+5 drivers, +2 MT7925, +1 syscalls-net; copy unchanged).
The task's `wifi2-out/report.md` and command logs record every invocation,
including the final yoga7 sound image build and the negative regressions.
Host tests cover the liveness decision, TID/key separation, ring wraps, scan plan,
maximum diagnostic writer/parser round trip, source labels, named/default routes,
and a verbatim boot-79 escape/filter fixture. The sim-chip scan test also checks
event DMA counts and verifies that an ordinary frame on the event ring cannot
replace the recorded firmware event ID. They do not run driver MMIO or
prove that an AP honors rejoin. The amd64 driver crate is empty on the host;
the real yoga7 build compiles its wiring. No hardware boot or deployment ran.

New kernel paths use fixed integer counters, fixed-size snapshots and a small
stack-only watchdog; no new heap allocation or unsafe is introduced. Ring reads
are observational and do not consume buffers. Console additions use `safe_print!`.
Userspace allocates bounded byte/text buffers as before. Crates reused:
`akuma-mt7925`, `akuma-ieee80211`, `akuma-wifi`, `akuma-net`,
`akuma-syscalls-net`; existing driver wiring and CLI library own the integration.
The offline clone has no `main` ref (`git merge-base main HEAD` fails), so the
requested main-to-HEAD bug-list sweep is unavailable; the tree started clean,
branch `wifi-fixes-2`, and every fix in this working-tree investigation is indexed.

## Background

- [Prior drop diagnostics](WIFI_DROPS_TRACE.md)
- [MT7925 port and awake follow-up](AKUMA_WIFI_MT7925.md)
- [Missed scans](YOGA7_WIFI_MISSED_SCANS.md), [5 GHz preference](YOGA7_WIFI_PREFER_5GHZ.md)
- [Fuzzing and lossy link tests](WIFI_FUZZ_AND_LOSSY_SIM.md)
- [Current protocol](../reference/subsystems/wifi.md), [CLI](../../userspace/wifi/README.md)
