#!/usr/bin/env python3
"""Build the NetBSD guest's root disk for the yoga7 VM boxes (docs/archive/YOGA7_VM_BOXES.md).

Nothing on Linux writes FFS reliably, so NetBSD builds it: QEMU (microvm, KVM) boots NetBSD's
MICROVM kernel single-user on the official live image (read-only, `snapshot=on`) with a blank
disk beside it; over the serial console this script starts dhcpcd and runs `netbsd/setup.sh`,
fetched from a throwaway HTTP server on this machine (QEMU's user network reaches it as
10.0.2.2). setup.sh labels the blank disk, `newfs`es it, unpacks `base` and `etc` (downloaded
here and checked against the release's SHA512 list; the staging clock is wrong for HTTPS)
and writes fstab, rc.conf, rc.local (the netcheck) and root's authorized_keys.

  netbsd-image.py OUT.img LIVE.img KERNEL [authorized_keys] [--size 1G] [--root ld0a]

LIVE.img: NetBSD-11.0-amd64-live.img (images/11.0/ on cdn.netbsd.org, SHA512-checked, gunzipped).
KERNEL: netbsd-MICROVM (amd64/binary/kernel/netbsd-MICROVM.gz, gunzipped).
"""
import argparse, functools, hashlib, http.server, os, re, shutil, subprocess, sys, tempfile, threading

import pexpect

here = os.path.dirname(os.path.abspath(__file__))
ap = argparse.ArgumentParser()
ap.add_argument("out")
ap.add_argument("live")
ap.add_argument("kernel")
ap.add_argument("keys", nargs="?", default="")
ap.add_argument("--size", default="1G")
ap.add_argument("--root", default="dk1", help="the live image's root partition as MICROVM sees it")
ap.add_argument("--sets", default="", help="directory caching base.tar.xz, etc.tar.xz (default: beside OUT)")
ap.add_argument("--release", default="11.0")
a = ap.parse_args()

# The sets, fetched here over HTTPS and checked against the release's SHA512 list.
sets = a.sets or os.path.join(os.path.dirname(os.path.abspath(a.out)), f"netbsd-{a.release}-sets")
os.makedirs(sets, exist_ok=True)
base_url = f"https://cdn.netbsd.org/pub/NetBSD/NetBSD-{a.release}/amd64/binary/sets"
subprocess.run(["curl", "-fsSo", f"{sets}/SHA512", f"{base_url}/SHA512"], check=True)
sums = dict(re.findall(r"SHA512 \((\S+)\) = (\w+)", open(f"{sets}/SHA512").read()))
srv_dir = tempfile.mkdtemp(prefix="netbsd-srv-")
for s in ("base.tar.xz", "etc.tar.xz"):
    path = f"{sets}/{s}"
    if not os.path.exists(path) or hashlib.sha512(open(path, "rb").read()).hexdigest() != sums[s]:
        subprocess.run(["curl", "-fsSo", path, f"{base_url}/{s}"], check=True)
    if hashlib.sha512(open(path, "rb").read()).hexdigest() != sums[s]:
        sys.exit(f"{s}: SHA512 does not match the release's list")
    os.symlink(path, f"{srv_dir}/{s}")
for f in ("setup.sh", "rc.local"):
    shutil.copy(f"{here}/netbsd/{f}", srv_dir)
open(f"{srv_dir}/authorized_keys", "w").write(open(a.keys).read() if a.keys else "")
httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(http.server.SimpleHTTPRequestHandler, directory=srv_dir))
threading.Thread(target=httpd.serve_forever, daemon=True).start()
port = httpd.server_address[1]

if os.path.exists(a.out):
    os.unlink(a.out)
subprocess.run(["truncate", "-s", a.size, a.out], check=True)
cmd = ["qemu-system-x86_64", "-M", "microvm,x-option-roms=off,rtc=on,acpi=off,pic=off", "-accel", "kvm", "-cpu", "host,+invtsc", "-m", "1024", "-smp", "1",
       "-global", "virtio-mmio.force-legacy=false",
       # QEMU puts the device list on the command line for Linux only; MICROVM parses the same words.
       "-kernel", a.kernel, "-append", "virtio_mmio.device=512@0xfeb00000:5 virtio_mmio.device=512@0xfeb00200:6 "
                                       f"virtio_mmio.device=512@0xfeb00400:7 console=com root={a.root} -s",
       "-drive", f"id=live,file={a.live},format=raw,if=none,snapshot=on", "-device", "virtio-blk-device,drive=live,bus=virtio-mmio-bus.0",
       "-drive", f"id=out,file={a.out},format=raw,if=none", "-device", "virtio-blk-device,drive=out,bus=virtio-mmio-bus.1",
       "-netdev", "user,id=n0", "-device", "virtio-net-device,netdev=n0,bus=virtio-mmio-bus.2",
       "-display", "none", "-serial", "stdio", "-no-reboot", "-nodefaults"]
c = pexpect.spawn(cmd[0], cmd[1:], encoding="latin1", timeout=180)
c.logfile_read = sys.stdout
c.expect("Enter pathname of shell or RETURN for /bin/sh:")
c.sendline("")
c.expect(r"# ")
for line in ("mount -uw / ; mount -t tmpfs tmpfs /tmp", "dhcpcd -w vioif0",
             f"ftp -V -o /tmp/setup.sh http://10.0.2.2:{port}/setup.sh"):
    c.sendline(line)
    c.expect(r"# ")
c.sendline(f"sh -x /tmp/setup.sh http://10.0.2.2:{port} && echo NETBSD-DONE-$((6*7))")
i = c.expect(["NETBSD-DONE-42", r"\n# $"], timeout=1800)
ok = i == 0
c.sendline("halt -p")
c.expect(pexpect.EOF, timeout=120)
httpd.shutdown()
print(f"\nnetbsd guest image: {a.out} ({a.size}) {'OK' if ok else 'FAILED'}")
sys.exit(0 if ok else 1)
