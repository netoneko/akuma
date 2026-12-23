#!/usr/bin/env python3
"""Build the OpenBSD box's disk for the yoga7 (docs/archive/YOGA7_VM_BOXES.md).

OpenBSD has no PVH entry, so it cannot be a herd VM service; on the yoga it runs under QEMU (TCG),
and this disk is what QEMU boots: MBR, `installboot`, one FFS partition, `set tty com0`.

QEMU (PC machine, KVM) boots the release's miniroot with the blank disk beside it. The boot
loader's prompt is on the (absent) display, so `set tty com0` is typed through QEMU's monitor
(`sendkey`); from there on everything is the serial console: this script answers the installer
with (S)hell, gives the NIC QEMU's static address and runs `openbsd/setup.sh`, fetched from a
throwaway HTTP server here (10.0.2.2 from QEMU's user network). setup.sh partitions, newfs-es,
unpacks the base set and writes fstab, boot.conf, ttys, rc.local and root's authorized_keys.

The base set is repacked without `usr/share/relink/kernel.tgz` (363 MiB of the 904 the set
unpacks to): that is the kit OpenBSD relinks a fresh kernel from at every boot, and without it the
system fits a 1 GiB disk with room to spare. The boot-time relink then reports it missing and
keeps the installed kernel.

  openbsd-image.py OUT.img [authorized_keys] [--size 1G] [--release 8.0] [--dl DIR]
"""
import argparse, functools, hashlib, http.server, os, re, shutil, socket, subprocess, sys, tempfile, threading, time

import pexpect

here = os.path.dirname(os.path.abspath(__file__))
ap = argparse.ArgumentParser()
ap.add_argument("out")
ap.add_argument("keys", nargs="?", default="")
ap.add_argument("--size", default="1G")
ap.add_argument("--release", default="8.0")
ap.add_argument("--dl", default="", help="download cache (default: beside OUT)")
a = ap.parse_args()

rel = a.release.replace(".", "")
dl = a.dl or os.path.join(os.path.dirname(os.path.abspath(a.out)), f"openbsd-{a.release}")
os.makedirs(dl, exist_ok=True)
url = f"https://cdn.openbsd.org/pub/OpenBSD/{a.release}/amd64"
subprocess.run(["curl", "-fsSo", f"{dl}/SHA256", f"{url}/SHA256"], check=True)
sums = dict(re.findall(r"SHA256 \((\S+)\) = (\w+)", open(f"{dl}/SHA256").read()))


def sha256(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for b in iter(lambda: f.read(1 << 20), b""):
            h.update(b)
    return h.hexdigest()


for f in (f"base{rel}.tgz", "bsd", f"miniroot{rel}.img"):
    p = f"{dl}/{f}"
    if not os.path.exists(p) or sha256(p) != sums[f]:
        subprocess.run(["curl", "-fsSo", p, f"{url}/{f}"], check=True)
    if sha256(p) != sums[f]:
        sys.exit(f"{f}: SHA256 does not match the release's list")

srv = tempfile.mkdtemp(prefix="openbsd-srv-")
subprocess.run(f"gzip -dc '{dl}/base{rel}.tgz' | tar --delete -f - ./usr/share/relink/kernel.tgz | gzip -1 > '{srv}/base.tgz'",
               shell=True, check=True)
os.symlink(f"{dl}/bsd", f"{srv}/bsd")
for f in ("setup.sh", "rc.local"):
    shutil.copy(f"{here}/openbsd/{f}", srv)
open(f"{srv}/authorized_keys", "w").write(open(a.keys).read() if a.keys else "")
httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(http.server.SimpleHTTPRequestHandler, directory=srv))
threading.Thread(target=httpd.serve_forever, daemon=True).start()
port = httpd.server_address[1]

if os.path.exists(a.out):
    os.unlink(a.out)
subprocess.run(["truncate", "-s", a.size, a.out], check=True)
mon = f"{srv}/monitor"
cmd = ["qemu-system-x86_64", "-M", "pc", "-accel", "kvm", "-cpu", "host", "-m", "1024", "-smp", "1",
       "-drive", f"file={dl}/miniroot{rel}.img,format=raw,if=ide,snapshot=on",
       "-drive", f"id=out,file={a.out},format=raw,if=none", "-device", "virtio-blk-pci,drive=out",
       "-netdev", "user,id=n0", "-device", "virtio-net-pci,netdev=n0",
       "-boot", "menu=off", "-display", "none", "-serial", "stdio", "-monitor", f"unix:{mon},server,nowait", "-no-reboot"]
c = pexpect.spawn(cmd[0], cmd[1:], encoding="latin1", timeout=180)
c.logfile_read = sys.stdout

# The boot loader reads the keyboard: type `set tty com0` into it through the monitor. Keys typed
# while the BIOS still runs wait in its buffer, so one early burst is enough.
time.sleep(3)
keys = {" ": "spc", "\n": "ret"}
m = socket.socket(socket.AF_UNIX)
m.connect(mon)
for ch in "set tty com0\n":
    m.sendall(f"sendkey {keys.get(ch, ch)}\n".encode())
    time.sleep(0.1)
c.expect("boot>", timeout=30)
c.sendline("boot")
c.expect(r"\(I\)nstall, \(U\)pgrade, \(A\)utoinstall or \(S\)hell\?")
c.sendline("s")
c.expect(r"# ")
for line in ("ifconfig vio0 10.0.2.15/24 up", "route -q add default 10.0.2.2",
             f"ftp -V -o /tmp/setup.sh http://10.0.2.2:{port}/setup.sh"):
    c.sendline(line)
    c.expect(r"# ")
c.sendline(f"sh -x /tmp/setup.sh http://10.0.2.2:{port}")
ok = c.expect(["OPENBSD-IMAGE-42", r"\n# $"], timeout=1800) == 0
c.sendline("halt")
c.expect("The operating system has halted", timeout=120)
m.sendall(b"quit\n")  # bsd.rd does not power a PC machine off
c.expect(pexpect.EOF, timeout=60)
m.close()
httpd.shutdown()
shutil.rmtree(srv, ignore_errors=True)
print(f"\nopenbsd guest image: {a.out} ({a.size}) {'OK' if ok else 'FAILED'}")
sys.exit(0 if ok else 1)
