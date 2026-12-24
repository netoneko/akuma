#!/bin/sh
# Runs as root inside a staging FreeBSD (freebsd-image.py): builds the FIRECRACKER kernel (PVH,
# virtio-mmio from the command line) from the release's source, turns the blank second disk
# (vtbd1) into the yoga7 FreeBSD VM box's root, and writes the kernel raw onto the third disk
# (vtbd2) for the builder to read back. Files come from the builder's HTTP server at $1.
set -eu
SRV=$1
REL=${REL:-15.2-RELEASE}
DIST=https://download.freebsd.org/releases/amd64/$REL
fetch -q -o /tmp/src.txz "$DIST/src.txz"
fetch -q -o /tmp/base.txz "$DIST/base.txz"
tar -xpf /tmp/src.txz -C /
fetch -q -o /tmp/AKUMA "$SRV/AKUMA"
cp /tmp/AKUMA /usr/src/sys/amd64/conf/AKUMA
cd /usr/src
make -j"$(sysctl -n hw.ncpu)" buildkernel KERNCONF=AKUMA >/tmp/buildkernel.log 2>&1 || { tail -40 /tmp/buildkernel.log; exit 1; }
K=/usr/obj/usr/src/amd64.amd64/sys/AKUMA/kernel
echo "KERNEL-SIZE $(stat -f %z $K)"
dd if=$K of=/dev/vtbd2 bs=1m conv=sync status=none

gpart create -s gpt vtbd1
gpart add -t freebsd-ufs -l akumaroot vtbd1
newfs -U -L akumaroot /dev/vtbd1p1 >/dev/null
mount /dev/vtbd1p1 /mnt
tar -xpf /tmp/base.txz -C /mnt
fetch -q -o /mnt/etc/rc.local "$SRV/rc.local"
install -d -m 700 /mnt/root/.ssh
fetch -q -o /mnt/root/.ssh/authorized_keys "$SRV/authorized_keys"
chmod 600 /mnt/root/.ssh/authorized_keys
cat > /mnt/etc/fstab <<'X'
/dev/vtbd0p1  /     ufs    rw  1 1
tmpfs         /tmp  tmpfs  rw,mode=1777,size=64m  0 0
X
cat > /mnt/etc/rc.conf <<'X'
hostname="akuma-freebsd"
ifconfig_vtnet0="DHCP"
sshd_enable="YES"
sendmail_enable="NONE"
dumpdev="NO"
X
sed -i '' 's/^#*PermitRootLogin.*/PermitRootLogin prohibit-password/' /mnt/etc/ssh/sshd_config
certctl -D /mnt rehash 2>/dev/null || true
df -h /mnt
umount /mnt
echo FREEBSD-IMAGE-DONE
