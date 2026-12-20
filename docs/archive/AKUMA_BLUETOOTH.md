# Akuma: minimal native Bluetooth (amd64, yoga7's MT7925)

Started 2026-12-16 on `post-hanukkah-cleanup`. Current design:
[`../reference/subsystems/bluetooth.md`](../reference/subsystems/bluetooth.md). Procedure:
[`../runbooks/bluetooth.md`](../runbooks/bluetooth.md). Provenance:
[`../../crates/akuma-bt-mtk/PROVENANCE.md`](../../crates/akuma-bt-mtk/PROVENANCE.md).

**It took about 4 hours** from the start of the work to Bluetooth working on the metal: the kernel transport
(MediaTek firmware download, HCI over xHCI, the user-channel socket), the `bt` headphones manager on
bt-classic-rs, and the same day a Sony WH-CH720N paired, a tone heard and the Khorne video's sound played on
it (§ Evidence).

## Goal

Discover, pair with and play A2DP audio to a headset from Akuma on the Yoga 7, with the kernel kept
to a transport. The host stack is the MIT/Apache bt-classic-rs, run unmodified on the Linux
`HCI_CHANNEL_USER` socket ABI.

## Milestones and state

| | Milestone | State |
|---|---|---|
| M1 | Controller init: firmware, `HCI_Reset`, version, BD_ADDR, from a cold boot | **Done on yoga7** 2026-12-16 (below) |
| M2 | Socket ABI: nonblocking, poll/epoll, exclusivity, cleanup on close | **Done on yoga7**: `hciprobe` 22 checks, 0 failures, plus a live inquiry |
| M3 | Discovery, pairing, SDP, reconnect | **Done on yoga7** 2026-12-16 with a Sony WH-CH720N: pairing on the first page, an encrypted link, reconnect from the saved bond in 3 s |
| M4 | Tone, WAV, then Akuma audio | **Done on yoga7**: `bt tone` heard; then mpv's audio from the Khorne video through `bt play -`, heard with the picture |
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

**2026-12-16, yoga7, Sony WH-CH720N** (`88:92:CC:29:08:EB`, class `0x240404`). Entry 13 again, `bt auto`
started by hand:

- Discovery never showed the headphones in pairing mode (40 scans of 10 s): they were bonded to Pop on the same
  adapter and did not answer inquiry. Their address came from Pop's BlueZ store, and `bt pair` pages by address,
  which needs no discovery: `paired and connected; saved as wh-ch720n` on the first try, the link authenticated
  and encrypted, A2DP up a few seconds later at SBC 44.1 kHz stereo, bitpool 35. `/etc/bt/wh-ch720n` is `0600`.
- `bt tone 5`: heard. The `bt tone` straight after `bt pair` had failed with "no headphones streaming" because
  the stream comes up a few seconds after the link; `play`/`tone` now wait up to 15 s while headphones are
  connected.
- `bt auto` killed and started again: reconnected from the bond and streaming after 3 s, no pairing mode.
- Akuma audio: mpv (the kiosk bundle) with `--ao=pcm --ao-pcm-file=/proc/self/fd/3 --ao-pcm-waveheader=no
  --audio-samplerate=44100 --audio-channels=stereo --audio-format=s16`, fd 3 piped into `bt play -`, playing
  `/root/khorne-berserker.mp4` on the panel: heard on the headphones with the picture, 0 dropped frames,
  A/V sync +0.04 to +0.07 s. The pipe paces mpv: `bt` reads only as fast as the SBC encoder consumes.
  `mkfifo` on p5 is `ENOSYS` (ext2 has no FIFO nodes here), hence the fd.

**2026-12-17**: with named pipes ([`AKUMA_NAMED_PIPES.md`](AKUMA_NAMED_PIPES.md)) `bt auto` keeps the FIFO
`/run/bt.pcm` open, and `MPV_AO=bt kiosk-mpv /root/khorne-berserker.mp4` played through it with no wrapper
("clear as day"). After a reboot `bt auto` reconnected the headphones from the bond in 3 s.

