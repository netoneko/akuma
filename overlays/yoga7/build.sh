#!/bin/sh
# overlays/yoga7, step 1 of 2 — run as a normal user, anywhere with a Rust
# toolchain (yoga7 itself, or the workstation). (README.md here.)
#
# Fresh clone of BRANCH, two kernels with every driver (a `no-tests` one for
# use, a plain one that runs the self-test suite: the first boots on new
# hardware want the suite), and a RAM root image holding the MT7925 firmware.
# Nothing here needs root and nothing outside $W is touched.
#
#   sh build.sh                                    # log: $W/build.log
#   FW_DIR=~/.akuma/yoga7-w0/fw sh build.sh        # firmware from there, not /lib/firmware
#
# The root is a RAM image (a GRUB module, `root.img`) until Akuma has a
# partition of its own (docs/archive/AKUMA_YOGA7.md § 4): 256 MiB, because the
# ESP has 539 MiB free and holds two kernels besides.
#
# Step 2 (`install.sh`, root, on yoga7) puts the result on the ESP behind
# systemd-boot. Unpushed work: a `$W/local.tar` of working-tree files (paths
# relative to the repo root) is unpacked over the clone before building.
export PATH=$HOME/.cargo/bin:$PATH
W=${W:-$HOME/akuma-yoga7}
BRANCH=${BRANCH:-yoga7}
REPO=${REPO:-https://github.com/netoneko/akuma-litter.git}
FW_DIR=${FW_DIR:-/lib/firmware/mediatek/mt7925}
OUT=$W/out
mkdir -p $W $OUT
exec > $W/build.log 2>&1
set -x
date
# The firmware first: without it the image is pointless for W1.
T=$W/fw
rm -rf $T
mkdir -p $T
for f in WIFI_MT7925_PATCH_MCU_1_1_hdr.bin WIFI_RAM_CODE_MT7925_1_1.bin; do
    if [ -f "$FW_DIR/$f" ]; then
        cp "$FW_DIR/$f" $T/
    elif [ -f "$FW_DIR/$f.zst" ]; then
        zstd -q -d -o $T/$f "$FW_DIR/$f.zst" || exit 1
    else
        echo "missing $FW_DIR/$f(.zst)"
        exit 1
    fi
done
sha256sum $T/*.bin

rm -rf $W/akuma
git clone --depth 1 --branch "$BRANCH" "$REPO" $W/akuma || exit 1
cd $W/akuma || exit 1
git submodule update --init --depth 1 --force \
    crates/akuma-fbcon/vendor/spleen userspace/meow
# tinycc: see overlays/ryzen/build.sh. Without the bundle the image has no /bin/tcc.
git submodule init userspace/tcc/tinycc
if [ -f $W/tinycc.bundle ]; then
    git clone -q --no-checkout $W/tinycc.bundle userspace/tcc/tinycc
    git -C userspace/tcc/tinycc checkout -q --force "$(git ls-tree HEAD userspace/tcc/tinycc | awk '{print $3}')"
fi
export CC=clang
git log --oneline -1
if [ -f $W/local.tar ]; then
    tar -xf $W/local.tar && tar -tf $W/local.tar
fi
rustup target add x86_64-unknown-none

K=target/x86_64-unknown-none/release/akuma
cargo build -p akuma --target x86_64-unknown-none --release --features vfat,ext4 || exit 1
cp $K $OUT/akuma-amd64.tests
cargo build -p akuma --target x86_64-unknown-none --release --features no-tests,vfat,ext4 || exit 1
cp $K $OUT/akuma-amd64
nm $K | grep -q 'mt7925' || { echo "the kernel has no mt7925 driver"; exit 1; }

sh amd64/mkdisk.sh $OUT/root.img 256 || exit 1
DEBUGFS=/sbin/debugfs
for d in /lib /lib/firmware /lib/firmware/mediatek /lib/firmware/mediatek/mt7925; do
    $DEBUGFS -w -R "mkdir $d" $OUT/root.img >/dev/null 2>&1
done
for f in $T/*.bin; do
    n=/lib/firmware/mediatek/mt7925/$(basename $f)
    $DEBUGFS -w -R "rm $n" $OUT/root.img >/dev/null 2>&1
    $DEBUGFS -w -R "write $f $n" $OUT/root.img >/dev/null 2>&1
    echo "image: $n $($DEBUGFS -R "stat $n" $OUT/root.img 2>/dev/null | grep -o 'Size: [0-9]*')"
done

# This overlay's rootfs/ onto the image (klog enabled): directories, then files;
# debugfs `write` refuses to overwrite, so an existing file is removed first.
(cd overlays/yoga7/rootfs && find . -mindepth 1 -type d | sed 's|^\./||' | sort) | while read -r d; do
    $DEBUGFS -w -R "mkdir /$d" $OUT/root.img >/dev/null 2>&1
done
(cd overlays/yoga7/rootfs && find . -type f | sed 's|^\./||' | sort) | while read -r f; do
    $DEBUGFS -w -R "rm /$f" $OUT/root.img >/dev/null 2>&1
    $DEBUGFS -w -R "write overlays/yoga7/rootfs/$f /$f" $OUT/root.img >/dev/null 2>&1
    echo "overlay: /$f $($DEBUGFS -R "stat /$f" $OUT/root.img 2>/dev/null | grep -o 'Size: [0-9]*')"
done

cp target/x86_64-unknown-none/release/amd64-ssh-test-key* $OUT/ 2>/dev/null
cp overlays/yoga7/grub.cfg $OUT/
md5sum $OUT/akuma-amd64 $OUT/akuma-amd64.tests $OUT/root.img
du -ch $OUT/akuma-amd64 $OUT/akuma-amd64.tests $OUT/root.img | tail -1
echo "== BUILD DONE $(date)"
