#!/bin/sh
# Pack an Akuma Multiboot2 kernel and its matching hello.elf into a nano boot disk.
set -eu

if [ "$#" -ne 3 ]; then
    echo "usage: $0 KERNEL HELLO_ELF OUTPUT_RAW" >&2
    exit 2
fi

kernel=$1
init=$2
output=$3
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
for input in "$kernel" "$init"; do
    if [ ! -s "$input" ]; then
        echo "missing or empty input: $input" >&2
        exit 1
    fi
done
if [ -e "$output" ]; then
    echo "output already exists: $output" >&2
    exit 1
fi

work=$(mktemp -d "$(dirname -- "$output")/.akuma-ami.XXXXXXXX")
trap 'rm -rf -- "$work"' EXIT
trap 'exit 1' HUP INT TERM

mkdir -p "$work/root/bin"
cp "$init" "$work/root/bin/hello"
chmod 755 "$work/root/bin/hello"
truncate -s 16M "$work/root.img"
mke2fs -q -F -t ext2 -d "$work/root" "$work/root.img"

set -- -O x86_64-efi -o "$work/BOOTX64.EFI" \
    --modules="part_gpt fat search search_fs_file serial terminal multiboot2" \
    "boot/grub/grub.cfg=$here/akuma-amd64.grub.cfg"
if [ -n "${GRUB_MODULE_DIR:-}" ]; then
    set -- -d "$GRUB_MODULE_DIR" "$@"
fi
grub-mkstandalone "$@"

truncate -s 64M "$work/esp.img"
mkfs.vfat -F 32 -n AKUMAESP "$work/esp.img" >/dev/null
mmd -i "$work/esp.img" ::/EFI ::/EFI/BOOT ::/EFI/akuma
mcopy -i "$work/esp.img" "$work/BOOTX64.EFI" ::/EFI/BOOT/BOOTX64.EFI
mcopy -i "$work/esp.img" "$kernel" ::/EFI/akuma/akuma
mcopy -i "$work/esp.img" "$work/root.img" ::/EFI/akuma/root.img

# Size the disk before writing GPT so the backup table is at the EBS end.
truncate -s 1G "$work/disk.raw"
printf 'label: gpt\nstart=2048, size=131072, type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B, name=AKUMAESP\n' |
    sfdisk "$work/disk.raw"
dd if="$work/esp.img" of="$work/disk.raw" bs=1M seek=1 conv=notrunc status=none
sfdisk --verify "$work/disk.raw"

# Link the completed image in place. A concurrent build cannot overwrite it.
ln -T -- "$work/disk.raw" "$output"
sha256sum -- "$output"
