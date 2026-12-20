# Wifi queue sizes: 16 frames and 64 tokens were too few (yoga7, 2026-12-18)

## Symptom

An agent downloading the FreeBSD and NetBSD install images on the yoga7 (MT7925, entry 14) saw the
transfer fall from ~700 KiB/s to ~250 KiB/s while the console filled with
`[mt7925] data tx: frame TX ring full`.

## What the log showed

`/var/log/ryzen/klog-163.all`, the `[mt7925] link:` lines over the evening:

- `tx failed` (the `ring full` drops) rose in three bursts to 2,349, each one all 64 TX tokens held
  for a moment and back to 0-8 afterwards: the card returns tokens, just not as fast as a burst
  takes them. mt76 keeps 8,192.
- `rxq dropped` climbed steadily to 4,324 and was still climbing: received frames thrown away
  because the 16-frame queue between the driver and the network stack was full. One TCP window
  arrives faster than the stack's poll drains 16 frames. This is what costs a download its rate.

## Change

| Buffer | Was | Now | Boot parameter |
|---|---|---|---|
| `akuma_net_nic::queued::FrameQueues`, each direction | 16 frames, fixed | 128 of a 256-frame static | `wifiq=N`, 1..256 |
| MT7925 TX0 tokens (`akuma_mt7925::tokens`) | 64, a `u64` bitmap | 256, `[u64; 4]` | `wifitx=N`, 1..256 |

Memory: the queue static is 768 KiB of `.bss` (was 48 KiB), the TX0 pool 512 KiB of DMA memory
(was 128 KiB), both whatever the parameter says. `FrameQueues` lost its `Default`: it may only be
a `static`, and its tests use statics for the same reason (a `Box::new` of it overflowed the test
thread's stack). The drivers drain the transmit queue by its live capacity, read from an atomic so
the per-lap read takes no queue lock.

The link line now prints the limits: `tokens held H/N` and `queues N`.

## Verified

- `akuma-mt7925` (token pool tests, 4 new) and `akuma-net-nic` (a capacity test, 1 new) pass
  their host tests and clippy.
- The yoga7 image builds; clippy on `akuma-drivers-amd64 --features all` reports only two
  findings older than this change (`wifi.rs` `EMPTY_SLOT`, `mt7925_sta.rs` `&mut` parameter).

## Open

- Measure a download on the yoga7 with the new defaults: `rxq dropped` and `tx failed` should
  stay near 0, and the rate should hold.
- Whether 128 is enough at full 802.11ax rates; `wifiq=256` is the ceiling without a rebuild.
