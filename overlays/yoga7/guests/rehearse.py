#!/usr/bin/env python3
"""Rehearse one yoga7 VM box on the workstation before the metal (docs/archive/YOGA7_VM_BOXES.md).

Boots the amd64 Akuma kernel under QEMU with nested SVM (`-accel kvm -cpu host,+invtsc`: the
yoga7's metal reports an invariant TSC, QEMU hides it unless asked; needs `kvm_amd nested=1`), with herd as init and exactly one `vm = true` service from `conf/`, the same
file the yoga7 gets. The guest's kernel and disk sit in the host's ext2 root where the conf says
(`/boot/...`), as on p5. The guest console is herd's log; it is read back with `debugfs` while the
VM runs. Passes when the log holds `GUEST-NETCHECK done` and no `FAIL` probe (or `--expect TEXT`).

  overlays/yoga7/guests/rehearse.py CONF FILE=HOSTPATH... [--expect TEXT] [--timeout S] [--hold]

e.g. rehearse.py ../rootfs/etc/herd/available/vm-linux.conf ~/dl/vmlinux=/boot/linux-vmlinux img/linux.img=/boot/linux.img
"""
import argparse, os, shutil, subprocess, sys, tempfile, time

here = os.path.dirname(os.path.abspath(__file__))
repo = os.path.abspath(os.path.join(here, "../../.."))
ap = argparse.ArgumentParser()
ap.add_argument("conf")
ap.add_argument("files", nargs="*", help="LOCAL=HOSTPATH (a file or a directory) to put in the host root")
ap.add_argument("--kernel", default=f"{repo}/target/x86_64-unknown-none/release/akuma")
ap.add_argument("--busybox", default=os.path.expanduser("~/busybox-x86_64"))
ap.add_argument("--expect", default="GUEST-NETCHECK done")
ap.add_argument("--timeout", type=int, default=600)
ap.add_argument("--hold", action="store_true", help="leave QEMU running after the verdict")
ap.add_argument("--port", type=int, default=0, help="host TCP port to forward to the same host port in Akuma")
ap.add_argument("--work", default="")
ap.add_argument("--kvmmem", type=int, default=3072,
                help="MiB for the kvmmem= reserve (/dev/kvm VMs need it whole: 2048 fits below the 4 GiB hole)")
a = ap.parse_args()

name = os.path.basename(a.conf).removesuffix(".conf")
w = a.work or tempfile.mkdtemp(prefix=f"rehearse-{name}-")
host = f"{w}/host"
shutil.rmtree(host, ignore_errors=True)
for d in ("bin", "boot", "etc/herd/enabled", "var/log/herd", "var/run/herd", "dev", "proc", "sys", "tmp", "root"):
    os.makedirs(f"{host}/{d}", exist_ok=True)
for src, dst in (("userspace/target/x86_64-unknown-none/release/herd", "bin/herd"), (a.busybox, "bin/busybox")):
    shutil.copy(os.path.join(repo, src), f"{host}/{dst}")
    os.chmod(f"{host}/{dst}", 0o755)
shutil.copy(a.conf, f"{host}/etc/herd/enabled/{name}.conf")
size = 64 << 20
for f in a.files:
    src, dst = f.split("=", 1)
    os.makedirs(os.path.dirname(f"{host}{dst}"), exist_ok=True)
    if os.path.isdir(src):
        subprocess.run(["cp", "-a", src, f"{host}{dst}"], check=True)
        size += int(subprocess.run(["du", "-sb", src], capture_output=True, text=True).stdout.split()[0])
    else:
        subprocess.run(["cp", "--sparse=always", src, f"{host}{dst}"], check=True)
        size += os.path.getsize(src)
root = f"{w}/root.img"
subprocess.run(["mke2fs", "-q", "-t", "ext2", "-d", host, "-L", "kvmhost", root, f"{size * 5 // 4 >> 20}M"], check=True)
log = f"{w}/serial.log"
fwd = f",hostfwd=tcp:127.0.0.1:{a.port}-:{a.port}" if a.port else ""
q = subprocess.Popen([
    "qemu-system-x86_64", "-M", "microvm", "-accel", "kvm", "-cpu", "host,+invtsc",
    "-global", "virtio-mmio.force-legacy=false", "-m", "6144", "-smp", "4",
    "-kernel", a.kernel,
    "-drive", f"id=d0,file={root},format=raw,if=none", "-device", "virtio-blk-device,drive=d0,bus=virtio-mmio-bus.0",
    "-netdev", f"user,id=n0{fwd}", "-device", "virtio-net-device,netdev=n0,bus=virtio-mmio-bus.1",
    "-append", "virtio_mmio.device=512@0xfeb00000:5 virtio_mmio.device=512@0xfeb00200:6 "
               f"kvmctl kvmmem={a.kvmmem} kvmcores=2,3 init=/bin/herd initargs=daemon",
    "-serial", f"file:{log}", "-display", "none", "-no-reboot"], stderr=subprocess.DEVNULL)
print(f"work {w}  qemu pid {q.pid}  serial {log}", flush=True)


def guest_log():
    r = subprocess.run(["debugfs", "-R", f"cat /var/log/herd/{name}.log", root], capture_output=True)
    return r.stdout.decode("latin1")


verdict, t0, text = "TIMEOUT", time.time(), ""
while time.time() - t0 < a.timeout:
    time.sleep(10)
    if q.poll() is not None:
        verdict = "QEMU EXITED"
        break
    text = guest_log()
    if a.expect in text:
        probes = [l for l in text.splitlines() if l.startswith("GUEST-NETCHECK ")]
        verdict = "FAIL" if any(" FAIL" in l for l in probes) else "PASS"
        break
print(f"--- {name}.log ({len(text)} bytes) ---\n{text[-6000:]}")
print(f"[rehearse] {name}: {verdict} after {int(time.time() - t0)} s")
if not a.hold:
    q.terminate()
sys.exit(0 if verdict == "PASS" else 1)
