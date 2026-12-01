# yoga7 wifi on all cores (MT7925): link lost, daemon silent (2026-11-30)

Status: **open** (narrowed). The changes below ran on the yoga 2026-11-30 (results at the end).

## Symptom

First boot of the yoga7 kiosk entries without `nosmp` (12 CPUs; klog boot 21):

1. Joined, DHCP ok; browsing worked, scrolling smoother than on one core.
2. Later the kernel's own DNS failed (`dns: 1.1.1.1: no reply before timeout`) while
   `[mt7925] link:` counters still rose (delivered 1323 -> 1364, tx 967 -> 1013, tx failed 0)
   and `wifi status` said connected at -51 dBm.
3. `wifi connect` while still associated: three join attempts, each `auth: tx acked, no answer`.
4. After `join failed: timeout; retrying in 1 s` the station daemon printed nothing more: no
   retry, and three `wifi scan` requests (each wakes it) never ran, while the rest of the kernel
   kept logging until a reboot.

The same kernel on one core (boot 20, `nosmp`) moved 35 k frames without trouble.

## Analysis

- **Frame queues dropped on every collision.** `akuma-net-nic`'s `FrameQueues` sides only ever
  `try_lock`ed, by design for one core (a spinner must not wait on a preempted holder). On many
  cores the driver daemon and netpoll really run at once, so every collision was a dropped frame,
  and `rx_dropped`/`tx_dropped` were never logged. A candidate for step 2, unconfirmed.
- **No deauthentication, ever.** `disconnect` said "the access point times the station out", and a
  `connect` while joined started a new join over the old association. The AP acknowledged each
  authentication at the MAC layer and never answered: step 3. (Akuma joins without PMF, and the
  MT7925 assigns sequence numbers itself, so neither PMF nor rtw89's sequence-number trap applies.)
- **The daemon stopped (step 4), cause unknown.** It naps with `block_until_deadline` and is woken
  by `sched::wake`. ryzen's rtw89 daemon runs unpinned on all cores without this, so it is not
  plainly a general lost wakeup. Nothing recorded whether the thread was parked or runnable.
- Empty `wifi scan` output after the failed join was not a dead receiver: scans never ran (step 4),
  and a failed join clears the result list.

## Changes

- `akuma-net-nic` `queued.rs`: `brief()` retries a contended queue lock up to `BRIEF_TRIES` (1024)
  times before dropping; bounded, so the one-core guarantee holds.
- `mt7925_sta.rs`: deauthenticate (`sta::deauth`, reason 3, new in `akuma-ieee80211`) before a
  rejoin and on disconnect; the daemon is pinned to core 0, where it ran on every `nosmp` boot.
- Instrumentation: `[mt7925] link:` adds `rxq dropped`, `txq dropped` and `laps`; a `/dev/wifi0`
  request that finds no lap for 1 s logs `[mt7925] daemon stalled: last lap N ms ago, laps L,
  parked|not parked`.
- yoga7 `grub.cfg` entry 11: entry 10 with `nosmp`, the A/B.

## Verify (next yoga boot, entry 10)

- `[mt7925] link:` lines keep rising for a long session; `rxq/txq dropped` stay near 0.
- A `wifi connect` while joined logs `deauthenticated from the access point`, then a join that
  is answered.
- If it fails again, the `daemon stalled` line says whether the wake was lost (`parked`) or the
  thread never ran (`not parked`); that decides the next step.

## Result: yoga7, entry 9, all 12 cores (2026-11-30)

- 82 of 82 probes passed over 14 min (one every 10 s from the workstation: DNS, an HTTPS GET
  of akuma.sh, a 0.5 MB download at ~180 KB/s), and the session ran over an hour on top of that
  with the user browsing. At the end: delivered 68 721, tx failed 0, **rxq dropped 6, txq dropped 0**.
- No `daemon stalled` line; the daemon ran its retry this time (see below). Whether pinning fixed
  the stall or it simply did not recur is not known — the heartbeat stays in to catch it.
- `wifi connect` while joined: `deauthenticated from the access point`, then the **same** AP
  (2.4 GHz, ch 1) acknowledged three rounds of authentication and answered none, as in boot 21.
  So the missing deauth was not the cause. The retry 1 s later picked the 5 GHz BSS of the
  same network (ch 56) and joined first try; no probe failed across it. The `wifi` CLI reported
  `failed: timeout` because it stopped waiting before the retry.

Still open:
- Why an AP ignores authentication right after it lost (or was told it lost) this station:
  an AP-side hold-off is likely; the fix may be a longer pause, or preferring another BSS
  after a failed rejoin (which the retry does by accident).
- `replayed 415` of 69 k frames (0.6 %; 12 in boot 21): duplicates dropped by the replay check,
  harmless if they are retransmissions; not yet checked against the retry bit.
- The `wifi` CLI should wait through one retry before reporting a failed join.

## Background

- klog boots 20 (one core) and 21 (all cores), p5 `/var/log/ryzen/`.
- `docs/archive/KIOSK_RS_WGPU_FRAMEBUFFER.md`: earlier "network connectivity was flaky" on one core.
