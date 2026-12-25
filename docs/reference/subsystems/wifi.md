# Wifi: `/dev/wifi0`, `/etc/wifi`, and the `wifi` tool

> **Stability: B (verify behaviour).** amd64 control protocol and userspace
> manager, with simulated, RTL8852CE and MT7925 backends. RF and firmware
> recovery behaviour requires hardware verification.

## The shape: no supplicant

On Linux a userspace daemon (`wpa_supplicant`, `iwd`) owns wifi: it keeps the
networks and their secrets, asks the kernel to scan and associate over
`nl80211`, and runs the WPA2 4-way handshake itself. **Akuma keeps the
handshake in the kernel** (user's decision, 2026-10-06), so userspace does only
three things:

1. **Store** known networks and their keys: `/etc/wifi/<network>`.
2. **Choose** one: `wifi`, run by herd as `wifi auto`.
3. **Hand the choice to the driver**: one line on `/dev/wifi0`,
   `connect wlan0 <ssid-hex> <psk-hex>`.

**How `wifi auto` chooses** (`userspace/wifi/src/lib.rs`):

- **First the last network**, without a scan of its own: the name in
  `/var/lib/wifi/last` (written on every join it makes), if that network is still
  known and `autoconnect` (`last_choice`). The driver scans for it and retries a miss
  itself; a scan of the tool's that missed every known network used to send it into
  its 10–60 s backoff, and on yoga7 one did at 8 of 44 starts.
- Otherwise scan and `choose`: priority, then 5 GHz where preferred, then signal.
- **Leave the driver's retries alone, except one:** while the driver retries a
  network with `not-found` (its own scans do not list it), and that lasts
  `SWITCH_GRACE_US` (10 s), join the best known network those scans *do* list
  (`AutoProfiles::switch_target`). The MT7925 station keeps its scan results after a
  `not-found` so the tool can see them.

**The MT7925 station after a lost link** tries the access point it had once, on
its channel, with no scan (`Station::rejoin`, from the last successful join), and
scans only if that gets no answer.

The kernel never reads a file; `wifi` never touches a frame. Design and
alternatives considered (`nl80211`, Wireless Extensions, a socket, a syscall):
[`proposals/AKUMA_WIFI_CONTROL.md`](../../../proposals/AKUMA_WIFI_CONTROL.md).
It is a device rather than a socket by choice: one radio, one manager, and
`echo`/`cat` debuggability. The protocol names the interface on every line, so
a socket transport later would not change the grammar.

```
herd ─ "wifi" service (/bin/wifi auto)
         │ reads /etc/wifi/*  (0600)
         │ write "scan wlan0" → read results → choose → write "connect wlan0 <ssid> <psk>"
         ▼
/dev/wifi0 ── crates/akuma-drivers-amd64/src/wifi.rs ── backend: simulated radio (`wifisim`) │ rtw89 (`rtw89wifi`) │ mt7925 (`mt7925wifi`)
```

## Where the code is

| | |
|---|---|
| [`crates/akuma-wifi`](../../../crates/akuma-wifi/src/lib.rs) | the protocol: command grammar (`cmd`), status text writer + parser (`status`), hex (`hex`), the simulated radio (`sim`). `no_std`, no allocation, `forbid(unsafe_code)`, 16 host tests. Shared by kernel and tool, so they cannot drift |
| [`crates/akuma-drivers-amd64/src/wifi.rs`](../../../crates/akuma-drivers-amd64/src/wifi.rs) | the device: backend selection, per-descriptor read cursors, command dispatch. `crates/akuma-kernel-amd64/src/chardev.rs` dispatches through the wireless driver registration |
| [`userspace/wifi`](../../../userspace/wifi/README.md) | the tool. Library half (config files, PBKDF2, network choice, the `auto` policy) has host tests |
| `crates/akuma-vfs/src/dev.rs` | the `wifi0` devfs node, present when a backend registered (`akuma_vfs_glue::set_wifi_present`) |
| `crates/akuma-exec-core` | `FileDescriptor::DevWifi` |

## The protocol (`/dev/wifi0`)

**Write** one or more command lines. All are parsed before any is applied,
so a bad line applies nothing.

```
scan <if>
connect <if> <ssid-hex> <psk-hex | -> [<bssid aa:bb:cc:dd:ee:ff>] [band=any | band=5ghz]
disconnect <if>
```

`band=` is the band preference among the SSID's access points; absent means
`band=5ghz`, so the tool writes only `band=any` (a profile's
`prefer_5ghz = false`). The two optional words come in either order.

The interface is `wlan0`. SSIDs are hex because an SSID is up to 32 arbitrary
bytes. The key is the 32-byte WPA2 **PSK**, never the passphrase, so the
kernel never runs PBKDF2. `-` joins an open network.

| refusal | errno |
|---|---|
| unknown verb | `EOPNOTSUPP` |
| an interface other than `wlan0` | `ENODEV` |
| missing/extra argument, bad hex, a key that is not 64 hex digits, bad BSSID, a `band=` other than `any`/`5ghz` | `EINVAL` |
| more than 512 bytes or more than one command in a `write` | `EINVAL` |
| a real radio already has an explicit command queued or running | `EBUSY` |

**Read** the driver's state: `key=value` lines, then one `bss` line per scan
result. Readers ignore keys they do not know, so the kernel may add some.

```
iface=wlan0
radio=sim                      none | sim | rtw89 | mt7925
state=connected                no-radio | down | scanning | associating | connected | failed
ssid=616b756d612d73696d2d77706132
bssid=02:00:00:00:00:02
chan=6
signal=-55                     dBm
security=wpa2-psk              open | wpa2-psk | other
error=none                     none | not-found | auth-failed | unsupported | timeout
scans=1                        external scan requests processed
connects=1                     external connects started
disconnects=0                  external disconnects completed
retry_pending=no               driver owns a retry after a failed join: yes | no
scan_result=fresh              MT7925 external scan: fresh | cached | unverified | failed
command_pending=no             an external command is queued or running: yes | no
bss ssid=… bssid=… chan=… signal=… security=…
```

The fields after `scans` are optional for older kernels and backends.

MT7925 also reports the following optional diagnostics. Values are unsigned
64-bit decimal. Times are boot-relative, never wall time. Zero means no event
for event timestamps; counters start at zero. The `rx_*`, `tx`, `tx_failed`,
queue-drop and token counters originate as 32-bit counters and may wrap.
Driver counters are published at the end of each daemon lap; heartbeat,
DHCP and net counters are sampled when status is read. These observations are
not one atomic snapshot across the station, scheduler and IP stack. Other
backends and older kernels omit these keys.

| key | meaning |
|---|---|
| `state_since_us` | Uptime in microseconds of the last change to `state` (including scans). |
| `last_disconnect_us` | Uptime in microseconds of the last recorded local leave or received loss. |
| `disconnect_source` | 0 none, 1 local leave, 2 received deauth, 3 received disassoc, 4 firmware beacon loss, 5 RX liveness timeout. Retained across rejoin. |
| `disconnect_reason` | 802.11 reason for sources 1–3; firmware reason byte for source 4. Zero before a loss and for source 5 (no IEEE reason). |
| `deauths` | Received deauth frames acted on, including during handshake. |
| `disassocs` | Received disassoc frames acted on, including during handshake. |
| `beacon_losses` | Firmware beacon losses acted on while keyed and filtering. |
| `local_leaves` | Explicit local leaves with a peer (connect-over-connected and disconnect); recovery leaving frames retain the original loss source. |
| `rejoins` | Detected joined-link losses scheduling autonomous recovery (not every retry). |
| `join_attempts` | Actual auth/association/handshake attempts, including direct rejoins and retries. |
| `pairwise_rekeys` | Fresh pairwise rekeys whose hardware key installation succeeded. |
| `group_rekeys` | Group rekeys whose hardware key installation succeeded. |
| `eapol_drops` | Supplicant errors in the associated idle path; excludes initial handshake. |
| `daemon_laps` | Outer station loop laps; scans and handshakes can take seconds inside one lap. |
| `daemon_last_lap_us` | Uptime in microseconds when the most recent outer lap began. |
| `daemon_parked` | 1 if scheduler reports daemon blocked, otherwise 0; deadline naps normally block. |
| `rx_data` | Decoded data frames from the current peer (cumulative across joins). |
| `rx_group` | Group-addressed decoded data frames. |
| `rx_refused` | Normal frames refused by RX decoding. |
| `rx_delivered` | Ethernet frames successfully queued to the stack, including A-MSDU subframes. |
| `rx_replayed` | Frames refused by the CCMP packet-number replay check. |
| `rx_clear` | Clear non-EAPOL data refused. |
| `rx_undecrypted` | Protected frames lacking hardware decryption metadata. |
| `tx` | Stack frames submitted to the station TX path. |
| `tx_failed` | Synchronous data TX enqueue failures; does not measure over-the-air retry failure. |
| `tokens_held` | TX frame buffers currently held by firmware (gauge). |
| `tokens_freed` | Firmware TX-free token completions. |
| `rxq_dropped` | Receive queue drops (contention, full queue, or oversize). |
| `txq_dropped` | Transmit queue drops (contention, full queue, or oversize). |
| `firmware_events` | Unsolicited MCU events observed by command waits; not a firmware-error count. |
| `dhcp_enabled` | 1 if DHCP is enabled, otherwise 0. |
| `dhcp_configured` | 1 if a lease is configured OR DHCP is disabled; interpret with `dhcp_enabled`. |
| `dhcp_starts` | Client initialization plus resets on observed link-generation changes; excludes wire retransmissions. |
| `dhcp_leases` | DHCP Configured events, including renewals. |
| `dhcp_deconfigurations` | DHCP Deconfigured events. |
| `dhcp_last_event_us` | Uptime in microseconds of last DHCP Configured/Deconfigured event; zero if none. |
| `resolver_ipv4` | Configured kernel resolver as an unsigned network-order IPv4 integer (`16843009` is 1.1.1.1). |
| `net_polls` | Stack progress counter (`poll_count`), not total poll entries. |
| `rx_stalls` | Receive-liveness timeouts scheduling recovery; retained across joins. |
| `last_rx_us` | Last AP data/A-MSDU activity, or initial connected observation, boot microseconds; zero when monitor is reset. |
| `rx_silence_us` | Age of last receive activity while connected; zero without a peer. |
| `rx_beacons` | AP beacon/probe-response frames parsed in the connected idle path, cumulative. |
| `rx_amsdu` | AP A-MSDU MPDUs parsed before replay checking, cumulative (subframes counted in rx_delivered). |
| `rx_actions` | All management action frames from the AP, including Block Ack negotiation. |
| `rx_bar` | BAR control frames from the AP, including those without a matching RX agreement. |
| `rx_tid_seen` | Bitmask of TIDs submitted to CCMP replay checking (0–15), cumulative. |
| `rx_replay_tids` | Bitmask of TIDs with replay refusals, cumulative. |
| `rx_last_replay_tid` | TID of last CCMP refusal; meaningful only when rx_replayed > 0. |
| `rx_last_replay_pn` | 48-bit PN from descriptor of last CCMP refusal. |
| `rx_last_replay_prev_pn` | Highest accepted PN in that exact key/TID space before the last refusal. |
| `rx_last_replay_key` | Last refusal: low two bits key ID, bit 2 group key (pairwise otherwise). |
| `rx_last_replay_seq` | Last refusal: raw IEEE sequence-control field (sequence = value >> 4, fragment = value & 15). |
| `rx_ring_head` | Data ring host head: next descriptor to arm, modulo 1536. |
| `rx_ring_tail` | Data ring host tail: oldest outstanding descriptor, modulo 1536. |
| `rx_ring_dma` | Data ring device DMA index register, raw. |
| `rx_ring_ctrl` | Data ring oldest descriptor control word, raw; bit 31 DMA_DONE. |
| `evt_ring_head` | Event ring host head: next descriptor to arm, modulo 512. |
| `evt_ring_tail` | Event ring host tail: oldest outstanding descriptor, modulo 512. |
| `evt_ring_dma` | Event ring device DMA index register, raw. |
| `evt_ring_ctrl` | Event ring oldest descriptor control word, raw; bit 31 DMA_DONE. |
| `rx_dma_packets` | Data DMA buffers consumed before frame decoding, cumulative wrapping u64. |
| `evt_dma_packets` | Event DMA buffers consumed, including synchronous command waits, cumulative wrapping u64. |
| `daemon_progress_us` | Inner progress timestamp before bounded drains, scan laps and deadline naps; unlike the outer heartbeat it advances within scans. |
| `scan_elapsed_us` | Last completed scan operation duration in boot microseconds, excluding initial filter/command preparation. |
| `scan_beacons` | Beacon/probe-response frames parsed during the last scan, including repeated BSSIDs. |
| `mcu_intr_seen` | OR of MCU software-interrupt words acknowledged since bring-up; raw, not an error count. |
| `firmware_last_eid` | Last unsolicited MCU event ID, excluding ordinary frames on the event ring; not a complete event history. |
| `stall_rx_ring_indices` | Retained data ring host head in bits 0–15, tail in bits 16–31, and DMA index in bits 32–63 at last liveness timeout. |
| `stall_rx_ring_ctrl` | Retained data ring oldest descriptor control word at last timeout. |
| `stall_evt_ring_indices` | Retained event ring host head in bits 0–15, tail in bits 16–31, and DMA index in bits 32–63 at last timeout. |
| `stall_evt_ring_ctrl` | Retained event ring oldest descriptor control word at last timeout. |
| `rx_ring_cpu` | Data ring hardware CPU-index (doorbell) register; compare with host rx_ring_head. |
| `evt_ring_cpu` | Event ring hardware CPU-index (doorbell) register; compare with host evt_ring_head. |
| `stall_rx_ring_cpu` | Retained data ring CPU doorbell register at last timeout; a mismatch with packed host head suggests a lost doorbell/register state. |
| `stall_evt_ring_cpu` | Retained event ring CPU doorbell register at last timeout; compare with packed host head. |
| `stall_rx_silence_us` | Retained receive-silence duration at last timeout. Retained stall fields are zero until rx_stalls > 0. |

Read until EOF: the longest status fits one 48 KiB snapshot (§ Scan table). A fresh open
starts a new snapshot; partial reads on that descriptor keep its snapshot.

MT7925 receives deauthentication/disassociation from its associated AP when
addressed to this station or broadcast; either starts the normal recovery path.

### Scan table

A scan keeps at most `MAX_BSS` (256) access points. When the table is full, a new
one evicts the weakest entry that is not of the wanted network, if it is of the
wanted network or stronger; an entry of the wanted network is never evicted
(`akuma_wifi::status::admit`, both drivers). First-come admission into a 24-entry
table let a crowded 2.4 GHz band hide every 5 GHz access point
([boot 80](../../archive/WIFI_RX_STALL.md)).

At 256 a table of `Bss` is about 11 KiB and amd64 kernel stacks are 32 KiB, so:

- **Never copy a `Status` or a scan table onto a kernel stack.** The drivers keep
  the status, the scan being collected (`SCAN`, `FOUND`) and the per-AP beacon
  facts (`EXTRA`) in `static`s, patch and render the status in place under its
  lock (`write_status`), and copy tables with `copy_from_slice`. `adopt` builds a
  `Status` by value only because it runs from `init` on the 256 KiB boot stack.
- **A `/dev/wifi0` snapshot is `STATUS_TEXT_MAX`** (48 KiB: an 8 KiB header budget
  plus 256 lines of at most 160 bytes), one per reader slot, 8 slots. A slot is
  reset field by field, never by assigning a whole `Slot`. The worst case is
  tested against both budgets (`diagnostics_round_trip_with_maximum_counters_and_full_scan`).
- `Reconnect` remembers at most `TRIED_MAX` (32) failed access points.

### Receive liveness and scan timing (MT7925)

The MT7925 receive-liveness monitor runs only with a connected peer. It resets
on association changes. AP data or A-MSDU frames reset silence (beacons do not),
before replay checking or delivery to the IP stack. If there is no such receive
activity for 30 seconds while stack TX attempts continue with gaps no greater
than five seconds, it counts `rx_stalls`, records disconnect source 5 with reason
0 and retained ring snapshots, logs the timeout, sends a leaving frame, and
starts the normal direct-rejoin/scanned-retry path. TX attempts do not prove an
over-the-air acknowledgement. An idle link never expires; a data-only stall with
beacons still arriving does. This is a recovery heuristic, not a
proof that the AP or DMA is broken.

Passive scans request 120 ms minimum and nominal dwell on all 39 world-domain
channels, including DFS 56 and 60, with a 5680 ms firmware timeout budget and an
8-second host completion wait. They send no probes. Band preference still allows
two extra scans before a 2.4 GHz fallback; it does not roam a connected link.
Inner progress suppresses stale-daemon warnings during a progressing scan.
See [receive-stall investigation](../../archive/WIFI_RX_STALL.md).

The manager's missing-network switch grace is tracked per observed SSID and
connect generation; a new connect or submitted profile starts a new grace.

### `wifi debug`

`wifi debug [--out PATH] [--seconds N]` creates one text report, mode 0600,
prints its path, and refuses an existing output file. The default is
`/var/log/wifi-debug-<uptime-seconds>.txt`; `N` defaults to 3 and accepts 0–60.
It takes one immediate status/IP sample and one per second for `N` seconds.
Collection overhead can make the elapsed time longer. No scan, connect,
disconnect, DHCP reset, control lock, or service restart is performed.

The report includes raw `/dev/wifi0` status, uptime/version/klogd boot count,
non-secret profile fields, the last-choice name and offline-marker presence,
herd's `/var/log/herd/wifi.log` tail, start/end non-consuming kernel-ring
snapshots (`syslog` READ_ALL, as in klogd), cleaned, filtered wifi/net lines, IPv4 via
`SIOCGIFADDR` on the legacy eth0 ioctl name (the report heading uses the active
NIC name from `/proc/net/route`), `/proc/net/dev`, and route/ARP/DHCP/resolver files when
available. Missing sources are recorded independently, including a missing
wifi device. Log tails are bounded to 128 KiB, profile reads to 16 KiB, and
other files to their stated collector bounds. Profiles are summarized by an
allowlist without parsing or deriving credentials; PSK/passphrase lines and
unknown fields are omitted. The report contains SSIDs/BSSIDs and network
metadata and is intended for local diagnosis. It does not contain packet
captures or a full boot history. Investigation: [WIFI_DROPS_TRACE](../../archive/WIFI_DROPS_TRACE.md).

The command counters advance independently of autonomous work. A real radio
holds its command slot until the daemon publishes the outcome. Serialized
`wifi` commands check the applicable counter and wait for the slot to clear.
Raw device writers bypass the userspace lock and can submit a new command
after the slot clears. Each read contains the latest status snapshot.

**Reads are a snapshot per descriptor.** The first read on a descriptor takes
a snapshot. Later reads continue through it, and the read at its end returns 0
(EOF), after which the next read takes a fresh snapshot. So `cat` shows the
state once, and a poller just reads to EOF each time. Cursors live in a fixed
table of 8 × 8 KiB keyed by (thread group, fd), with **no allocation** on the
path. A full table evicts the least recently used cursor, whose reader simply
restarts at a fresh snapshot. A `fork`ed copy of the fd is its own key and so
gets its own cursor. `close` frees it.

## Backends

| backend | selected by | |
|---|---|---|
| none | default | **no `/dev/wifi0` node at all** (`open` is `ENOENT`, `ls /dev` omits it) |
| simulated | `wifisim` on the kernel command line (PVH and multiboot2 paths) | `akuma_wifi::sim`, below. **`wifisim=lossy`** (2026-10-12) adds a seeded fault model — scans that miss a network 1 in 4, joins that sit in `associating` for a few reads 1 in 3 (and 1 in 8 of those end `timeout`), a `connected` link that drops to `associating` 1 in 25 reads and comes back `connected` or `failed`, a signal that wanders — so `wifi auto` can be soaked against a radio that behaves like the real one (ryzen entry 15) |
| rtw89 | `rtw89wifi` (multiboot2 path, after the root mount) | ryzen's RTL8852CE, kept up after its bring-up; `crates/akuma-kernel-amd64/src/rtw89_sta.rs` is the backend. **Joins a WPA2-PSK network and carries IP** (2026-10-06): scan, auth, assoc, the 4-way handshake in the kernel, keys installed (survey doc § 5.4), then DHCP, SNTP, DNS and **ssh into Akuma over wifi** (§ 5.6) — the stack runs on `ExternalDevice::Queued`. Outbound TCP works since the station is yielded to by blocking socket waits (§ 5.6). W1 (`rtw89`, firmware) and W2 (`rtw89rx`, receive) are the earlier stages, below |
| mt7925 | `mt7925wifi` (multiboot2 path, after the root mount) | yoga7's MT7925, kept up as a station interface; `crates/akuma-drivers-amd64/src/mt7925_sta.rs` is the backend. **Joins WPA2-PSK and carries IP**: scan, auth, assoc, the 4-way handshake in the kernel, keys in the card, DHCP, ssh over wifi (below) |

**The simulated radio** is deterministic: the same networks every boot, scans
complete at once, and fixed rules for `connect`. A test that passes against it
fails later only because a real radio differs.

| network | security | chan | dBm | joins with |
|---|---|---|---|---|
| `akuma-sim-open` | open | 1 | -40 | `-` |
| `akuma-sim-wpa2` | WPA2-PSK | 6 | -55 | the PSK of passphrase `akuma-sim-passphrase` (`SIM_WPA2_PSK`); anything else is `auth-failed` |
| `akuma-sim-far` | WPA2-PSK | 11 | -82 | any key |
| `sim☃` (non-ASCII bytes) | open | 36 | -70 | `-` |
| `akuma-sim-sae` | other (WPA3) | 44 | -50 | refused: `unsupported` |

These names and the passphrase are the simulator's, fake and public. Real
network names and passphrases never go in the repo. Real passphrases live on
the laptop in `~/.akuma/wifi/<network>`.

## The radio: MT7925 (`akuma-mt7925`)

yoga7's card, `14c3:7925`, feature `mt7925`. It is a port of mt76's `mt7925e`,
not a replay of a recording. Its join is firmware commands, not register
scripts: [`../../archive/AKUMA_WIFI_MT7925.md`](../../archive/AKUMA_WIFI_MT7925.md)
(§ 13 for the station).

| piece | where | does |
|---|---|---|
| the sequence | `crates/akuma-mt7925` (`forbid(unsafe_code)`, host-tested) | the chip-address remap, WFDMA rings, ROM patch + RAM code download, MCU framing, the NIC capability query (`tests/sim_chip.rs` replays Linux's probe of this card); `mac_init` and the station interface (`scan`); the join's UNI records (`join`); frames out through TX ring 0 (`tx`) |
| the hardware | `crates/akuma-drivers-amd64/src/mt7925.rs` | finds `14c3:7925`, D0, maps the 2 MiB BAR0, bus mastering on the root port, `.bss` DMA memory below 4 GiB, streams `/lib/firmware/mediatek/mt7925/*.bin`, logs `[mt7925]` lines |
| the station | `crates/akuma-drivers-amd64/src/mt7925_sta.rs` | `/dev/wifi0`'s radio: passive scan of 39 channels, then `BSS_INFO`/`STA_REC` → `ROC` → auth → assoc → records → 4-way handshake → message 4 freed → keys. WPA2-PSK only. HT20 with immediate Block Ack, or legacy 802.11a/g with WMM. The card's own MAC. Prefers the strongest 5 GHz BSS of the wanted network, and rescans up to `RESCANS_FOR_5GHZ` (2) times when it saw the network only on 2.4 GHz, unless the connect said `band=any` (`akuma_mt7925::station`; [archive](../../archive/YOGA7_WIFI_PREFER_5GHZ.md)) |
| the boot tokens | multiboot2 path, after the root mount | `mt7925`: bring-up, one scan, report, card shut down (`overlays/yoga7` entry 3). `mt7925wifi`: kept as the station (entry 6) |

Polled: the host interrupt stays off, and waits read the rings.

Rules the port depends on:

- **A WTBL entry with no peer is addressed with MUAR 0x0e.** That is the
  interface's own entry (`join::BMC_WCID`), which holds the group key, as
  `__mt76_connac_mcu_alloc_sta_req` addresses it. With MUAR 0 the firmware
  accepts the key and broadcasts are never decrypted: unicast works, ARP does
  not, and clients see `no route to host` (archive § 13).
- **A TX frame buffer is the card's until TX-free returns its token**, not
  until the ring's DMA index passes the descriptor. Cut-through: the MAC
  fetches the frame later (`akuma_mt7925::tx`).
- **Message 4 must have left before the pairwise key goes in**: the station
  waits for its token (`Card::tx_done`).
- **A decrypted frame arrives with its CCMP header and MIC stripped** and the
  Protected bit still set. The packet number is in descriptor group 1
  (`scan::Frame::decrypted`).
- **RX header translation is off** (`STA_REC_HDR_TRANS` `dis_rx_hdr_tran`), so
  frames arrive as 802.11.

### MT7925 HT20 and Block Ack

With `mt7925wifi`, HT20 is enabled by default on both bands. Add **`wifi_ht=0`**
to the kernel command line to force the legacy WMM association and disable
Block Ack. A missing NIC stream count or incompatible HT Capabilities and
Operation elements also select legacy. The station stays on the primary
20 MHz channel and limits the TX MCS mask to rates supported in both the scan
and the association response, at most two streams. Rejoining after a leave
uses a fresh association.

The keyed station requests immediate Block Ack for its only TX TID (0).
It pauses dequeue for up to 50 ms for the first data TX status, then up to
100 ms for ADDBA. An unsuccessful attempt resumes ordinary QoS and allows
another attempt after five seconds. The firmware aggregates only after the
AP accepts and the TX BA record succeeds. The station accepts AP requests
on RX TIDs 0–7 with up to 64 slots each. The MAC handles immediate ACKs.
The host reorders decrypted MPDUs before CCMP replay checking and advances
past holes on BAR or after 100 ms (40 ms for TIDs 4–7). A pairwise key
change drops buffered MPDUs. Disconnect removes both directions' records.
A-MSDU inside A-MPDU, VHT and HE are disabled.

Look for `[mt7925] connected HT20 nss=2 tx_mcs=0xffff` (example for two
streams) or `[mt7925] connected legacy`. A `BA TX` or `BA RX` line gives
the TID, starting sequence and window. `start ok` reports firmware acceptance
of the record. For RX this precedes sending the ADDBA response. A `stop`
line records removal. The periodic link report includes cumulative
`ba_probes` (data TX status requests), `addba_sent` (requests queued) and
`rx_ampdu_mpdu` (decrypted unicast QoS MPDUs marked aggregated by RXD).
Confirm actual TX aggregation and rate with AP statistics or a monitor
capture. See [throughput investigation](../../archive/WIFI_THROUGHPUT_THEORIES.md).
The first 40 Block Ack events of a boot are also logged as `[mt7925] ba-diag`
lines: each action frame from the AP with its raw fields and whether it parsed,
each request sent (with the frame's hex) and each request, response and DELBA
handled.

**A cipher mismatch is not a receive error.** Once the pairwise key is in, the
MAC tags every frame from the AP with the link's cipher, and an unprotected
management frame (the Block Ack action frames among them) arrives with `CM` or
`CLM` set in RXD DW1. `akuma_mt7925::scan::frame` passes such a frame up with
`decrypted: None`; the station refuses undecrypted data itself (`rx_clear`,
`rx_undecrypted`). Only an ICV/MIC error, a bad FCS (RXD **DW3** bit 24; DW1
bits 27-28 are the band index) or a header-translated frame is dropped there
([archive](../../archive/MT7925_ADDBA_DROPPED_AS_CIPHER_MISMATCH.md)).

## The radio: RTL8852CE (`akuma-rtw89`)

Stage W1 of the wifi plan: from a powered-off card to running firmware.

| piece | where | does |
|---|---|---|
| the sequence | `crates/akuma-rtw89` (`forbid(unsafe_code)`, host-tested) | power-on (`rtw8852c_pwr_on_func`), the DMA engine's download-mode setup (`dle_init(DLFW)`, H2C flow control, `rtw89_pci_ops_mac_pre_init_ax`), the firmware CPU reset, the download on CH12, the wait for `fw ready`; the firmware container and header parser |
| the hardware | `crates/akuma-kernel-amd64/src/rtw89.rs` | finds `10ec:c852`, D0, maps BAR2, **Bus Master on the root port** as well as the card, `.bss` DMA memory, streams the firmware file through `fs::read_at` (never loaded whole), logs `[rtw]` lines, always shuts the card down |
| the boot token | `rtw89` (multiboot2 path, after the root mount) | ryzen menu entry 8 |
| W2: the start | `akuma_rtw89::script` + `seq/up.seq` | the rest of Linux's `rtw89_core_start` after `fw ready`, **replayed from a recording** of Linux on this card (writes, checked reads, polls, delays, 45 H2Cs); reports where the chip departs from it |
| W2: receive | `akuma_rtw89::rx`, `akuma-ieee80211` | RXQ entries with their own buffers, the RX descriptor, beacons and probe responses (SSID, channel, RSN); token `rtw89rx`, ryzen menu entry 9 |
| W3/W4: the station | `crates/akuma-kernel-amd64/src/rtw89_sta.rs` over `rtw89::Card`, `akuma_rtw89::{tx, script::JOIN1..4}`, `akuma_ieee80211::sta`, `akuma_wpa` | `/dev/wifi0`'s radio: `JOIN1` at start, scan with the RX filter opened, then `JOIN2` → auth → assoc → `JOIN3` → 4-way handshake → msg 4 → `JOIN4` (keys). WPA2-PSK only; open networks answer `unsupported`. Station address `02:41:4b:55:4d:41`. Token `rtw89wifi`, ryzen menu entry 10 |

**What a good boot logs** (`boot-N.early` on p3):

```
[rtw] firmware /lib/firmware/rtw89/rtw8852c_fw-1.bin, 2375560 bytes
[rtw] root port command was 0x0000000000000003
[rtw] chip cut 0x0000000000000001
[rtw] h2c path ready, FW_CTRL 0x0000000000000023
[rtw] header accepted, FW_CTRL 0x0000000000000027
[rtw] section packets sent 0x00000000000000a6
[rtw] fw ready v0.27.122 (cut 1, 166 packets, FW_CTRL 0x00000000000000e2, 49631 us)
[rtw] card shut down
```

`WCPU_FW_CTRL` (`0x1e0`) is the handshake: `0x01` download enabled → `0x23`
H2C path ready → `0x27` header accepted → `0xc3` image in (status 6) →
`0xe2` **init ready** (status 7). Linux's driver walks the same values (W0
trace). A failure names the stage, the register and its last value, and dumps
`DMAC_ERR_ISR` and `HAXI_IDCT` — the DMA engine's own account of what stuck.

**How it is tested.** `tests/golden_trace.rs` replays the whole bring-up
against Linux's register trace of this very card (`tests/golden/w0_up.txt`,
651 accesses): every write must match register, width and value, ring base
addresses excepted. `tests/sim_chip.rs` checks what the trace cannot see — the
DMA payload: header packet then every section byte in order, slot reuse under a
slow chip, a garbage ring index, a rejected image, a short read.
`tests/real_firmware.rs` runs the parser over the real file when
`AKUMA_RTW89_FW` points at it (166 packets, version 0.27.122.0).

**The trap it hit.** Five metal runs stalled at "header accepted" with the
register sequence provably identical to Linux's. The card's root port had come
out of firmware with command `0x0003`: decode on, **Bus Master off**, so every
DMA read the card made was dropped at the port (`HAXI_IDCT` bit 0,
`TXMDA_STUCK`). Linux's `pci_enable_device` enables bus mastering on every
bridge above a device; Akuma's `pci::enable_full` only ever touched the device.
`pci::enable_bridges_above` now does what Linux does. The NVMe never showed it
because firmware booted through its port.

## `/etc/wifi/<network>`

One file per network, named by the user, mode `0600` (the directory `0700`):

```
ssid = <the network name>        # or ssid_hex = … for bytes that are not plain text
psk = <64 hex digits>            # absent = open network
priority = 0                     # higher wins when several are in range
autoconnect = true
bssid = aa:bb:cc:dd:ee:ff        # optional: pin one access point
```

`passphrase = …` is accepted when the file is written by hand. It is turned
into `psk` (PBKDF2-HMAC-SHA1, 4096 rounds, the SSID as salt) when read, and
`wifi` never writes it back. `wifi add` (and `wifi add -i`) stores only the PSK, so the human
passphrase, which people reuse, never reaches the disk. The PSK is still the
network's full credential, hence `0600`. Today every Akuma process is uid 0
(`geteuid` answers 0), so the modes state the intent rather than enforce it.

## Testing

| layer | how |
|---|---|
| protocol | `cargo test -p akuma-wifi` (host): grammar round trips and refusals, status write-then-parse, the 8 KiB diagnostic worst case, the simulator's rules |
| tool | `cargo test -p wifi --lib --no-default-features` in `userspace/` (host): PBKDF2 against IEEE 802.11i Annex H.4 (`password`/`IEEE` → `f42c6fc5…a12e`) and against the simulator's key, config round trips including non-UTF-8 SSIDs, refusals, network choice |
| devfs node | `cargo test -p akuma-vfs` (host): `wifi0` follows the probe, is `0600`, hidden in boxes |
| end to end | ryzen overlay menu entry 7 (`wifisim` + the `wifitest` herd service): the real tool through the real device in the QEMU rehearsal (`DISK=nvme sh qemu.sh 7`), or on the laptop (`arm.sh 7`). The transcript goes to `/var/log/ryzen/wifitest-N.txt` on p3: scan, add, list, a wrong key failing, the right key joining, auto-choice, disconnect, forget. **Entry 15** (`wifisim=lossy` + `wifisoak`): `wifi auto` for 5 minutes against the lossy radio, `wifi status` sampled every 10 s into `wifisoak-N.txt`. Rehearsed 2026-10-12 with entry 7: both passed (`overlays/ryzen/README.md`, rows 7 and 15) |
| fuzzing | one `tests/fuzz*.rs` per crate — `akuma-ieee80211` (every frame parser), `akuma-wpa` (`Key::parse`, the supplicant in all states, key unwrap), `akuma-rtw89` (the RX buffer parser, the ring arithmetic), `akuma-wifi` (the grammar, the status text, the simulator) — over mutated valid inputs and random bytes, seeded, ~2 s in all. **Every parser here runs in the kernel on a frame anyone in range can send** (no PMF, spoofable addresses): a panic is a remote kernel abort. Two were found this way (`docs/archive/WIFI_FUZZ_AND_LOSSY_SIM.md`) |
| the bad link | `crates/akuma-wpa/tests/lossy.rs`: the 4-way handshake and both rekeys over a simulated channel (loss to 50 %, duplication, reordering, bit flips, spoofed message 1s, access-point reboots) against a hostapd-like access point, with a station driver doing exactly what the kernel's `attempt`/`idle` do with each `Action`. Six scenarios, hundreds of seeds; asserts the station always ends up holding the access point's keys |
| the tool's loop | `auto_keeps_the_lossy_radio_joined` in `userspace/wifi`: the `wifi auto` policy (`auto_step`, `auto_backoff`) against the lossy simulated radio, 20 seeds × 2000 looks, on the host |

First end-to-end run, 2026-10-06, in the rehearsal: every step as expected.
`wifi connect` with no name chose `akuma-sim-open` over `akuma-sim-wpa2` (equal
priority, stronger signal), and the non-UTF-8 SSID displayed as `sim\xe2\x98\x83`.

## Known gaps

- **2.4 GHz only** (`rtw89wifi`; channels 1–13). **The home access point
  moves**, and the station follows it (2026-10-07, **verified on the metal**: boot 47's
  entry 10 swept all 13 channels and heard 24 networks; entry 12 then joined
  the home AP on **channel 11** on attempt 1, auth and assoc accepted, ssh over
  wifi, a group rekey ran). Boot 46 scanned for 5 minutes on channel 1 and
  never saw an AP that Pop was associated to on channel 11; an AP that re-picks
  its channel is the likeliest reading of "wifi goes dark" and of klog-45's
  `not-found` rejoins. What exists now:
  - `crates/akuma-rtw89/seq/chan01..13.seq`: Linux's own `set_channel` for each
    channel, recorded with `CHAN=1 sh overlays/ryzen/w0-trace.sh` (monitor mode,
    `iw set channel N`; register-only, no H2C, nothing private) and compiled by
    `overlays/ryzen/w2-chans.py`. Each segment writes the whole channel state
    (channel fields, TX power tables, RX gain offsets), not a delta: two walks in
    different orders ended on the same register values bar a few calibration
    read-backs, so visit order does not matter. ~13 KB each.
  - `Station::sweep` listens channel by channel (`SCAN_DWELL_MS` = 300 ms, 600 ms on the first four,
    ~5 s for all 13) in `script::scan_order`: the network's last channel
    first (`Wanted::chan`, set on every successful join), then 1, 6, 11, then the
    rest. A targeted sweep (`find`) stops on the channel it hears the network on.
    Associated, it listens on the current channel only — leaving it would drop
    the link.
  - `attempt` switches to the AP's channel before `JOIN2` and **again after
    it**: `JOIN2`'s last write to `0x19fe4` puts channel 1 back in that register.
  - A join that times out out, or a lost link, forgets the cached scan result
    for that SSID, so the next try rescans instead of going back to the channel
    the AP just left.
  - **Measured at `smp=8`, 2026-10-07** (ryzen entry 14, kernel with the channel
    segments): joined and stayed `connected` for 40+ minutes with
    `failed 0 / retry-limit 0 / dropped 0` on the `[rtw] link:` line. `curl`
    downloads from the Mac (64 MB files) ran at **~110–125 KB/s in total**,
    one stream or four (each of four got ~30 KB/s), so the ceiling is the link,
    not parallelism. It was on channel 1 with `signal=0`; whether the cause is
    the channel, the channel-1 calibrations or the RX path is untested.
    Still seen at `smp=8`: `[bkls>]` long holds (owner core 6) and the
    `max gap 1844…` `now_us` underflow.
  - Known cost: on the odd channels (3, 5, 7, 9, 11, 13) the last poll of the
    segment (register `0xac`, the bit Linux sees set — `0x...8b` vs our `0x...03`)
    times out after 108 ms; RX and the join work regardless. Open: what that
    bit is, and whether the other 'differ' checks (calibration read-backs) matter.
  - Boot 47's entry 10 (one `wifi connect`, no retry) missed the AP at 350 ms
    dwell although it was at -51 dBm: that is why the first four channels get 600 ms.
  - Not covered: 5/6 GHz and channel 14. The RF calibrations `JOIN2` carries
    were recorded on channel 1 and are not redone per channel (Linux's channel
    segments contain no calibration of their own); whether that costs
    sensitivity or TX quality on channel 11 is unmeasured until the metal run.
  Without `rtw89wifi` or `wifisim` there is no `/dev/wifi0`, and `wifi auto`
  says so every poll.
- **Rejoin is the kernel's job now** (`rtw89wifi`): after a deauthentication,
  a disassociation or the firmware's beacon-loss report the station rejoins
  the network it was told to join, at once and then every second until
  `disconnect`; `wifibackoff` on the command line makes the wait double to
  30 s instead. Untested on the metal so far: the beacon-loss report's
  decode (`BCNFLTR_RPT` C2H) follows Linux's `mac.c` but has never fired here.
- **No signal strength from the real radio**: scan results report `signal=0`
  (the PPDU status reports that carry RSSI are not parsed), so `wifi` picks
  among equal-priority networks by order, not strength.
- **`disconnect` sends no deauthentication**; the access point times the
  station out.
- **Group rekey** replays `JOIN4_GROUP` (`seq/join4g.seq`, cut from `JOIN4` by
  `overlays/ryzen/w2-join4-group.py` 2026-10-07): the group key's CAM entry,
  DCTL and ADDR_CAM, not the pairwise key or the beacon filter. Not yet
  verified on the metal across a real rekey.
- **Pairwise rekey** (2026-10-12): an access point that starts the 4-way
  handshake over on the live link now gets message 2 and message 4 under the
  installed key, then `JOIN4` replayed with the new keys (packet number and
  receive replay counters start over). Before, message 1 was ignored and the
  access point deauthenticated the station at every rekey. **Never seen on
  this network and not run on the metal**; the host simulation runs it under
  40 % loss. The supplicant keeps a ring of four candidate keys from recent
  message 1s and moves its replay counter only on MIC'd frames (802.11
  12.7.2), so a spoofed message 1 can neither clobber the installed key nor
  lock the access point out — `docs/archive/WIFI_FUZZ_AND_LOSSY_SIM.md`.
