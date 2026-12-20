# Provenance: `akuma-bt-mtk` and Akuma's Bluetooth support

What was read, under which licence, and what each Akuma file owes to it.
The rule this work was held to: **no Linux kernel source other than the two
MediaTek files below, and no GPL/LGPL/AGPL source at all** — not to copy,
not to translate, not to "check a constant".

## Sources consulted

| Source | Revision | Licence (as verified) | Used for | Destination | How |
|---|---|---|---|---|---|
| Linux `drivers/bluetooth/btmtk.c` | tag `v6.18` | `SPDX-License-Identifier: ISC`, `Copyright (C) 2021 MediaTek Inc.` (see note 1) | MT79xx bring-up sequence, WMT framing and event decode, vendor register requests, firmware container layout, firmware file name | `src/setup.rs`, `src/wmt.rs`, `src/fw.rs`, `src/regs.rs` | Translated to Rust and restructured (below) |
| Linux `drivers/bluetooth/btmtk.h` | tag `v6.18` | `SPDX-License-Identifier: ISC`, `Copyright (C) 2021 MediaTek Inc.` | Register addresses, WMT opcodes and states, struct layouts, firmware names | `src/regs.rs`, `src/wmt.rs`, `src/fw.rs` | Translated |
| FreeBSD `sys/netgraph/bluetooth/drivers/ubt/ng_ubt.c`, `ng_ubt_var.h` | `main`, fetched 2026-12-16 | `SPDX-License-Identifier: BSD-2-Clause`, Copyright (c) 2001-2009 Maksim Yevmenkin | Cross-check of the USB HCI mapping (`UBT_HCI_REQUEST` = `0x20` to the interface; one event per interrupt transfer, one ACL packet per bulk transfer, validated by length) | `crates/akuma-bt-hci/src/usb.rs`, `reassembly.rs` | Read; nothing copied. The reassembly is Akuma's own and deliberately differs (it does not trust transfer boundaries) |
| `bt-hci-linux` 0.2.0 (crates.io, `embassy-rs/bt-hci`) | 0.2.0 | MIT OR Apache-2.0 | The socket calls a userspace stack makes: `socket(AF_BLUETOOTH=31, SOCK_RAW\|NONBLOCK\|CLOEXEC, BTPROTO_HCI=1)`, `bind` with a 6-byte `sockaddr_hci {family, dev, channel}`, `HCI_CHANNEL_USER = 1`, one packet per `read`/`write` with its H4 type byte | `crates/akuma-bt-hci/src/sock.rs`, `crates/akuma-syscalls-glue/src/bt.rs` | Constants and layout taken as interface facts; implementation independent |
| `bt-classic-rs` (`MatMaul/bt-classic-rs`) | commit `2bcbcff2b743db1b72b645aa27db2217c002834d` | MIT OR Apache-2.0 (`LICENSE-MIT`, `LICENSE-APACHE`) | The userspace host stack to run; its SBC tables are from the A2DP specification (Appendix B), per `bt-classic-sbc/src/tables.rs` | Not vendored | Built and run unmodified as a userspace program |
| Bluetooth Core Specification v5.4, Vol 4 Part A (UART/H4 packet indicators) and Part B (USB transport) | 5.4 | Bluetooth SIG specification | Packet types, header layouts, the control/interrupt/bulk mapping, `bmRequestType 0x20` | `crates/akuma-bt-hci` | Independent implementation |
| USB 2.0 specification, ch. 9 | 2.0 | USB-IF specification | Descriptors, standard requests | existing `akuma-usb`, `xhci_bt.rs` | Independent implementation |

Nothing else was opened. In particular **not** read: `drivers/bluetooth/btusb.c`,
anything under `net/bluetooth/`, Linux USB core sources, Linux kernel headers
(`include/net/bluetooth/*`, `include/linux/usb*`), BlueZ, or any
mailing-list patch. The two MediaTek files reference functions defined
elsewhere in Linux (`__hci_cmd_send`, `__hci_cmd_sync`, `usb_control_msg`,
`request_firmware`, ...); those were **not** followed. What they do here is
independently implemented from the specifications above:

- `__hci_cmd_send(hdev, opcode, ..)` on a USB controller: an HCI command as a
  control-OUT class request (`0x20`) to the HCI interface (Core v5.4 Vol 4 Part B).
