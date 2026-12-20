# Run once at boot by herd's `display-power` service: each line of /etc/yoga7/display-power
# to /dev/power, in order. No file: the boot firmware's display state is left alone.
B=/bin/busybox
F=/etc/yoga7/display-power
if [ ! -f $F ]; then
    echo "[yoga7] display-power: no $F, boot state kept"
    exit 0
fi
while read -r line; do
    case "$line" in ''|'#'*) continue ;; esac
    if echo "$line" > /dev/power; then
        echo "[yoga7] display-power: $line"
    else
        echo "[yoga7] display-power: /dev/power refused $line"
    fi
done < $F
