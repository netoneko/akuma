# Wifi on the MediaTek MT7925 (yoga7): where the driver comes from, and why

**Status, 2026-11-28: W0 done** (§8), **W1 done on the metal** (§10, §11). This records the decisions made
before W0 and the reasons for them, so the port does not reopen them. The
machine is [`AKUMA_YOGA7.md`](AKUMA_YOGA7.md).

## 1. The chip

| | |
|---|---|
| Device | MediaTek **MT7925**, Wi-Fi 7 (802.11be), 2×2, PCIe `14c3:7925`, Lenovo sub `17aa:e0ff` |
| Bus | PCIe Gen2 x1; BAR0 2 MiB @ `0xb0600000`, BAR2 32 KiB @ `0xb0800000` (on yoga7) |
| Generation | MediaTek **connac3**: the same family as MT7921/MT7922 (connac2) on the host side, newer firmware interface ("unified" `UNI_CMD` MCU commands) |
| Linux driver | `mt7925e`, on top of `mt7925_common` → `mt792x_lib` → `mt76_connac_lib` → `mt76` → `mac80211` |
| Firmware | `mediatek/mt7925/WIFI_MT7925_PATCH_MCU_1_1_hdr.bin` (ROM patch, 198 KB) and `mediatek/mt7925/WIFI_RAM_CODE_MT7925_1_1.bin` (WM RAM code, 1.25 MB), build 20250305 on yoga7. MediaTek's redistributable licence from linux-firmware; **not committed to this repository**, like rtw89's |
| Bluetooth | the same card's USB function, `0489:e111`. Out of scope |

## 2. Decision: there is no NetBSD driver, so we follow mt76

The request was to port "the same driver from NetBSD". **No BSD has one**
(checked 2026-11-28 against upstream source trees):

| source | MT7925 driver? |
|---|---|
| NetBSD `sys/dev/pci`, `sys/dev/usb` | **no**. `pcidevs` names the ID (`MEDIATEK MT7925 0x7925`, with MT7921/7922/7927/7996), but no driver attaches to any of them. NetBSD's wifi drivers are `iwm`, `iwn`, `rtwn`, `athn`, `run`, `ral`, `wpi` |
| OpenBSD `sys/dev/pci` | **no** (its only MediaTek wifi is `mtw`, the USB MT7601U) |
| FreeBSD | **yes, but it is Linux's**: `sys/contrib/dev/mediatek/mt76/` is an unchanged vendor import of Linux mt76, `mt7925/` included, built through FreeBSD's LinuxKPI shim |
| Linux | `drivers/net/wireless/mediatek/mt76/`, the upstream |

So the only open driver is **mt76**, and we follow it. The akuma repo's
`userspace/rumpkernel/src-netbsd` is rump's trimmed NetBSD for the TCP/IP
stack and was never a source for drivers.

Considered and rejected:

- **Run a NetBSD driver through rump** (as the TCP/IP stack is). There is no
  driver to run.
- **Run mt76 through a LinuxKPI-style shim**, as FreeBSD does. It would bring
  in `mac80211`'s model (rate control, aggregation sessions, power save, MLO)
  behind a shim several times the driver's size, and it would make Akuma's
  wifi the only subsystem written to another kernel's API. Akuma already
  has the station side (`akuma-ieee80211`, `akuma-wpa`, `akuma-wifi`); it
  needs only the radio. That is the same decision rtw89 made.
- **A USB dongle with a small, well-understood chip** instead. Still possible
  as a fallback (it was ryzen's §6 option too), but the point is the laptop's
  own card.

## 3. Licence

Every mt76 file checked carries `SPDX-License-Identifier: BSD-3-Clause-Clear`:
`mt7925/pci.c`, `mt7925/mcu.c`, `mt792x_dma.c`, `mt76_connac_mcu.c`,
`dma.c`. That is BSD-3-Clause with an explicit statement that no patent
licence is granted. It is permissive and compatible with this repository, and
simpler than rtw89, which is GPL-2.0 OR BSD-3-Clause and taken under BSD-3.

Rules, as for `akuma-rtw89`:

- The new crate keeps the mt76 copyright notice and the licence text in its
  `src/lib.rs` and its README § "Licence of the source it follows".
- Register names, struct layouts and command ids are named as mt76 names them,
  so a reader can go from our code to theirs line by line.
- **The source followed is FreeBSD main's copy** (user's decision,
  2026-11-28): `sys/contrib/dev/mediatek/mt76/` at FreeBSD
  `7a5d7dfa3f50` (main on 2026-11-28). Its last vendor import, `63a40b65c9be`
  (2026-04-18), is Linux **v7.0** (`028ef9c96e96`); the three mt76 commits
  since are FreeBSD build glue plus one mt7925 detach fix (`482fda981493`).
  Check it out in `~/.akuma/src/mt76`, outside the repo. Citations in the
  crate name the FreeBSD path and that commit.