- **A retransmitted message 4 goes out in the clear** (2026-10-07). Before, it
  was protected once the pairwise key was in; ryzen boots 34/38/39/44 show the
  AP resending message 3 three times and then deauthenticating with reason 2.
  Hypothesis, not yet confirmed on the metal: an AP that missed the first
  message 4 has not installed the key and cannot read a protected one.
- **A dark link is logged sparsely.** Scan reports print only when the set of
  access points changes, and `rejoining` / `join failed` only on the 1st, 2nd,
  4th, 8th... consecutive failure, so a minute of retries no longer wraps
  `klog`'s 64 KB ring over the lines that preceded the loss (klog-45 had).
  `[rtw] link:` is also printed at every rekey, deauthentication and beacon
  loss. The per-attempt `join2` diff lines are still printed.
- **No `poll(2)` readiness on `/dev/wifi0`.** The tool polls by reading (100 ms
  steps). Readiness-on-state-change is the natural next step once a real radio
  makes state change asynchronously.
- **`wifi add -i`** (2026-11-17) is the interactive form: it asks for the
  network name (the SSID: any bytes, UTF-8 included; the file name is derived
  from it by `name_for_ssid` and printed, see `userspace/wifi/README.md`)
  and the password (echo off, empty means an open network) and writes the same
  `0600` file as `wifi add`. It does not ask twice, so a mistyped password is
  only found when `wifi connect` fails. `wifi add` itself has suppressed echo
  on a terminal since 2026-11-16 (`userspace/wifi/docs/ISSUES_2026_11_16.md` W2).
