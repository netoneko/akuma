#!/usr/bin/env python3
"""One loop cycle on yoga7, driven from the workstation (overlays/yoga7/README.md).

    python3 overlays/yoga7/cycle.py [entry] [--grep RE] [--kernel PATH] [--delay S] [--no-wait]

1. ship the kernel (default: this tree's `no-tests` build) to the ESP, verified
   by md5; this tree's grub.cfg too, re-embedding grubx64.efi when it changed;
2. copy this overlay's rootfs/ onto p5 (unmounted again before the boot), with
   `--delay` written to /etc/yoga7/autoreboot.delay, userspace/copypaste's
   wl-copy, wl-paste and herdr-paste, and powersaved and powerlog to /bin;
   `--job S` stages S as entry 15's one-shot power job (`--show-job` prints
   its newest log, read under Pop);
3. `arm.sh <entry>` (default 4, the unattended entry: Akuma resets itself
   after the delay and the one-shot puts Pop back);
4. wait for Pop to answer ssh again, mount p5 read-only, and print the newest
   boot's klog lines matching RE (default `\\[mt7925`).

ssh goes through Python with BatchMode, as the repository's rules ask. A boot
that hangs instead of resetting needs a person at the power button: there is
no watchdog on this machine yet.
"""
import argparse
import hashlib
import os
import re
import subprocess
import sys
import time

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
HOST = "root@192.168.1.183"
OPTS = ["-o", "BatchMode=yes", "-o", "StrictHostKeyChecking=no", "-o", "ConnectTimeout=8"]
ESP = "/boot/efi/EFI/akuma"
OVERLAY = os.path.join(ROOT, "overlays", "yoga7")


def sh(cmd, timeout=300, check=True, data=None):
    r = subprocess.run(["ssh", *OPTS, HOST, cmd], input=data, capture_output=True, timeout=timeout)
    if check and r.returncode:
        sys.exit(f"yoga7: {cmd!r} failed: {r.stderr.decode(errors='replace')}")
    return r.returncode, r.stdout.decode(errors="replace")


def ship(local, remote):
    data = open(local, "rb").read()
    want = hashlib.md5(data).hexdigest()
    rc, o = sh(f"md5sum {remote} 2>/dev/null", check=False)
    if rc == 0 and o.split()[:1] == [want]:
        return False
    sh(f"cat > {remote}.new", timeout=900, data=data)
    sh(f"echo '{want}  {remote}.new' | md5sum -c - >/dev/null && mv {remote}.new {remote} && sync")
    return True


KIOSK_BIN = os.path.join(ROOT, "userspace/graphics/target/x86_64-unknown-linux-musl/release/kiosk")
FBSHOT_BIN = os.path.join(ROOT, "userspace/graphics/target/x86_64-unknown-linux-musl/release/fbshot")


def kiosk_tar(url=None, inject=True):
    """overlays/kiosk's session script and test page plus the compositor at
    /bin/kiosk; not the rig's herd or herdr config (p5 has its own)."""
    import io, tarfile
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w") as t:
        k = os.path.join(ROOT, "overlays/kiosk/rootfs")
        for rel in ("usr/local/bin/kiosk", "root/kiosk.html", "etc/kiosk.ctl") + (("etc/kiosk.inject",) if inject else ()):
            t.add(os.path.join(k, rel), "./" + rel)
        t.add(KIOSK_BIN, "./bin/kiosk")
        t.add(FBSHOT_BIN, "./bin/fbshot")
        if url:
            data = (url + "\n").encode()
            info = tarfile.TarInfo("./etc/kiosk.url")
            info.size = len(data)
            t.addfile(info, io.BytesIO(data))
    return buf.getvalue()


COPYPASTE_DIR = os.path.join(ROOT, "userspace/target/x86_64-unknown-none/release")
COPYPASTE_BINS = ("wl-copy", "wl-paste", "herdr-paste")


def copypaste_tar():
    """userspace/copypaste's three binaries at /bin: the console's userland
    clipboard (userspace/copypaste/README.md). Built here if missing, so a
    cycle never ships a p5 without them."""
    import io, tarfile
    if not all(os.path.exists(os.path.join(COPYPASTE_DIR, b)) for b in COPYPASTE_BINS):
        subprocess.run(["cargo", "build", "-q", "-p", "copypaste", "--target", "x86_64-unknown-none", "--release"],
                       cwd=os.path.join(ROOT, "userspace"), check=True)
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w") as t:
        for b in COPYPASTE_BINS:
            info = t.gettarinfo(os.path.join(COPYPASTE_DIR, b), "./bin/" + b)
            info.mode = 0o755
            info.uid = info.gid = 0
            with open(os.path.join(COPYPASTE_DIR, b), "rb") as f:
                t.addfile(info, f)
    return buf.getvalue()