- **The trace comes from Linux 6.16**, the kernel on yoga7, which is older than
  v7.0. Where W1's golden trace and the followed source disagree, diff the
  `mt7925/`, `mt792x_*` and `mt76_connac*` files between v6.16 and v7.0
  before deciding which one is right. The trace says what the chip accepted;
  the source says what is current.
- The **firmware blobs** are not ours to commit. A
  `fetch-firmware.sh` (as in `overlays/ryzen/`) copies them from the box's
  `/lib/firmware/mediatek/mt7925/` into the staged root.

## 4. Why this chip is less work than rtw89

On the RTL8852CE, after the firmware was ready, Linux's start ran ~17 000
register accesses and 45 H2Cs, most of it MAC/BB/RF init and calibration.
That could not reasonably be ported, so `akuma-rtw89` **replays a recording**
of it (`seq/up.seq`, `JOIN1..4`) and patches run-time fields into it.

The MT7925 is a **firmware-offload ("soft-MAC with a fat MCU") chip**. On the
host side, mt76 does PCIe/DMA setup, downloads two firmware images, and then
talks to the chip through MCU commands; calibration, channel switching and
scanning happen in firmware. From the source (`mt7925/main.c`,
`mt7925/mcu.c`, `mt792x_dma.c`), the host's job is:

| step | mt76 functions | Akuma's piece |
|---|---|---|
| PCI: BARs, bus master, ASPM off | `mt7925_pci_probe`, `mt76_pci_disable_aspm` | `akuma-pci`, `MmioWindow` |
| WFSYS reset | `mt792x_wfsys_reset` | pure crate, behind `Bus` |
| WFDMA rings | `mt792x_dma_init`: TX data ring (`MT7925_TXQ_BAND0`, 2048 entries), MCU WM ring (TX ring 15, 256), FWDL ring (TX ring 16, 128); RX MCU-event ring (512) and RX data ring (1536) | descriptors and indices in the pure crate; storage in `akuma-dma` `DmaArray`s |
| firmware download | `mt792x_load_firmware`: ROM patch (patch semaphore, header, sections over FWDL) then RAM code (`mt76_connac2_load_ram`), then start | pure crate: container/header parsers + the download plan, like `akuma-rtw89::fw` |
| post-boot config | `mt7925_load_clc` (country/regulatory data), `mt7925_mcu_set_channel_domain`, `mt7925_mcu_set_rate_txpower`, `mt7925_mcu_fw_log_2_host` | a short, fixed MCU command sequence |
| interface | `mt7925_add_interface` → dev info / BSS info `UNI_CMD`s | MCU TLV builders |
| **scan** | `mt7925_mcu_hw_scan` / `cancel_hw_scan`: the firmware scans; beacons and probe responses come up the RX data ring | `akuma-ieee80211::beacon` parses them, as now |
| before auth | `mt7925_mgd_prepare_tx` → `mt7925_mcu_set_roc` (remain on channel; the grant comes back as an event, `mt7925_mcu_roc_handle_grant`) | station state machine waits for the grant |
| join | `mt7925_mcu_add_bss_info`, `mt7925_mcu_sta_update` (station record) on association | MCU TLV builders |
| keys | `mt7925_set_key` → `mt7925_mcu_add_key`: CCMP in hardware | `akuma-wpa` derives PTK/GTK, the driver installs them |
| data | TX descriptor (`mt76_connac3_mac.h` TXD) + ring; RX descriptor (RXD) | pure crate `tx`/`rx`, as in `akuma-rtw89` |

**So the default is to port the code, not replay a recording.** The MCU
commands are TLV structures documented by their C definitions in
`mt76_connac_mcu.h` and `mt7925/mcu.h`. A builder per command, checked
byte-for-byte against the recording, replaces rtw89's `script` module.
A recording replay stays the fallback for any part that turns out to be opaque.

What we deliberately leave out, as rtw89 did: 802.11n/ac/ax/be rate tables
beyond what association requires, A-MPDU/BA sessions (`uni_tx_ba`/`uni_rx_ba`)
until throughput matters, power save, MLO, sched scan, AP/monitor modes,
testmode, debugfs, ACPI SAR, and Bluetooth coexistence beyond the firmware
default.

## 5. Where the code goes

Mirrors rtw89 exactly:

