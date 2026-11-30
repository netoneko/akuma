#!/bin/sh
# Boot the amd64 kernel the way the laptops do — OVMF -> GRUB (multiboot2, a real
# GOP framebuffer) -> NVMe root — on a root holding the kiosk compositor and
# Alpine's Chromium, laid out by overlays/kiosk: Chromium on the whole
# framebuffer as kiosk's Wayland client (docs/archive/KIOSK_RS_WGPU_FRAMEBUFFER.md).
#
#   sh amd64/run-kiosk.sh stage     # build the NVMe image ($W/nvme.img)
#   sh amd64/run-kiosk.sh boot      # boot it (QEMU/KVM, q35, std VGA), QMP at $QMP
#   sh amd64/run-kiosk.sh shot F    # screendump to F (PNG) through QMP
#   sh amd64/run-kiosk.sh keys TEXT # type TEXT into the guest's PS/2 keyboard
#   sh amd64/run-kiosk.sh stop      # stop this rig's QEMU (and no other VM)
#
# Inputs (env):
#   KERNEL   the kernel (default target/x86_64-unknown-none/release/akuma, built with
#            the default driver set: fbcon is not in `headless`)
#   BASE     an amd64/mkdisk.sh image to start from (herd, sshd, busybox)
#   APKROOT  a directory with Alpine's chromium installed, made with
#            `apk.static --root $APKROOT --initdb --usermode --no-scripts add chromium font-dejavu ...`
#   KIOSK    the static compositor (default userspace/graphics/target/x86_64-unknown-linux-musl/
#            release/kiosk, from userspace/graphics/build.sh)
#   HERDR    optional: a herdr linux-x86_64 binary, installed as /bin/herdr
#   URL      what Chromium opens (default file:///root/kiosk.html; the rig has no network)
#   W        work directory (default target/kiosk)
#
# No root, no mount, no mtools: the root is `mkfs.ext2 -d`, the GPT is `parted` on
# a file, and the ESP is QEMU's virtual FAT of a directory.
set -e
cd "$(dirname "$0")/.."
W=${W:-target/kiosk}
KERNEL=${KERNEL:-target/x86_64-unknown-none/release/akuma}
URL=${URL:-file:///root/kiosk.html}
KIOSK=${KIOSK:-userspace/graphics/target/x86_64-unknown-linux-musl/release/kiosk}
# A Unix socket path must be under 108 bytes; $W may not be.
QMP=${QMP:-/tmp/akuma-kiosk-$(id -u).qmp}
mkdir -p "$W"

qmp() {
    python3 - "$QMP" "$@" <<'PY'
import json, os, socket, sys
s = socket.socket(socket.AF_UNIX); s.connect(sys.argv[1]); f = s.makefile("rw")
f.readline(); f.write(json.dumps({"execute": "qmp_capabilities"}) + "\n"); f.flush(); f.readline()
cmd = sys.argv[2]
def call(c, **a):
    f.write(json.dumps({"execute": c, "arguments": a}) + "\n"); f.flush()
    while True:
        r = json.loads(f.readline())
        if "return" in r or "error" in r:
            return r
if cmd == "shot":
    print(call("screendump", filename=sys.argv[3]))
elif cmd == "keys":
    names = {" ": "spc", "\n": "ret", "-": "minus", "/": "slash", ".": "dot", ":": "shift-semicolon",
             "_": "shift-minus", "=": "equal", "'": "apostrophe", '"': "shift-apostrophe", ",": "comma",
             "\x1b": "esc", "\t": "tab"}
    import time
    for ch in sys.argv[3]:
        k = names.get(ch) or (("shift-" + ch.lower()) if ch.isupper() else ch)
        keys = [{"type": "qcode", "data": p} for p in k.split("-")]
        call("send-key", keys=keys); time.sleep(float(os.environ.get("KEY_DELAY", "0.15")))
elif cmd == "key":
    keys = [{"type": "qcode", "data": p} for p in sys.argv[3].split("-")]
    print(call("send-key", keys=keys))
PY
}

case "${1:-}" in
stage)
    : "${BASE:?BASE= an amd64/mkdisk.sh image}" "${APKROOT:?APKROOT= the chromium root}"
    [ -x "$KIOSK" ] || { echo "no kiosk at $KIOSK (userspace/graphics/build.sh)" >&2; exit 1; }
    S=$W/stage
    rm -rf "$S" && mkdir -p "$S"
    cp -a "$APKROOT"/. "$S"/
    # The base image over it: its /bin (herd, sshd, busybox) and /etc win.
    # (`rdump /` writes nothing: dump each top-level entry instead.)
    B=$W/base && rm -rf "$B" && mkdir -p "$B"
    for e in $(debugfs -R "ls -p /" "$BASE" 2>/dev/null | awk -F/ '$6 != "" && $6 != "." && $6 != ".." && $6 != "lost+found" {print $6}'); do
        debugfs -R "rdump /$e $B" "$BASE" >/dev/null 2>&1
    done
    [ -x "$B/bin/herd" ] || { echo "no /bin/herd in $BASE" >&2; exit 1; }
    # rdump writes busybox's 300-odd hard links as copies: make them symlinks again.
    python3 - "$B/bin" <<'PY'
