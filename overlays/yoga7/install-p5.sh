#!/bin/sh
# overlays/yoga7 — run as root on yoga7, after build.sh's $OUT is copied here.
#
# Makes nvme0n1p5 (the user's 88 GiB ext2, label `akuma`, made 2026-11-28) Akuma's
# root: the files of root.img are copied into it. The filesystem itself is the
# user's and is kept (no mkfs, no dd, no resize). Refuses unless p5 is exactly
# the partition measured 2026-11-28 — the same GPT window the kernel's NVMe
# driver confines itself to — is unmounted, and is empty (only lost+found);
# FORCE=1 copies over an existing tree (a refresh: newer files replace older).
#
#   OUT=/path/to/out sh install-p5.sh
set -e
OUT=${OUT:-$HOME/akuma-yoga7/out}
DEV=/dev/nvme0n1p5
WANT_START=807329792
WANT_SIZE=184492032
WANT_PARTUUID=03a40aa4-1d47-4597-bc19-bf5e4efd85bf
M=/mnt/akuma-p5
I=/mnt/akuma-img

[ -s "$OUT/root.img" ] || { echo "missing $OUT/root.img" >&2; exit 1; }
start=$(cat /sys/class/block/nvme0n1p5/start)
size=$(cat /sys/class/block/nvme0n1p5/size)
partuuid=$(blkid -s PARTUUID -o value $DEV)
if [ "$start" != $WANT_START ] || [ "$size" != $WANT_SIZE ] || [ "$partuuid" != $WANT_PARTUUID ]; then
    echo "refusing: $DEV is start=$start size=$size partuuid=$partuuid, not the partition this was written for" >&2
    exit 1
fi
[ "$(blkid -s TYPE -o value $DEV)" = ext2 ] || { echo "refusing: $DEV is not ext2" >&2; exit 1; }
grep -q "^$DEV " /proc/mounts && { echo "refusing: $DEV is mounted" >&2; exit 1; }

mkdir -p $M $I
mount $DEV $M
trap 'umount $I 2>/dev/null; umount $M 2>/dev/null' EXIT
if [ -z "$FORCE" ] && [ -n "$(ls -A $M | grep -v '^lost+found$')" ]; then
    echo "refusing: $DEV is not empty (FORCE=1 to copy over it):" >&2
    ls -A $M >&2
    exit 1
fi
mount -o loop,ro "$OUT/root.img" $I
(cd $I && tar --exclude=./lost+found -cf - .) | (cd $M && tar -xpf -)
mkdir -p $M/var/log/ryzen
sync
du -sh $M
ls $M $M/etc/herd/enabled $M/lib/firmware/mediatek/mt7925
umount $I
umount $M
trap - EXIT
e2fsck -fn $DEV 2>&1 | tail -1
echo "== P5 DONE"
