#!/bin/sh
# Build the Linux guest's root disk for the yoga7 VM boxes (docs/archive/YOGA7_VM_BOXES.md):
# a 1 GiB ext4 image of Alpine's minirootfs plus dropbear, booted by busybox init.
# At boot the guest takes DHCP from the hypervisor's gateway, starts dropbear on 22 and prints one
# `GUEST-NETCHECK` line per probe to its console (the herd log), so a boot proves the internet
# from the log alone.
#
#   sh overlays/yoga7/guests/linux-image.sh OUT.img [authorized_keys]
#
# Runs as an ordinary user: fakeroot holds the ownership between apk and mke2fs.
# Needs: curl, tar, fakeroot, mke2fs (e2fsprogs >= 1.43 for -d).
set -eu
OUT=${1:?usage: linux-image.sh OUT.img [authorized_keys]}
KEYS=${2:-}
ALPINE=${ALPINE:-3.25}
MIRROR=${MIRROR:-https://dl-cdn.alpinelinux.org/alpine}
SIZE=${SIZE:-1G}
HERE=$(cd "$(dirname "$0")" && pwd)

W=$(mktemp -d)
trap 'rm -rf "$W"' EXIT
REL=$(curl -fsS "$MIRROR/v$ALPINE/releases/x86_64/latest-releases.yaml" | sed -n 's/^ *file: \(alpine-minirootfs-.*-x86_64.tar.gz\)$/\1/p' | head -1)
APK=$(curl -fsS "$MIRROR/v$ALPINE/main/x86_64/" | grep -o 'apk-tools-static-[^"]*\.apk' | head -1)
curl -fsSo "$W/mini.tgz" "$MIRROR/v$ALPINE/releases/x86_64/$REL"
curl -fsSo "$W/apk.apk" "$MIRROR/v$ALPINE/main/x86_64/$APK"
mkdir "$W/apk" "$W/root"
tar -xzf "$W/apk.apk" -C "$W/apk" 2>/dev/null || true

R=$W/root
fakeroot -s "$W/fr" sh -eu -c '
  tar -xzpf "$1/mini.tgz" -C "$2"
  "$1/apk/sbin/apk.static" --root "$2" --keys-dir "$2/etc/apk/keys" --no-scripts --no-cache \
      -X "$3/v$4/main" -X "$3/v$4/community" add dropbear dropbear-ssh >/dev/null
' sh "$W" "$R" "$MIRROR" "$ALPINE"

rm -f "$OUT"
# Every edit inside the same fakeroot session as mke2fs: a file written outside it can land on
# an inode the session recorded for one of apk's temporaries and inherit its mode (the first
# image's /etc/rc.guest booted as "Permission denied").
fakeroot -i "$W/fr" sh -eu -c '
  R=$1 HERE=$2 KEYS=$3
  install -m 644 "$HERE/linux/inittab" "$R/etc/inittab"
  install -m 755 "$HERE/linux/rc.guest" "$R/etc/rc.guest"
  echo akuma-linux > "$R/etc/hostname"
  printf "nameserver 10.0.2.3\n" > "$R/etc/resolv.conf"
  install -d -m 700 "$R/root/.ssh"
  install -d -m 755 "$R/etc/dropbear"
  [ -z "$KEYS" ] || install -m 600 "$KEYS" "$R/root/.ssh/authorized_keys"
  # Root logs in with a key only; an empty password field would let a console login through.
  sed -i "s|^root:[^:]*:|root:*:|" "$R/etc/shadow"
  chown -R 0:0 "$R/etc" "$R/root"
  mke2fs -q -t ext4 -L akuma-linux -d "$R" "$4" "$5"
' sh "$R" "$HERE" "$KEYS" "$OUT" "$SIZE"
echo "linux guest image: $OUT ($SIZE, alpine $REL)"
