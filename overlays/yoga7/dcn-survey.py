#!/usr/bin/env python3
"""The DCN 3.6 power survey under Pop (amdgpu loaded), to diff against Akuma's boot log.

    python3 overlays/yoga7/dcn-survey.py [host]      # default root@192.168.1.183, port 22 (Pop)
    python3 overlays/yoga7/dcn-survey.py --range 0x4e0:0x6d0 [host]

`--range a:b` reads every segment-2 dword offset in [a, b) instead (`dcn36::PEEK_RANGE`, the hub
and pipe 0), printed `0x5f3=0x........`: the format `dcn-peek.py` prints for Akuma's
`dcn_peek=` dump, so the two can be diffed line by line.

Reads the register list from crates/akuma-amdgpu/src/lib.rs (`dcn36::SURVEY`, `SEG2`), so the
two sides cannot drift, then reads each register through amdgpu's `amdgpu_regs` debugfs file
(byte offset = dword index x 4). Prints `name=0x........` lines in Akuma's log format. Reads only.
"""
import os, re, subprocess, sys

ROOT = os.path.dirname(os.path.dirname(os.path.dirname(os.path.abspath(__file__))))
src = open(os.path.join(ROOT, "crates/akuma-amdgpu/src/lib.rs")).read()
seg2 = int(re.search(r"pub const SEG2: u32 = (0x[0-9A-Fa-f]+);", src).group(1), 16)
regs = [(n, int(o, 16)) for n, o in re.findall(r'\("([A-Z0-9_]+)", (0x[0-9a-fA-F]+)\)', src)]
args = sys.argv[1:]
if args[:1] == ["--range"]:
    a, b = (int(x, 16) for x in args[1].split(":"))
    regs = [(f"0x{o:03x}", o) for o in range(a, b)]
    args = args[2:]
host = args[0] if args else "root@192.168.1.183"
prog = ("import os,struct,glob\n"
        "f=os.open(sorted(glob.glob('/sys/kernel/debug/dri/*/amdgpu_regs'))[0],os.O_RDONLY)\n"
        f"for n,i in {[(n, seg2 + o) for n, o in regs]!r}:\n"
        "    print(f'{n}=0x{struct.unpack(\"<I\",os.pread(f,4,i*4))[0]:08x}')\n")
r = subprocess.run(["ssh", "-o", "BatchMode=yes", host, "python3", "-"], input=prog, capture_output=True, text=True, timeout=60)
sys.stdout.write(r.stdout)
sys.stderr.write(r.stderr)
