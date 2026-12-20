# Run once at boot by herd's `nvme-apst` service: write /etc/yoga7/nvme_apst_ms
# to /dev/power's `nvme_apst_ms=`. No file: APST stays off.
B=/bin/busybox
MS=$($B cat /etc/yoga7/nvme_apst_ms 2>/dev/null)
if [ -z "$MS" ]; then
    echo "[yoga7] nvme-apst: no /etc/yoga7/nvme_apst_ms, APST left off"
    exit 0
fi
if echo "nvme_apst_ms=$MS" > /dev/power; then
    echo "[yoga7] nvme-apst: on, ${MS} ms"
else
    echo "[yoga7] nvme-apst: /dev/power refused nvme_apst_ms=$MS"
fi
