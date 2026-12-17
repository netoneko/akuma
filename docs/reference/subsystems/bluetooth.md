# Bluetooth (amd64)

Stability: **C** — new (2026-12-16); the USB transport and socket ABI have host tests and a
QEMU passthrough rig, and the MediaTek bring-up has a simulated-controller suite. Hardware
evidence is recorded in the archive doc.

## Shape

The kernel is a **transport**. It carries HCI packets between one USB Bluetooth controller and one
userspace owner, and does nothing else. It has no L2CAP, no pairing, no profiles and no BlueZ
emulation. The host stack is a userspace program on the Linux user-channel ABI: `userspace/bt`, on
bt-classic-rs, which is being replaced layer by layer behind its own interface. SBC already is
(`userspace/akuma-sbc`, through a `[patch.crates-io]` shim named `bt-classic-sbc`).

```
 userspace host stack (bt-classic-rs, hciprobe)
        │  socket(AF_BLUETOOTH, SOCK_RAW, BTPROTO_HCI); bind {31, dev 0, HCI_CHANNEL_USER}
        │  one H4 packet per read/write, epoll/poll readiness
 akuma-syscalls-glue::bt       socket state: refcounts, exclusive owner, errno mapping
        │  BtOps (registered by the kernel at boot)
 akuma-kernel-amd64::drivers   `Bluetooth` class slot (absent → EAFNOSUPPORT)
        │
 akuma-drivers-amd64 xhci::bt  third xHCI slot: EP0 / interrupt IN / bulk IN / bulk OUT
        │  akuma-bt-hci (H4, USB mapping, reassembly, queue, socket rules)
        │  akuma-bt-mtk (MediaTek MT79xx firmware bring-up, before HCI is usable)
 USB controller (yoga7: MT7925, 0489:e111)
```

| Crate | Owns | `unsafe` |
|---|---|---|
| `akuma-bt-hci` | H4 framing and write validation, the USB HCI endpoint and class-request mapping (Core v5.4 Vol 4 Part B), byte-stream reassembly of events and ACL, the bounded packet queue, the `sockaddr_hci` and binding rules | forbidden |
| `akuma-bt-mtk` | MT79xx chip identification, WMT commands and events, firmware container parsing and download, function on/off, subsystem reset | forbidden |
| `akuma-syscalls-glue::bt` | the fd variant's lifetime, the owner table, read/write/poll | (glue) |
| `crates/akuma-drivers-amd64/src/xhci_bt.rs` | enumeration, the rings, the event routing, the kernel's own init checks | forbidden (crate) |

## Rules

- **Only the user channel is offered.** `HCI_CHANNEL_RAW`, `MONITOR` and `CONTROL` give
  `EOPNOTSUPP`, so nothing can share the controller with the owner.
- **One owner per controller.** A second `bind` gives `EBUSY`. The binding follows the open file
  description across `dup` and `fork`. When the last reference closes, the binding is released and
  the controller gets an `HCI_Reset`, so the next owner starts clean.
- **One packet per call.** A read returns one whole packet, type byte first. A buffer that is too
  short truncates the packet, as Linux's raw socket does. A write must hold exactly one well-formed
  command or ACL packet. A length mismatch gives `EINVAL`, an event or other type gives
  `EOPNOTSUPP`, and an oversized ACL packet gives `EMSGSIZE`.
- **Readiness.** The socket is always writable, and readable while a packet is queued. Edge-triggered
  epoll (tokio's `AsyncFd`) works because every new packet is a new edge.
- **Inbound does not trust transfer boundaries.** Events and ACL packets are rebuilt from their own
  length fields. A short transfer ends a packet, and a packet that ends early is dropped and counted
  rather than delivered.
- **Polled, like the rest of the xHCI driver.** A read, a readiness check or a blocked reader's 1 ms
  tick drains the event ring under `try_lock`. There is no interrupt.
- **The queue is static** (32 KiB in `.bss`). When it fills, new packets are dropped and counted.
  Nothing is allocated per packet.
- **Firmware is never in the tree.** The MediaTek patch is read from
  `/lib/firmware/mediatek/mt7925/BT_RAM_CODE_MT7925_1_<n>_hdr.bin` on the root filesystem, under
  MediaTek's firmware licence.

## Enabling

`bt` on the kernel command line. The driver is the `bluetooth` feature of `akuma-drivers-amd64`, in
`all` and in `headless` (`storage-and-input`). A kernel built without the feature, and every other
kernel, answers `socket(AF_BLUETOOTH, …)` with `EAFNOSUPPORT`. A kernel built with it opens the
socket either way. Without the token, or without a controller, `bind` gives `ENODEV`.

When the xHCI already runs for a USB root disk, the controller is found on another port of that
xHCI. Otherwise each xHCI is started in turn, and the ones without a Bluetooth controller are halted
again.

## Provenance

The MediaTek sequence is translated from Linux `drivers/bluetooth/btmtk.{c,h}` at v6.18. Those files
carry an ISC header, and their use was explicitly authorized. No other Linux source and no copyleft
source was read. The full ledger is `crates/akuma-bt-mtk/PROVENANCE.md`.

## Background

- `docs/archive/AKUMA_BLUETOOTH.md`: the build-out, the evidence, and what is open.
- `docs/runbooks/bluetooth.md`: bring it up and test it.
