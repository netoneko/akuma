#!/bin/sh
# Build the Denver and Taoxichuan EC2 disks from this checkout.
#
#   SSH_PUBLIC_KEY_FILE=key.pub scripts/ami/build-tokio-amis.sh OUTDIR
#
# Writes OUTDIR/{denver,taoxichuan}.elf, the staged root OUTDIR/root (shared:
# the packer only reads it), and OUTDIR/{denver,taoxichuan}.raw with their
# SHA-256 in OUTDIR/SHA256SUMS. Upload each with scripts/ami/upload-snapshot.sh.
#
# Both kernels boot `init=/bin/sshd` from the NVMe root, on every vCPU the
# instance has up to AKUMA_AMI_SMP_CPUS. Denver carries the JVM gate's feature
# set (overlays/denver/build-kernel.sh) minus trace-err, whose per-syscall
# console lines would go to the EC2 serial port.
#
# Environment:
#   SSH_PUBLIC_KEY_FILE / SSH_PUBLIC_KEY   the baked login key (stage-ssh-root.sh)
#   AKUMA_AMI_DISK_MIB   disk size, default 4096 (room for a JDK and a Rust toolchain)
#   AKUMA_AMI_SMP_CPUS   default 2
#   DENVER_FEATURES      default ami + the JVM set below
#   HELLO_ELF            the ESP fallback's /bin/hello, default the staged busybox
#   KERNELS_DIR          take denver.elf and taoxichuan.elf from here instead of building them
#                        (a host without the pinned nightly; build them elsewhere with the
#                        same features)
#   AMI_TOOLS_ENV        a file sourced (in a subshell) before each pack, for a host whose
#                        grub-mkstandalone/mtools/sfdisk live outside PATH; never before cargo
#   BUSYBOX, USERSPACE_BIN, SKIP_BUILD, APK, APK_KEYS_DIR   passed to stage-ssh-root.sh
set -eu

[ "$#" -eq 1 ] || { sed -n '2,27p' "$0" | sed 's/^# \{0,1\}//'; exit 2; }
out=$1
here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
repo=$(CDPATH='' cd -- "$here/../.." && pwd)
target=x86_64-unknown-none
denver_features=${DENVER_FEATURES:-ami,wx-relaxed,vsyscall,procfs-diag,lazy-release-sweep,sysinfo,getcpu,fault-signal}
[ ! -e "$out" ] || { echo "OUTDIR already exists: $out" >&2; exit 1; }
mkdir -p "$out"
out=$(CDPATH='' cd -- "$out" && pwd)
tdir=${CARGO_TARGET_DIR:-$repo/target}

cd "$repo"
if [ -n "${KERNELS_DIR:-}" ]; then
    echo "== kernels from $KERNELS_DIR"
    cp "$KERNELS_DIR/denver.elf" "$KERNELS_DIR/taoxichuan.elf" "$out/"
else
    echo "== denver ($denver_features)"
    cargo build -p denver --target "$target" --release --features "$denver_features"
    cp "$tdir/$target/release/denver" "$out/denver.elf"
    echo "== taoxichuan (ami)"
    cargo build -p taoxichuan --target "$target" --release --features ami
    cp "$tdir/$target/release/taoxichuan" "$out/taoxichuan.elf"
fi

echo "== root"
"$here/stage-ssh-root.sh" "$out/root"
hello=${HELLO_ELF:-$out/root/bin/busybox}

for k in denver taoxichuan; do
    echo "== pack $k"
    (
        if [ -n "${AMI_TOOLS_ENV:-}" ]; then . "$AMI_TOOLS_ENV"; fi
        NVME_ROOT_TREE="$out/root" AKUMA_AMI_INIT=/bin/sshd \
            AKUMA_AMI_SMP_CPUS="${AKUMA_AMI_SMP_CPUS:-2}" AKUMA_AMI_DISK_MIB="${AKUMA_AMI_DISK_MIB:-4096}" \
            "$here/build-amd64.sh" "$out/$k.elf" "$hello" "$out/$k.raw"
    ) > "$out/$k-pack.log" 2>&1 || { tail -20 "$out/$k-pack.log" >&2; exit 1; }
done
(cd "$out" && sha256sum denver.elf taoxichuan.elf denver.raw taoxichuan.raw > SHA256SUMS && cat SHA256SUMS)