import os, sys, filecmp
d = sys.argv[1]; bb = os.path.join(d, "busybox")
for n in os.listdir(d):
    p = os.path.join(d, n)
    if n != "busybox" and os.path.isfile(p) and not os.path.islink(p) and os.path.getsize(p) == os.path.getsize(bb) and filecmp.cmp(p, bb, shallow=False):
        os.remove(p); os.symlink("busybox", p)
PY
    chmod 755 "$B/bin/busybox"
    cp -a "$B"/. "$S"/ && rm -rf "$B"
    cp -a overlays/kiosk/rootfs/. "$S"/
    install -m 755 "$KIOSK" "$S/bin/kiosk"
    [ -z "$HERDR" ] || install -m 755 "$HERDR" "$S/bin/herdr"
    echo "$URL" > "$S/etc/kiosk.url"
    mkdir -p "$S/tmp" "$S/dev" "$S/proc" "$S/sys" "$S/run" "$S/var/log" "$S/root"
    size=$(du -sm "$S" | cut -f1)
    part=$((size * 3 / 2 + 512))
    rm -f "$W/root.ext2"
    mkfs.ext2 -q -F -L kiosk -d "$S" "$W/root.ext2" "${part}M"
    rm -f "$W/nvme.img"
    truncate -s $((part + 2))M "$W/nvme.img"
    parted -s "$W/nvme.img" mklabel gpt mkpart root ext2 1MiB $((part + 1))MiB
    dd if="$W/root.ext2" of="$W/nvme.img" bs=1M seek=1 conv=notrunc status=none
    rm -f "$W/root.ext2"
    rm -rf "$S"
    echo "nvme.img: ${part} MiB root (staged $size MiB) in $W"
    ;;
boot)
    E=$W/esp
    rm -rf "$E" && mkdir -p "$E/EFI/BOOT"
    cp "$KERNEL" "$E/akuma"
    cat > "$W/grub.cfg" <<EOF
insmod part_gpt
insmod part_msdos
insmod fat
insmod multiboot2
insmod efi_gop
set timeout=0
# The EFI GOP only, in a 32-bit mode: with all_video, GRUB picks the bochs driver
# on std VGA, 800x600 at 24 bpp,
# which the kiosk (XRGB8888 only) refuses.
set gfxmode=${GFXMODE:-1280x800x32,1024x768x32,auto}
set gfxpayload=keep
terminal_output gfxterm
search --no-floppy --file --set=root /akuma
menuentry "kiosk" {
    multiboot2 /akuma init=/bin/herd initargs=daemon root=/dev/nvme0n1p1 ${CMDLINE:-skiptests}
    boot
}
EOF
    grub-mkstandalone -O x86_64-efi -o "$E/EFI/BOOT/BOOTX64.EFI" "boot/grub/grub.cfg=$W/grub.cfg"
    # OVMF does not boot a virtual FAT disk's removable-media path by itself; its
    # shell runs startup.nsh after a 5 s countdown.
    printf 'fs0:\\EFI\\BOOT\\BOOTX64.EFI\r\n' > "$E/startup.nsh"
    rm -f "$QMP"
    exec qemu-system-x86_64 -M q35 -accel kvm -cpu host -m "${MEM:-6144}" -smp "${SMP:-4}" \
        -bios /usr/share/ovmf/OVMF.fd -vga std -display none \
        -drive file=fat:rw:"$E",format=raw,if=ide,index=0 \
        -drive file="$W/nvme.img",format=raw,if=none,id=nv -device nvme,drive=nv,serial=AKUMAKIOSK \
        -serial file:"$W/serial.log" -qmp unix:"$QMP",server,nowait -no-reboot
    ;;
shot)
    out=${2:?shot FILE.png}
    qmp shot "$(realpath "$W")/shot.ppm" >/dev/null
    python3 -c "from PIL import Image; import sys; Image.open(sys.argv[1]).save(sys.argv[2])" "$W/shot.ppm" "$out"
    echo "$out"
    ;;
stop)
    # Only this rig's QEMU (its NVMe serial), never another VM; matched by the
    # process name so the shell running this is not a match itself.
    for p in $(pgrep -x qemu-system-x86); do
        tr '\0' ' ' </proc/$p/cmdline | grep -q 'serial=AKUMAKIOSK' && kill "$p"
    done
    ;;
keys) qmp keys "${2:?keys TEXT}" ;;
key) qmp key "${2:?key NAME (qcode, e.g. ctrl-c)}" ;;
*) sed -n '2,25p' "$0"; exit 2 ;;
esac
