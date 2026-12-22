#!/usr/bin/env python3
"""Verify the Akuma UEFI image with a 512-MiB NVMe guest and no NIC."""

import argparse
import os
from pathlib import Path
import shutil
import subprocess
import tempfile
import time


MARKERS = (
    b"AKUMA_AMI_GRUB",
    b"Akuma/amd64 - bare metal, booted by",
    b"[elf] loaded from a real ELF image",
)


def drive_path(path):
    return str(path.resolve()).replace(",", ",,")


def boot(args):
    with tempfile.TemporaryDirectory(prefix="akuma-ovmf-") as work:
        variables = Path(work) / "vars.fd"
        shutil.copyfile(args.ovmf_vars, variables)
        command = [
            args.qemu, "-machine", "q35", "-accel", args.accel,
            "-cpu", "host" if args.accel == "kvm" else "max",
            "-smp", "2", "-m", "512M",
            "-display", "none", "-monitor", "none", "-nic", "none", "-no-reboot",
            "-drive", f"if=pflash,format=raw,readonly=on,file={drive_path(args.ovmf_code)}",
            "-drive", f"if=pflash,format=raw,file={drive_path(variables)}",
            "-drive", f"if=none,id=boot,format=raw,snapshot=on,file={drive_path(args.disk)}",
            "-device", "nvme,drive=boot,serial=AKUMAAMI",
            "-serial", "stdio",
        ]
        if args.qemu_data:
            command.extend(["-L", str(args.qemu_data)])
        with args.log.open("xb") as log:
            guest = subprocess.Popen(
                command, stdout=log, stderr=subprocess.STDOUT,
                env={**os.environ, "TMPDIR": work},
            )
            try:
                end = time.monotonic() + args.timeout
                while True:
                    log_text = args.log.read_bytes()
                    offset = 0
                    for marker in MARKERS:
                        offset = log_text.find(marker, offset)
                        if offset < 0:
                            break
                        offset += len(marker)
                    else:
                        print(f"GRUB, kernel and init passed. Serial log: {args.log}")
                        return 0
                    if guest.poll() is not None or time.monotonic() >= end:
                        print(f"Missing {marker.decode()}. QEMU status: {guest.poll()}. Log: {args.log}")
                        return 1
                    time.sleep(0.25)
            finally:
                if guest.poll() is None:
                    guest.terminate()
                    try:
                        guest.wait(timeout=5)
                    except subprocess.TimeoutExpired:
                        guest.kill()
                        guest.wait()


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("disk", type=Path)
    parser.add_argument("log", type=Path, help="New file for serial output and QEMU diagnostics")
    parser.add_argument("--ovmf-code", required=True, type=Path)
    parser.add_argument("--ovmf-vars", required=True, type=Path)
    parser.add_argument("--qemu", default="qemu-system-x86_64")
    parser.add_argument("--qemu-data", type=Path, help="QEMU ROM directory for a staged installation")
    parser.add_argument("--accel", choices=("kvm", "tcg"), default="tcg")
    parser.add_argument("--timeout", type=int, default=120)
    args = parser.parse_args()
    try:
        return boot(args)
    except OSError as error:
        parser.exit(1, f"boot check failed: {error}\n")


if __name__ == "__main__":
    raise SystemExit(main())
