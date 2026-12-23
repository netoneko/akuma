# Run on OpenBSD's install kernel (bsd.rd, the miniroot's shell) by openbsd-image.py: put a
# bootable OpenBSD on the blank 1 GiB disk sd0 for the yoga7 boxes (docs/archive/YOGA7_VM_BOXES.md).
# $1: the builder's HTTP server (base set without the kernel relink kit, bsd, rc.local, keys).
set -eu
SRV=$1
D=sd0
(cd /dev && sh ./MAKEDEV $D)
fdisk -iy $D
echo '/ 1M-* 100%' > /tmp/layout
disklabel -w -A -T /tmp/layout $D
newfs -q /dev/r${D}a
mount -o async /dev/${D}a /mnt
ftp -V -o - "$SRV/base.tgz" | tar -zxphf - -C /mnt
tar -zxphf /mnt/var/sysmerge/etc.tgz -C /mnt
ftp -V -o /mnt/bsd "$SRV/bsd"
(cd /mnt/dev && sh ./MAKEDEV all)
installboot -r /mnt $D
duid=$(disklabel $D | sed -n 's/^duid: //p')
[ -n "$duid" ] && [ "$duid" != 0000000000000000 ]
echo "$duid.a / ffs rw,wxallowed 1 1" > /mnt/etc/fstab
# The console is COM1: the box runs under QEMU with no display.
echo 'set tty com0' > /mnt/etc/boot.conf
sed -i -e 's|^console.*|console "/usr/libexec/getty std.9600" vt220 off secure|' \
       -e 's|^tty00.*|tty00 "/usr/libexec/getty std.9600" vt220 on secure|' /mnt/etc/ttys
echo akuma-openbsd > /mnt/etc/myname
echo 'inet autoconf' > /mnt/etc/hostname.vio0
chmod 640 /mnt/etc/hostname.vio0
ln -sf /usr/share/zoneinfo/UTC /mnt/etc/localtime
echo https://cdn.openbsd.org/pub/OpenBSD > /mnt/etc/installurl
mkdir -p -m 700 /mnt/root/.ssh
ftp -V -o /mnt/root/.ssh/authorized_keys "$SRV/authorized_keys"
chmod 600 /mnt/root/.ssh/authorized_keys
ftp -V -o /mnt/etc/rc.local "$SRV/rc.local"
dd if=/dev/random of=/mnt/etc/random.seed bs=512 count=1 2>/dev/null
dd if=/dev/random of=/mnt/var/db/host.random bs=65536 count=1 2>/dev/null
chmod 600 /mnt/etc/random.seed /mnt/var/db/host.random
df -h /mnt
umount /mnt
echo OPENBSD-IMAGE-$((6*7))
