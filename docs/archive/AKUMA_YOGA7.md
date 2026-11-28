# Akuma/amd64 on yoga7 (bare metal): bring-up log

**Status, 2026-11-28: preparing.** Nothing has booted on this machine yet. Two
things are in progress:

1. **The disk**: the user is preparing it so Akuma can be installed from the
   Linux already on the laptop (§4).
2. **The wifi driver** for the MediaTek MT7925, which is the laptop's only
   network. The port has its own doc,
   [`AKUMA_WIFI_MT7925.md`](AKUMA_WIFI_MT7925.md). **W0 is done** (2026-11-28,
   its §8): two unattended captures of Linux loading the card and joining,
   with `overlays/yoga7/w0-trace.sh`.

The laptop is the third bare-metal amd64 target, after the trashcan
([`AKUMA_AMD64_ON_HP_500_502NJ.md`](AKUMA_AMD64_ON_HP_500_502NJ.md)) and ryzen
([`AKUMA_AMD64_ON_RYZEN_LAPTOP.md`](AKUMA_AMD64_ON_RYZEN_LAPTOP.md)). The plan
is ryzen's, step for step. ryzen is the same class of machine: a Lenovo
consumer laptop, AMD, UEFI, systemd-boot, NVMe, i8042 keyboard, no serial, no
ethernet, wifi as the only link. What differs is listed in §2, and the main
difference is the wifi chip.

## 1. The machine (measured 2026-11-28, over ssh from Linux)

