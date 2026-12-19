# Power job (entry 15): the display clock floor (dcfclk_min=), then stutter on top. ~22 min;
#   cycle.py 15 --job overlays/yoga7/jobs/dcfclk-ab.sh --delay 1800
# The boot firmware's DCFCLK hard minimum holds FCLK/MEMCLK at 2000/1000 MHz (socket 5.7 W);
# 200 MHz lets them fall to Linux's 400/400. The boot floor cannot be restored (its value is not
# readable), so the baseline comes first. Each window ends with the firmware's own metrics.
B=/bin/busybox
g(){ $B grep "^$1=" /proc/power | $B cut -d= -f2-; }
win(){
  t0=$($B date +%s); e0=$(g pkg_energy_uj); s=0; n=0
  while [ $(( $($B date +%s) - t0 )) -lt $2 ]; do s=$((s + $(g power_mw))); n=$((n+1)); $B sleep 5; done
  t1=$($B date +%s); e1=$(g pkg_energy_uj); echo smu_metrics=1 > /dev/power
  echo "$1 secs=$((t1-t0)) pkg_mW=$(( (e1-e0)/((t1-t0)*1000) )) batt_mW=$((s/n)) pct=$(g percent) dcfclk_min=$(g dcfclk_min) stutter=$(g stutter) wm=$(g dcn_wm) underflow=$(g dcn_underflow)"
  echo "  $(g smu_metrics)"
  $B sync
}
set_(){ if echo "$1" > /dev/power; then echo "set $1"; else echo "REFUSED $1"; fi; $B sleep 20; }
echo "start $($B date) smu_fw=$(g smu_fw)"
$B sleep 120
win base 150
set_ dcfclk_min=200
win dcfclk200 150
set_ dcn_wm=linux
win dcfclk200-wm 150
for v in 1 0 1 0; do set_ stutter=$v; win dcfclk200-stutter-$v 150; done
echo "done $($B date)"
