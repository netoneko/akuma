#!/usr/bin/env bash
# Build and run the standalone amd64 self-hosting demo on an x86_64 Linux host.
set -euo pipefail
cd "$(dirname "$0")/../.."

out=$PWD/target/selfhost-amd64
image=$out/root.img
target=x86_64-unknown-none
guest_kernel=/src/akuma/target/$target/release/akuma
font=crates/akuma-fbcon/vendor/spleen
alpine=https://dl-cdn.alpinelinux.org/alpine/v3.23/main
mkdir -p "$out"
exec 9>"$out/lock"
flock -n 9 || { echo 'The self-host demo is already in use.' >&2; exit 1; }

build_seed() {
    CARGO_TARGET_DIR=$out/seed-target \
        cargo "$@" build --locked -p akuma --target "$target" --release --features no-tests
}

rebuild_kernel() {
    [[ -f $image ]] || { echo 'Run prepare first.' >&2; exit 1; }
    build_seed
    cp "$out/seed-target/$target/release/akuma" "$out/seed.elf.new"
    mv -f "$out/seed.elf.new" "$out/seed.elf"
    echo "Rebuilt the host boot kernel at $out/seed.elf."
}

prepare() (
    if [[ $(uname -s)/$(uname -m) != Linux/x86_64 ]]; then
        echo 'Prepare this demo on x86_64 Linux.' >&2
        exit 1
    fi
    if [[ -e $image ]]; then
        echo "Image already exists at $image. Move $out aside to start over." >&2
        exit 1
    fi

    local nightly musl revision stage root package index
    nightly=$(awk -F '"' '/^channel = / {print $2}' rust-toolchain.toml)
    musl=$nightly-x86_64-unknown-linux-musl
    revision=$(git rev-parse --short HEAD)
    git submodule update --init -- "$font"
    rustup toolchain install "$nightly" --profile minimal --target "$target"
    rustup toolchain install "$musl" --profile minimal --target "$target" --force-non-host

    stage=$(mktemp -d "$out/stage.XXXXXX")
    trap 'rm -r -- "$stage"' EXIT
    root=$stage/root
    mkdir -p "$root"/{src/akuma,root,tmp,usr/local}
    git archive HEAD | tar -x -C "$root/src/akuma"
    git -C "$font" archive "$(git rev-parse "HEAD:$font")" | tar -x -C "$root/src/akuma/$font"
    printf '%s\n' "$revision" > "$root/root/source-revision"
    cp overlays/devbox-amd64/selfhost-build.sh "$root/root/"

    (
        cd "$root/src/akuma"
        AKUMA_SHA_OVERRIDE=$revision build_seed "+$nightly"
        cargo "+$nightly" vendor --locked > "$stage/vendor.toml"
        printf '\n' >> .cargo/config.toml
        cat "$stage/vendor.toml" >> .cargo/config.toml
    )
    local rustc
    rustc=$(rustup which --toolchain "$musl" rustc)
    cp -a "$(dirname "$(dirname "$rustc")")" "$root/usr/local/rust"

    index=$(curl -fsSL --retry 3 "$alpine/x86_64/APKINDEX.tar.gz" | tar -xzO APKINDEX)
    for package in apk-tools-static alpine-keys; do
        local version
        version=$(awk -v name="$package" '$0 == "P:" name { getline; print substr($0, 3); exit }' <<< "$index")
        [[ -n $version ]] || { echo "Alpine package missing: $package" >&2; exit 1; }
        curl -fsSL --retry 3 "$alpine/x86_64/$package-$version.apk" -o "$stage/$package.apk"
    done
    tar --warning=no-unknown-keyword -xzf "$stage/apk-tools-static.apk" -C "$stage" sbin/apk.static
    tar --warning=no-unknown-keyword -xzf "$stage/alpine-keys.apk" -C "$root" etc/apk/keys
    "$stage/sbin/apk.static" --root "$root" --initdb --no-cache --no-scripts --usermode \
        --repositories-file /dev/null --repository "$alpine" add busybox-static ca-certificates-bundle gcc musl-dev
    install -m 0755 "$stage/sbin/apk.static" "$root/bin/apk"
    printf '%s\n' "$alpine" > "$root/etc/apk/repositories"
    printf 'nameserver 10.0.2.3\n' > "$root/etc/resolv.conf"
    install -m 0644 overlays/devbox-amd64/rootfs/etc/profile "$root/etc/profile"
    local applets applet
    applets=$("$root/bin/busybox.static" --list)
    for applet in $applets; do
        [[ -e $root/bin/$applet || -L $root/bin/$applet ]] || ln -s busybox.static "$root/bin/$applet"
    done

    truncate -s 6G "$stage/root.img"
    mkfs.ext2 -q -F -d "$root" "$stage/root.img"
    cp "$out/seed-target/$target/release/akuma" "$out/seed.elf"
    mv "$stage/root.img" "$image"
    echo "Prepared $revision. Run $0 boot."
)

boot() {
    local kernel=$out/seed.elf
    local cpus
    local cmdline='virtio_mmio.device=512@0xfeb00000:5 virtio_mmio.device=512@0xfeb00200:6 init=/bin/busybox.static initargs=sh,-l'
    local -a disk_mode=()
    if [[ ${1:-} == rebuilt ]]; then
        kernel=$out/rebuilt.elf
        disk_mode=(-snapshot)
    fi
    if [[ ${SELFHOST_VERBOSE:-0} != 1 ]]; then
        cmdline+=' serial_quiet'
    fi
    [[ -f $image && -s $kernel ]] || { echo 'Run prepare or extract first.' >&2; exit 1; }
    cpus=$(nproc)
    if (( cpus < 2 )); then
        cpus=2
    elif (( cpus > 4 )); then
        cpus=4
    fi
    exec qemu-system-x86_64 -M microvm -accel kvm -cpu host \
        -m 6144 -smp "$cpus" -global virtio-mmio.force-legacy=false \
        -kernel "$kernel" -drive "file=$image,if=none,format=raw,id=d0" \
        -device virtio-blk-device,drive=d0,bus=virtio-mmio-bus.0 \
        -netdev user,id=n0 -device virtio-net-device,netdev=n0,bus=virtio-mmio-bus.1 \
        -append "$cmdline" \
        -nographic -no-reboot "${disk_mode[@]}"
}

extract() (
    local elf expected actual
    expected=$(debugfs -R 'cat /root/selfhost.sha256' "$image")
    if [[ ! $expected =~ ^[0-9a-f]{64}$ ]]; then
        echo 'No build checksum. Complete the in-guest build first.' >&2
        exit 1
    fi
    elf=$(mktemp)
    trap 'rm -- "$elf"' EXIT
    debugfs -R "dump $guest_kernel \"$elf\"" "$image"
    actual=$(sha256sum "$elf")
    if [[ ${actual%% *} != "$expected" ]] || ! readelf -h "$elf" >/dev/null; then
        echo 'Extracted kernel failed ELF or checksum verification.' >&2
        exit 1
    fi
    cp "$elf" "$out/rebuilt.elf"
    sha256sum "$out/rebuilt.elf"
)

case "$*" in
    prepare) prepare ;;
    rebuild-kernel) rebuild_kernel ;;
    boot) boot ;;
    'boot rebuilt') boot rebuilt ;;
    extract) extract ;;
    *) echo "Usage: $0 {prepare|rebuild-kernel|boot|extract|boot rebuilt}" >&2; exit 2 ;;
esac
