#!/usr/bin/env python3
"""Boot the amd64 kernel under QEMU with a host USB Bluetooth controller passed
through, and run commands on its serial shell.

The rig is `scripts/utils/amd64_console_probe.py --usb`'s: q35, `qemu-xhci`, a USB
root disk (`usbroot`), plus `-device usb-host` for the controller and `bt` on the
kernel command line. It exercises the generic USB HCI transport and the HCI
socket ABI against real silicon without the yoga7 (whose controller is a
MediaTek; a non-MediaTek controller skips the vendor setup).

The host must let QEMU open the device node, and QEMU detaches the host's own
driver while the guest has it (Bluetooth on the host is gone for the run):

    sudo chmod 666 /dev/bus/usb/BBB/DDD     # from `lsusb`

Usage:
    scripts/bt_qemu_passthrough.py --usb 0bda:5852 [--add PATH ...] -- 'hciprobe scan 5'

Each extra file is written to `/bin/<basename>` on the guest's root. The
commands run in order on the guest's `sh`; the serial log goes to stdout and to
`target/bt-qemu.log`.
"""
import argparse
import os
import select
import subprocess
import sys
import time

REPO = os.path.abspath(os.path.join(os.path.dirname(__file__), ".."))
REL = os.path.join(REPO, "target/x86_64-unknown-none/release")


def build_kernel():
    subprocess.run(
        ["cargo", "build", "-p", "akuma", "--target", "x86_64-unknown-none", "--release",
         "--no-default-features", "--features", "headless"],
        cwd=REPO, check=True)


def build_disk(extra):
    ext2 = os.path.join(REL, "amd64-bt-root.img")
    subprocess.run(["sh", "amd64/mkdisk.sh", ext2, "256"], cwd=REPO, check=True, stdout=subprocess.DEVNULL)
    for path in extra:
        name = os.path.basename(path)
        subprocess.run(["debugfs", "-w", "-R", f"write {path} /bin/{name}", ext2],
                       check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
        subprocess.run(["debugfs", "-w", "-R", f"sif /bin/{name} mode 0100755", ext2],
                       check=True, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    usb = os.path.join(REL, "amd64-bt-usb.img")
    with open(ext2, "rb") as f:
        body = f.read()
    mbr = bytearray(512)
    mbr[446 + 4] = 0x83
    mbr[446 + 8:446 + 12] = (2048).to_bytes(4, "little")
    mbr[446 + 12:446 + 16] = (len(body) // 512).to_bytes(4, "little")
    mbr[510:512] = b"\x55\xaa"
    with open(usb, "wb") as f:
        f.write(mbr)
        f.write(b"\0" * (2048 * 512 - 512))
        f.write(body)
    return usb


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--usb", required=True, help="vendor:product of the host controller, e.g. 0bda:5852")
    ap.add_argument("--add", action="append", default=[], help="a host file to install as /bin/<name>")
    ap.add_argument("--no-build", action="store_true")
    ap.add_argument("--timeout", type=int, default=240)
    ap.add_argument("--kcmdline", default="", help="extra kernel command-line tokens")
    ap.add_argument("cmds", nargs="*")
    a = ap.parse_args()
    if not a.no_build:
        build_kernel()
    usb = build_disk(a.add)
    vid, pid = a.usb.split(":")
    cmd = [
        "qemu-system-x86_64", "-M", "q35,i8042=off", "-cpu", "max", "-m", "2048", "-smp", "2",
        "-kernel", os.path.join(REL, "akuma"),
        "-append", f"init=/bin/busybox initargs=sh pci usbroot bt skiptests {a.kcmdline}".strip(),
        "-device", "qemu-xhci,id=xhci",
        "-drive", f"id=u0,file={usb},if=none,format=raw",
        "-device", "usb-storage,bus=xhci.0,drive=u0",
        "-device", f"usb-host,bus=xhci.0,vendorid=0x{vid},productid=0x{pid}",
        "-serial", "stdio", "-display", "none", "-no-reboot",
    ]
    log = open(os.path.join(REPO, "target/bt-qemu.log"), "wb")
    q = subprocess.Popen(cmd, stdin=subprocess.PIPE, stdout=subprocess.PIPE, stderr=subprocess.STDOUT)
    buf = b""

    def pump(t):
        nonlocal buf
        end = time.time() + t
        while time.time() < end:
            r, _, _ = select.select([q.stdout], [], [], 0.2)
            if r:
                chunk = os.read(q.stdout.fileno(), 4096)
                if not chunk:
                    return False
                buf += chunk
                log.write(chunk)
                log.flush()
                sys.stdout.write(chunk.decode("utf-8", "replace"))
                sys.stdout.flush()
        return True

    def wait_for(needle, t):
        end = time.time() + t
        start = len(buf)
        while time.time() < end:
            if needle in buf[start:]:
                return True
            if not pump(0.5):
                return False
        return False

    try:
        if not wait_for(b"# ", a.timeout):
            print("\n[harness] no shell prompt", file=sys.stderr)
            return 2
        for c in a.cmds:
            marker = b"__done_%d__" % len(buf)
            q.stdin.write(c.encode() + b"; echo " + marker + b"\n")
            q.stdin.flush()
            if not wait_for(marker + b"\n", a.timeout):
                print(f"\n[harness] command timed out: {c}", file=sys.stderr)
                return 3
        q.stdin.write(b"dmesg | grep -a '\\[bt\\]'\n")
        q.stdin.flush()
        pump(3)
        return 0
    finally:
        q.kill()
        q.wait()


if __name__ == "__main__":
    sys.exit(main())
