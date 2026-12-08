#!/usr/bin/env python3
"""Which `crates/*` the pre-commit hook must lint and test for the staged change.

Prints one crate directory name per line: every crate with a staged path, plus
every workspace crate that depends on one of those, transitively (a signature
change in `akuma-isolation` must re-test `akuma-exec`, which uses it). Prints
`ALL` when the change can reach every crate: the root manifest, the lockfile, the
toolchain file or `.cargo/` config. A change confined to the root package (`src/`,
`build.rs`, `linker.ld`) selects no crate; the hook's root-kernel clippy covers it.

proposals/FUTURE_WORK.md G1. `FULL_HOOK=1 scripts/git-hooks/pre-commit` skips
this and checks everything.
"""
import json
import os
import re
import subprocess
import sys

REPO = subprocess.run(["git", "rev-parse", "--show-toplevel"], capture_output=True, text=True,
                      check=True).stdout.strip()
GLOBAL = re.compile(r"^(Cargo\.toml|Cargo\.lock|rust-toolchain(\.toml)?|\.cargo/.*)$")


def main():
    # Paths on the command line stand in for the staged set (for trying it out).
    staged = sys.argv[1:] or subprocess.run(["git", "diff", "--cached", "--name-only"],
                                            capture_output=True, text=True, check=True,
                                            cwd=REPO).stdout.split()
    if any(GLOBAL.match(p) for p in staged):
        print("ALL")
        return
    touched = {p.split("/")[1] for p in staged if p.startswith("crates/") and p.count("/") >= 2}
    if not touched:
        return

    meta = json.loads(subprocess.run(
        ["cargo", "metadata", "--format-version", "1", "--no-deps", "--offline"],
        capture_output=True, text=True, check=True, cwd=REPO).stdout)
    crates_dir = os.path.join(REPO, "crates")
    # package name -> crate directory name, for packages under crates/
    dir_of = {}
    for pkg in meta["packages"]:
        d = os.path.dirname(pkg["manifest_path"])
        if os.path.dirname(d) == crates_dir:
            dir_of[pkg["name"]] = os.path.basename(d)
    # reverse edges: dependency dir -> dependent dirs (path dependencies only, any kind)
    rdeps = {}
    for pkg in meta["packages"]:
        me = dir_of.get(pkg["name"])
        if me is None:
            continue
        for dep in pkg["dependencies"]:
            target = dir_of.get(dep["name"])
            if target is not None and dep.get("path"):
                rdeps.setdefault(target, set()).add(me)

    out, todo = set(), [t for t in touched if os.path.isdir(os.path.join(crates_dir, t))]
    while todo:
        c = todo.pop()
        if c in out:
            continue
        out.add(c)
        todo.extend(rdeps.get(c, ()))
    print("\n".join(sorted(out)))


if __name__ == "__main__":
    try:
        main()
    except (subprocess.CalledProcessError, OSError, ValueError) as e:
        # Never let the selector make the hook check *less*: on any failure, check everything.
        print(f"hook_affected_crates: {e}; checking every crate", file=sys.stderr)
        print("ALL")
