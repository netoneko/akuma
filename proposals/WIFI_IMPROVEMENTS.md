# Wifi improvements: survive a missed scan, join the last network first

Status: proposal, 2026-12-09. **Partly done the same night**
([`YOGA7_WIFI_MISSED_SCANS.md`](../docs/archive/YOGA7_WIFI_MISSED_SCANS.md)): the
manager joins the last network first and switches away from one the driver's scans
do not show; the station rejoins a lost access point directly once. Still open:
§ 1 (grace on beacon loss) and the cross-boot no-scan join in § 2. Radio in question: MT7925 on yoga7
(`crates/akuma-drivers-amd64/src/mt7925_sta.rs`, policy in
`crates/akuma-mt7925/src/station.rs`); the same two ideas apply to the RTL8852CE
station (`akuma-rtw89`), which already does half of the second one.

## What the user saw

(Measured afterwards: 8 of 44 `wifi auto` starts had a scan that saw no known
network; and boot 54 chased a neighbour's network that had gone for ~15 minutes
with the home network in range.)

The home network (Onyxia) is sometimes missing from a scan. When it is, nothing
joins until a later scan happens to see it, both at boot and after the link drops.

## Why the code does that

- **No grace on loss.** The station tears the link down on the first firmware
  beacon-loss event, or on a deauthentication (`Station::link_lost`, called from
  the receive loop where `take_beacon_loss` reports one): peer and keys are dropped
  and the link goes `Associating` at once.
- **Every join starts from a scan.** `join_wanted` picks an access point from the
  last scan's results (`Reconnect::select_ap`) and scans again if there is none. If
  the scan misses the SSID (a passive 5 GHz/DFS channel, a beacon lost to a busy
  channel), the join fails `not-found` and `Reconnect::failed` backs off
  1, 2, 4 … 30 s before the next try, which again needs a scan to see it. One missed
  sweep can cost tens of seconds; at boot it is the whole join.
- The userspace manager (`wifi auto`) only acts on `Down`/`Failed`; it cannot make
  the station try an access point the scan did not list.

## Proposal

### 1. A grace period before a lost link is lost

On beacon loss, keep the association (peer, keys, channel) for a grace window,
e.g. 5 s, instead of dropping it:

- send a unicast probe (null-data or probe request) to the BSSID once a second;
- any frame from the access point (beacon, probe response, data, ACKed null) ends
  the grace and the link was never down: no `link_changed`, no DHCP restart;
- only when the window ends with nothing heard, call `link_lost` as today.

A deauthentication/disassociation from the access point still ends the link at
once: the AP said so. Scans the station runs while associated must not count as
loss either (none run today, but a background scan for roaming would).

Policy (window length, probe count, what ends it) goes into
`akuma-mt7925::station` as a pure state machine with host tests, the way
`Reconnect` is; the driver supplies the events and the clock.

### 2. Join the last network directly, before any scan

Remember the last successful join: SSID, BSSID, channel, and the beacon fields the
join already uses (`Extra`: beacon interval, basic rates, DTIM). On boot or after a
lost link, try that access point first **without scanning**: authenticate on the
remembered channel, associate, run the 4-way handshake. If it does not answer
within one attempt's timeout, fall back to today's scan-then-join.

- At boot this skips the full sweep (seconds on 5 GHz with passive channels).
- After a missed scan it still joins, since nothing depends on the scan having
  seen the network.
- Where it lives: the remembered record in the kernel for the life of the boot
  (`Reconnect` already holds `Wanted`), and on disk for the next boot. The wifi
  tool already owns `/etc/wifi/<network>`; a `last = <bssid> <chan>` line (or a
  separate `/var/lib/wifi/last`) written by `wifi auto` on `connected` and passed
  in `Connect` (a `bssid` hint plus `chan`, not a pin) keeps the kernel stateless
  across boots. RTL8852CE's `Wanted::chan` ("the network's last channel first")
  is the same idea for the scan order; this goes one step further and skips the
  scan.
- A directed probe request for the SSID on the remembered channel is the cheap
  middle step when the direct join fails: one channel, active, answers in
  milliseconds where a passive sweep takes seconds.

### 3. Smaller

- A `not-found` caused by a scan that missed a network joined minutes ago should not
  back off to 30 s; cap that case at a few seconds.
- Report which of these happened in the `[mt7925] link:` line (`grace`, `rejoin
  direct`, `rejoin scan`), so a flaky night on the yoga leaves numbers in klog.

## Verify

- Host: the grace and direct-join state machines in `akuma-mt7925` (beacon loss
  then a beacon within the window keeps the link; silence ends it; a direct join
  that times out falls back to a scan; `not-found` after a recent join retries
  quickly).
- yoga7: boot-to-joined time over 10 boots before and after (klog timestamps of
  `fw ready` and `DHCP configured`); a soak with the AP far away and the count of
  `link_lost` vs `grace survived`.

## Background

- `docs/reference/subsystems/wifi.md` (the station, `/etc/wifi`, `wifi auto`)
- `docs/archive/AKUMA_WIFI_MT7925.md`, `docs/archive/YOGA7_WIFI_PREFER_5GHZ.md`
  (the passive 5 GHz rescans), `docs/archive/AMD64_WIFI_JOIN_LATENCY.md`
