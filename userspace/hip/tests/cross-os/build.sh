cd "$(dirname "$0")"
C=/usr/lib/llvm23/bin
$C/clang++ -w -std=c++20 -x hip --offload-arch=gfx1153 -O3 -I/opt/hip/include --rocm-path=/opt/hip --rocm-device-lib-path=/opt/hip/amdgcn/bitcode --cuda-device-only -c xos.hip -o xos.hipfb || exit 1
$C/clang++ -w -std=c++20 -x hip --offload-arch=gfx1153 -O3 -I/opt/hip/include --rocm-path=/opt/hip --rocm-device-lib-path=/opt/hip/amdgcn/bitcode --cuda-device-only --no-gpu-bundle-output -c xos.hip -o xos.co
$C/llvm-readelf -sW xos.co | grep -o "[^ ]*\.kd" | sed 's/\.kd//' > names
n(){ grep "$1" names | head -1; }
D="-DN_Q4G=\"$(n 'q4_stream_matvecILi2048ELb1')\" -DN_Q4D=\"$(n 'q4_stream_matvecILi7680ELb0')\" -DN_Q6=\"$(n q6_streamILi1Ef)\" -DN_MM=\"$(n mm_wmmaILb0ELb1)\""
echo "$D" | sed 's/"/\\"/g' > defs
eval $C/clang++ -std=c++20 -O2 host.cpp $(cat defs) -o xos-akuma -L/opt/hip/lib -lamdhip64 -Wl,-rpath,/opt/hip/lib
head -c 24 xos.hipfb | od -c | head -2
