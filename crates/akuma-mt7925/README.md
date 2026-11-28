# akuma-mt7925

The MediaTek MT7925 (PCIe `14c3:7925`, the Yoga Slim 7 14AGP11's wifi) as pure logic:
`no_std`, `forbid(unsafe_code)`, no dependencies. It is a port of mt76's `mt7925e`
from FreeBSD main's copy (Linux v7.0, BSD-3-Clause-Clear; notice in `src/lib.rs`).
`docs/archive/AKUMA_WIFI_MT7925.md` explains why it is a port and not a replayed recording.

| module | mt76 counterpart |
|---|---|
| `regs` | `mt792x_regs.h`, `mt7925/regs.h`, the bits the driver touches |
| `hw` | `__mt7925_reg_addr` (fixed windows + L1/L2 remap), `mt76_rmw`/`set`/`clear`/`poll_msec` |
| `dma` | `mt76_desc`, `mt76_dma_alloc_queue`/`add_buf`/`kick`/`dequeue`/`rx_fill` |
| `fw` | `mt76_connac2_patch_hdr`/`fw_trailer` parsing, download modes |
| `mcu` | `mt7925_mcu_fill_message` headers, `msg_seq`, `mt7925_mcu_rxd`, NIC capability TLVs |
| `bringup` | `mt7925_pci_probe` → `mt7925_dma_init` → `mt7925e_mcu_init` → `mt7925_run_firmware` |

The glue (`crates/akuma-drivers-amd64/src/mt7925.rs`) provides a `Bus` (BAR0) and a `Mem`
(DMA statics below 4 GiB). This crate does the waiting by polling; the host interrupt stays off.

## Tests

```bash
cargo test -p akuma-mt7925 --target $(rustc -vV | grep '^host:' | cut -d' ' -f2)
# with the real firmware files (not in the tree): <dir>/mediatek/mt7925/*.bin
AKUMA_MT7925_FW=<dir> cargo test -p akuma-mt7925 --target ... --test sim_chip
```

`tests/sim_chip.rs` runs the bring-up against a model of the card. Register accesses
are replayed from `tests/golden/w0_load.txt`, which is Linux's own probe on yoga7
recorded by `overlays/yoga7/w0-trace.sh`. The rings are simulated: the model answers
commands as the firmware did and reassembles every firmware byte. It checks the
command ids and sequence numbers Linux sent.