| | |
|---|---|
| `crates/akuma-mt7925` (new) | pure: register offsets (`regs`), the firmware container and headers (`fw`), the WFDMA descriptor/ring logic (`dma`), MCU command builders and event parsers (`mcu`), TXD/RXD (`tx`, `rx`), the bring-up sequence (`bringup`), all through a `Bus` trait (MMIO reads/writes, delay) and `fw::Source`. `no_std`, no allocation, **`forbid(unsafe_code)`**, budget 0 in `docs/reference/unsafe-budget.json`. Named for the chip it owns; if MT7921/7922 support follows, the shared connac part splits out then, not before |
| `crates/akuma-drivers-amd64/src/mt7925.rs`, `mt7925_sta.rs` (new) | the MMIO/DMA half, beside `rtw89.rs`/`rtw89_sta.rs`: BAR mapping via `pci::map_bar_window`, rings in `DmaArray`, the IRQ/poll loop, the station glue. `forbid(unsafe_code)` like the rest of that crate |
| `akuma-drivers-amd64` features | **a feature of its own**. Today `wifi` pulls `akuma-rtw89` in; split it so `wifi` is `/dev/wifi0` + station + `wifisim` and `rtw89` / `mt7925` are each a driver feature (the one-feature-per-driver rule). Both register in the existing **wireless** class slot; the machine half gets no `cfg` |
| `akuma-wifi` | `radio=mt7925` in the status grammar (`none | sim | rtw89` today) |
| unchanged | `akuma-ieee80211` (frames, join state machine), `akuma-wpa` (4-way + group key, in the kernel: no supplicant), `userspace/wifi`, `/dev/wifi0` |

Allocation: none on the data path. Ring storage is static (`DmaArray`), the
firmware is streamed from the file in FWDL-ring-sized chunks (as
`akuma-rtw89::fw::Source` does), and MCU commands are built into a fixed
buffer.

## 6. Stages

Same numbering as rtw89 (`AKUMA_AMD64_ON_RYZEN_LAPTOP.md` §5) so the two can be
compared.

| stage | work | done when |
|---|---|---|
| **W0** | On yoga7 under Linux: mmiotrace of `mt7925e` loading, scanning and joining (`w0-trace.sh` adapted; it runs detached because unloading the driver drops ssh, and writes to disk). Dump firmware headers. Pin the mt76 source tag | trace + summary in the run directory; this doc gets the numbers |
| **W1** | `akuma-mt7925`: reset, WFDMA, patch + RAM download, NIC capability; `tests/sim_chip.rs` replays W0's trace (every write matches in register and value; ring addresses excepted) and models the rings, with the real files when `AKUMA_MT7925_FW` is set (§10) | `[mt7925] fw ready` and the card's MAC on the framebuffer (`overlays/yoga7` entry 0). **Passed 2026-11-28**, boots 1 and 2 (§11) |
| **W2** | post-boot config, add interface, hw scan, RX data ring | SSIDs/BSSIDs from beacons in dmesg |
| **W3** | ROC, auth/assoc TX + RX, BSS/STA records | associated |
| **W4** | EAPOL through `akuma-wpa`, key install, CCMP data both ways | DHCP lease over wifi |
| **W5** | the network link on the loop | ssh into Akuma on yoga7 over its own wifi |

W0 needs only Linux and can start before the disk (`AKUMA_YOGA7.md` §4)
is ready. W1 and later need the boot loop.

## 7. Decisions taken before implementation (user, 2026-11-28)

| question | answer |
|---|---|
| How W0 captures without losing ssh | **A detached script**, as on ryzen: started over ssh, it unloads `mt7925e`, traces load → scan → join to disk, reloads the driver, and ssh returns. A wedge costs a manual power cycle |
| Which source to follow | **FreeBSD main's mt76** (§3: Linux v7.0 underneath) |
| Access point security | **WPA2-PSK or mixed WPA2/WPA3**: `akuma-wpa` as it is, no SAE needed |
| Feature layout | **Split now**, in the first implementation commit: `wifi` becomes `/dev/wifi0` + the station + `wifisim`; `rtw89` and `mt7925` are driver features, both in `all`, so ryzen's default build is unchanged. A build that names `wifi` explicitly adds `rtw89` |

## 8. W0 results, 2026-11-28

