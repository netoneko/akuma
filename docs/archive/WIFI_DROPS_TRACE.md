# Yoga 7 Wi-Fi drops: trace and capture (2026-12-11)

Status: two small confirmed fixes, diagnostic collection implemented; hardware
causes below remain unproven. Written offline from this repository and the
provided logs only. No GPL/LGPL source was read. No commits or deployment.

## Evidence and its limits

The supplied `mt7925-boot71.log` (347 lines), `boot72` (52), and `boot73`
(191) contain no `sent away`, firmware beacon-loss, group-rekey, or pairwise-rekey
message. They cannot establish that an AP initiated a drop or that a rekey failed.
They are filtered extracts, without full scheduler/DHCP context or event timestamps.
The service log spans many boots with no boot separators; it cannot be aligned
one-to-one with these three boots by its IPv4 lines alone.

Boot 73 lines 26–29 are particularly easy to misread:

1. `deauthenticated from the access point` is emitted by **local** `leave`,
   after enqueueing a deauth, not by reception of an AP frame:
   `crates/akuma-drivers-amd64/src/mt7925_sta.rs:1104`. It does not prove the AP received or acknowledged it.
2. `disconnected` is emitted only by the explicit disconnect path with a peer:
   `crates/akuma-drivers-amd64/src/mt7925_sta.rs:1124`. A raw device writer, user command, or other
   caller issued disconnect; these logs do not identify that caller. Autonomous
   loss uses `link_lost`, not this message.
3. A scan then runs; `daemon stalled: last lap 5010 ms ... not parked` is
   followed by rescanning and a successful channel-56 join (lines 30–40).
   It is not evidence of a permanent dead daemon. The heartbeat is the start
   of an **outer** lap, so an ordinary multi-second scan makes it stale.

The first boot-73 join took channel 1 after all three scans missed channel 56.
The later join found channel 56. The supplied BSSID identities `…:83:59` and
`…:83:61` belong to the same SSID, on 2.4 and 5 GHz respectively; kernel log
lines deliberately redact their suffixes. This is AP selection, not evidence
of roaming: the implementation never roams an established association.

Final link observations (counters are cumulative across joins):

| boot | delivered | replayed | TX failures | held tokens | RX/TX queue drops | laps |
|---|---:|---:|---:|---:|---:|---:|
| 71 | 221687 | 100 | 0 | 0 | 11 / 0 | 8708600 |
| 72 | 7632 | 0 | 0 | 0 | 0 / 0 | 796937 |
| 73 | 210605 | 155 | 0 | 0 | 226 / 104 | 3914025 |

Boot 73's `replayed 26` is 26 refusals by CCMP packet-number checks, not
26 rekeys or disconnects. Duplicate/reordered traffic can account for it;
incorrect hardware PN metadata remains possible. Nothing here distinguishes
them. `tx failed` is an enqueue error, not over-the-air delivery status.
`tokens held` is a gauge, not a leak counter. Returning to zero with increasing
`freed`, delivered frames and laps argues against a persistent TX-token or
daemon stall in these excerpts. Queue drops can lose DHCP/DNS/TCP packets but
do not directly trigger link loss. Packet loss under load is evidenced; its
cause and whether it explains the user's symptom are not established.

## Findings and fixes

“Confirmed” means a reproducible code behavior; it does not mean that behavior
caused the observed hardware symptom. “Suspected” needs a new metal capture.

### F1 — confirmed, fixed: a new connect inherited an old missing-network timer

`userspace/wifi/src/lib.rs:338` and `userspace/wifi/src/lib.rs:381`.
Sequence: a `failed/not-found/retry_pending` observation arms `missing_since`;
there is no eligible alternative, so it remains armed; a manual connect finishes
between manager polls and itself returns `not-found`; the manager never sees its
intermediate `associating` state. On the next poll an alternative is present,
so the new connect could be switched away from immediately using the previous
command's expired 10 s grace. The same SSID can trigger this on a new connect
generation. The timer now belongs to `(SSID, connects generation)` and restarts
when either changes; a manager submission also explicitly clears it. Tests:
`missing_network_grace_follows_observed_command_identity` covers same/different
SSID, and `submitting_a_profile_restarts_its_missing_network_grace` covers
submission. Both fail against the actual clean-HEAD library in an isolated /tmp
package and pass with the fix.

### F2 — confirmed, fixed: broadcast AP leave frames were ignored

