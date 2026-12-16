# Akuma: minimal native Bluetooth (amd64, yoga7's MT7925)

Started 2026-12-16 on `post-hanukkah-cleanup`. Current design:
[`../reference/subsystems/bluetooth.md`](../reference/subsystems/bluetooth.md). Procedure:
[`../runbooks/bluetooth.md`](../runbooks/bluetooth.md). Provenance:
[`../../crates/akuma-bt-mtk/PROVENANCE.md`](../../crates/akuma-bt-mtk/PROVENANCE.md).

## Goal

Discover, pair with and play A2DP audio to a headset from Akuma on the Yoga 7, with the kernel kept
to a transport. The host stack is the MIT/Apache bt-classic-rs, run unmodified on the Linux
`HCI_CHANNEL_USER` socket ABI.

## Milestones and state

| | Milestone | State |
|---|---|---|
| M1 | Controller init: firmware, `HCI_Reset`, version, BD_ADDR, from a cold boot | **Done on yoga7** 2026-12-16 (below) |
| M2 | Socket ABI: nonblocking, poll/epoll, exclusivity, cleanup on close | **Done on yoga7**: `hciprobe` 22 checks, 0 failures, plus a live inquiry |
| M3 | Discovery, pairing, SDP, reconnect | `userspace/bt` on bt-classic-rs. Discovery done on yoga7 (`bt scan`). Pairing/reconnect: host-tested against a bt-classic A2DP sink in an emulated air; waiting for headphones in pairing mode |
| M4 | Tone, WAV, then Akuma audio | `bt tone`, `bt play file.wav`, `bt play -` written; host test decodes the tone at the sink. Hardware: pending |
| M5 | Stability | Not started |
| M6 | Provenance audit | `PROVENANCE.md` written. Every new file carries an SPDX line |

## Design decisions

- **Glue owns socket state, the kernel registers a transport.** `akuma-syscalls-glue::bt` keeps the
  owner table and refcounts, using `akuma-bt-hci`'s rules. The amd64 kernel registers `BtOps` at boot
  only when its `Bluetooth` driver slot is filled. Every other kernel (AArch64, Taoxichuan, Shanghai,
  Denver) still answers `EAFNOSUPPORT` and needed no change beyond the new `FileDescriptor::BtHci`
  arm in the shared matches.
- **The fd variant carries `retain`/`release` function pointers**, the same pattern as `DevVmix`.
  `dup`, `fork` and `SCM_RIGHTS` keep the binding alive, and the last close releases it.
- **Readiness reuses the poll crate's `DevTun` state** (readable when queued, always writable), so
  `akuma-syscalls-poll` did not change.
- **No interrupts.** The xHCI driver is polled. A blocked `read` re-polls every 1 ms, and readiness
  checks drain the event ring.
- **Byte-stream reassembly** instead of trusting USB transfer boundaries. Each TD is one max-packet
  read, and packets are rebuilt from the HCI length fields. This copes with both controllers that
  coalesce and controllers that split.
- **Third xHCI slot.** It is a separate device context, four rings and DMA buffers in `.bss` beside
  the disk's and keyboard's. Events are routed in `next_event` the way the keyboard's are. `xhci::init`
  was split into `start` (controller bring-up) and the disk attach, so a machine with no USB disk
  (yoga7 boots from NVMe) can still run the controller for Bluetooth.
- **The kernel checks the controller itself before any user sees it.** It sends `HCI_Reset`,
  `Read_Local_Version` and `Read_BD_ADDR` and prints the answers. This is the M1 evidence, and it
  proves the event path without a userspace program.
- **MediaTek bring-up is a pure crate over two traits** (`Bus`: control transfers plus a delay;
  `Firmware`: random-access reads). The whole sequence is tested against a simulated MT7925.

## Evidence

**2026-12-16, yoga7, cold boot of GRUB entry 13** (`overlays/yoga7/cycle.py 13 --bt --delay 600`, kernel `8f651fca`,
`no-tests,vfat,ext4,linux-tid`, `bt` on the command line, firmware copied onto p5 from Pop's linux-firmware):

```
[bt] port 1 device 30c9:011c class ef speed 3
[bt] port 1: no Bluetooth HCI interface
[bt] port 5 device 0489:e111 class ef speed 3
[bt] HCI interface 0 int 0x81/16 bulk 0x82/0x02 mps 512
[bt] MediaTek controller: vendor setup
[bt] chip 0x7925 fw_ver 0x00004200 build 20260605184935 sections sent 1 skipped 2 wmt 170 in 177 ms
[bt] HCI_Reset ok
[bt] HCI version 13 rev 0x0518 LMP 13 manufacturer 0x0046 subver 0x2606
[bt] BD_ADDR 44:f7:9f:ca:e2:76
```

The camera (`30c9:011c`) on port 1 was looked at and passed over. Over ssh (wifi) in the same boot, `hciprobe`
passed all 22 socket checks (exclusive user channel, `EOPNOTSUPP`/`ENODEV`/`EBUSY`/`EINVAL` refusals, epoll
edge-triggered readiness, one H4 packet per read, rebind after close) and an 8-unit `HCI_Inquiry` found four
devices. Then `bt auto` took the controller and `bt status`, `bt scan 12` (six devices, names from EIR) and
`bt list` answered over `akuma.bt`. `bt scan` printed a device once per inquiry result; it now merges them by
address and prints at the end.

## Open

- Hardware evidence for M3 to M5: needs headphones in pairing mode beside yoga7.
- **Replace bt-classic-rs with our own stack, layer by layer** (decided 2026-12-16): bt-classic is ~36k code
  lines across four crates; a headphones-only A2DP source needs ~5k. The replacements keep bt-classic's
  interface, so `userspace/bt/src/headset.rs` and its tests stay unchanged, and bt-classic stays as a
  dev-dependency only, as the peer in the emulated air (`userspace/bt/src/air.rs`). Order: HCI + security,
  L2CAP + SDP, AVDTP, SBC last. Written from the Bluetooth SIG specifications only.
- SCO/eSCO (HFP) is out of scope: interface 1 stays at alternate setting 0.
- An ACL write waits synchronously for its bulk completion, with a 2 s budget. Under heavy A2DP
  that serializes writers behind the xHCI lock. Measure before changing it.
