# The OpenBSD box (docs/archive/YOGA7_VM_BOXES.md): OpenBSD has no PVH entry, so it runs under
# QEMU with TCG (QEMU's KVM accelerator does not start on Akuma's /dev/kvm), not as a herd VM.
# QEMU is Alpine's, unpacked in /opt/qemu (overlays/yoga7/guests/README.md); the console is
# this service's log, sshd is host port 2227. Started by `herd enable vm-openbsd`.
T=/opt/qemu
/bin/busybox mkdir -p /var/tmp
exec $T/lib/ld-musl-x86_64.so.1 --library-path $T/lib:$T/usr/lib $T/usr/bin/qemu-system-x86_64 -L $T/usr/share/qemu \
  -M pc -accel tcg -cpu max -m 2048 -smp 1 \
  -drive file=/boot/openbsd.img,format=raw,if=virtio \
  -netdev user,id=n0,hostfwd=tcp::2227-:22 -device virtio-net-pci,netdev=n0 \
  -display none -serial stdio -monitor none -no-reboot </dev/null
