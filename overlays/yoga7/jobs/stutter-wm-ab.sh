# Power job (entry 15): stutter A/B on amdgpu's watermarks (dcn_wm=linux). ~25 min; stage with
#   cycle.py 15 --job overlays/yoga7/jobs/stutter-wm-ab.sh --delay 1800
# The boot firmware forces self-refresh off (DCHUBBUB_ARB_DRAM_STATE_CNTL 0x20001002); amdgpu
# leaves it allowed (0x20001000). stutter= flips only that bit and is reversible; an underflow
# from the boot firmware's watermarks shows as dcn_underflow=1 (sticky) in each window's line.
# Underflow is cleared at every change, so each line says whether that window underflowed.
B=/bin/busybox
g(){ $B grep "^$1=" /proc/power | $B cut -d= -f2; }
win(){
  t0=$($B date +%s); e0=$(g pkg_energy_uj); s=0; n=0
  while [ $(( $($B date +%s) - t0 )) -lt $2 ]; do s=$((s + $(g power_mw))); n=$((n+1)); $B sleep 5; done
  t1=$($B date +%s); e1=$(g pkg_energy_uj)
  echo "$1 secs=$((t1-t0)) pkg_mW=$(( (e1-e0)/((t1-t0)*1000) )) batt_mW=$((s/n)) pct=$(g percent) stutter=$(g stutter) dram=$(g dcn_dram_state) underflow=$(g dcn_underflow) wm=$(g dcn_wm)"
  $B sync
}
set_(){ if echo "$1" > /dev/power; then echo "set $1"; else echo "REFUSED $1"; fi; $B sleep 20; }
echo "start $($B date) smu_fw=$(g smu_fw) stutter=$(g stutter) dram=$(g dcn_dram_state) underflow=$(g dcn_underflow) wm=$(g dcn_wm)"
$B sleep 120
win base-a 150
set_ dcn_wm=linux
win wm-linux-stutter-0 150
for v in 1 0 1 0 1; do set_ stutter=$v; win stutter-$v 150; done
$B dmesg | $B grep -a 'dram_state_cntl\|watermarks'
echo "done $($B date)"