- **No IP layer yet.** Joining does not bring up an interface in
  `akuma-net-nic`; that is the `ExternalDevice::Rtw89` work in W5.

## Background

- [`YOGA7_WIFI_MISSED_SCANS.md`](../../archive/YOGA7_WIFI_MISSED_SCANS.md): the last-network-first and switch rules, and the direct rejoin

- [`../../archive/WIFI_FUZZ_AND_LOSSY_SIM.md`](../../archive/WIFI_FUZZ_AND_LOSSY_SIM.md): the fuzzers, the simulated bad link, the eight defects they found (2026-10-12)
- [`proposals/AKUMA_WIFI_CONTROL.md`](../../../proposals/AKUMA_WIFI_CONTROL.md): the design, accepted 2026-10-06
- [`../../archive/AKUMA_AMD64_ON_RYZEN_LAPTOP.md`](../../archive/AKUMA_AMD64_ON_RYZEN_LAPTOP.md): the wifi plan (§ 5) this serves
- [`../../../overlays/ryzen/README.md`](../../../overlays/ryzen/README.md): the reboot loop, the `wifitest` entry and the `rtw89` entry
- [`../../archive/AKUMA_AMD64_ON_RYZEN_LAPTOP.md`](../../archive/AKUMA_AMD64_ON_RYZEN_LAPTOP.md) § 5.1–5.2: the W0 trace and the W1 metal runs

Kernel-ring and service-log tails are capped at 128 KiB of source bytes. CSI,
OSC (BEL or ST terminated), other ESC strings and control bytes are removed
before filtering and display; newline and tab survive. Filters recognize
`[mt7925]`, `[SmolNet]`, `[wifi`, `[net`, `[dhcp`, `DHCP`, `IPv4:` and `dns:`.
On a shared console/kernel line the filtered section starts at the first tag.
This cleans text, without reconstructing a terminal screen or identifying the
origin of tag-like text. Bounded history already overwritten by console traffic
cannot be recovered by the collector.

The route formatter reports `wlan0` when an amd64 stack was initialized on its
queued Wi-Fi NIC, and `eth0` otherwise. Radio presence alone does not choose the
name. AArch64 route text and the existing eth0 ioctl/proc-dev ABI retain their
names. An unavailable/empty route table makes the debug heading's interface
unavailable, rather than guessing a NIC.
