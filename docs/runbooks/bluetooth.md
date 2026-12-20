# Bring up Bluetooth on Akuma/amd64 and test it

Reference: [`../reference/subsystems/bluetooth.md`](../reference/subsystems/bluetooth.md).

## 1. Build

```bash
cargo build -p akuma --target x86_64-unknown-none --release --no-default-features --features headless
x86_64-linux-musl-gcc -static -O2 -o target/hciprobe userspace/probes/hciprobe/hciprobe.c
```

`bluetooth` is in `headless` and in the default (`all`). The kernel runs the driver only when the
command line has `bt`.

## 2. Rehearse in QEMU with a host controller passed through

Any USB Bluetooth controller works. A non-MediaTek controller skips the vendor setup and
exercises everything else. Find it, give QEMU the device node, and run:

```bash
lsusb | grep -i bluetooth                 # e.g. Bus 001 Device 003: ID 0bda:5852
sudo chmod 666 /dev/bus/usb/001/003       # QEMU detaches the host's driver itself
scripts/bt_qemu_passthrough.py --usb 0bda:5852 --add target/hciprobe -- 'hciprobe' 'hciprobe scan 5'
```

Expect, in this order:

```
  [bt] port N device 0bda:5852 class e0 speed 3
  [bt] HCI interface 0 int 0x81/16 bulk 0x82/0x02 mps 512
  [bt] HCI_Reset ok
  [bt] HCI version .. manufacturer 0x.... subver 0x....
  [bt] BD_ADDR XX:XX:XX:XX:XX:XX
ok socket(AF_BLUETOOTH, SOCK_RAW, BTPROTO_HCI)
...
PASS: 0 failure(s)
```

`hciprobe connect AA:BB:CC:DD:EE:FF` also moves ACL data both ways (an L2CAP Information
Request and its response) to a device in range that accepts connections.

## 3. yoga7 (MediaTek MT7925, `0489:e111`)

1. Check the firmware is on the Akuma root: `ls /lib/firmware/mediatek/mt7925/BT_RAM_CODE_MT7925_1_*_hdr.bin`.
   It comes from `linux-firmware` on Pop (`/lib/firmware/mediatek/mt7925/`, sometimes `.zst`,
   so decompress it). It is under MediaTek's licence and is never committed to this tree.
2. Add `bt` to the Akuma GRUB entry's command line, then install and boot as
   `overlays/yoga7/README.md` describes. Unattended, arm entry 7 with a delay, and never entry 0.
3. Copy `hciprobe` to the box, check its md5, and run it.

On a cold boot, expect:

```
  [bt] MediaTek controller: vendor setup
  [bt] chip 0x7925 fw_ver 0x........ build YYYYMMDDhhmmss sections sent N skipped 0 wmt K in T ms
  [bt] HCI_Reset ok
```

A warm boot (from Pop, with the firmware still resident) reports `sent 0 skipped N`.

## 4. The userspace host stack: `bt`

`userspace/bt` (README there) is the headphones manager, on bt-classic-rs. On yoga7:

```bash
python3 overlays/yoga7/cycle.py 13 --bt --delay 900 --no-wait   # ships /bin/bt, /bin/hciprobe, the firmware
# then, over ssh -p 2222 once wifi is up:
bt auto &                          # or: herd enable bt
bt scan                            # 10 s; headphones show as `headphones`
bt pair AA:BB:CC:DD:EE:FF buds     # headphones in pairing mode first
bt tone 3
```

Expect `connected`, `paired`, `streaming 44100 Hz 2 ch` from `bt pair`, then sound.

## Symptoms

| You see | Meaning |
|---|---|
| No `[bt]` lines | `bt` is not on the command line, or the image was built without `bluetooth` |
| `no Bluetooth controller on this xHCI` for every controller | The device is not enumerated: QEMU lacks permission on the node, or (yoga7) the controller sits behind a hub |
| `MediaTek setup failed: no WMT event` | The vendor event read never returned data. Take a usbmon capture of Pop's btusb init and compare it |
| `firmware ...` error | The file is missing or truncated. Check the file name printed above it against `/lib/firmware` |
| `bind` gives `ENODEV` | The controller did not finish bring-up. Read `dmesg \| grep '\[bt\]'` |
| `bind` gives `EBUSY` | Another process owns it. The owner is released when its last fd closes |

## Verify

`hciprobe` exits 0 and prints `PASS: 0 failure(s)`, and `dmesg | grep '\[bt\]'` shows the
controller's BD_ADDR.

## Background

- `../archive/AKUMA_BLUETOOTH.md`
- `../../crates/akuma-bt-mtk/PROVENANCE.md`
