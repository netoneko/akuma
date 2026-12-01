#!/bin/sh
# Boot Akuma once, then come back to Pop — run as root on yoga7, after install.sh.
#
#   sh arm.sh          # menu entry 0 (the default: all cores, herd defaults)
#   sh arm.sh 4        # any other entry of grub.cfg, by index, for this boot only
#
# Two one-shots stacked: systemd-boot's (`bootctl set-oneshot`) picks Akuma
# over Pop, GRUB's (`next_entry` in /EFI/akuma/grubenv) picks the menu entry.
# Both are consumed by the boot they select, so any reset returns to Pop.
set -e
D=/boot/efi/EFI/akuma
[ -f $D/grubx64.efi ] || { echo "not installed: run install.sh first" >&2; exit 1; }
grub-editenv $D/grubenv set next_entry="${1:-0}"
grub-editenv $D/grubenv list
bootctl set-oneshot akuma.conf
sync
date +%T
(sleep 2; systemctl reboot) >/dev/null 2>&1 &
