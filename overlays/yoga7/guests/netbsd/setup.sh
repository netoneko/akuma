#!/bin/sh
# Runs as root inside a staging NetBSD (netbsd-image.py): turns the blank second disk (ld1) into
# the yoga7 NetBSD VM box's root. Files (the sets too, checked by the builder) come from the
# builder's HTTP server at $1: the staging system's clock is wrong, so HTTPS from here fails.
set -eu
set -o pipefail
SRV=$1
d=ld1
# disklabel exits non-zero over a blank disk's "boot block size 0"; the label it prints is fine.
disklabel $d > /tmp/label.raw 2>/dev/null || true
total=$(sed -n 's/^total sectors: //p' /tmp/label.raw)
sed '/^ *[a-p]:/d' /tmp/label.raw > /tmp/label
echo " a: $total 0 4.2BSD 0 0 0" >> /tmp/label
echo " d: $total 0 unused 0 0" >> /tmp/label
disklabel -R -r $d /tmp/label
newfs -O 2 -V 0 /dev/r${d}a
mount -o log /dev/${d}a /mnt
for s in base etc; do
  echo "set $s"
  ftp -V -o - "$SRV/$s.tar.xz" | tar -xpJf - -C /mnt
done
(cd /mnt/dev && sh ./MAKEDEV all)
ftp -V -o /mnt/etc/rc.local "$SRV/rc.local"
ftp -V -o /tmp/keys "$SRV/authorized_keys"
install -d -m 700 /mnt/root/.ssh
install -m 600 /tmp/keys /mnt/root/.ssh/authorized_keys
cat > /mnt/etc/fstab <<'X'
/dev/ld0a  /      ffs     rw,log  1 1
kernfs     /kern  kernfs  rw
ptyfs      /dev/pts ptyfs rw
procfs     /proc  procfs  rw
tmpfs      /tmp   tmpfs   rw,-s=64M
X
mkdir -p /mnt/kern /mnt/proc
cat >> /mnt/etc/rc.conf <<'X'
rc_configured=YES
hostname=akuma-netbsd
dhcpcd=YES
dhcpcd_flags="-q -w vioif0"
sshd=YES
no_swap=YES
savecore=NO
postfix=NO
X
sed -i 's/^#*PermitRootLogin.*/PermitRootLogin prohibit-password/' /mnt/etc/ssh/sshd_config
chroot /mnt /usr/sbin/certctl rehash || true
df -h /mnt
umount /mnt
echo NETBSD-IMAGE-DONE
