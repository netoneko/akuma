#!/bin/sh
# Build (or test) the graphics workspace for Akuma: static x86_64 musl binaries.
#
#   userspace/graphics/build.sh            # kiosk and fbshot in target/x86_64-unknown-linux-musl/release
#   userspace/graphics/build.sh test       # host tests (run as static musl binaries)
#
# Smithay links libxkbcommon. The host has none for musl, so Alpine's static
# build is fetched once (apk.static, no root) into target/akuma-sysroot and only
# libxkbcommon.a is put on the link path. At runtime the keymap comes from the
# guest's /usr/share/X11/xkb (xkeyboard-config, which Chromium's packages pull in).
set -eu
cd "$(dirname "$0")"
T=x86_64-unknown-linux-musl
SYS=$PWD/target/akuma-sysroot
LIB=$PWD/target/akuma-xkb
ALPINE=${ALPINE:-https://dl-cdn.alpinelinux.org/alpine/latest-stable}
APK_TOOLS=${APK_TOOLS:-apk-tools-static-3.0.9-r0.apk}

if [ ! -f "$LIB/libxkbcommon.a" ]; then
    mkdir -p "$SYS" "$LIB" target/apk
    if [ ! -x target/apk/sbin/apk.static ]; then
        wget -q -O target/apk/apk-tools-static.apk "$ALPINE/main/x86_64/$APK_TOOLS"
        tar -xzf target/apk/apk-tools-static.apk -C target/apk sbin/apk.static 2>/dev/null
    fi
    target/apk/sbin/apk.static --root "$SYS" --initdb --usermode --no-scripts --allow-untrusted \
        -X "$ALPINE/main" -X "$ALPINE/community" add libxkbcommon-static >/dev/null
    cp "$SYS/usr/lib/libxkbcommon.a" "$LIB/"
fi
export RUSTFLAGS="${RUSTFLAGS:-} -L native=$LIB"

case "${1:-build}" in
build)
    cargo build --release --target $T -p kiosk-rs -p fbshot --no-default-features --features akuma
    ;;
test)
    cargo test --target $T -p smithay-wgpu-renderer
    cargo test --target $T -p kiosk-rs --no-default-features --features akuma
    cargo test --target $T -p fbshot
    ;;
*) echo "usage: $0 [build|test]" >&2; exit 2 ;;
esac
