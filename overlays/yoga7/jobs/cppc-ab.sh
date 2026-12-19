# Power job (entry 15, `cycle.py 15 --job overlays/yoga7/jobs/cppc-ab.sh --delay 1800`):
# CPPC A/B. CPPC_ENABLE is one way until a reset, so the CPPC-off windows come first:
# 2 x off, then epp 128 / 255 / 0 twice, 150 s each, after a 120 s settle. ~21 min.
# Prints one line per window: package mW from RAPL, battery mW from the EC.
B=/bin/busybox
g(){ $B grep "^$1=" /proc/power | $B cut -d= -f2; }
win(){
  t0=$($B date +%s); e0=$(g pkg_energy_uj); s=0; n=0
  while [ $(( $($B date +%s) - t0 )) -lt $2 ]; do s=$((s + $(g power_mw))); n=$((n+1)); $B sleep 5; done
  t1=$($B date +%s); e1=$(g pkg_energy_uj)
  echo "$1 secs=$((t1-t0)) pkg_mW=$(( (e1-e0)/((t1-t0)*1000) )) batt_mW=$((s/n)) pct=$(g percent) cores=$(g cppc_cores) req=\"$(g cppc_req)\""
  $B sync
}
echo "start $($B date) caps=$(g cppc_caps) cppc=$(g cppc) apst=$($B grep ^apst_ms= /proc/diskstat | $B cut -d= -f2)"
$B sleep 120
win off-a 150
win off-b 150
for e in 128 255 0 128 255 0; do
  echo "epp=$e" > /dev/power; $B sleep 20
  win epp-$e 150
done
echo "done $($B date) caps=$(g cppc_caps)"