The 11-minute run of 2026-12-16 ended with 0 dropped frames and the link up throughout, but `bt` logged 15 PCM
underruns of 7 SBC frames (~20 ms each) and 3 "controller packet rejected" (host stack refusing an incoming packet);
both are M5 items.

**2026-12-17, seek lag.** With Bluetooth in yoga7's default boot (entry 0 `bt`, herd's `bt auto`), every mpv
seek (`MPV_AO=bt`) froze the video and played old audio for about 1.5 s: mpv's log showed `avsync` jumping from
+0.04 s to +1.42-1.50 s and draining to normal, 0 frames dropped, with no underrun or link event in `bt`'s log.
mpv's raw-PCM output counts audio as played once it is written, and at a seek the pre-seek audio still queued
downstream plays out first: the FIFO's 64 KiB (0.37 s), `bt`'s 96-frame queue before the encoder (0.28 s), and
the headphones' own buffer. Fix: the kernel gained `fcntl(F_SETPIPE_SZ/F_GETPIPE_SZ)`, `bt` shrinks
`/run/bt.pcm` to 16 KiB (93 ms) when it opens it, and `TARGET_FRAMES` went from 96 to 48 (140 ms), cutting the
part we own from ~0.65 s to ~0.23 s. The headphones' buffer is not ours. A smaller encoder queue has less slack
against underruns; watch `bt`'s underrun count on the next long run.

**Correction (2026-12-17, later the same day): those queues were not the cause.** mpv's own verbose log
(`--log-file`, `-v`) shows its `pcm` output has a fixed device buffer of 65,536 samples (1.486 s at 44.1 kHz:
`[ao/pcm] device buffer: 65536 samples`), and after every seek it logs `starting AO` ~1.37 s after `playback
restart complete`, then the desync warning. `--audio-buffer=0.1` leaves it unchanged (tested headless on yoga7,
`--vo=null --volume=0` with a Lua script seeking every 3 s). The same clip through `--ao=alsa` (ALSA's OSS
plugin, `/dev/dsp`, HDA) has a 4,096-sample device buffer and `starting AO` at the restart itself, with no
desync. So the fix is not in the pipe or `bt` but in giving mpv a real-time output for Bluetooth: an OSS device
that `bt` drains (so ALSA's OSS plugin works as it does for the speakers), not `ao=pcm` into a FIFO.

The laptop has no `sound` feature in this kernel: the HDA driver is not involved. The PCM is encoded to SBC
in `bt` and leaves as ACL packets over the HCI socket and USB.

## Open

- M5: an hour of playback, a reboot with `herd enable bt` reconnecting unattended, headphones walked out of
  range and back.
- **bt-classic-rs stays** (decided 2026-12-17, reversing the 2026-12-16 plan to replace it layer by layer).
  It runs only in the `bt` daemon, never in the kernel, so a fault in it costs a disconnect, not the
  machine; coverage of `bt`'s tests shows about 4-7k of its ~22k executable lines ever run. Two things were
  done before the reversal and are kept for reference, not in the tree:
  - `akuma-sbc`, an SBC codec from A2DP 1.4 Appendix B (1,082 lines), swapped in through a
    `[patch.crates-io]` shim named `bt-classic-sbc`. Its frames were byte-identical to the SIG reference
    encoder's on 19,840 of 19,860 conformance frames and it decoded all 28 reference bitstreams. Commit
    `02a7b4c4`; removed in the next. A `package =` key in a `[patch]` entry is silently not applied; a
    patch needs a package of the same name.
  - Two thin-stack designs: `proposals/BT_THIN_STACK.md` and `proposals/BT_THIN_STACK_ASTRA.md`
    (about 2.5k lines for a headphones-only source).
- SCO/eSCO (HFP) is out of scope: interface 1 stays at alternate setting 0.
- An ACL write waits synchronously for its bulk completion, with a 2 s budget. Under heavy A2DP
  that serializes writers behind the xHCI lock. Measure before changing it.