Script: [`overlays/yoga7/w0-trace.sh`](../../overlays/yoga7/w0-trace.sh)
(from ryzen's, see its header). Two runs, both unattended over ssh, each
back on the network within 30 s. The data stays off the repository, in
`~/.akuma/yoga7-w0/` on the workstation and `/var/tmp/akuma-w0/` on yoga7
(it holds the card's MAC):

| run | what | recorded |
|---|---|---|
| `20261128-185512-load` | mmiotrace: unbind → bind (probe + firmware download) → `ip link up` → down | **6 324 MMIO accesses** (1 940 R, 4 384 W) on BAR0 only (2 MiB @ `0xb0600000`; BAR2 is never mapped). 6 092 of them are in `0xd4xxx`, the WFDMA host block. 476 MCU sends, 233 MCU events, 961 IRQs |
| `20261128-185626-join` | mt76 `reg_rr`/`reg_wr` tracepoints (no mmiotrace) while NetworkManager joins the WPA2 network | **21 417 bus-op accesses** (7 450 R, 13 967 W; ring indices excluded, see the script). 585 MCU sends, 456 events, 563 RX descriptors, 7 mgmt TX + 7 mgmt RX (auth, assoc req/resp, ADDBA actions), 2 key installs. Associated 5 s after NM got the card |

What the numbers already settle:

- **The start is small.** Load, download and start come to 6 324 register
  accesses, against rtw89's ~17 000 after `fw ready` alone. That supports
  porting over replaying (§4).
- **Rings as the source says.** MCU commands go on TX ring 15 (`MT7925_TXQ_MCU_WM`):
  163 at load, 272 for a full join. The firmware goes over ring 16 (`MT7925_TXQ_FWDL`):
  313 chunks, 1 275 392 bytes, the same in both runs. Every event arrives on RX
  queue 1 (`MT_RXQ_MCU`).
- **Binding to `wlp192s0` takes 2–3 s**, the firmware download included.
- **Keys:** each install is one 124-byte command, UNI `0x03`
  (`STA_REC_UPDATE`) carrying the key TLV, issued from `wpa_supplicant`'s task
  inside `mt7925_mcu_add_key`. `redact` zeroed both past their 48-byte header
  (verified), plus 18 occurrences of the network's name.
- **The firmware changed after boot.** yoga7 booted with build `20250305`;
  both runs loaded `20260605` (the linux-firmware package was updated on disk
  in the meantime). The trace is of the newer one, whose sha256s are in each
  run's `fw-files.txt`. Akuma ships whichever file `fetch-firmware.sh` copies;
  pin it to these hashes.

## 9. Open questions

- What exactly the RAM firmware needs before it accepts a scan. The CLC
  (country) blob is loaded from inside the RAM code file in `mt7925_load_clc`;
  whether a scan works without it is to be measured.
- Whether `UNI_CMD` responses are synchronous enough to poll (sequence
  numbers on the MCU event ring) or need the IRQ. rtw89 polled.
- IOMMU state at handoff, which matters for the first DMA (`AKUMA_YOGA7.md` §1).
- Whether hardware CCMP covers group keys on this firmware the same way
  (`mt7925_mcu_add_key` with a group key index).

## 10. W1, as written (2026-11-28)

Code: `crates/akuma-mt7925` (pure) and `crates/akuma-drivers-amd64/src/mt7925.rs`
(glue, boot token `mt7925`, feature `mt7925`). What it does, in mt76's order:
`fw_pmctrl`/`drv_pmctrl`, chip id, `EMI_CTL` sleep protection, `wfsys_reset`,
`dma_init` (five rings), `mcu_init` (own handshake, L0s off), the ROM patch
under the semaphore, the RAM code, `FW_START`, `FW_N9_RDY`, then
`CHIP_CONFIG(NIC_CAPA)` for the MAC. Then it shuts the card down: DMA off, the
chip handed back to its firmware, PCI bus mastering off. W1 has no use for running
firmware yet.

Choices made while writing it, and why:

- **Polled, host interrupt off.** Linux's IRQ handler and tasklet only mask,
  acknowledge and schedule. The driver does the two acknowledgements that matter
  (`HOST_INT_STA`, `MCU_CMD`) itself, while it waits. That settles §9's second
  question for the download, where the answer to each command is found by its
  sequence number on the event ring. Whether the same works for scan results is W2's
  question.
- **Linux's ring sizes, smaller buffer pools.** The `ring_size` registers are
  in the trace, so they stay (2048/256/128/512/1536). The buffers do not:
  8 command, 16 download, 32 event and 128 frame buffers, with entry *i* using
  buffer *i* mod *K*. An RX entry is given back to the chip only once the
  entry *K* behind it has been consumed, so the chip never owns more than *K*
  entries (`dma::tests::rx_window_never_exceeds_the_pool`). That is 500 KiB of
  `.bss` where Linux uses 4 MiB of pages.
- **32-bit DMA addresses.** The descriptors carry 32-bit buffer pointers, so the
  glue refuses to start if any static ends above 4 GiB. In the default image
  they sit at about 32 MiB physical.
- **One test instead of three.** The planned `golden_trace.rs`, `sim_chip.rs`
  and `real_firmware.rs` became one, `tests/sim_chip.rs`: register replay
  and ring model share a single chip, because which ring traffic comes next
  depends on where the replay has reached. The fixture
  (`tests/golden/w0_load.txt`) is run A from `pci_probe` to the `FW_N9_RDY`
  read: 88 accesses once the interrupt registers (`d4200 d4204 d41f0 10188`)
  and the ring indices are left out, because Linux makes those from its
  interrupt path. It holds no MAC address and no network data.
- **Sequence numbers are checked.** `FW_SCATTER` takes a sequence number and
  sends no header, so the recorded commands go 1, 2, 13, 8, 9, 10, 15, 5, 14, 8, 9.
  The simulated run reproduces that list exactly. It pins `msg_seq`'s skip-zero rule
  and the chunk count (313 chunks, 1 275 392 bytes with the real files).

Verified on the host: 21 unit tests, and 5 sim-chip runs: the full
bring-up, an already-loaded patch, a refused semaphore, a silent firmware, and
the real files from yoga7. A single changed bit in a recorded write fails the
replay. Built: the amd64 default image and `headless`. Checked: `headless` with
`wifi` only, with `mt7925`, and with `rtw89`.

**Not verified: the metal.** Nothing here has touched a real MT7925. The first run
is `overlays/yoga7` entry 0, which needs the install on yoga7 (`install.sh`,
the user's step). What it can show that the host could not: whether the chip
answers the polled waits as the model does, the IOMMU and bus-master state at
handoff (§9), and the time the download takes.


## 11. W1 on the metal (2026-11-28)

Two boots of `overlays/yoga7` entry 0 (root on p5, `klog` to `/var/log/ryzen/klog-N.all`), read
back from Pop. Both identical for the card:

```
[mt7925] root port command was 0x0000000000000007
[mt7925] arrived: CONN_ON_LPCTL 0x0000000000000000
[mt7925] arrived: CONN_ON_MISC 0x0000000000000000
[mt7925] fw ready: rev 0x0000000079250000, patch 20260605184651a, ram 20260605184805, 284349 us
[mt7925] mac <redacted>, 24/24 capability elements, 0 unsolicited events
[mt7925] card handed back to its firmware, bus mastering off
```

The MAC is the one Linux reports for `wlp192s0`. Boot 2 took 283521 us. Boot 1 was headless:
the GOP framebuffer is the Radeon's resizable BAR at `0x48_0000_0000`, past the 64 GiB physmap;
`akuma_boot_amd64::paging::map_high_framebuffer` (`432badf8`) maps it, and boot 2 had the
console (`wc on`, clear 1.1 ms). `/dev/wifi0` does not exist yet, as intended: W1 registers no
backend, so the `wifi` tool reports none. That is W2's first job.

## 12. W2 on the metal (2026-11-28)

Boot 5 on yoga7 (unattended entry 3, commit `1281a551`): after `fw ready`,
`Card::start_station` (`mt7925_mac_init`, EFUSE buffer mode, `SET_DOMAIN_INFO`
with the 39 world-domain channels Linux used, RTS threshold, `DEV_INFO` +
`BSS_INFO` for own-MAC 0) and one **passive** `SCAN_REQ` of all 39 channels.
`SCAN_DONE` came back after 1060 ms, with 36 beacon frames and 34 networks on
2.4 and 5 GHz. The target network was heard on channel 6 (-49 dBm) and channel 60
(-52 dBm), WPA2-PSK/CCMP. It is identified in the log only by its FNV-1a hash.

Facts established:

- Scan results arrive on the **event** ring as RXD type 7 / flag 1 (normal
  frames), with descriptor groups 1–3 and header padding 4. There is no FCS to strip.
- Nothing more was needed: no CLC, no per-rate power limits, no firmware log,
  no `EDCA_UPDATE` and no RX filter. All of those still matter for TX (W3),
  where an active scan or an authentication frame has to leave the card.
- `mac_init` writes the same 76 register values Linux wrote
  (`tests/mac_init.rs`).

Next, W3: an active probe or authentication needs the CLC/power-limit
commands (Linux's 0x2c answers show which are refused), then ROC, auth/assoc
and STA_REC.

## 13. W3–W5 on the metal: ssh over the MT7925 (2026-11-29)

**Akuma on yoga7 is reachable over its own wifi.** Boot 6 (entry 6,
`mt7925wifi`, commit `cf1a98db`) scanned, joined the home network with
WPA2-PSK, got its address by DHCP and served `ssh -p 2222` over the link. Boot 7
(commit `1b5126cc`) stayed reachable for the whole boot window, from the
workstation and from the user's machine alike.

### What was built

| piece | where |
|---|---|
| the join's records: `BSS_INFO` (prepare, connected with a 20 MHz RLM, keyed), `STA_REC` for the AP as a **legacy** peer (receive header translation off), `ROC` acquire/abort, `BCNFT`, `IFS_TIME`, `STA_REC_KEY_V3` | `akuma_mt7925::join`, checked byte for byte against the W0 join trace with the addresses replaced |
| frames out: the cut-through TXD + hardware TXP, TX ring 0's 64-slot pool, tokens busy until the card's TX-free notification returns them, TX status by PID | `akuma_mt7925::tx`, `dma::TxRing::push_frame`, `Card::send_frame` |
| frames in: RX ring 2 drained (`Card::next_rx`); a decrypted frame's packet number from descriptor group 1 (the card strips the CCMP header and MIC) | `scan::frame` → `Frame::decrypted` |
| the legacy association request (OFDM rates, power capability, RSN, WMM; capability ESS + privacy) | `akuma_ieee80211::sta::ASSOC_TAIL_5G_LEGACY` / `_2G_LEGACY` |
| the station: scan, join, 4-way handshake (`akuma_wpa::eapol::Supplicant`), keys, replay check (`akuma_ieee80211::ccmp::Replay`), the data path over `wifi::LINK` | `crates/akuma-drivers-amd64/src/mt7925_sta.rs`, modelled on `rtw89_sta.rs` |
| the boot token `mt7925wifi`: the card is kept as `/dev/wifi0`'s radio instead of being shut down | `mt7925.rs` (`KEPT`, `shutdown_for_reset`), `wifi.rs` (`Backend::Mt7925`) |

The userspace half was already on p5: `/etc/wifi`, `/bin/wifi`, herd's
`wifi auto` service. The tool derives the PSK, so the kernel never sees a
passphrase.

### Boot 6: joined, but reachable only once

```
[mt7925] scan: 26 beacons, 17 networks          (three scans by `wifi auto`)
[mt7925] join: bss 62:d8:a4:xx:xx:xx ch 6 ssid#.. basic 0xf dtim 1
[mt7925] roc: granted after ms 108
[mt7925] auth: tx acked, answered / auth: accepted
[mt7925] assoc: tx acked, answered / assoc: accepted, aid 20
[mt7925] eapol: message 1 answered
[mt7925] eapol: message 3 answered, keys installed, group key id 1
[SmolNet] DHCP configured
[mt7925] link: rx data 149 delivered 149 replayed 0 ... tx 66 tx failed 0
```

Every firmware command was accepted the first time. Nothing Linux also sends
was needed: no CLC, no power limits, no EDCA, no RX filter. ssh worked once, 74 s
into the boot. Then every client got `no route to host`, while the station's
own reports showed it associated and passing traffic, with no deauthentication.

**Cause.** The working ssh was unicast all the way. The workstation already had
.183's MAC cached, because Pop uses the same card and so the same MAC, and DHCP
gave Akuma the same address. A client that had to **ARP** for the box never got
an answer. ARP requests are broadcast, and broadcast frames are encrypted with
the **group** key. That key went into the interface's own WTBL entry (19) with
`muar_idx` 0. mt76 addresses an entry with no peer behind it with MUAR 0x0e
(`__mt76_connac_mcu_alloc_sta_req`: `if (wcid && !wcid->sta) hdr.muar_idx =
0xe`). The trace shows 0x0e on that entry's HDR_TRANS record, which `join.rs`
had copied, but not on its key, whose bytes the trace zeroes. The firmware
accepted the record either way (status 0).

**Fix.** `join::key` sends MUAR 0x0e for `Key::Group` (`key_layout` pins it).
The link report gained `group` (group-addressed data received) and `refused`
(normal frames the decoder rejected, decrypt failures among them), so a repeat
shows in the log instead of only at a client.

**Verified.** Boot 7: ssh from the workstation every minute across the boot
window, and from the user's machine.

### Open

- **It joins on 2.4 GHz.** Both boots joined channel 6, though `find` prefers
  the 5 GHz BSS (channel 60). Either the scan did not list it or `wifi auto`
  named the BSSID. The 5 GHz path (`Band::G5` records, the 5 GHz tail) has
  host tests only.
- **Legacy rates only**, 20 MHz, no A-MPDU. That is enough for ssh. HT/VHT/HE is
  the next speed step, and needs the `STA_REC` HT/VHT/HE TLVs and their
  association elements.
- **Silent AP loss remained open in these runs.** The
  [beacon-loss follow-up](#beacon-loss-and-command-completion) adds the
  firmware event path and lists the hardware checks still needed.
- **No deauthentication on `disconnect`**, as on rtw89.
- **The IPv6 probe.** `socket(domain=10, type=0x2): unsupported` in the log is
  a userspace IPv6 check getting `EAFNOSUPPORT` (the stack is IPv4-only), not
  the wifi.
- The pre-commit hook has not run on any W2–W5 commit (`--no-verify`, by request).

## Background

- [`AKUMA_YOGA7.md`](AKUMA_YOGA7.md): the machine and its bring-up
- [`AKUMA_AMD64_ON_RYZEN_LAPTOP.md`](AKUMA_AMD64_ON_RYZEN_LAPTOP.md) §5: the
  rtw89 port this one follows, W0–W5
- `crates/akuma-rtw89/README.md`: the crate shape, the test pattern, the
  licence section
- `docs/reference/subsystems/wifi.md`: `/dev/wifi0`, the in-kernel station, no supplicant
- [`AKUMA_AMD64_ON_RYZEN_LAPTOP.md`](AKUMA_AMD64_ON_RYZEN_LAPTOP.md) §5.6: the 32 KiB kernel-stack trap the station daemon avoids by keeping the card in its static
- Source followed: Linux `drivers/net/wireless/mediatek/mt76/` (also
  FreeBSD `sys/contrib/dev/mediatek/mt76/`), BSD-3-Clause-Clear

## Yoga 7 awake Wi-Fi follow-up

The station policy in `akuma-mt7925::station` is shared by the PCIe driver
and host tests. A timeout triggers a new scan after 1, 2, 4, 8, 16, then 30 s
of backoff. A lost link detected by the driver starts a fresh scan
immediately. The same BSSID on a new channel is eligible. Unpinned retries
give other WPA2 BSSIDs a turn after a timeout, and a pin still constrains all
attempts. Authentication and unsupported security failures return control
to the manager. The manager can then cool down its selected profile and try
another. Successful joins and manual disconnect reset backoff.

The external reference for the scan completion change is FreeBSD src
`7a5d7dfa3f504d88521da026cf7c546f0f121a4e`, under
`sys/contrib/dev/mediatek/mt76/mt7925/`. The basic scan-completion TLV
in `mt7925_scan_work` signals completion. Channel information and
scheduled-scan results share the event ID. `mt7925_queue_rx_skb` distinguishes
MCU events from frames on the event ring, and `mt7925_mcu_hw_scan` wraps the
request sequence at seven bits. Akuma's W2 metal log above
establishes that this firmware sends `SCAN_DONE`. The log does not contain
its raw completion TLVs or establish how its sequence field correlates with
requests. A basic completion observed during the sweep marks it fresh.
A delayed completion after a timed-out sweep remains ambiguous. The
[completion follow-up](#beacon-loss-and-command-completion) records how the
driver handles that case.
[FreeBSD main.c](https://github.com/freebsd/freebsd-src/blob/7a5d7dfa3f504d88521da026cf7c546f0f121a4e/sys/contrib/dev/mediatek/mt76/mt7925/main.c#L1323)
[FreeBSD mcu.h](https://github.com/freebsd/freebsd-src/blob/7a5d7dfa3f504d88521da026cf7c546f0f121a4e/sys/contrib/dev/mediatek/mt76/mt7925/mcu.h)
[FreeBSD scan request](https://github.com/freebsd/freebsd-src/blob/7a5d7dfa3f504d88521da026cf7c546f0f121a4e/sys/contrib/dev/mediatek/mt76/mt7925/mcu.c#L2958)
[FreeBSD mac.c](https://github.com/freebsd/freebsd-src/blob/7a5d7dfa3f504d88521da026cf7c546f0f121a4e/sys/contrib/dev/mediatek/mt76/mt7925/mac.c#L1209)

FreeBSD handles beacon-loss reports for a matching station with beacon
filtering enabled. The available Akuma captures leave open whether the
current Akuma firmware setup emits that event and what precedes it after a
silent AP power cut. The [completion follow-up](#beacon-loss-and-command-completion)
implements event handling for this case. Safe off-channel scans during
association, a real disassociation on manual disconnect, and reduced 2 ms
associated ring polling remain driver work. Userspace still polls the
control device. Its IPv4 diagnostic reports the current interface address
and identifies link-local addresses. DHCP lease acquisition and reachability
are separate milestones. [FreeBSD mcu.c](https://github.com/freebsd/freebsd-src/blob/7a5d7dfa3f504d88521da026cf7c546f0f121a4e/sys/contrib/dev/mediatek/mt76/mt7925/mcu.c#L275)

On the next hardware boot, use console access on entry 7 and confirm that
herd runs one `powersave` and one `wifi auto`, and that both the staged
image and installed p5 carry the expected binaries and configs. Confirm
physical dim and restore at 60/180/600 s idle and after a daemon restart,
with keyboard, touchpad and EC brightness keys. Record AUX failures
separately from the commanded dim. Compare equally long awake battery runs
with a valid EC source, fixed starting brightness and the same traffic.

While disconnected, capture a fresh scan and a known 5 GHz BSSID. Join the
pinned BSSID and check the actual channel, address acquisition and fresh
SSH on port 2222 from a client without a warm ARP entry. While associated
check that a scan reports cached results. Test one bad saved key with a
working fallback, alternate BSSIDs or a channel change, AP deauth and
return, silent AP power loss, and a longer rekey soak. During a retry,
disconnect and check that the link stays down across a service restart,
repeat across an entry 7 reboot, then resume and check that DHCP and SSH return.

### Beacon loss and command completion

The driver already sent the BCNFT BSS record during association. It now sets
the receive filter's drop-other-beacon bit after the WPA2 keys are installed
and clears it before disconnected scans and on explicit disconnect. An
unsolicited beacon-loss event for BSS 0 while the filter is enabled and the
station has a keyed peer runs the existing link-loss path and wakes DHCP
polling. The MCU wait retains unsolicited events, even when their header
sequence matches a command reply, and checks the event type and command ID
when accepting a generic UNI result.

The firmware layout and filter lifecycle come from FreeBSD src
`7a5d7dfa3f504d88521da026cf7c546f0f121a4e`. The references are
`mt7925_mcu_set_beacon_filter`, `mt7925_mcu_set_rxfilter` and the
connection-loss handlers in `mt7925/mcu.c`, the event structure in
`mt7925/mt7925.h`, the filter bit in `mt792x_regs.h` and the event ID
and unsolicited flag in `mt76_connac_mcu.h`.
[FreeBSD MT7925 firmware commands](https://github.com/freebsd/freebsd-src/blob/7a5d7dfa3f504d88521da026cf7c546f0f121a4e/sys/contrib/dev/mediatek/mt76/mt7925/mcu.c)
[FreeBSD MT7925 event layouts](https://github.com/freebsd/freebsd-src/blob/7a5d7dfa3f504d88521da026cf7c546f0f121a4e/sys/contrib/dev/mediatek/mt76/mt7925/mt7925.h)
[FreeBSD RX filter bits](https://github.com/freebsd/freebsd-src/blob/7a5d7dfa3f504d88521da026cf7c546f0f121a4e/sys/contrib/dev/mediatek/mt76/mt792x_regs.h)
[FreeBSD UNI event IDs](https://github.com/freebsd/freebsd-src/blob/7a5d7dfa3f504d88521da026cf7c546f0f121a4e/sys/contrib/dev/mediatek/mt76/mt76_connac_mcu.h)

On scan timeout the driver sends FreeBSD's UNI scan cancellation using the
seven-bit scan request number. A later sweep is fresh if the sole late
completion was drained before the next request. Once two scans may have
outstanding completions, the driver runs later sweeps to their deadline and
labels available results `unverified` until firmware restart. Completion
during the initial MCU reply wait is also unverified because the wait can
consume scan frames. The source and captures do not establish a request
identifier in the MT7925 UNI BASIC completion or prove that a cancellation
acknowledgement excludes a later BASIC. The hardware test needs to capture
both the request header and raw completion header across a normal sweep and
a forced timeout. [FreeBSD scan cancellation](https://github.com/freebsd/freebsd-src/blob/7a5d7dfa3f504d88521da026cf7c546f0f121a4e/sys/contrib/dev/mediatek/mt76/mt7925/mcu.c#L3222)

Confirm on the Yoga 7 that the filter command is acknowledged and that
cutting power to the associated AP produces the firmware loss report. Check
the link generation, DHCP reset, scan and rejoin on AP return, then confirm
broadcast delivery from a client with an empty ARP cache. The event carries a
BSS index without an association generation. The available captures leave
open whether a late report can arrive after that index has been reused. At
the device boundary, send overlapping commands and verify that the second
write returns `EBUSY` until the first publishes its result.
