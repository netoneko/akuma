# Power job (entry 15): GFXOFF A/B, then CPPC A/B. ~36 min; stage with
#   cycle.py 15 --job overlays/yoga7/jobs/gfxoff-cppc-ab.sh --delay 2400
# GFXOFF is reversible, so it alternates; CPPC_ENABLE is one way until a reset, so its
# windows come last. 150 s windows after a 120 s settle, 20 s after every change.
# One line per window: package mW from RAPL, battery mW from the EC.
B=/bin/busybox
g(){ $B grep "^$1=" /proc/power | $B cut -d= -f2; }
win(){
  t0=$($B date +%s); e0=$(g pkg_energy_uj); s=0; n=0
  while [ $(( $($B date +%s) - t0 )) -lt $2 ]; do s=$((s + $(g power_mw))); n=$((n+1)); $B sleep 5; done
  t1=$($B date +%s); e1=$(g pkg_energy_uj)
  echo "$1 secs=$((t1-t0)) pkg_mW=$(( (e1-e0)/((t1-t0)*1000) )) batt_mW=$((s/n)) pct=$(g percent) gfxoff=$(g gfxoff) cppc=$(g cppc) cores=$(g cppc_cores) req=\"$(g cppc_req)\""
  $B sync
}
set_(){ if echo "$1" > /dev/power; then echo "set $1"; else echo "REFUSED $1"; fi; $B sleep 20; }
echo "start $($B date) smu_fw=$(g smu_fw) caps=$(g cppc_caps) apst=$($B grep ^apst_ms= /proc/diskstat | $B cut -d= -f2)"
$B dmesg | $B grep -a '\[amdgpu\]'
$B sleep 120
win base-a 150
win base-b 150
for v in 1 0 1 0; do set_ gfxoff=$v; win gfxoff-$v 150; done
$B dmesg | $B grep -a '\[amdgpu\]' | $B tail -6
set_ gfxoff=1
for e in 128 255 0 128 255 0; do set_ epp=$e; win epp-$e 150; done
echo "done $($B date)"
