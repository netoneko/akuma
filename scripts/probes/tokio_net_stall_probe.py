#!/usr/bin/env python3
"""Reproduce the tokio-kernel RX stall on the denver/taoxi EC2 labs.

The first large HTTPS transfer after boot succeeds; every later one
stalls mid-flight and the stuck apk.static keeps spinning while
ignoring SIGKILL. This probe measures each fetch cycle, checks whether
a stalled apk survives kill -9, and prints a verdict per host.

Usage:
    python3 scripts/probes/tokio_net_stall_probe.py \
        --key target/akuma-ami/ssh/lab-key \
        --hosts denver.lab.akuma.sh taoxi.lab.akuma.sh
"""

import argparse
import subprocess
import sys
import time

FETCH_OK = "OK: "  # apk update success prefix
CMD_TIMEOUT = 100


def ssh(key, host, cmd, timeout=CMD_TIMEOUT):
    start = time.monotonic()
    try:
        out = subprocess.run(
            ["/bin/ssh", "-y", "-i", key, f"root@{host}", cmd],
            capture_output=True, text=True, timeout=timeout, check=False,
        )
        return out.stdout + out.stderr, time.monotonic() - start, out.returncode
    except subprocess.TimeoutExpired as err:
        return (err.stdout or "") + (err.stderr or ""), time.monotonic() - start, "TIMEOUT"


def probe_host(key, host, cycles):
    print(f"== {host} ==")
    verdicts = []
    for n in range(1, cycles + 1):
        out, secs, code = ssh(key, host, "apk update")
        ok = FETCH_OK in out and "lock" not in out
        verdicts.append(ok)
        print(f"  fetch {n}: {'OK' if ok else 'STALLED'} ({secs:.1f}s, exit {code})")
        if not ok:
            break
    # Did a stalled apk survive a kill -9?
    _, _, _ = ssh(key, host, "ps", timeout=30)
    out, _, _ = ssh(
        key, host,
        "for p in $(ps | awk '/apk/ {print $1}'); do kill -9 $p 2>/dev/null; done; sleep 1; "
        "ps | awk '/apk/ && !/awk/ {print \"SURVIVOR\", $0}'; "
        "rm -f /lib/apk/db/lock",
        timeout=60,
    )
    unkillable = "SURVIVOR" in out
    print(f"  kill -9 on stalled apk: {'IGNORED (bug)' if unkillable else 'honored'}")
    stable = all(verdicts)
    print(f"  VERDICT: {'STABLE' if stable and not unkillable else 'STALL REPRODUCED'}")
    return stable and not unkillable


def main():
    ap = argparse.ArgumentParser(description=__doc__)
    ap.add_argument("--key", required=True)
    ap.add_argument("--hosts", nargs="+", required=True)
    ap.add_argument("--cycles", type=int, default=3)
    args = ap.parse_args()
    results = {h: probe_host(args.key, h, args.cycles) for h in args.hosts}
    for host, ok in results.items():
        print(f"{host}: {'STABLE' if ok else 'STALL REPRODUCED'}")
    sys.exit(0 if all(results.values()) else 1)


if __name__ == "__main__":
    main()
