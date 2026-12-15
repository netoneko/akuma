#!/usr/bin/env python3
"""Ratchet on kernel stack frames: no function may grow a large stack frame unseen.

Kernel threads and syscalls run on 32 KiB stacks (amd64 `sched::STACK_SIZE`), and a
function reserves its whole frame in its prologue. A by-value copy of a big struct or
a fixed array as a local costs that frame on every call, with nothing in the source to
show it: the wifi scan table went from 24 to 256 entries (2026-12-13) and only
disassembly showed which paths would have put 11 KiB copies on a syscall stack.

This disassembles built kernel images (both architectures, with the pinned toolchain's
`llvm-objdump`), measures each function's frame from its prologue, and compares every
frame of at least THRESHOLD bytes with `docs/reference/stack-budget.json`:

- a function over THRESHOLD that is not in the budget fails;
- a function over its budgeted size fails;
- a function that shrank or dropped below THRESHOLD is reported, to ratchet down.

`--update` rewrites the budget from the images given, so an increase is carried into
review as a diff of that file. A budget is per architecture and per function name (the
largest frame across all images given; monomorphs of one generic share a name).

    scripts/check_stack_frames.py                  # the gate's kernels ($GATE/kernels/*)
    scripts/check_stack_frames.py IMAGE...         # chosen images
    scripts/check_stack_frames.py --update IMAGE...
    scripts/check_stack_frames.py --report 30      # the 30 largest frames per architecture
    scripts/check_stack_frames.py --chains 20      # the 20 deepest direct-call chains

Frames are measured, not estimated: pushes, `sub` from the stack pointer, pre-indexed
stores and stack-probe loops (`%r11` on amd64, a scratch register on aarch64). Chains
follow direct calls only (`call`, `bl`); indirect calls, interrupt frames and recursion
are not in them, so a chain is a lower bound on the real worst case.
"""
import argparse
import glob
import json
import os
import re
import subprocess
import sys
from concurrent.futures import ThreadPoolExecutor

REPO = os.path.dirname(os.path.dirname(os.path.abspath(__file__)))
BUDGET = os.path.join(REPO, "docs", "reference", "stack-budget.json")
GATE = os.environ.get("GATE_DIR", "/var/tmp/akuma-gate")  # as scripts/gate.py
# Below this a frame is not tracked. 2 KiB is 1/16 of a kernel stack.
THRESHOLD = 2048
# How many instructions into a function its prologue may run (aarch64 interleaves
# argument moves with the stack adjustments).
PROLOGUE = 48

HEADER = re.compile(r"^<(.*)>:$")
SUFFIX = re.compile(r" \(\.llvm\.\d+\)$|::h[0-9a-f]{16}$")

# amd64 (AT&T, as llvm-objdump prints it)
X_PUSH = re.compile(r"^\s*pushq\s")
X_SUB = re.compile(r"^\s*subq\s+\$0x([0-9a-f]+), %rsp")
X_LOOP_BOUND = re.compile(r"^\s*subq\s+\$0x([0-9a-f]+), %r11")
X_LOOP_END = re.compile(r"^\s*cmpq\s+%r11, %rsp")
X_CALL = re.compile(r"^\s*callq\s+0x[0-9a-f]+ <(.*)>$")
# aarch64
A_SUB = re.compile(r"^\s*sub\s+sp, sp, #0x([0-9a-f]+)(, lsl #12)?")
A_PRE = re.compile(r"^\s*(?:stp|str)\s+[xwqd]\d+(?:, [xwqd]\d+)?, \[sp, #-0x([0-9a-f]+)\]!")
A_LOOP_BOUND = re.compile(r"^\s*sub\s+(x\d+), sp, #0x([0-9a-f]+)(, lsl #12)?")
A_LOOP_END = re.compile(r"^\s*cmp\s+sp, (x\d+)")
A_CALL = re.compile(r"^\s*bl\s+0x[0-9a-f]+ <(.*)>$")


def name_of(raw):
    return SUFFIX.sub("", SUFFIX.sub("", raw))


def objdump():
    sysroot = subprocess.run(["rustc", "--print", "sysroot"], cwd=REPO, capture_output=True,
                             text=True, check=True).stdout.strip()
    host = re.search(r"host: (\S+)", subprocess.run(["rustc", "-vV"], cwd=REPO, capture_output=True,
                                                    text=True, check=True).stdout).group(1)
    tool = os.path.join(sysroot, "lib", "rustlib", host, "bin", "llvm-objdump")
    if not os.path.exists(tool):
        sys.exit(f"{tool} missing: `rustup component add llvm-tools` for the pinned toolchain")
    return tool


