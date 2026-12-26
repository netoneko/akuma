#!/bin/sh
# Build ROCm's device libraries (ocml, ockl, oclc_*; NCSA licence) on the workstation with the
# yoga's own compiler: Alpine's clang 23 in an unprivileged Alpine root under bwrap. The bitcode
# has to come from a clang no newer than the one that links it (Alpine clang23 on the yoga's
# Akuma); TheRock's, from LLVM 24, warns on every link. ~20 s on 16 cores.
#
#   sh overlays/yoga7/hip-devlibs.sh WORKDIR [BRANCH]
#
# Leaves WORKDIR/devlibs-clang23.tar (amdgcn/bitcode/*.bc + share/hip/version) for /opt/hip on
# the yoga, and prints what to record in overlays/yoga7/BUILDS.md.
set -eu
W=${1:?workdir}
BRANCH=${2:-amd-staging}
ALPINE=https://dl-cdn.alpinelinux.org/alpine/latest-stable
mkdir -p "$W" && cd "$W"
R=$PWD/root
run() { bwrap --bind "$R" / --dev /dev --proc /proc --unshare-user --uid 0 --gid 0 "$@"; }

if [ ! -x "$R/usr/lib/llvm23/bin/clang" ]; then
    V=$(curl -sf $ALPINE/releases/x86_64/latest-releases.yaml | grep -m1 'file: alpine-minirootfs' | awk '{print $2}')
    curl -sfLO "$ALPINE/releases/x86_64/$V"
    mkdir -p "$R" && tar -xzf "$V" -C "$R"
    cp /etc/resolv.conf "$R/etc/"
    run --share-net /bin/sh -c 'apk add -q build-base cmake samurai clang23 clang23-dev clang23-static llvm23 llvm23-dev llvm23-static lld23'
    # Alpine's LLVM cmake exports name test-only archives it does not ship; device-libs links none.
    run /bin/sh -c 'for f in $(grep -ho "\${_IMPORT_PREFIX}/lib/lib[A-Za-z0-9_]*\.a" /usr/lib/llvm23/lib/cmake/llvm/LLVMExports-*.cmake /usr/lib/llvm23/lib/cmake/clang/ClangTargets-*.cmake | sed "s|\${_IMPORT_PREFIX}|/usr/lib/llvm23|" | sort -u); do [ -e $f ] || /usr/lib/llvm23/bin/llvm-ar rc $f; done'
fi

rm -rf src && git clone -q --depth 1 --filter=blob:none --sparse -b "$BRANCH" https://github.com/ROCm/llvm-project.git src
(cd src && git sparse-checkout set amd/device-libs)
rm -rf "$R/build" && mkdir -p "$R/build/out" && cp -r src/amd/device-libs "$R/build/"
run /bin/sh -c 'cd /build/out && cmake -G Ninja -DCMAKE_BUILD_TYPE=Release \
    -DCMAKE_C_COMPILER=/usr/lib/llvm23/bin/clang -DCMAKE_CXX_COMPILER=/usr/lib/llvm23/bin/clang++ \
    -DLLVM_DIR=/usr/lib/llvm23/lib/cmake/llvm -DClang_DIR=/usr/lib/llvm23/lib/cmake/clang \
    ../device-libs > cfg.log && ninja > build.log'

# clang adds its HIP wrapper header (device math) only when it recognises a HIP install by this file.
mkdir -p share/hip
printf 'HIP_VERSION_MAJOR=7\nHIP_VERSION_MINOR=17\nHIP_VERSION_PATCH=26434\n' > share/hip/version
tar -cf devlibs-clang23.tar -C "$R/build/out" amdgcn -C "$W" share/hip

echo "source:    ROCm/llvm-project $BRANCH $(git -C src rev-parse --short HEAD) amd/device-libs"
echo "compiler:  $(run /usr/lib/llvm23/bin/clang --version | head -1), Alpine $(cat "$R/etc/alpine-release")"
md5sum devlibs-clang23.tar "$R"/build/out/amdgcn/bitcode/ocml.bc "$R"/build/out/amdgcn/bitcode/ockl.bc