`crates/akuma-ieee80211/src/sta.rs:174`, `crates/akuma-drivers-amd64/src/mt7925_sta.rs:982`,
`crates/akuma-drivers-amd64/src/mt7925_sta.rs:1136`. Before the fix both receive paths required `g.to == mac`.
An AP sending a broadcast deauth/disassoc to its stations, for example on
shutdown, was ignored. Recovery then depended on a later firmware beacon-loss
event, which is not established by these captures. The shared predicate now
accepts our AP's unicast-to-us or broadcast leave, and rejects another AP or
another station's unicast. Test:
`ap_leave_reaches_the_station_by_unicast_or_broadcast_only`, both subtypes;
an isolated copy using the old recipient predicate fails on broadcast.
The current network has no PMF; source addresses are not authenticated, as
before. No AP broadcast leave is evidenced in boots 71–73.

### F3 — confirmed behavior, suspected drop cause: rekey state advances before hardware commit

`crates/akuma-wpa/src/eapol.rs:355`, `crates/akuma-wpa/src/eapol.rs:388`,
`crates/akuma-drivers-amd64/src/mt7925_sta.rs:1243`,
`crates/akuma-drivers-amd64/src/mt7925_sta.rs:1258`.
The supplicant commits its PTK/replay state while producing the response. If
sending that response or installing a key fails, idle leaves the link marked
connected. During pairwise rekey this can leave software using the new PTK
while the card has the old key (or only one of pairwise/group installed).
For a group rekey, the old GTK can remain after the replay counter advances.
An identical replay-counter retry is rejected at
`crates/akuma-wpa/src/eapol.rs:314`; the host tests explicitly pin that
replay rejection. AP retries with larger counters can recover some sequences.
No rekey event appears in the provided logs.

Proposed fix: transactionally prepare/commit supplicant and hardware key state,
or force an explicit recoverable link failure on send/install error. It crosses
the supplicant/driver API and needs host fault injection for failed response TX,
pairwise install, group install, duplicate counters and retransmissions. It is
not changed here. `pairwise_rekeys`, `group_rekeys`, `eapol_drops`, `tx_failed`,
reason/source and the ring distinguish failed completion from normal recovery.

### F4 — confirmed pinned divergence, suspected rekey problem: all message-3 retries answer in clear

