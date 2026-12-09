# yoga7 wifi: a missed scan kept the box offline (2026-12-09)

## Symptom

The user's report: the scan sometimes does not show the home network (Onyxia), and
then no join happens, apparently until a later scan sees it.

## Evidence

- **Missed scans at startup.** `/var/log/herd/wifi.log` (appended across boots):
  of 44 `wifi auto` starts, 8 had at least one scan that found no known network at
  all (`wifi: no eligible known network in range`), 18 such scans in all. After one,
  `wifi auto` backs off 10, 20, 40, 60 s before scanning again.
- **Chasing a network that left.** klog-54: the station had joined a neighbour's
  network that is also in `/etc/wifi` at the same priority (`ssid#2188eacf`, channel 2).
  The firmware reported beacon loss; three rejoin attempts timed out; then 30
  consecutive kernel retries failed `not-found`, every 30 s, for about 15 minutes,
  while each scan listed 10–24 networks. Only then did it join Onyxia
  (`ssid#2ce1df73`, channel 56), which had been in range throughout.
- klog-57: a beacon loss on Onyxia itself rejoined, but only after three full scans
  (the 5 GHz rescans), when the same access point was still there.

## Cause

- `wifi auto` lets the driver own a retry: while `retry_pending` it only waits. The
  MT7925 station treats `not-found` as transient and retries it for ever (backoff to
  30 s). Nothing ever picked another known network that was in range.
- The station cleared its scan results after every failed join, so even a manager
  that wanted to look could not see what the driver's scans had found.
- Every join, including the first at boot and a rejoin after a blip, starts from a
  scan, so one missed scan costs a backoff.

## Fix

- **`wifi auto` joins the last network first, without a scan of its own**
  (`/var/lib/wifi/last`, `last_choice`). The driver scans and retries a miss quickly.
- **`wifi auto` switches away from a network the driver's scans do not show**: after
  `SWITCH_GRACE_US` (10 s) of `failed`/`not-found` with a retry pending, the best known
  network in the driver's latest scan (`AutoProfiles::switch_target`). The grace rides
  out one missed scan.
- **The MT7925 station keeps its scan results after `not-found`** (it still clears them
  after a timeout, so the retry rescans a channel the AP may have left).
- **After a lost link the station tries the lost access point once, on its channel,
  with no scan** (`Station::rejoin`, filled from the last successful join, with that
  join's beacon fields), and scans only if it gets no answer.

## Verified

- Host: `switch_from_a_network_the_scans_do_not_show` (boot 54's shape: grace,
  switch, no switch when the chased network is in the scan or the error is not
  `not-found`, the grace restarting), `last_network_is_tried_first_only_if_still_known_and_autoconnect`;
  `cargo test -p wifi --lib --no-default-features`: 22 passed.
- yoga7, boot 66 (new tool, no `last` file yet): joined Onyxia from a scan, wrote `last`.
  Boot 67: `wifi: joining home (Onyxia) first, the last network joined (no scan)`,
  connected; ssh answered 9.3 s after boot.

## Still open

- **Not exercised on the metal:** the switch and the direct rejoin need a beacon loss
  or a network that goes away. They are host-tested (the switch) or small (the
  rejoin: one `join` call with one attempt before the old path).
- **No grace on beacon loss itself** (`proposals/WIFI_IMPROVEMENTS.md` § 1): the link
  is still torn down on the firmware's event; the direct rejoin makes the recovery
  short instead.
- **Across boots** the kernel still scans before the first join; joining the
  remembered BSSID and channel with no scan at all needs the hint passed in `connect`
  (proposal § 2).
- Gana Square (a neighbour's network) is a known network at the same priority as
  home; `priority = 1` in `/etc/wifi/home` would make the scan path prefer Onyxia.

## Background

- [`proposals/WIFI_IMPROVEMENTS.md`](../../proposals/WIFI_IMPROVEMENTS.md)
- [`YOGA7_WIFI_PREFER_5GHZ.md`](YOGA7_WIFI_PREFER_5GHZ.md)
- [`../reference/subsystems/wifi.md`](../reference/subsystems/wifi.md)