def arch_of(path):
    with open(path, "rb") as f:
        head = f.read(20)
    if head[:4] != b"\x7fELF":
        sys.exit(f"{path}: not an ELF image")
    machine = int.from_bytes(head[18:20], "little")
    return {0x3E: "amd64", 0xB7: "aarch64"}.get(machine) or sys.exit(f"{path}: machine {machine:#x}")


def measure(tool, path, want_calls):
    """{function: frame bytes}, and {function: set(callees)} when asked."""
    arch = arch_of(path)
    frames, calls = {}, {}
    fn, n, frame, in_loop, loop_reg, done = None, 0, 0, False, None, True

    def close():
        if fn is not None:
            frames[fn] = max(frames.get(fn, 0), frame)

    proc = subprocess.Popen([tool, "-d", "--demangle", "--no-show-raw-insn", "--no-leading-addr", path],
                            stdout=subprocess.PIPE, text=True, errors="replace", bufsize=1 << 20)
    for line in proc.stdout:
        m = HEADER.match(line)
        if m:
            close()
            fn, n, frame, in_loop, loop_reg, done = name_of(m.group(1)), 0, 0, False, None, False
            if want_calls:
                calls.setdefault(fn, set())
            continue
        if fn is None or not line.strip():
            continue
        if want_calls:
            c = (X_CALL if arch == "amd64" else A_CALL).match(line)
            if c:
                calls[fn].add(name_of(c.group(1)))
        if done:
            continue
        n += 1
        if arch == "amd64":
            if X_PUSH.match(line):
                frame += 8
            elif (b := X_LOOP_BOUND.match(line)):
                frame += int(b.group(1), 16)
                in_loop = True
            elif in_loop and X_LOOP_END.match(line):
                in_loop = False
            elif (s := X_SUB.match(line)):
                if not in_loop:
                    frame += int(s.group(1), 16)
        else:
            if (p := A_PRE.match(line)):
                frame += int(p.group(1), 16)
            elif (b := A_LOOP_BOUND.match(line)):
                frame += int(b.group(2), 16) << (12 if b.group(3) else 0)
                in_loop, loop_reg = True, b.group(1)
            elif in_loop and (e := A_LOOP_END.match(line)) and e.group(1) == loop_reg:
                in_loop = False
            elif (s := A_SUB.match(line)):
                if not in_loop:
                    frame += int(s.group(1), 16) << (12 if s.group(2) else 0)
        if n >= PROLOGUE:
            done = True
    close()
    if proc.wait():
        sys.exit(f"llvm-objdump failed on {path}")
    return arch, frames, calls


def chains(frames, calls, top):
    """Deepest direct-call chains: (total bytes, [function, ...])."""
    best = {}
    sys.setrecursionlimit(100000)

    def walk(f, stack):
        if f in best:
            return best[f]
        if f in stack:
            return (0, [])
        stack.add(f)
        tail = max((walk(c, stack) for c in calls.get(f, ())), default=(0, []), key=lambda t: t[0])
        stack.discard(f)
        best[f] = (frames.get(f, 0) + tail[0], [f] + tail[1])
        return best[f]

    for f in calls:
        walk(f, set())
    # Report each chain once, by its first function, and skip chains that are a
    # suffix of a deeper reported one.
    out, seen = [], set()
    for total, path in sorted(best.values(), key=lambda t: -t[0]):
        if path[0] in seen:
            continue
        seen.update(path)
        out.append((total, path))
        if len(out) == top:
            break
    return out


