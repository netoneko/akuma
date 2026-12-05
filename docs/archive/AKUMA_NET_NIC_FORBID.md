# akuma-net-nic forbids unsafe (2026-12-05)

`akuma-net-nic` held all of networking's `unsafe`: 8 production sites. It now holds none and carries
`#![forbid(unsafe_code)]`. No site moved to another crate: `akuma-virtio` went from 5 to 3, because its two
`unsafe fn`s became a safe API, and the tree went from 346 sites to 336.

## What the sites were

| sites | where | what |
|---|---|---|
| 2 | `nic.rs` | `NetRaw::receive_begin` / `receive_complete`, `unsafe fn` because the device owns the buffer until completion |
| 2 | `rump_tap.rs` | the same two calls, on a caller's `&mut [u8]` passed through the safe `akuma_rump::RawNic` trait |
| 3 | `device.rs`, `loopback.rs` x2 | `slice::from_raw_parts` building smoltcp's `RxToken` from a pointer, so the rx frame and the `TxToken` could both borrow the device |
| 1 | `irq.rs` | `MmioReg::new(base + 0x60/0x64)` for the IRQ-context interrupt acknowledge |

(`queued.rs` had a ninth in a test, also gone.)

## What replaced them

- **The device owns its buffer, by type** (`akuma_virtio::net`). `receive_begin` takes a `'static`
  `FrameLease` (a slot of a BSS `FrameArena`, so allocated at a fixed address) and returns an `RxInFlight`
  that holds it and lets nothing reach it. `receive_complete` takes the same `RxInFlight` back, so it cannot
  be given another buffer, and checks the device id stamped on it. It returns the lease and the
  bounds-checked `(header, frame)` lengths, or the `RxInFlight` again if the device still owns it. An
  `RxInFlight` dropped before completion **leaks** its slot (`ManuallyDrop`): the slot stays marked
  borrowed, so it is never handed out while the device may still write it. Neither function had an unsafe
  operation in its body. The `unsafe fn` was only how the contract was stated.
- **The rump tap receives into its own slot** (`TAP_RX`) and copies the frame into the trait's buffer at the
  same offsets, so `akuma-rump`'s `TapNic` and its host tests are unchanged. A safe trait can no longer hand
  caller memory to DMA. That costs one copy of at most 2 KiB per frame on the deferred rump path.
- **Received frames are owned or borrowed disjointly** (`device::RxFrame`). A virtio frame is the slot's
  lease itself (`RxFrame::Slot`), so the `RxToken` borrows nothing and dropping it frees the slot for the
  next post (this replaces `rx_handed_up`). The Realtek, the queued wifi link and the test wire copy into
  `LoopbackAwareDevice::rx_scratch` (`RxFrame::Scratch`). The `RxToken` borrows that field while the `TxToken`
  borrows `external` and `loopback`, which are disjoint field borrows. Those devices dropped their own
  `rx_scratch` fields, so memory is unchanged. `LoopbackAwareRxToken` became an opaque struct.
- **The interrupt acknowledge is a handle** (`akuma_virtio::mmio::InterruptAck`, `Copy`, made from the
  validated `Transport`'s `MmioWindow`), recorded once in a `OnceCopy` for the IRQ path.

## Then akuma-virtio (3 -> 0, forbids)

Its last three sites were all one claim: "slot `i` of the recorded virtio-mmio window is device memory".
`probe.rs` formed `MmioReg::new(addr + 0x8)` from it, `Transport::at_slot` and the rng driver formed
`MmioWindow::new(slot, len)`. That record was written by the safe `set_virtio_window(base_va, ..)`, so the
claim rested on whoever called a safe function with an address.

- `akuma_primitives::addr::set_virtio_window` takes an **`MmioWindow`**, the one the mapper produced
  (`akuma_boot_amd64::paging::map_device_window`, whose `unsafe` makes the claim where the pages are mapped).
  Both amd64 kernels map the whole slot array as one window. Mapping pages the per-device loop already mapped
  rewrites the same leaves.
- `addr::virtio_slot_window(i)` hands out a bounds-checked `sub()` of it. Its one `unsafe` rebuilds the window
  from the record, which only `set_virtio_window` (from a window) writes, or which is AArch64's fixed
  `DEV_VIRTIO_VA` span from `DEV_WINDOW_SPANS`. Off AArch64 the default length is 0, so an unconfigured
  window yields no slot instead of an unmapped address. `clear_virtio_window` zeroes it too.
- `probe`, `Transport::at_slot` and `rng` read through slot windows; `akuma-virtio` forbids `unsafe`.

`akuma-primitives` went 11 -> 12, and the tree went 336 -> 334 sites, with 119 forbid crates.

## Verified

Host tests for `akuma-net-nic` (default, and with `rtl8169,rump`), `akuma-virtio` and `akuma-net`, and
clippy on all three, passed. The kernels built for aarch64 and for amd64 (yoga7's all-driver build).
Results on the metal follow.

## Background

- `docs/archive/AKUMA_NET_SPLIT.md`: why the crate exists.
- `docs/archive/UNSAFE_BOUNDARIES.md` item 3: device ownership expressed in types.
