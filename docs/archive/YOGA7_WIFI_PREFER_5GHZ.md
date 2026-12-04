# yoga7: a join that settled on 2.4 GHz because one scan missed the 5 GHz AP

**Status (2026-12-04): fixed in the join policy; not yet verified on the metal.** The 2.4 GHz stall
itself (below) is not understood and is still open.

## Symptom

Boot 29 on yoga7 (`klog-29.all`, `docs/archive/YOGA7_SLOW_BOOT_AND_CONSOLE_RESET.md` § 4) joined the home
network on **ch 11 (2.4 GHz)**, leased an address, and then sent nothing for three minutes (`tx` flat at 10,
`rx` 111 → 165, `txq dropped 0`), so `curl` and `ssh` hung. After `wifi disconnect` / `wifi connect` the
station joined the same network on **ch 56 (5 GHz)** and worked. Earlier boots show the same split:
2.4 GHz associations carry climbing `replayed` counts and twice ended without a DHCP lease, while 5 GHz
associations behave.

**Boot 30 (2026-12-04, kernel `4e04e738`)** repeated it. The join took Onyxia on ch 1
(`62:d8:a4:8f:83:59`, the 2.4 GHz radio of the router whose 5 GHz radio is `…:83:61` on ch 56).
DHCP leased, then `clock: could not resolve pool.ntp.org` ran for minutes while tx and rx both
moved (192 tx, 221 delivered in the first minute). Then DHCP dropped and the user reconnected by
hand. Not a kernel regression: across boots 15-30, the join's channel predicts the outcome.

| join channel | boots | DNS / SNTP |
|---|---|---|
| 36, 44, 56 (5 GHz) | 15, 17, 19, 20, 24, 25, 28 | fine |
| 11 | 16, 18, 29 | resolved; 29 stalled later |
| 1, 4, 5 | 21, 26, 27, 30 | `could not resolve` for minutes (21: never synced) |

The router's 2.4 GHz radio moved from ch 11 (2026-12-02/03) to ch 1 (2026-12-04), which is why
this boot looked worse than the last.

## Cause

`akuma_mt7925::station::Reconnect::select_ap` already ranked 5 GHz above signal, so it never preferred
ch 11 over ch 56. It never saw ch 56: the first scan of that join (`scan: 26 beacons, 15 networks`) held
the SSID only on ch 11. Ch 56 is a DFS channel and is scanned passively, so one sweep can miss its beacon.
The rescan after the failed rejoin (`24 beacons, 17 networks`) found it. Nothing in the join policy ever
looked a second time while a 2.4 GHz candidate existed.

## Fix

A per-network band switch, on by default, carried from the profile file to the kernel:

- `/etc/wifi/<name>`: `prefer_5ghz = true|false`, default **true**; written to the file only when false.
  `wifi add` over an existing file keeps it. Between known networks of equal `priority`, `choose` takes the
  one seen on 5 GHz.
- `/dev/wifi0`: `connect ... [band=any | band=5ghz]`. When the word is absent the default is `5ghz`, so
  the tool writes only `band=any`, and a line from an older tool means the same as before
  (`akuma_wifi::cmd`, `CmdError::BadBand` → `EINVAL`).
- `akuma-mt7925`'s `Wanted::prefer_5ghz` gates the 5 GHz rank. In addition,
  `Reconnect::wants_5ghz_rescan` makes the join scan again, up to `RESCANS_FOR_5GHZ = 2` times, when the
  pick is 2.4 GHz and the scan holds no 5 GHz AP of the SSID at all. A 5 GHz AP that is in the scan but
  already failed is no reason to look again, and a BSSID pin decides the AP by itself
  (`mt7925_sta.rs` `look_for_5ghz`, which logs `join: only 2.4 GHz seen; rescanning for 5 GHz`).
- rtw89 parses the word and ignores it.

**Cost.** Up to two extra scans, only on a join whose scan saw the network on 2.4 GHz alone.

## Verified

- Host tests:
  - `akuma-wifi`: `connect_band_word_in_either_order`, round trips with `band=any`, and the fuzzer's
    random `prefer_5ghz`.
  - `akuma-mt7925`: `five_ghz_outranks_a_stronger_2ghz_ap_unless_turned_off` and
    `rescan_for_5ghz_only_when_none_was_seen`.
  - `userspace/wifi`: `prefer_5ghz_defaults_on_and_round_trips_off` and
    `choose_takes_5ghz_between_equal_priorities`.
- The amd64 kernel and the `wifi` binary build.
- On yoga7 the next boots' `[mt7925] join:` lines should name a 5 GHz channel. Not yet checked.

## Open

- Why a 2.4 GHz association, worst on ch 1-5, carries frames but not DNS, or stops transmitting: the station queued nothing, so
  netpoll or the sockets above it stopped producing. The next step is still netpoll counters in the
  `[mt7925] link:` report.
- No roaming: a station already joined on 2.4 GHz stays there until the link drops.

## Background

- `docs/archive/YOGA7_SLOW_BOOT_AND_CONSOLE_RESET.md` § 4 (the boot 29 findings)
- `docs/archive/AKUMA_WIFI_MT7925.md`, `userspace/wifi/README.md`, `docs/reference/subsystems/wifi.md`
