#!/bin/sh
# overlays/yoga7, step 2 of 2 — run as root on yoga7, after build.sh (its $OUT
# copied here if it was built elsewhere).
#
# yoga7 boots systemd-boot, which cannot load a multiboot2 kernel. So: a
# standalone GRUB EFI binary (this overlay's grub.cfg embedded) on Pop's ESP,
# and one systemd-boot entry that chainloads it. Pop's own entries and
# `default` are not touched; undo = `rm -r $ESP/EFI/akuma $ESP/loader/entries/akuma.conf`.
#
# It does NOT arm a boot. To boot Akuma once and come back to Pop on the next
# reset:   sh arm.sh        (entry 0, wifi W1)
#
#   OUT=/path/to/out sh install.sh
set -e
OUT=${OUT:-$HOME/akuma-yoga7/out}
ESP=/boot/efi
D=$ESP/EFI/akuma
HERE=$(dirname "$0")

for f in akuma-amd64 akuma-amd64.tests root.img; do
    [ -s "$OUT/$f" ] || { echo "missing $OUT/$f — run build.sh first" >&2; exit 1; }
done
CFG=$HERE/grub.cfg
[ -f "$CFG" ] || CFG=$OUT/grub.cfg
[ -f "$CFG" ] || { echo "missing grub.cfg" >&2; exit 1; }
command -v grub-mkstandalone >/dev/null || apt-get install -y --no-install-recommends grub-efi-amd64-bin
for k in akuma-amd64 akuma-amd64.tests; do
    grub-file --is-x86-multiboot2 "$OUT/$k" || { echo "$k: no multiboot2 header" >&2; exit 1; }
done
# The ESP is small (1022 MiB, ~539 MiB free on 2026-11-28): refuse rather than fill it.
need=$(du -cm "$OUT/akuma-amd64" "$OUT/akuma-amd64.tests" "$OUT/root.img" | tail -1 | cut -f1)
have=$(df -m --output=avail $ESP | tail -1 | tr -d ' ')
[ -d $D ] && have=$((have + $(du -sm $D | cut -f1)))
[ "$need" -lt $((have - 64)) ] || { echo "ESP: need ${need} MiB, ${have} MiB available (keeping 64 spare)" >&2; exit 1; }

mkdir -p $D
cp "$OUT/akuma-amd64" "$OUT/akuma-amd64.tests" "$OUT/root.img" $D/
sync
grub-mkstandalone -O x86_64-efi -o $D/grubx64.efi "boot/grub/grub.cfg=$CFG"
cp "$CFG" $D/grub.cfg.embedded
[ -f $D/grubenv ] || grub-editenv $D/grubenv create

cat > $ESP/loader/entries/akuma.conf <<'EOF'
title   Akuma/amd64
efi     /EFI/akuma/grubx64.efi
EOF

ls -la $D $ESP/loader/entries
grep '^default' $ESP/loader/loader.conf || true
md5sum $D/akuma-amd64 $D/akuma-amd64.tests $D/root.img
df -h $ESP | tail -1
echo "== INSTALL DONE (nothing armed)"
