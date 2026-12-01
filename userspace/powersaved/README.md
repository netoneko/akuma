# powersaved

The power-saving daemon. A **dedicated binary** (see
[`docs/reference/userspace-layout.md`](../../reference/userspace-layout.md),
"Binaries, not scripts" — this is the design the `klogd`-replaces-`klog.sh`
precedent established), supervised by herd like every resident service.

## What it does

Once a second it reads `/dev/power`, takes the kernel's `idle_ms=` fact
(console-input inactivity — a keystroke on the keyboard, serial or USB HID
resets it inside `crates/akuma-kernel-amd64/src/input.rs`), and applies the idle staircase:

| idle | brightness (with the default `base_pct=100`) |
|---|---|
| < 60 s | 100 % |
| 60 s | 60 % |
| 180 s | 30 % |
| 600 s | 10 % |

Each step is one `dim=<percent>` write to `/dev/power` (a line logged to
stdout, which herd drains to `/var/log/herd/powersave.log`); a keystroke
makes the next observation `100 %`, so the screen is back one poll later.
Nothing is written on quiet seconds.

## The split

- **Policy** — `src/lib.rs`, pure, host-tested:
  `cargo test -p powersaved --lib --no-default-features`
- **Effects** — `src/main.rs`: read a file, maybe write one line, sleep.
- **Lever** — the kernel scales the panel backlight when the driver is
  available and the framebuffer console colours otherwise.

Sample `/proc/power` separately when measuring the battery energy ledger.

## argv

`base_pct=<n>` is the brightness while someone is active (default 100): what a
keystroke restores to, and what the staircase steps down from. A stage above it
is held at it — idling never brightens the screen. ryzen sets `base_pct=80`
(`overlays/ryzen/rootfs/etc/herd/available/powersave.conf`).
`after_ms=<n>` moves the first step; `stage=<ms>:<pct>` (repeatable) replaces
the whole staircase (sorted by time, with distinct times and non-increasing brightness). Use either `after_ms=` or custom stages; `period_ms=<n>` is the poll period. A
malformed argv prints and exits 2 — a typo in a boot config must not silently
dim on defaults.

## The herd service

`overlays/ryzen/rootfs/etc/herd/available/powersave.conf`, `restart = true` —
kernel restarts of the daemon re-read `/dev/power`'s `dim=` first, so a
restart mid-dim continues the staircase instead of double-stepping.
