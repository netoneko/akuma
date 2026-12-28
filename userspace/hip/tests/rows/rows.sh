# Times q4_stream_matvec (a copy of ggml's kernel, 27 December 2026) by number of waves. Runs on the yoga with no server up; needs rows.hip beside it.
for p in $(pidof llama-server); do kill $p; done; sleep 2
cd /root/hip/gu; cp "$OLDPWD/rows.hip" . 2>/dev/null; echo smu=p:1b:960 > /dev/power
b(){ n=$1; shift; /usr/lib/llvm23/bin/clang++ -w -std=c++20 -x hip --offload-arch=gfx1153 -O3 -I/opt/hip/include --rocm-path=/opt/hip --rocm-device-lib-path=/opt/hip/amdgcn/bitcode "$@" -c rows.hip -o $n.o 2>&1 | grep -A3 "error:" | head -20;  /usr/lib/llvm23/bin/clang++ $n.o -o $n -L/opt/hip/lib -lamdhip64 -Wl,-rpath,/opt/hip/lib; }
b r0 & b r1 -DAHEAD=1 & b r2 -DSTAGE=2560 & b r3 -DSTAGE=2560 -DAHEAD=1 & b r4 -DSTAGE=2560 -DAHEAD=1 -DEARLY & b r5 -DSTAGE=1280 -DAHEAD=1 & wait
for v in "r0 base" "r1 ahead" "r2 stage2560" "r3 both" "r4 both+early" "r5 stage1280+ahead" "r0 base"; do echo "== $v"; ./${v%% *} | grep waves; done
/usr/lib/llvm23/bin/clang++ -w -std=c++20 -x hip --offload-arch=gfx1153 -O3 -I/opt/hip/include --rocm-path=/opt/hip --rocm-device-lib-path=/opt/hip/amdgcn/bitcode --cuda-device-only -S rows.hip -o r0.s; grep -a "vgpr_count\|group_segment_fixed_size" r0.s | paste - - | sort | uniq -c
