#!/usr/bin/env python3
"""Dump Akuma's display registers in `dcn-survey.py --range` format, for a line-by-line diff.

    python3 overlays/yoga7/dcn-peek.py 0x4e0:0x6d0 [host]   # default root@192.168.1.183, port 2222

Writes `dcn_peek=<off>:<count>` to /dev/power in 64-register chunks and parses the kernel's
`[dcn] 0x<off>: v v v v` console lines back out of dmesg. Reads only.
"""
import re, subprocess, sys

a, b = (int(x, 16) for x in sys.argv[1].split(":"))
host = sys.argv[2] if len(sys.argv) > 2 else "root@192.168.1.183"
cmds = "; ".join(f"echo dcn_peek={o:x}:{min(64, b - o):x} > /dev/power" for o in range(a, b, 64))
r = subprocess.run(["ssh", "-o", "BatchMode=yes", "-p", "2222", host, f"{cmds}; dmesg"],
                   capture_output=True, text=True, timeout=60)
vals = {}
for m in re.finditer(r"\[dcn\] 0x([0-9a-fA-F]+):((?: (?:[0-9a-fA-F]+|-))+)", r.stdout):
    base = int(m.group(1), 16)
    for i, v in enumerate(m.group(2).split()):
        vals[base + i] = v  # the last dump wins
for o in range(a, b):
    v = vals.get(o)
    print(f"0x{o:03x}=" + ("-" if v in (None, "-") else f"0x{int(v, 16):08x}"))