BT_FW = "mediatek/mt7925/BT_RAM_CODE_MT7925_1_1_hdr.bin"


def bt_tar():
    """userspace/bt and the hciprobe probe at /bin (docs/runbooks/bluetooth.md), and
    userspace/vol (the mixer). hciprobe is C: built with x86_64-linux-musl-gcc when
    the compiler is there."""
    import io, tarfile
    subprocess.run(["cargo", "build", "-q", "-p", "bt", "-p", "vol", "--target", "x86_64-unknown-none", "--release"],
                   cwd=os.path.join(ROOT, "userspace"), check=True)
    rel = os.path.join(ROOT, "userspace/target/x86_64-unknown-none/release")
    bins = {"bt": os.path.join(rel, "bt"), "vol": os.path.join(rel, "vol")}
    probe = os.path.join(ROOT, "target", "hciprobe")
    src = os.path.join(ROOT, "userspace/probes/hciprobe/hciprobe.c")
    if subprocess.run(["x86_64-linux-musl-gcc", "-static", "-O2", "-o", probe, src]).returncode == 0:
        bins["hciprobe"] = probe
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w") as t:
        for name, path in bins.items():
            info = t.gettarinfo(path, "./bin/" + name)
            info.mode = 0o755
            info.uid = info.gid = 0
            with open(path, "rb") as f:
                t.addfile(info, f)
    return buf.getvalue()


def push_bt():
    """The binaries, and the controller's firmware copied on yoga7 from Pop's
    linux-firmware onto p5: it never leaves the machine (LICENCE.mediatek)."""
    push_tar(bt_tar())
    sh("grep -q '^/dev/nvme0n1p5 ' /proc/mounts && exit 1; mount /dev/nvme0n1p5 /mnt/akuma-p5 "
       f"&& mkdir -p /mnt/akuma-p5/lib/firmware/mediatek/mt7925 && cp /lib/firmware/{BT_FW} /mnt/akuma-p5/lib/firmware/{BT_FW} "
       "&& mkdir -p -m 0700 /mnt/akuma-p5/etc/bt "
       # The Python vol this tree shipped until 2026-12-17; /usr/local/bin would shadow /bin/vol.
       "&& rm -f /mnt/akuma-p5/usr/local/bin/vol; r=$?; sync; umount /mnt/akuma-p5; exit $r")


def power_tar():
    """userspace/powersaved and userspace/powerlog at /bin: the power daemon, herdr's bar line
    (powerbar) and the power experiment's recorder (docs/archive/POWER_EXPERIMENT_YOGA7.md)."""
    import io, tarfile
    subprocess.run(["cargo", "build", "-q", "-p", "powersaved", "-p", "powerlog", "--target", "x86_64-unknown-none", "--release"],
                   cwd=os.path.join(ROOT, "userspace"), check=True)
    rel = os.path.join(ROOT, "userspace/target/x86_64-unknown-none/release")
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w") as t:
        for name in ("powersaved", "powerlog", "powerbar"):
            info = t.gettarinfo(os.path.join(rel, name), "./bin/" + name)
            info.mode = 0o755
            info.uid = info.gid = 0
            with open(os.path.join(rel, name), "rb") as f:
                t.addfile(info, f)
    return buf.getvalue()


def push_rootfs(delay, kiosk=False, url=None, attended=False, bt=False):
    tar = subprocess.run(["tar", "-C", os.path.join(OVERLAY, "rootfs"), "-cf", "-", "."], capture_output=True, check=True).stdout
    push_tar(copypaste_tar())
    push_tar(power_tar())
    if bt:
        push_bt()
    if kiosk:
        push_tar(kiosk_tar(url, inject=not attended))
    if attended:
        # Nobody's pointer gets moved for them: no scripted pointer test.
        sh("mkdir -p /mnt/akuma-p5 && mount /dev/nvme0n1p5 /mnt/akuma-p5 && rm -f /mnt/akuma-p5/etc/kiosk.inject; sync; umount /mnt/akuma-p5")
    push_tar(tar, delay)


def push_tar(tar, delay=0):
    sh("grep -q '^/dev/nvme0n1p5 ' /proc/mounts && exit 1; mkdir -p /mnt/akuma-p5 && mount /dev/nvme0n1p5 /mnt/akuma-p5 "
       "&& tar -C /mnt/akuma-p5 --no-same-owner -xf - "
       + (f"&& echo {int(delay)} > /mnt/akuma-p5/etc/yoga7/autoreboot.delay " if delay else "")
       + "; r=$?; sync; umount /mnt/akuma-p5; exit $r", data=tar)


def push_job(path):
    """Stage `path` as /etc/yoga7/power-job/run.sh on p5 (entry 15's `power-job` runs it once)."""
    import io, tarfile
    buf = io.BytesIO()
    with tarfile.open(fileobj=buf, mode="w") as t:
        data = open(path, "rb").read()
        info = tarfile.TarInfo("etc/yoga7/power-job/run.sh")
        info.size, info.mode = len(data), 0o755
        t.addfile(info, io.BytesIO(data))
    push_tar(buf.getvalue())


