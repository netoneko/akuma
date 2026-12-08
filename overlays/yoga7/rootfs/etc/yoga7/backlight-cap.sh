# Run once at boot by herd's `backlight-cap` service. The kernel adopts the
# luminance the firmware left as the user's level and writes nothing, and
# yoga7's firmware leaves the panel at full. Lower it to CAP percent (default
# 60, or /etc/yoga7/backlight.cap) when it is brighter; a dimmer panel is left
# alone, and the brightness keys still reach 100 afterwards.
#
# One `dd` read: /dev/power has no cursor, so every read returns the snapshot
# again and `cat`/`sed` on it never see EOF.
B=/bin/busybox
CAP=$($B cat /etc/yoga7/backlight.cap 2>/dev/null)
CAP=${CAP:-60}
CUR=$($B dd if=/dev/power bs=80 count=1 2>/dev/null | $B sed -n 's/^backlight=//p')
if [ -z "$CUR" ]; then
    echo "[yoga7] backlight-cap: no backlight driver up"
    exit 0
fi
if [ "$CUR" -gt "$CAP" ]; then
    echo "backlight=$CAP" > /dev/power
    echo "[yoga7] backlight-cap: $CUR% -> $CAP%"
else
    echo "[yoga7] backlight-cap: $CUR% <= $CAP%, left alone"
fi
