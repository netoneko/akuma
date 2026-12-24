# The OpenBSD box (docs/archive/YOGA7_VM_BOXES.md): OpenBSD has no PVH entry, so it runs under QEMU,
# not as a herd VM. With the hypervisor armed (`kvmctl`, entries 16 and 17) QEMU uses Akuma's
# /dev/kvm (`-accel kvm` with the split irqchip, docs/archive/QEMU_KVM_ACCEL.md); on any other entry
# /dev/kvm does not open and it falls back to TCG. QEMU is Alpine's, unpacked in /opt/qemu
# (overlays/yoga7/guests/README.md); the console is this service's log, sshd is host port 2227.
# Started by `herd enable vm-openbsd`.
T=/opt/qemu
/bin/busybox mkdir -p /var/tmp
if ( : < /dev/kvm ) 2>/dev/null; then
  ACCEL="-M pc,kernel-irqchip=split,smm=off -vga none -accel kvm -cpu host,+invtsc -m 2048"
else
  ACCEL="-M pc -accel tcg -cpu max -m 2048"
fi
exec $T/lib/ld-musl-x86_64.so.1 --library-path $T/lib:$T/usr/lib $T/usr/bin/qemu-system-x86_64 -L $T/usr/share/qemu \
  $ACCEL -smp 1 \
  -drive file=/boot/openbsd.img,format=raw,if=virtio \
  -netdev user,id=n0,hostfwd=tcp::2227-:22 -device virtio-net-pci,netdev=n0 \
  -display none -serial stdio -monitor none -no-reboot </dev/null
