# Checks the Q2_0 decode kernel (a copy of ggml-hip mmvq-rdna35.cu, 29 December 2026) against the CPU and times it. On the yoga, stops llama-server; expects q2.hip in /root/hip/q2.
for p in $(pidof llama-server); do kill $p; done; cd /root/hip/q2; echo smu=p:1b:960 > /dev/power
b(){ n=$1; shift; /usr/lib/llvm23/bin/clang++ -w -std=c++20 -x hip --offload-arch=gfx1153 -O3 -I/opt/hip/include --rocm-path=/opt/hip --rocm-device-lib-path=/opt/hip/amdgcn/bitcode "$@" -c q2.hip -o $n.o 2>&1 | grep -A3 "error:" | head -20;  /usr/lib/llvm23/bin/clang++ $n.o -o $n -L/opt/hip/lib -lamdhip64 -Wl,-rpath,/opt/hip/lib; }
b base & b g256 -DGROUP=256 & b loads -DNO_MATH & b math -DNO_LOAD & wait
for v in base g256 loads math; do echo "== $v"; timeout 60 ./$v 2>&1 | grep -v REFUSED; done