def main():
    ap = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    ap.add_argument("images", nargs="*")
    ap.add_argument("--update", action="store_true", help="rewrite the budget from these images")
    ap.add_argument("--report", type=int, metavar="N", help="print the N largest frames per architecture")
    ap.add_argument("--chains", type=int, metavar="N", help="print the N deepest direct-call chains per architecture")
    a = ap.parse_args()

    images = a.images or sorted(glob.glob(os.path.join(GATE, "kernels", "*")))
    if not images:
        sys.exit(f"no images: give paths, or build them with scripts/gate.py ({GATE}/kernels)")
    tool = objdump()
    with ThreadPoolExecutor(max_workers=min(8, os.cpu_count() or 1)) as pool:
        results = list(pool.map(lambda p: (p, *measure(tool, p, a.chains is not None)), images))

    measured = {"amd64": {}, "aarch64": {}}
    where = {}
    graphs = {"amd64": ({}, {}), "aarch64": ({}, {})}
    for path, arch, frames, calls in results:
        for f, size in frames.items():
            if size > measured[arch].get(f, -1):
                measured[arch][f] = size
                where[(arch, f)] = os.path.basename(path)
        if a.chains is not None:
            gf, gc = graphs[arch]
            for f, size in frames.items():
                gf[f] = max(gf.get(f, 0), size)
            for f, cs in calls.items():
                gc.setdefault(f, set()).update(cs)

    if a.report:
        for arch, frames in measured.items():
            if frames:
                print(f"== {arch}: largest frames")
                for f in sorted(frames, key=lambda f: -frames[f])[:a.report]:
                    print(f"{frames[f]:8d}  {f}  [{where[(arch, f)]}]")
    if a.chains:
        for arch, (gf, gc) in graphs.items():
            if gf:
                print(f"== {arch}: deepest direct-call chains (a lower bound: no indirect calls)")
                for total, path in chains(gf, gc, a.chains):
                    print(f"{total:8d}  " + " -> ".join(f"{p} ({gf.get(p, 0)})" for p in path))

    tracked = {arch: {f: s for f, s in frames.items() if s >= THRESHOLD} for arch, frames in measured.items()}
    archs = {arch for _, arch, _, _ in results}
    # Only the whole set of gate kernels says a frame shrank or went away: a function absent
    # from a subset may live in a kernel that was not given, and its largest copy may too.
    whole = not a.images or set(map(os.path.abspath, images)) >= set(
        map(os.path.abspath, glob.glob(os.path.join(GATE, "kernels", "*"))))
    if a.update:
        old = json.load(open(BUDGET)) if os.path.exists(BUDGET) else {}
        new = {"threshold": THRESHOLD}
        for arch in ("amd64", "aarch64"):
            if arch not in archs:
                new[arch] = old.get(arch, {})  # an architecture not among the images keeps its budget
            elif whole:
                new[arch] = dict(sorted(tracked[arch].items()))
            else:
                # A subset only moves what it measured: a function it saw takes its new size
                # (or leaves, below the threshold) and every other entry stays.
                kept = {f: n for f, n in old.get(arch, {}).items() if f not in measured[arch]}
                new[arch] = dict(sorted({**kept, **tracked[arch]}.items()))
        with open(BUDGET, "w") as f:
            json.dump(new, f, indent=1)
            f.write("\n")
        print(f"check_stack_frames: wrote {os.path.relpath(BUDGET, REPO)} "
              f"({', '.join(f'{arch} {len(new[arch])}' for arch in ('amd64', 'aarch64'))} frames >= {THRESHOLD} B)")
        return 0

    budget = json.load(open(BUDGET)) if os.path.exists(BUDGET) else {}
    bad, shrunk = [], []
    for arch in sorted(archs):
        allowed = budget.get(arch, {})
        for f, size in sorted(tracked[arch].items(), key=lambda t: -t[1]):
            if f not in allowed:
                bad.append(f"{arch}: NEW {size} B frame: {f}  [{where[(arch, f)]}]")
            elif size > allowed[f]:
                bad.append(f"{arch}: {allowed[f]} -> {size} B: {f}  [{where[(arch, f)]}]")
            elif size < allowed[f] and whole:
                shrunk.append(f"{arch}: {allowed[f]} -> {size} B: {f}")
        for f in sorted(set(allowed) - set(tracked[arch])):
            if f in measured[arch]:
                shrunk.append(f"{arch}: {allowed[f]} -> below {THRESHOLD} B: {f}")
            elif whole:
                shrunk.append(f"{arch}: {allowed[f]} B -> gone: {f}")
    for line in shrunk:
        print(f"check_stack_frames: smaller (ratchet down with --update): {line}")
    if bad:
        for line in bad:
            print(f"check_stack_frames: FAIL {line}")
        print("check_stack_frames: a frame grew or appeared. Keep big buffers and structs off the stack "
              "(a static, a per-thread slot, a reference), or run with --update to carry the increase "
              "into review (docs/reference/stack-budget.json).")
        return 1
    print(f"check_stack_frames: ok ({len(images)} images; "
          + ", ".join(f"{arch} {len(tracked[arch])} frames >= {THRESHOLD} B" for arch in sorted(archs)) + ")")
    return 0


if __name__ == "__main__":
    sys.exit(main())
