# Run by herd's `power-job` service (entry 15). One job per boot, from
# /etc/yoga7/power-job/run.sh; the workstation stages it (it is not in the
# overlay). Output goes to /root/power-job/<n>.log; the script is renamed
# run.sh.done-<n> before it starts, so a wedge mid-job cannot loop it.
B=/bin/busybox
J=/etc/yoga7/power-job
[ -f $J/run.sh ] || { echo "[yoga7] power-job: none staged"; exit 0; }
$B mkdir -p /root/power-job
N=$(( $($B cat /root/power-job/count 2>/dev/null || echo 0) + 1 ))
echo $N > /root/power-job/count
$B mv $J/run.sh $J/run.sh.done-$N
$B sync
echo "[yoga7] power-job: running job $N"
/bin/sh $J/run.sh.done-$N > /root/power-job/$N.log 2>&1
echo "exit=$?" >> /root/power-job/$N.log
$B sync
echo "[yoga7] power-job: job $N done"