`crates/akuma-drivers-amd64/src/mt7925_sta.rs:1232`
calls `send_eapol_as(..., false)`, even after a pairwise rekey. The supplicant's
Action documentation distinguishes the initial handshake from a rekey. The
clear response was intentionally pinned for the initial message-4-loss case
(see WIFI_FUZZ_AND_LOSSY_SIM and the reference's known gaps). Do not change it
blindly. A lost rekey response followed by retransmitted message 3 is the
trigger to test. Proposed fix: preserve which key epoch/protection mode belongs
to the completed exchange and extend the lossy simulator to check it. Need an
AP-side packet trace and the kernel's rekey log to establish impact here.

### F5 — confirmed diagnostic ambiguity: outer heartbeat age is not daemon death

`crates/akuma-drivers-amd64/src/mt7925_sta.rs:238`, `crates/akuma-drivers-amd64/src/mt7925_sta.rs:462`,
`crates/akuma-drivers-amd64/src/mt7925_sta.rs:567`. A scan waits up to 8 s, a join can include three scans,
multiple management attempts and a 10 s handshake per attempt. None advances
the outer heartbeat. A new request can therefore log “stalled” while useful
work continues; `not parked` is only the scheduler state at that instant.
The original message is retained; the new status supplies state age, busy flag,
laps, heartbeat and parked state on every read. A future progress phase/inner
heartbeat would further distinguish a long command from starvation. No
scheduler fix is justified by boot 73's warning alone.

### F6 — suspected: beacon-loss delivery, stale firmware event, or daemon starvation

`crates/akuma-mt7925/src/bringup.rs:690`, `crates/akuma-mt7925/src/bringup.rs:670`,
`crates/akuma-drivers-amd64/src/mt7925_sta.rs:1194`,
`crates/akuma-drivers-amd64/src/mt7925_sta.rs:184`. Only matching BSS-index-0 firmware losses while
keyed/filtering cause recovery; pre-keyed reports are cleared. BSS index has no
association generation, so a delayed event after rejoin remains a possible
false loss. Conversely, no event means no autonomous timeout based on last
received data. The daemon is pinned to core 0 (a deliberate workaround) and
has no restart watchdog. An unchanging lap/last-lap counter for longer than
all active command deadlines with increasing report uptime would justify
scheduler/MCU investigation. Test silent AP power-off/return and capture both
sides of the loss; do not add a speculative beacon grace or reset policy here.

### F7 — confirmed packet-loss path, suspected symptom cause: bounded queues and TX enqueue loss

`crates/akuma-net-nic/src/queued.rs:191`, `crates/akuma-drivers-amd64/src/mt7925_sta.rs:1220`,
`crates/akuma-mt7925/src/bringup.rs:759`. Queue contention/full queues drop frames;
TX frames already popped from LINK are not requeued when frame tokens or DMA
slots are exhausted. The link stays connected and no recovery timer watches
stagnant token completions. A burst can lose a DHCP request or response; stack
retries may recover, and TCP has its own retransmission. Persistent token
exhaustion would blackhole traffic without dropping the association. Proposed
fix: add backpressure/retained-frame retry with ownership tests, and only add
firmware reset after a measured no-progress timeout. Compare `tokens_held`,
`tokens_freed`, `tx_failed`, queue drops and `net_polls` over debug samples.
The observed held-token gauges do not support a persistent leak.

### F8 — confirmed: immediate link-local output is not a DHCP timeout

`userspace/wifi/src/main.rs:698`, `userspace/wifi/src/main.rs:427`,
`crates/akuma-kernel-amd64/src/net.rs:313`. `join` waits for WPA2 Connected, then
`print_status` immediately reads eth0's IPv4 address. The interface already
has the static link-local fallback `169.254.65.77/16`; there is no wait for
DHCP here. `wifi auto` normally prints no subsequent address after autonomous
DHCP success. Thus `wifi.log` saying link-local often, but 192.168.1.183 on
some joins, can be a race in observation. It does not prove a lease never
arrived. The new report samples address and `dhcp_configured` repeatedly.

### F9 — confirmed recovery path: DHCP remains enabled after fallback

`crates/akuma-drivers-amd64/src/mt7925_sta.rs:1075`, `crates/akuma-drivers-amd64/src/mt7925_sta.rs:1056`,
`crates/akuma-net-nic/src/queued.rs:179`, `crates/akuma-net/src/smoltcp_net/poll.rs:54`,
`crates/akuma-net/src/smoltcp_net/poll.rs:100`.
Both clearing an actual peer and successful key installation bump LINK's
generation. Netpoll resets an existing DHCP socket after a changed generation
(the initial observation just records it); a down/up between polls still
changes the generation. The reset does not require seeing a disconnected
status sample. Configured installs the lease address and router. Deconfigured
restores the static fallback address/router and clears the lease flag. The
DHCP handle is retained and polled on every stack lap; no Akuma timeout path
removes/disables it. It therefore continues driving the DHCP client after
fallback rather than permanently stopping at link-local. Exact wire retry
scheduling belongs to the pinned smoltcp dependency, not this wrapper; no
new retry interval is claimed from these filtered logs.

`crates/akuma-kernel-amd64/src/net.rs:871` is a bounded startup wait returning a
boolean, not a DHCP cancellation. A read-only debug run does not restart DHCP.
The new `dhcp_starts` counts initialization and link resets, not Discover
packets. `dhcp_leases`, `dhcp_deconfigurations` and `dhcp_last_event_us`
distinguish delayed acquisition, lease loss, and repeated link resets.

### F10 — confirmed policy: alternate bands/BSSIDs and retry ownership

`crates/akuma-mt7925/src/station.rs:74`, `crates/akuma-mt7925/src/station.rs:120`,
`crates/akuma-drivers-amd64/src/mt7925_sta.rs:708`, `userspace/wifi/src/lib.rs:344`.
SSID + optional pin constrains candidates. WPA2-compatible, untried BSSIDs rank
5 GHz first (unless disabled), then signal. After up to two extra scans when
only 2.4 GHz is seen, channel 1 is a valid fallback. There is no automatic
roam from that successful join. Unpinned transient failures give other
BSSID/channel pairs a turn; exhausted candidates reset that history. After
loss, the old AP gets one direct attempt first, then scans/normal attempts.
Timeout/not-found retries back off 1, 2, 4, 8, 16, 30 s, terminal auth/security
failure releases ownership. This is not a guarantee that every join selects
channel 56. Passive DFS scan misses, a BSSID pin, or the preferred AP having
failed are sufficient sequences for channel 1.

`wifi auto` waits for queued commands, Scanning/Associating, and `retry_pending`;
it does not periodically disconnect a Connected link. After 10 s of missing
SSID in driver scans it can choose another known network. Terminal failures
cool down its submitted profile for 60 s; tool failures use a 5→10→20→40→60 s
poll backoff. `not-found (driver will retry)` is a current failed attempt, not
proof retry stopped or a reason for userspace to issue another scan.

### F11 — confirmed intentional DNS policy; suspected IP-only failures

`crates/akuma-kernel-amd64/src/net.rs:313`, `crates/akuma-net/src/smoltcp_net/poll.rs:74`.
The kernel resolver is statically configured (normally 1.1.1.1 on yoga7), not
replaced by the DHCP offer's DNS list. This is documented policy, left intact.
A network blocking that resolver can have association and a lease but fail
DNS. `/etc/resolv.conf` is captured separately because userspace and kernel
resolvers can differ. `resolver_ipv4` reports the kernel setting. Route, ARP,
lease details and remaining lease lifetime are captured only if proc exposes
them; the report marks missing files. It is not a packet capture or a full
smoltcp lease dump. A metal test must compare a numeric-IP connection with a
DNS lookup and inspect offered DHCP options before changing resolver policy.

## Device and capture mechanics

The task's historical `crates/akuma-kernel-amd64/src/wifi.rs` moved to
`crates/akuma-drivers-amd64/src/wifi.rs:190`; machine dispatch is in `chardev.rs` and
`drivers.rs`. It keeps fixed per-descriptor snapshots: open/read until EOF,
close and reopen for the next observation. Debug does exactly that, retaining
raw unknown keys and BSS rows. Cursor buffers grow from 4 to 8 KiB to fit a
maximum-size scan plus diagnostic counters without heap allocation.
`crates/akuma-wifi/src/status.rs:116` generates the paired writer/parser.

`userspace/wifi/src/debug.rs:84` uses an interface with no command method.
The runtime uses klogd's non-consuming syslog READ_ALL action, captures the ring
before waiting, and captures it again at the end. The yoga7 klog service config
names `/var/log/ryzen`; klogd's `count` is its invocation count, normally one per
boot (a service restart can advance it). Herd's standard service-name log is
`/var/log/herd/wifi.log`. Logs are capped at 128 KiB per source; filtering is
within that bounded tail, not a search of unlimited history. Missing files,
missing device, and individual read errors become sections rather than aborts.
Profiles go through an allowlist, never `parse_config`/PBKDF2; credential lines
and unknown keys are not copied. Host test
`report_survives_missing_device_and_never_copies_profile_keys` checks the
whole report, missing files and repeated samples. Output uses exclusive
creation, regular-file verification, mode 0600, and handles short writes.

New kernel paths use only fixed diagnostic structs, atomics and existing
locks. No heap allocation, console output, or unsafe was added. Userspace
allocates bounded source buffers and a report String whose size scales with
the bounded 0–60 s sample count. No sources are uploaded or transmitted.

## Next metal run

1. Install the built kernel and wifi binary by the normal yoga7 procedure;
   confirm version and that the new status keys exist. Do not infer successful
   deployment from a host build. Nothing was installed by this task.
2. Immediately after a drop, run `wifi debug --seconds 10` on the console,
   before any manual reconnect. Save the printed file. A manual disconnect
   intentionally replaces the last-loss source/reason with local leave.
3. Check retained source/reason/time and counters first. Sources 2/3 identify
   received AP leave; 4 identifies firmware loss; 1 identifies local leave.
   Firmware reason and 802.11 reason use different namespaces. Compare state
   timestamps to uptime, heartbeat and `command_pending` before calling a
   long scan a dead daemon.
4. Separate association from IP: compare address, DHCP enabled/configured,
   starts/leases/deconfigurations and net progress across samples. If WPA2 stays
   up but only link-local persists, inspect queue drops and obtain AP DHCP
   traffic. If leased but DNS fails, try numeric IP and compare resolvers.
5. With console access, separately test unicast/broadcast AP leave, silent AP
   power cut/return, channel change, pinned 5 GHz vs unpinned 2.4 GHz, a DHCP
   server temporarily unavailable, and a rekey soak. Capture AP traffic for
   rekey protection/commit hypotheses. Do not combine all faults in one run.
6. On a suspected stall, keep the full unfiltered tail (scheduler/BKL/firmware
   context); compare 12-core and `nosmp` runs with the same traffic. A lone
   queue-drop count or old heartbeat inside a scan does not establish causality.

## Verification

See `wifi-out/report.md` and individual command logs for executed checks and
results. Host tests cannot establish RF reliability or firmware event delivery;
no hardware run was available. The main-branch sweep requested by the bug-list
runbook could not run because this offline clone has no `main` ref. The working
tree started clean on `wifi-debug`; the two fixes here are indexed in BUG_FIX_LIST.

## Background

- [AKUMA_WIFI_MT7925](AKUMA_WIFI_MT7925.md), awake follow-up and beacon-loss/command completion.
- [YOGA_WIFI_ALL_CORES](YOGA_WIFI_ALL_CORES.md): pinning, queues, local deauth and heartbeat.
- [YOGA7_WIFI_MISSED_SCANS](YOGA7_WIFI_MISSED_SCANS.md): switch grace and direct rejoin.
- [YOGA7_WIFI_PREFER_5GHZ](YOGA7_WIFI_PREFER_5GHZ.md): passive DFS misses and no roaming.
- [AMD64_WIFI_JOIN_LATENCY](AMD64_WIFI_JOIN_LATENCY.md): older rtw89 observations, not proof about MT7925.
- [WIFI_FUZZ_AND_LOSSY_SIM](WIFI_FUZZ_AND_LOSSY_SIM.md): replay/protection decisions and existing tests.
- [Current protocol and debug command](../reference/subsystems/wifi.md).
