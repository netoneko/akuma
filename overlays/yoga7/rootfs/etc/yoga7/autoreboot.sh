# Run by herd's `autoreboot` service (overlays/yoga7 unattended entries; sh is
# exec'd explicitly: execve here does not understand `#!`). Waits DELAY seconds
# (/etc/yoga7/autoreboot.delay, default 90), saves the kernel log to p5 and
# resets. The firmware then boots Pop: the systemd-boot one-shot that brought us
# here is consumed, so `cycle.py` on the workstation reads the log from Pop.
# klogd keeps /var/log/ryzen/klog-N.all meanwhile; this adds the final dmesg.
D=/var/log/ryzen
/bin/busybox mkdir -p $D
DELAY=$(/bin/busybox cat /etc/yoga7/autoreboot.delay 2>/dev/null)
DELAY=${DELAY:-90}
echo "[yoga7] autoreboot: rebooting to Pop in ${DELAY}s"
/bin/busybox sleep $DELAY
# klogd's boot number (it bumps `count` at its start), read now so it is set.
N=$(/bin/busybox cat $D/count 2>/dev/null)
/bin/busybox dmesg > $D/boot-${N:-x}.dmesg
/bin/busybox sync
/bin/busybox sleep 3
/bin/busybox reboot -f