| | |
|---|---|
| Address | `192.168.1.183`, hostname `akuma0`, `ssh root@192.168.1.183` (key auth) |
| Model | **Lenovo Yoga Slim 7 14AGP11** (`83QS`), BIOS `TFCN21WW`. Pop!_OS 24.04 LTS, kernel 6.16.3 |
| CPU / RAM | **AMD Ryzen AI 7 445** w/ Radeon 840M, family 26 (`0x1A`, Zen 5) model 104; 12 threads; `svm`, `avx512f`. 15 GiB RAM |
| Firmware | UEFI, **Secure Boot off** (`SecureBoot` efivar = 0) |
| Boot | **systemd-boot** 255 on `nvme0n1p1`; entries `Pop_OS-current`, `Pop_OS-oldkern`, `Recovery-5060-4362`; `default Pop_OS-current` |
| Disk | **Sandisk PC SN5100S** 512 GB NVMe (`15b7:5062`, BAR0 16 KiB @ `0xb0500000`), GPT, **no free space**: p1 ESP 1022 MiB (539 MiB free) · p2 `recovery` vfat 4 GiB · **p3 Pop root ext4 468 GiB** · p4 swap 4 GiB (cryptswap) |
| Wifi | **MediaTek MT7925** `14c3:7925` sub `17aa:e0ff`, BAR0 2 MiB @ `0xb0600000`, BAR2 32 KiB @ `0xb0800000`, PCIe Gen2 x1. Linux `mt7925e`, interface `wlp192s0`. Firmware `mediatek/mt7925/WIFI_MT7925_PATCH_MCU_1_1_hdr.bin` + `WIFI_RAM_CODE_MT7925_1_1.bin`, build 20250305. Bluetooth is the same card's USB function (`0489:e111`) |
| Ethernet | **none**. Wifi is the only network, so a Linux-side capture that unloads `mt7925e` drops ssh, as on ryzen |
| Keyboard | **real i8042** (`AT Translated Set 2 keyboard`, `isa0060/serio0`), so `kbd.rs` should work as it does on ryzen |
| Display | Radeon 840M (`1002:1902`). The GRUB GOP framebuffer is all `akuma-fbcon` needs |
| USB | AMD xHCI at `c1:00.4` (`1022:1135`) and `c3:00.{0,3,4,5,6}` (`1022:1138`–`113c`). The camera is USB |
| Audio | HDA on `c1:00.1` (HDMI) and `c1:00.6` (`1022:15e3`, codec), plus ACP `1022:15e2` |
| Serial | none (only Linux's 8250 driver banner; no ports found) |
| IOMMU | AMD-Vi present, interrupt remapping on under Linux. State at handoff not measured |
| Watchdog | `sp5100_tco` is **not loaded**. Whether this FCH has the device `crates/akuma-kernel-amd64/src/watchdog.rs` drives is unmeasured |

## 2. What differs from ryzen

- **Wifi is MediaTek, not Realtek.** `akuma-rtw89` does not apply. A new
  driver is needed, and there is nothing to take from NetBSD: see
  [`AKUMA_WIFI_MT7925.md`](AKUMA_WIFI_MT7925.md).
- **Zen 5, a newer generation.** ryzen is Zen 4 (8845HS). Unknowns a first
  boot will settle: whether the xHCI, NVMe, HDA and FCH layouts match closely
  enough for the existing drivers, and SMP at 12 threads (boot `nosmp` first,
  as on ryzen).
- **No Windows partition to reuse.** On ryzen, Akuma got the ex-Windows p3.
  Here Pop's root fills the disk, so space has to be made (§4).
- **The NVMe is different** (Sandisk, not SK hynix). `akuma-nvme`'s GPT window
  and its fail-stop rules apply unchanged. The partition Akuma may write gets
  its own measured bounds.
- The ESP is small: 539 MiB free, enough for `EFI/akuma/` (GRUB + kernel +
  a RAM root).

## 3. The boot path and the loop

**Same as ryzen**
([`AKUMA_AMD64_ON_RYZEN_LAPTOP.md`](AKUMA_AMD64_ON_RYZEN_LAPTOP.md) §3):
systemd-boot → standalone GRUB → Akuma, with Pop as the permanent default and
Akuma armed with `bootctl set-oneshot`. That way any reset (a wedge, the
watchdog, `reboot -f`) lands back in Linux, and ssh from Linux reads the log.

```
/boot/efi/EFI/akuma/grubx64.efi     # grub-mkstandalone -O x86_64-efi (multiboot2 part_gpt fat ext2)
/boot/efi/EFI/akuma/akuma-amd64     # the kernel
/boot/efi/EFI/akuma/root.img        # RAM root until the NVMe partition exists
/boot/efi/loader/entries/akuma.conf # title Akuma/amd64, efi /EFI/akuma/grubx64.efi
```

The staging becomes an overlay, `overlays/yoga7/`, built by copying
`overlays/ryzen/` and changing the machine-specific parts: the partition the
installer may format and write (start, length, PARTUUID), the kernel feature
set, and the wifi probe. **Created 2026-11-28 for the RAM root** (`build.sh`, `install.sh`,
`arm.sh`, `grub.cfg`; `overlays/yoga7/README.md`): entry 0 is wifi W1. The firmware goes into
`root.img`, so W1 needs only the ESP, not the partition in §4. yoga7 has no Rust toolchain;
`build.sh` runs on the workstation.

Kernel build: the ryzen set (every driver; `fbcon` is needed because the panel
is the only console until wifi works). The wifi driver arrives as its own
feature (one feature per driver, as in `akuma-drivers-amd64`).

## 4. The disk (done by the user 2026-11-28)

The user prepares it from Linux. What Akuma needs from it:

- **An ext2 partition that only Akuma writes**, in `amd64/mkdisk.sh`'s format
  (ryzen's was `format-p3.sh`: the root image `dd`'d onto the partition,
  `e2fsck`'d, then `resize2fs`'d). It becomes Akuma's persistent root
  (`root=/dev/nvme0n1pN`) and the log sink Linux reads after each cycle.
- **Its bounds measured and pinned** in the overlay's format/install script,
  which refuses on any mismatch. `akuma-nvme` limits every command to that one
  partition's GPT window.
- **The space has to come from p3**, Pop's root (ext4, 468 GiB). ext4 cannot
  shrink while mounted, so this needs a live USB or the Pop recovery partition
  (p2). Then `resize2fs` + `parted resizepart`, and a new partition after p3
  (or after p4 if swap moves). That is the user's call and the user's work.
- Until it exists, the first boots use a RAM root on the ESP, with the
  `autoreboot` stage-in-delay side channel from ryzen
  ([`AKUMA_AMD64_ON_RYZEN_LAPTOP.md`](AKUMA_AMD64_ON_RYZEN_LAPTOP.md) §9) as
  the only way a boot reports anything.

## 5. Wifi

Summary here, decisions in
[`AKUMA_WIFI_MT7925.md`](AKUMA_WIFI_MT7925.md). There is no BSD driver for this
chip. The source we follow is Linux's mt76, which is BSD-3-Clause-Clear and
which FreeBSD carries unchanged. Stages follow rtw89's W0–W5: record Linux
with mmiotrace (`CONFIG_MMIOTRACE=y` on this kernel), a pure
`akuma-mt7925` crate tested against that recording, the MMIO/DMA half in
`akuma-drivers-amd64`, then scan → join → ssh over Akuma's own wifi.

## Suggested order

1. Disk partition (user, §4).
2. `overlays/yoga7/`: stage, then QEMU rehearsal on yoga7 itself (OVMF +
   a sparse NVMe image with the same GPT, as `overlays/ryzen/qemu.sh DISK=nvme`).
3. First attended boot: framebuffer, keyboard, `nosmp`.
4. NVMe root and log sink; FCH watchdog check. Then the loop is unattended.
5. Wifi W0 (can start before 1–4: it only needs Linux).
6. Wifi W1 onward on the loop. **W1 passed on the metal 2026-11-28** (`AKUMA_WIFI_MT7925.md` § 11).
   Done the same day: p5 (88 GiB ext2, label `akuma`, made by the user) is Akuma's root and log sink
   (`overlays/yoga7/install-p5.sh`), and the first attended boots found the framebuffer at 288 GiB,
   above the physmap (fixed, `432badf8`); keyboard and NVMe worked first time. Before that, W1 was written and host-verified and needed only the ESP install
   (`overlays/yoga7` entry 0, attended, result on the framebuffer); W2 onward wants the loop.

## Background

- [`AKUMA_AMD64_ON_RYZEN_LAPTOP.md`](AKUMA_AMD64_ON_RYZEN_LAPTOP.md): the
  same bring-up on ryzen, which this one copies
- [`AKUMA_AMD64_ON_HP_500_502NJ.md`](AKUMA_AMD64_ON_HP_500_502NJ.md): the trashcan
- [`AKUMA_WIFI_MT7925.md`](AKUMA_WIFI_MT7925.md): the wifi port
- `docs/runbooks/amd64-bare-metal-loop.md`: boot options, xHCI rules, self-install
- `overlays/ryzen/README.md`: the overlay `overlays/yoga7/` is copied from