def show_jobs():
    """Print the newest power-job log from p5 (read under Pop)."""
    _, o = sh("mount -o ro /dev/nvme0n1p5 /mnt/akuma-p5 2>/dev/null; D=/mnt/akuma-p5/root/power-job; "
              "N=$(cat $D/count 2>/dev/null); echo job ${N:-none}; [ -n \"$N\" ] && cat $D/$N.log; umount /mnt/akuma-p5", timeout=120)
    print(o)


def wait_down_up(t0, limit=900):
    down = False
    while time.time() - t0 < limit:
        try:
            rc = subprocess.run(["ssh", *OPTS, HOST, "true"], capture_output=True, timeout=30).returncode
        except subprocess.TimeoutExpired:
            rc = 255
        if rc and not down:
            down = True
            print(f"  {time.time() - t0:5.0f}s  Pop gone", flush=True)
        elif rc == 0 and down:
            print(f"  {time.time() - t0:5.0f}s  Pop back", flush=True)
            return True
        time.sleep(10)
    return False


def show(pattern):
    _, o = sh("mount -o ro /dev/nvme0n1p5 /mnt/akuma-p5 2>/dev/null; D=/mnt/akuma-p5/var/log/ryzen; "
              "N=$(cat $D/count); echo boot $N; cat $D/klog-$N.all; umount /mnt/akuma-p5", timeout=120)
    lines = o.splitlines()
    print(lines[0] if lines else "no log")
    rx = re.compile(pattern)
    for l in lines[1:]:
        if rx.search(l):
            print(l)


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("entry", nargs="?", default="4")
    ap.add_argument("--grep", default=r"\[mt7925|panic|PANIC|fault")
    ap.add_argument("--kernel", default=os.path.join(ROOT, "target/x86_64-unknown-none/release/akuma"))
    ap.add_argument("--delay", type=int, default=0)
    ap.add_argument("--no-wait", action="store_true")
    ap.add_argument("--kiosk", action="store_true", help="also ship /bin/kiosk and overlays/kiosk's session script, test page and click batches")
    ap.add_argument("--url", help="with --kiosk: write /etc/kiosk.url (file:///root/kiosk.html is the click test)")
    ap.add_argument("--attended", action="store_true", help="with --kiosk: no /etc/kiosk.inject pointer test (someone is at the laptop); implies --no-wait")
    ap.add_argument("--stage", action="store_true", help="ship and install everything, but do not arm or reboot (someone is using Pop); `sh arm.sh <entry>` later")
    # Bluetooth is part of the default boot (entry 0 passes `bt`, herd's enabled set runs `bt auto`),
    # so every deploy ships it; `--bt` is kept so older command lines still work.
    ap.add_argument("--bt", action="store_true", help="accepted for compatibility: /bin/bt, /bin/hciprobe and the firmware always ship")
    ap.add_argument("--show", action="store_true", help="only print the newest boot's log")
    ap.add_argument("--job", help="stage this script as entry 15's one-shot power job (/etc/yoga7/power-job/run.sh)")
    ap.add_argument("--show-job", action="store_true", help="only print the newest power-job log")
    ap.add_argument("--wait", action="store_true", help="only wait for Pop to go and come back, then --show")
    a = ap.parse_args()
    if a.show_job:
        show_jobs()
        return
    if a.show:
        show(a.grep)
        return
    if a.wait:
        if not wait_down_up(time.time()):
            sys.exit("Pop did not come back")
        show(a.grep)
        return
    if ship(a.kernel, f"{ESP}/akuma-amd64"):
        print("kernel shipped")
    if ship(os.path.join(OVERLAY, "grub.cfg"), f"{ESP}/grub.cfg.embedded"):
        sh(f"grub-mkstandalone -O x86_64-efi -o {ESP}/grubx64.efi boot/grub/grub.cfg={ESP}/grub.cfg.embedded && sync")
        print("grub.cfg re-embedded")
    push_rootfs(a.delay, a.kiosk, a.url, a.attended, bt=True)
    if a.job:
        push_job(a.job)
        print(f"power job staged: {a.job}")
    if a.stage:
        print(f"staged; boot it with: sh /root/akuma-yoga7/overlay/arm.sh {a.entry}")
        return
    t0 = time.time()
    sh(f"sh /root/akuma-yoga7/overlay/arm.sh {a.entry}")
    print(f"armed entry {a.entry}")
    if a.no_wait or a.attended:
        return
    if not wait_down_up(t0):
        sys.exit("Pop did not come back: the boot hung (power button), or is still up")
    show(a.grep)


if __name__ == "__main__":
    main()