- `usb_control_msg(udev, pipe, request, requesttype, value, index, ..)`: an
  ordinary USB control transfer (USB 2.0 §9.3); the argument order is how
  the MediaTek code's calls were read into setup packets.

### Note 1: the licence of `btmtk.c`

The file's SPDX line and copyright header say **ISC** (MediaTek Inc., 2021),
and that is the licence this translation relies on. The same file also
contains `MODULE_LICENSE("GPL")` and `EXPORT_SYMBOL_GPL`; those are Linux
module-loader metadata, not a licence grant for the source text, and the file
header governs it. The use of this file was explicitly authorized by the
project owner for this work, on the strength of that ISC header; the
discrepancy is recorded here so a later reviewer sees it was noticed.

## What was translated, and how it changed

| Upstream | Akuma | Changes |
|---|---|---|
| `struct btmtk_patch_header`, `btmtk_global_desc`, `btmtk_section_map`, `MTK_FW_ROM_PATCH_*` | `fw::Header`, `fw::Section` | Fallible parsers over bytes; bounds checks against the file length that upstream does not make |
| `btmtk_fw_get_filename` | `fw::file_name` | Writes into a fixed buffer, no `snprintf` |
| `btmtk_setup_firmware_79xx` | `setup::download` | Same query / 250-byte chunk / flag 1-2-3 sequence and retry count; reads the file in place through a trait |
| `btmtk_usb_hci_wmt_sync`, `btmtk_usb_submit_wmt_recv_urb`, `btmtk_usb_wmt_recv` | `setup::wmt_sync`, `wmt::{command, Event}` | URB + wait-on-bit became a synchronous loop: send, then poll vendor request 1 / value 48 every 500 us |
| `btmtk_usb_reg_read`, `btmtk_usb_uhw_reg_read/_write` | `regs::{reg_read, uhw_read, uhw_write}`, `setup::{reg_read, uhw_read, uhw_write}` | Setup packets as data |
| `btmtk_usb_subsys_reset` | `setup::subsys_reset` | Returns `ResetTimeout` where upstream logs and continues |
| `btmtk_usb_setup` (MT79xx path) | `setup::setup` | MT7663/MT7668 path, coredump registration, MSFT/AOSP flags and the ISO interface are not carried |
| `btmtk_usb_shutdown` | `setup::shutdown` | |

Akuma's own (BSD-2-Clause): `src/lib.rs` (the `Bus`/`Firmware` seams, the
error type), `src/sim.rs` (the simulated controller and every test), all of
`akuma-bt-hci`, the glue `bt` module, and the xHCI wiring
(`crates/akuma-drivers-amd64/src/xhci_bt.rs`).

## Dependencies

`akuma-bt-mtk` depends only on `akuma-bt-hci`; `akuma-bt-hci` only on
`akuma-usb`. Both are in-tree, BSD-2-Clause, `no_std`, no third-party crates.

## Firmware

`mediatek/mt7925/BT_RAM_CODE_MT7925_1_1_hdr.bin` comes from the
`linux-firmware` collection on the target machine, under MediaTek's own
firmware licence (`LICENCE.mediatek` there), which is separate from any
driver's licence. **It is not committed to this repository and not
redistributed by it**: the kernel reads it from `/lib/firmware/` on the
machine's root filesystem, where the operator put it (as for the MT7925 wifi
firmware, `docs/archive/AKUMA_WIFI_MT7925.md`). Anyone building an image that
*includes* it must follow that licence's redistribution terms.

Checked 2026-12-16 on yoga7 (`/usr/share/doc/linux-firmware/licenses/LICENCE.mediatek.gz`; the file belongs to
the `linux-firmware` package there): MediaTek "grants permission to use and redistribute aforementioned firmware
files for the use with devices containing MediaTek chipsets, but not as part of the Linux kernel or in any other
form which would require these files themselves to be covered by the terms of the GNU General Public License or
the GNU Lesser General Public License", without warranty. Loading it into that machine's own MT7925 is that use.
`overlays/yoga7/cycle.py --bt` copies it from Pop's `/lib/firmware` onto p5 on the machine itself, so it never
passes through the workstation or this repository.
