#!/bin/sh
# Pack an Akuma Multiboot2 kernel and its matching hello.elf into a nano boot disk.
set -eu

if [ "$#" -ne 3 ]; then
    echo "usage: [NVME_ROOT_TREE=DIR] [AKUMA_AMI_SMP_CPUS=N] [AKUMA_AMI_INIT=/PATH] [AKUMA_AMI_DISK_MIB=N] $0 KERNEL HELLO_ELF OUTPUT_RAW" >&2
    exit 2
fi

smp_cpus=${AKUMA_AMI_SMP_CPUS:-}
case "$smp_cpus" in
    '') ;;
    *[!0-9]*|0*) echo "AKUMA_AMI_SMP_CPUS must be a positive integer" >&2; exit 2 ;;
esac

disk_mib=${AKUMA_AMI_DISK_MIB:-1024}
case "$disk_mib" in
    ''|*[!0-9]*|0*) echo "AKUMA_AMI_DISK_MIB must be a positive integer" >&2; exit 2 ;;
esac
# The ESP (1 MiB offset + 64 MiB) and the backup GPT leave nothing below this.
[ "$disk_mib" -ge 128 ] || { echo "AKUMA_AMI_DISK_MIB must be at least 128" >&2; exit 2; }

ami_init=${AKUMA_AMI_INIT:-}
case "$ami_init" in
    '') ;;
    *[!a-zA-Z0-9_./-]*) echo "invalid AKUMA_AMI_INIT path" >&2; exit 2 ;;
    /*) ;;
    *) echo "AKUMA_AMI_INIT must be an absolute path" >&2; exit 2 ;;
esac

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

config="$here/akuma-amd64.grub.cfg"
esp_start_mib=1
esp_mib=64
root_start_mib=$((esp_start_mib + esp_mib))
# Leave 1 MiB at the end of the disk for the backup GPT and alignment.
root_mib=$((disk_mib - root_start_mib - 1))
if [ -n "${NVME_ROOT_TREE:-}" ]; then
    test -x "$NVME_ROOT_TREE/bin/ami-init"
    truncate -s "${root_mib}M" "$work/nvme-root.img"
    mke2fs -q -F -t ext2 -d "$NVME_ROOT_TREE" "$work/nvme-root.img"
    config="$work/nvme.grub.cfg"
    # The ESP holds the factory kernel. An SSH upload to /boot/akuma on
    # the writable root can override it without rebuilding or mounting FAT.
    sed '
        s|init=/bin/hello|root=/dev/nvme0n1p2 init=/bin/ami-init|
        /^multiboot2 /{
            i\
set kernel=/EFI/akuma/akuma\
if search --no-floppy --file --set=update /boot/akuma; then\
    set kernel="($update)/boot/akuma"\
fi
            s|/EFI/akuma/akuma|"$kernel"|
        }
    ' "$here/akuma-amd64.grub.cfg" > "$config"
fi

if [ -n "$smp_cpus" ]; then
    sed "s/ nosmp / smp=$smp_cpus /" "$config" > "$work/smp.grub.cfg"
    config="$work/smp.grub.cfg"
fi

if [ -n "$ami_init" ]; then
    sed "s|init=/bin/[^ ]*|init=$ami_init|" "$config" > "$work/custom-init.grub.cfg"
    config="$work/custom-init.grub.cfg"
fi

set -- -O x86_64-efi -o "$work/BOOTX64.EFI" \
    --modules="part_gpt fat ext2 search search_fs_file serial terminal multiboot2" \
    "boot/grub/grub.cfg=$config"
if [ -n "${GRUB_MODULE_DIR:-}" ]; then
    set -- -d "$GRUB_MODULE_DIR" "$@"
fi
grub-mkstandalone "$@"

truncate -s "${esp_mib}M" "$work/esp.img"
mkfs.vfat -F 32 -n AKUMAESP "$work/esp.img" >/dev/null
mmd -i "$work/esp.img" ::/EFI ::/EFI/BOOT ::/EFI/akuma
mcopy -i "$work/esp.img" "$work/BOOTX64.EFI" ::/EFI/BOOT/BOOTX64.EFI
mcopy -i "$work/esp.img" "$kernel" ::/EFI/akuma/akuma
mcopy -i "$work/esp.img" "$work/root.img" ::/EFI/akuma/root.img

# Size the disk before writing GPT so the backup table is at the EBS end.
truncate -s "${disk_mib}M" "$work/disk.raw"
{
    printf 'label: gpt\nstart=%s, size=%s, type=C12A7328-F81F-11D2-BA4B-00A0C93EC93B, name=AKUMAESP\n' \
        "$((esp_start_mib * 2048))" "$((esp_mib * 2048))"
    if [ -n "${NVME_ROOT_TREE:-}" ]; then
        printf 'start=%s, size=%s, type=0FC63DAF-8483-4772-8E79-3D69D8477DE4, name=AKUMAROOT\n' \
            "$((root_start_mib * 2048))" "$((root_mib * 2048))"
    fi
} | sfdisk "$work/disk.raw"
dd if="$work/esp.img" of="$work/disk.raw" bs=1M seek="$esp_start_mib" conv=notrunc status=none
if [ -n "${NVME_ROOT_TREE:-}" ]; then
    dd if="$work/nvme-root.img" of="$work/disk.raw" bs=1M seek="$root_start_mib" conv=notrunc status=none
fi
sfdisk --verify "$work/disk.raw"

# Link the completed image in place. A concurrent build cannot overwrite it.
ln -T -- "$work/disk.raw" "$output"
sha256sum -- "$output"
