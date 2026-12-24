#!/usr/bin/env python3
"""Build the FreeBSD guest's kernel and root disk for the yoga7 VM boxes (docs/archive/YOGA7_VM_BOXES.md).

FreeBSD ships no kernel that boots under Akuma's hypervisor (GENERIC has no virtio-mmio bus; no
release carries FIRECRACKER), so a real FreeBSD builds one: QEMU (q35, KVM) boots the official
VM image under UEFI (through a qcow2 overlay, so the download stays untouched), this script
sets the loader's console to COM1, logs in on the serial console as root (no password on the VM images) and runs `freebsd/setup.sh`, fetched from a
throwaway HTTP server here (10.0.2.2 from QEMU's user network). setup.sh builds `freebsd/AKUMA`
from the release's src.txz, newfs-es the blank 1 GiB disk with `base` unpacked into it, and writes
the kernel raw onto a third disk, which this script cuts to the size setup.sh printed.

  freebsd-image.py OUT.img KERNEL_OUT VMIMAGE.raw [authorized_keys] [--size 1G] [--cpus 8]

VMIMAGE.raw: FreeBSD-15.2-RELEASE-amd64-ufs.raw (VM-IMAGES/15.2-RELEASE/amd64/Latest, checked
against CHECKSUM.SHA256, unxz-ed).
"""
import argparse, functools, http.server, os, re, shutil, subprocess, sys, tempfile, threading

import pexpect

here = os.path.dirname(os.path.abspath(__file__))
ap = argparse.ArgumentParser()
ap.add_argument("out")
ap.add_argument("kernel_out")
ap.add_argument("vmimage")
ap.add_argument("keys", nargs="?", default="")
ap.add_argument("--size", default="1G")
ap.add_argument("--cpus", type=int, default=8)
a = ap.parse_args()

w = tempfile.mkdtemp(prefix="freebsd-stage-")
for f in ("setup.sh", "rc.local", "AKUMA"):
    shutil.copy(f"{here}/freebsd/{f}", w)
open(f"{w}/authorized_keys", "w").write(open(a.keys).read() if a.keys else "")
httpd = http.server.ThreadingHTTPServer(("127.0.0.1", 0), functools.partial(http.server.SimpleHTTPRequestHandler, directory=w))
threading.Thread(target=httpd.serve_forever, daemon=True).start()
port = httpd.server_address[1]

overlay, kdisk = f"{w}/stage.qcow2", f"{w}/kernel.raw"
subprocess.run(["qemu-img", "create", "-q", "-f", "qcow2", "-b", os.path.abspath(a.vmimage), "-F", "raw", overlay, "24G"], check=True)
for path, size in ((a.out, a.size), (kdisk, "128M")):
    if os.path.exists(path):
        os.unlink(path)
    subprocess.run(["truncate", "-s", size, path], check=True)
# UEFI, not BIOS: the image's BIOS path talks to VGA only, while OVMF mirrors its console (and so
# FreeBSD's loader menu) to the serial line, where this script can ask the loader for a serial
# kernel console.
shutil.copy("/usr/share/OVMF/OVMF_VARS_4M.fd", f"{w}/vars.fd")
cmd = ["qemu-system-x86_64", "-M", "q35", "-accel", "kvm", "-cpu", "host", "-m", "8192", "-smp", str(a.cpus),
       "-drive", "if=pflash,format=raw,readonly=on,file=/usr/share/OVMF/OVMF_CODE_4M.fd",
       "-drive", f"if=pflash,format=raw,file={w}/vars.fd",
       "-drive", f"file={overlay},format=qcow2,if=virtio",
       "-drive", f"file={a.out},format=raw,if=virtio",
       "-drive", f"file={kdisk},format=raw,if=virtio",
       "-netdev", "user,id=n0", "-device", "virtio-net-pci,netdev=n0",
       "-display", "none", "-serial", "stdio", "-no-reboot"]
c = pexpect.spawn(cmd[0], cmd[1:], encoding="latin1", timeout=600)
c.logfile_read = sys.stdout
c.expect(["Autoboot in", "autoboot", "Hit \\[Enter\\]"])
c.send("3")                       # "Escape to loader prompt"
c.expect("OK")
c.sendline("set console=comconsole")
c.expect("OK")
c.sendline("boot")
c.expect("login:", timeout=900)
c.sendline("root")
c.expect(r"root@[^ ]*:~ # |# ")
c.sendline("PS1='FBSD# '; export PS1")
c.expect("FBSD# ")
c.sendline(f"fetch -q -o /tmp/setup.sh http://10.0.2.2:{port}/setup.sh && sh /tmp/setup.sh http://10.0.2.2:{port}; echo SETUP-EXIT-$?")
c.expect(r"SETUP-EXIT-(\d+)", timeout=7200)
ok = c.match.group(1) == "0"
before = c.before
c.expect("FBSD# ")
c.sendline("shutdown -p now")
c.expect(pexpect.EOF, timeout=300)
httpd.shutdown()
m = re.search(r"KERNEL-SIZE (\d+)", before)
if ok and m:
    with open(kdisk, "rb") as src, open(a.kernel_out, "wb") as dst:
        dst.write(src.read(int(m.group(1))))
shutil.rmtree(w, ignore_errors=True)
print(f"\nfreebsd guest: {a.out} ({a.size}), kernel {a.kernel_out}: {'OK' if ok and m else 'FAILED'}")
sys.exit(0 if ok and m else 1)
