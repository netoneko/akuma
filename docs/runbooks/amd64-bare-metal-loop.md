# The trashcan loop — editing Akuma/amd64 on real hardware without touching it

**Stability: B.** The loop itself is reliable; the machine it drives has a NIC
that needs restarting and no working wall clock.

The HP 500-502nj ("the trashcan", "the dumpster", "vaporwave") is one box that
boots two systems. This is how to change kernel code and see the result on real
silicon, from a laptop, with no keyboard and no photographs.

## Before you debug anything here: **grep `docs/archive/` first**

This target is a *port*, so most of what breaks on it has already broken once on
AArch64 and been written up. Searching the archive is not the thorough option,
it is the **cheap** one — and skipping it has cost real time more than once,
including twice on 2026-09-18 alone.

```sh
ls docs/archive | grep -i <subsystem>        # git, pipe, socket, tls, futex, cow …
grep -rln -i "<the exact symptom string>" docs/archive
```

Two things make this worth doing *before* forming a theory:

- **The symptom usually already has a name, and often more than one cause.**
  `git clone` hanging with three processes at 0:00 CPU is written up in
  `AKUMA_FROM_SCRATCH.md` §3.1 — which by now lists **three** distinct causes for
  that one signature and a one-command test that separates them. Re-deriving
  that from scratch took an hour; reading it takes two minutes.
- **A prior fix may be real *and* the bug still present**, because the fix landed
  in AArch64-only code. That is this target's characteristic failure, not a rare
  one: the `[SWITCH FREED-CR3]` use-after-free was a gate whose second arm was
  registered by a function amd64 never calls
  (`AKUMA_AMD64_SWITCH_FREED_CR3_UAF.md`). So when the archive says "fixed",
  the next question is **"fixed where?"** — check whether the code is in a shared
  crate or behind `akuma-kernel-glue` / `akuma_vfs_glue::fs::init`, neither of
  which amd64 goes through.

`docs/README.md`'s symptom matrix is the index; its amd64 rows are near the top.


## Boot it with `netprobe`. Not optional on this machine.

`GRUB_DEFAULT="Akuma/amd64"`'s entry in `/etc/grub.d/45_akuma` carries
` netprobe` on its `multiboot2` line. Keep it there.

It turns on `crates/akuma-kernel-amd64/src/net.rs`'s `print_probe_line` plus the NIC's DMA layout,
and `enable_probe()` prints them **immediately before `run_init`** so they land
at the bottom of the log rather than scrolling off — written for exactly the
case where the console is a television being photographed.

```
  nic:  rx_desc va=0xffffffff805b7500 pa=0x00000000005b7500
[probe] t=115s ticks=9639(cal) link=up/1000M/full ip=192.168.1.123/24 dhcp=leased clk=set
[probe]   rx=306 tx=115 drop=0 isr=0x4095 dry=5 kicks=1 polls=280 irq=0 laps=7290
```

| reading | what it settles |
|---|---|
| `polls=` / `laps=` climbing | the receive loop is running — so driver silence is its own gating, not a dead loop |
| `rx=16` exactly | the receiver halted after one `RING_LEN` and needs **restarting**; acking `RDU` is not enough on this part |
| `rx=0` | nothing has ever been received — a different fault from a stalled ring |
| `rx_desc pa=` vs a stall dump's `rdsar=` | whether the chip is writing where the driver reads. Invisible until catastrophic, and it went unchecked for a whole session |
| `dry=` climbing, `rx` flat | `RDU` raised and acknowledged and the receiver still not resuming |
| `link=up/1000M/full` | the PHY, so a carrier theory can be killed in one line |
| **`kicks=0` with `rx` frozen** | **the stall detector never armed.** Not "the recovery failed" — the recovery never ran. Before the `Silent` arm below this was the normal outcome, and it is why a deaf box stayed deaf until somebody walked to it |

### The `Silent` arm: a receiver that started, then stopped (2026-09-20)

**Symptom.** `rx=` frozen at a small number (16 = `RING_LEN` is the classic),
`tx=` climbing, `dhcp=pending`, and the box unreachable at **both** `.123` and
the static `.220`. Ubuntu on the same machine, same cable, same switch, leases
fine — which is what proves it is the driver and not the network.

**Why it used to be permanent.** The stall watch had two arms and this fault is
neither:

* `Backpressure` — the chip raised `RDU` ("the ring ran dry with a frame
  waiting"). A receiver that has *stopped* takes nothing off the wire, so it has
  nothing to report and can never raise it again.
* `Blind` — not one frame since bring-up. `on_rx_frame` sets `rx_seen = true`,
  which retires this arm **for the rest of the boot**, on the first frame.

So a receiver that delivered a few frames and then stopped disarmed both
detectors on the way, and `kicks=` stayed at `0` while every recovery in the
file — resync, kick, full re-init — sat intact and unreachable.

**The third arm.** `Silent`: frames arrived, then stopped, and the chip is not
complaining. Ten seconds of total silence (`STALL_SILENT_US`), then five between
retries, escalating to a full `init()` every fourth attempt. The decision lives
in `akuma-net-rtl8169::stall` with host tests — including one per *conflict*,
because a test that sets one condition at a time passes under every ordering.

**Measured on the box, first boot with the arm (at a 60 s horizon):**

```
[rtl] SILENT: no frame for 60000000 us with no RDU (rx=16 frames) - receiver stopped
[probe] rx=357 tx=101 dry=5 kicks=1 ip=192.168.1.123/24 dhcp=leased dns=1.1.1.1 clk=set
```

One detection, one kick, full recovery, and the lease arrived on its own. The
horizon is 10 s rather than 60 s because the box is off the network for every
second of the window — a minute was measurably too generous.

Full record, including the four theories the evidence killed on the way:
[`../archive/AMD64_RTL8169_SILENT_STALL.md`](../archive/AMD64_RTL8169_SILENT_STALL.md).

**So `kicks=` is the number to read first.** `kicks=0` next to a frozen `rx=`
means no arm fired and the fault is in the *detection*; `kicks=` climbing with
`rx=` still flat means detection works and the *recovery* is insufficient, which
is a different and more interesting problem — go to the stall dump's `rdsar=`
against the bring-up `rx_desc pa=`.

**It was off by default and that cost a session.** Every `[rtl]` line in the
driver is gated behind a stall condition that may never arm, so their absence
means nothing on its own. `[probe]` is unconditional once the flag is set.
Turning it on produced the whole diagnosis on the next boot:
[`../archive/AKUMA_SELF_HOSTING_AMD64.md`](../archive/AKUMA_SELF_HOSTING_AMD64.md)
§ "`netprobe`: the answer was a command-line flag away the whole time".

Editing that file: **keep backups outside `/etc/grub.d/`** — `update-grub` runs
every executable there, so a mode-755 `cp` becomes a second menu entry with the
same title. Change the default entry only; leave `Akuma/amd64 (known good)`
pristine, since it is the remote-free way back and a diagnostic has no business
in it.

## The two personalities

| | address | how to reach it |
|---|---|---|
| **Ubuntu** — builds, stages, arms GRUB | `192.168.1.123:22` | `ssh -F /dev/null -p 22 root@192.168.1.123` |
| **Akuma** — the thing under test | `192.168.1.123:2222` | `ssh akuma` |

Same IP. `~/.ssh/config` has an `akuma` alias (port 2222, root, the test key,
no host checking) — so **plain `ssh root@192.168.1.123` reaches Akuma, not
Ubuntu.** Anything meant for the Ubuntu side must pass `-F /dev/null` or it
silently talks to the wrong operating system. That is not hypothetical: a build
once ran `cd /root/akuma` inside a kernel with no such directory and reported
`Function not implemented`.

Host checking is off for `akuma` on purpose: **sshd generates a new host key
every boot and nothing persists it**, so the fingerprint changes by design and a
`known_hosts` entry would be wrong rather than reassuring.

## Since 2026-09-18: Akuma is the GRUB **default**, and there is no remote way back

`GRUB_DEFAULT="Akuma/amd64"`, not a `grub-reboot` one-shot. Two consequences, and
the second one costs a walk to the machine if you forget it:

- **`reboot -f` from Akuma comes back to Akuma.** That is the point — it is what
  collapses the self-host loop to build → install → reboot, with no Ubuntu round
  trip and nothing to arm (see "Self-hosting on the metal" below).
- **Akuma cannot put the box back on Ubuntu.** `grub.cfg` and `grubenv` live on
  sda2 (ext4) and the ESP is vfat; **this kernel has neither filesystem**, so
  there is no command you can ssh in and run. Getting to Ubuntu means picking it
  from the GRUB menu at the machine — `GRUB_TIMEOUT=10`,
  `GRUB_TIMEOUT_STYLE=menu`, so it is one keypress, but it is a *physical* one.

So `hpbox.reboot_to("ubuntu")` **no longer works** (its docstring predates this
and still says a consumed one-shot returns you to Ubuntu). Everything else in
`hpbox` is unaffected. To restore the old arrangement, set `GRUB_DEFAULT=0` in
`/etc/default/grub` from Ubuntu and `update-grub`.

The second entry, `Akuma/amd64 (known good)`, boots `/boot/akuma-amd64.good` —
the last kernel known to work. It exists because a self-built kernel now
overwrites the default one. There were deliberately *never* two Akuma entries
before; that rule came from `grub-reboot` one-shots resolving to the wrong entry,
and selecting the default **by title** removes that mechanism.

## Self-hosting on the metal: install a kernel from inside Akuma

The kernel and the RAM recovery image live on **Akuma's own ext2 partition**
(`sdb1` to Ubuntu, `/dev/sda1` here), and GRUB reads them from there:

```
search --no-floppy --file --set=root /boot/akuma-amd64
multiboot2 /boot/akuma-amd64 init=/bin/herd root=/dev/sda1
module2 /boot/root.img rootfs
```

So installing a kernel is an ordinary file write on a normal filesystem:

```sh
kbuild -c -j 1                                   # build in the guest
scripts/install_kernel_amd64.sh                  # -> /boot/akuma-amd64, md5-verified
/bin/busybox reboot -f                           # up on what you just built
```

**Promote `.good` after a kernel proves itself, not when you install it.**
`Akuma/amd64 (known good)` is the only remote-free way back, and it is worth
exactly as much as the kernel sitting behind it. On 2026-09-19 it was three
weeks stale: recovering onto it worked, but it landed the box on a kernel
without that day's `git clone`, DNS, `poll_input_event` and terminal fixes, so
every one of them had to be reinstalled before work could resume.

The promotion is one copy, and the ordering is the whole point — **boot it,
verify it, then promote**:

```sh
# on Akuma, after a reboot that came back and passed its self-tests
cp -f /boot/akuma-amd64 /boot/akuma-amd64.good && sync
```

Promoting at install time instead would have overwritten the fallback with the
kernel that was about to hang, which is the one thing the entry exists to
prevent.

`install_kernel_amd64.sh` refuses an ELF with **no multiboot2 header** and
re-reads what it wrote. Both matter more here than they would with a one-shot:
this is the *default* entry, so a bad install means the box comes up at the GRUB
prompt.

Why this is smaller than the AArch64 equivalent: there, QEMU's `-kernel` *is* the
bootloader, so `KERNEL_DROPOFF` needs a raw block device, a flattened image, and
lives with a fixed drive capacity that can `ENOSPC` onto the live file. Here GRUB
already speaks ext2 and multiboot2 parses the ELF, so none of that exists. The
GRUB config is **immutable rig state**: the path is fixed once, only the file's
contents change, and Akuma never needs vfat or ext4.

**Two traps when setting this up** (both cost time on 2026-09-18):

- `search --file` must match exactly one filesystem. `/boot/akuma-amd64` on sdb1
  is deliberately *not* `/boot/akuma/akuma-amd64` on sda2.
- `update-grub` runs every **executable** file in `/etc/grub.d/`, so a `cp`
  backup of `45_akuma` (mode 755 preserved) is sourced as a live GRUB script and
  produces a second entry with the same title. Keep backups outside that
  directory.

Full record, with the measurements:
[`../archive/AKUMA_AMD64_BARE_METAL_SELFHOST.md`](../archive/AKUMA_AMD64_BARE_METAL_SELFHOST.md).

## Working **on** the box: its own checkout, toolchain and cargo cache

Since 2026-09-19 the Akuma partition carries a development environment, not just
a staged rootfs, and the intended loop is the one in
[`../archive/AKUMA_FROM_SCRATCH.md`](../archive/AKUMA_FROM_SCRATCH.md) §8 —
edit, build, install, reboot, commit, with nothing outside the machine involved.

| | path (as Akuma sees it) |
|---|---|
| the repository | `/src/github.com/netoneko/akuma` — a full clone, `origin` over https |
| the toolchain | `/usr/local/rust` (nightly musl, `x86_64-unknown-{none,linux-musl}`, `rust-src`) |
| the cargo cache | `/root/.cargo` — an ordinary registry cache, **not** `vendor/` |
| box-local cargo config | `/root/.cargo/config.toml` |
| the environment | `/etc/akuma-dev.env`, sourced by `/etc/profile` and by every wrapper |
| the wrappers' source | [`scripts/box/`](../../scripts/box/) in this repo — installed by `cp`, never authored on the machine, so the rig is rebuildable from a checkout |
| the agent | `/bin/meow` (built here for `x86_64-unknown-none`), configured against z.ai in `/etc/meow/config` — `meow -c '<prompt>'` for one shot |

Measured 2026-09-19, running the whole loop on the machine: `kbuild -j 1` from
a cold `/root/ktarget` is **12 m 16 s** for 95 crates, `kinstall` + `reboot -f`
puts ssh back **48 s** later, and the kernel that comes up reports its own
branch in `uname` (`0.0.8 13bd1595-release-smp-shared`) and passes **775/0**.

```sh
kbuild -c -j 1        # kernel -> /root/ktarget   (-c cleans; that is the trial)
ubuild                # userspace -> /root/utarget (paws httpd herd hget wall box sshd)
mbuild                # meow      -> /root/mtarget
kinstall              # /boot/akuma-amd64, multiboot2-checked and md5-verified
/bin/busybox reboot -f
```

**Verify which kernel came up:** `uname -v` is the git SHA the kernel was
stamped with (`6d9017b1`; a non-release build appends its profile, `-debug`) and must equal `git rev-parse
--short HEAD` of the tree you built. The stamp comes from
`crates/akuma-build-identity` (called from `crates/akuma-syscalls-glue/build.rs`), which cargo only re-runs when a path it
registered changes. Until 2026-10-02 that was `.git/HEAD` plus the branch ref *if
it was a loose file at the time*; a ref that sat in `packed-refs` for that run
froze the list, so a kernel built on a later commit still reported the old SHA
(a day-old `6d9017b1` for `e40e50a0`). It now also tracks `.git/logs/HEAD`, which
every commit, checkout and reset appends to. If the label ever disagrees with
`HEAD` again, compare the binary's md5 against what you pushed before suspecting
GRUB, and `touch crates/akuma-syscalls-glue/build.rs` to force the stamp.

Five things about that environment, each of which cost time to establish:

- **A session has no environment at all.** sshd sets `TERM` and nothing else, so
  `ssh akuma 'cargo build'` finds no `cargo`. The wrappers source
  `/etc/akuma-dev.env` themselves; do the same (`. /etc/akuma-dev.env`) before
  running cargo or rustc by hand. `LD_LIBRARY_PATH` is not optional —
  `rustc` is a 9 KB shim that finds `librustc_driver` through `$ORIGIN`, and
  musl resolves `$ORIGIN` by reading `/proc/self/exe`, which this kernel lacks.
- **Build from the manifest directory.** Cargo reads `.cargo/config.toml` from
  the *working directory*, not from `--manifest-path`. Get it wrong and the
  kernel's `relocation-model`/`code-model` silently vanish and the link fails
  with `relocation R_X86_64_32 cannot be used against symbol '_start'`.
- **Nothing the rig needs lives in the checkout**, so `git status` stays clean
  and the box can diff and commit exactly what it changed. The `--threads=1`
  lld flag and the host linker are in `/root/.cargo/config.toml`; build output
  goes to `/root/{k,u,m}target`.
- **Proc macros link as musl dylibs and need `-lc`/`-lgcc_s`,** and there is no
  `cc` here. The linker is the toolchain's own
  `lib/rustlib/x86_64-unknown-linux-musl/bin/gcc-ld/ld.lld`
  (`/root/.cargo/config.toml`), and the two libraries are **copies of musl's
  `libc.so` — which is the loader — and `libgcc_s.so`, placed in
  `lib/rustlib/x86_64-unknown-linux-musl/lib` and its `self-contained/`**, i.e.
  on the search path lld already has. They cannot be reached with a flag:
  cargo does not apply `rustflags` to host units. A build that dies with
  `can't find crate for thiserror_impl` is this.
- **The linker cannot be a shell wrapper, because `execve` here does not
  understand `#!`.** A script exec'd by anything other than a shell fails with
  `Exec format error`, and rustc execs the linker directly — so
  `could not exec the linker …: Exec format error (os error 8)` is the kernel,
  not the path. Measured 2026-09-19, which is why the `-L` problem above is
  solved by moving files rather than by wrapping the linker. The same limit
  applies to any `#!` script a build script tries to run.

`hpbox.restage_disk()` excludes `/src`, `/root`, `/usr/local` and `/boot` for
this reason; anything else you add to the partition by hand is *not* protected
from its `--delete`.

### Staging or repairing it, from Ubuntu

The partition is just a filesystem when Ubuntu is up, so all of this is done
with `mount /dev/sdb1 /mnt/ak` — **and `umount` it before booting Akuma**, or
two kernels write one ext2.

**Do the work with the box's own toolchain, not Ubuntu's.** Copy Akuma's musl
loader to `/lib/ld-musl-x86_64.so.1` on the Ubuntu side and every binary on the
partition runs there:

```sh
cp /mnt/ak/lib/ld-musl-x86_64.so.1 /lib/ld-musl-x86_64.so.1   # once
export LD_LIBRARY_PATH=/mnt/ak/usr/local/rust/lib:/mnt/ak/usr/lib:/mnt/ak/lib
export PATH=/mnt/ak/usr/local/rust/bin:$PATH
export HOME=/mnt/ak/root CARGO_HOME=/mnt/ak/root/.cargo CARGO_TARGET_DIR=/root/prime-target
cd /mnt/ak/src/github.com/netoneko/akuma && cargo fetch --locked   # prime the cache
cargo build -p akuma --target x86_64-unknown-none --release --offline -j8
```

That is the *exact* cargo, rustc and cache the box will use, at Ubuntu's speed
and with Ubuntu's network — which is what makes it worth doing here rather than
guessing. `libgcc_s.so.1` lives in the partition's `/usr/lib`, hence the third
`LD_LIBRARY_PATH` entry. Keep `CARGO_TARGET_DIR` on **Ubuntu's** disk: those
artifacts carry absolute paths and are useless to the box.

Four failures to expect, three of which are silent about their real cause
([`../archive/AKUMA_FROM_SCRATCH.md`](../archive/AKUMA_FROM_SCRATCH.md) §9 has
the measurements):

| what you see | what it is |
|---|---|
| `only metadata stub found for rlib dependency 'core'`, on crate 3 of 137 | a **truncated toolchain copy**. `libcore.rmeta` for `x86_64-unknown-none` must be tens of MB (68 MB), not 209 KB, and `liballoc`/`libcompiler_builtins` must be there. `._*` files in the tree mean it came off a Mac. Reinstall with `rustup toolchain install nightly-<date>-x86_64-unknown-linux-musl --profile minimal --force-non-host -c rust-src -t x86_64-unknown-none` and rsync it whole |
| `can't find crate for 'thiserror_impl'` (or any proc macro) | the **host linker**. Proc macros are musl dylibs needing `-lc`/`-lgcc_s`; there is no `cc`, and cargo does **not** apply `target.*.rustflags` to host units, so no flag can add a `-L`. Copy musl's `libc.so` (the loader) and `libgcc_s.so` into `lib/rustlib/x86_64-unknown-linux-musl/lib` **and** its `self-contained/`, where lld already looks, and point `linker` at `…/bin/gcc-ld/ld.lld`. On Ubuntu a shell wrapper injecting `-L` also works; **on the box it cannot** — next row |
| `could not exec the linker …: Exec format error (os error 8)` | **`execve` on this kernel does not understand `#!`.** The linker was a shell script; rustc execs it directly and only a *shell* falls back to interpreting scripts itself (which is why `/bin/kbuild` runs fine and the same file as a linker does not). Anything a build invokes by `execve` must be a real ELF |
| `relocation R_X86_64_32 cannot be used against symbol '_start'` | built from the **wrong cwd**. Cargo finds `.cargo/config.toml` from the working directory, not from `--manifest-path`, so the kernel's `relocation-model`/`code-model` were never applied |
| a submodule directory containing only `.git`, while `git submodule status` says it is clean | the objects were fetched and the worktree never checked out. `git submodule update --init` does nothing here because the SHA already matches — it needs **`--force`**. Without `crates/akuma-fbcon/vendor/spleen` the kernel does not build at all |

Staged and verified this way on 2026-09-19, all `--offline`: the kernel in
**52 s at `-j8` (3 411 960 B)**, every userspace member, and **`meow` for
`x86_64-unknown-none` (246 KB)** — the first amd64 meow, which
`amd64/mkdisk.sh` does not stage yet.

## The cycle (laptop-driven kernel development)

```
ssh akuma "reboot -f"          # NOTE: now returns to Akuma, not Ubuntu
   ... hpbox.deploy()                       # box lands on a commit + your patch
   ... cargo build -p akuma --target x86_64-unknown-none --release
   ... sh amd64/mkdisk.sh
   ... cp to /boot/akuma/{akuma-amd64,root.img}; grub-reboot "Akuma/amd64"
ssh -F /dev/null -p 22 root@192.168.1.123 "reboot"   # -> Akuma
ssh akuma "<test>"
```

**`/root/akuma` on the box is a git checkout** (since 2026-09-07), not the
snapshot the older parts of this runbook were written against. That is what
makes `hpbox.deploy()` possible and it is why there is no file-copying step
above any more.

`reboot -f`, not `reboot`: busybox `reboot` opens `/proc` to find init and
refuses without it. `/proc` exists as an empty directory now, but `-f` skips the
check entirely and is what makes this unattended. (From a *running* Akuma,
plain `reboot -f` has answered `I/O error` and done nothing —
`/bin/busybox reboot -f` works.)

A helper that knows both personalities lives at
[`scripts/utils/hpbox.py`](../../scripts/utils/hpbox.py): `which_system()`,
`wait_for()`, `reboot_to()`, `deploy()`, `ubuntu()`, `akuma()`, plus a CLI
(`python3 scripts/utils/hpbox.py which` / `wait akuma` / `ak '<cmd>'` /
`ub '<cmd>'` / `reboot-to ubuntu`). **Ask which system is running — never
assume.** Every confusing failure in this loop has started with talking to the
wrong one.

## Two machines at once (the fast lane)

**Run local QEMU and the box's Firecracker in parallel, not one after the
other.** They share nothing but the source, they take minutes each, and run
together the cost is the slower of the two instead of the sum — in practice the
local TCG boot, because the box builds and boots under KVM while the laptop is
emulating x86 on Apple Silicon.

```bash
python3 scripts/utils/amd64_trials.py --sync origin/<branch>
python3 scripts/utils/amd64_trials.py --smp 4 --grep 'block:'
python3 scripts/utils/amd64_trials.py --local-only        # laptop only
```

Exit status is 0 only if every trial that ran reported `0 failed`. A boot that
produced **no** tally is reported as `NO TALLY`, not as a pass: silence means it
hung or died, and the two must never read alike.

### Why both, and not just the faster one

They fail differently, and that is the point rather than a caveat:

| | local QEMU | box Firecracker |
|---|---|---|
| CPU | TCG, emulated | KVM, a real vCPU |
| entry | PVH, `-M microvm` | PVH |
| devices | virtio-MMIO, slirp | virtio-MMIO, the box's own disk |
| timing | wrong, and slow | close to the metal |

A change that breaks one and not the other is the interesting case. Timing bugs
and anything touching the scheduler or the clock will show on KVM and hide under
TCG; anything touching device discovery tends to do the reverse.

**Neither of these reboots the box.** Firecracker runs on the *Ubuntu*
personality, so the fast lane costs no reboot and does not disturb whatever is
running. Bare metal is a separate, slower step you take once the fast lane is
green:

```
fast lane  →  amd64_trials.py            (no reboot, ~minutes)
   then    →  hpbox.stage()              (build, image, arm GRUB)
   then    →  hpbox.reboot_to("akuma")   (the metal, ~a minute each way)
```

**This ordering is a rule, not a suggestion, for anything touching a driver hot
path or the poll loop.** `/boot/akuma-amd64` is the *default* GRUB entry, so a
kernel that cannot serve ssh is only replaceable by someone standing at the
machine. And the gates you have cannot catch it: measured 2026-09-19, a kernel
that livelocked the receive poll loop — eleven MMIO reads per idle lap, added by
a one-line diagnostic — passed `cargo check`, `clippy` and **1463 host tests**,
then booted into silence (no ping, 22 and 2222 closed). No host test executes
that loop, and a livelock is a timing property of code running against real
MMIO. `AMD64_TRASHCAN_ISSUES.md` §7b.

Recovery, at the machine: the GRUB menu's second entry, **`Akuma/amd64 (known
good)`**, boots `/boot/akuma-amd64.good`. `install_kernel_amd64.sh` also keeps
`/boot/akuma-amd64.prev` — the kernel it just overwrote, saved on every install
since 2026-09-19 (it was documented here before it existed). `.prev` is *a*
kernel; `.good` is a **verified** one, and only the second is worth trusting
blind.

**From inside Akuma you cannot pick an entry — but you can change what the
default entry loads**, because it names a path on a filesystem this kernel owns.
So the self-rescue, for anything short of a kernel that will not boot, is a `cp`:
`cp -f /boot/akuma-amd64.good /boot/akuma-amd64 && sync && /bin/busybox reboot -f`.
Only "it does not come up at all" needs the menu, and therefore a person.

**And know what the fast lane does *not* cover.** Both of its targets are
virtio — local QEMU is `-M microvm` with virtio-MMIO, the box's Firecracker is
virtio too — so **neither one runs `crates/akuma-net-nic/src/rtl8169.rs` at
all**. That driver is behind the `rtl8169` feature, which only amd64 bare metal
enables, and the Realtek exists on exactly one machine. Measured 2026-09-19: the
corrected kernel passes the local trial **767/0 in 29 s**, and the kernel that
bricked the box would very likely have passed it too, because the changed code
never executed.

So for that file the fast lane proves it *builds and boots*, nothing more, and
there is no test anywhere that would have caught the livelock. The defence is to
reason about cost at the call site before writing the line — see
`AMD64_TRASHCAN_ISSUES.md` §7b and `AKUMA_NET_ISSUES.md` §11.7 — and to keep
changes to the driver small enough to review on that basis.

Going straight to the metal for a change the fast lane would have caught is the
single most expensive habit in this loop.

### Getting the source onto the box

> **The box can only reset to a commit it can fetch** (2026-10-07). `deploy()` picks the newest
> local commit that exists on *any* remote, so a commit pushed only to the private `litter`
> remote is chosen, and the box (which fetches `origin` over HTTPS with no credentials) cannot
> reach it. The reset failed silently, the box stayed 210 commits back, and the patch was applied
> to that old tree. Two Firecracker runs measured a kernel nobody had written. `deploy()` now
> refuses when the reset does not land. To carry the commits over, use a bundle:
> `git bundle create k.bundle HEAD ^<box head>`, copy it with `cat` over ssh, then on the box run
> `git fetch /tmp/k.bundle HEAD:refs/heads/laptop-head`, and deploy again.

**`hpbox.deploy()`.** One call, and it handles the case that used to need
judgement — a fix that is neither pushed nor committed:

1. fetch, and hard-reset the box to the newest local commit the remote has;
2. `git apply --3way` everything after that — unpushed commits and the working
   tree together, as one patch against the commit it just landed on.

So the box ends at *a named commit plus a named patch*, which is a state you can
report and reproduce. A hard reset is right here and nowhere else: `/root/akuma`
is a deployment checkout, never authored on, so there is nothing to destroy.
(The project rule against `git reset` is about the developer's repository.)

`git apply --3way`, not `patch -p1`: it understands renames and deletions and
merges a hunk whose context moved. `hpbox.send_files([...])` remains for when a
patch will not apply and you know exactly which files you want overwritten —
but note it **cannot express a deletion**, so a file you removed locally stays
on the box and keeps compiling.

The failure every one of these must avoid is the same one: sync too little, the
build succeeds against stale source, and the bug you just fixed is still there
while the evidence says it is not. `deploy` cannot fail that way quietly —
either the reset lands or it errors, either the patch applies or it conflicts.

One-time setup, already done: the box needs
`git config --global --add safe.directory /root/akuma`, without which git exits
128 with "detected dubious ownership" and prints **nothing to stdout** — so a
caller reading only stdout sees an empty success.

## Rules that cost time to learn

- **Never let a deploy rebuild a disk that is already configured.** Both hosts
  have a staged disk that is worth more than the kernel you are pushing, and on
  both the default path replaces it. This cost a restore on the Ryzen box on
  2026-09-20.

  | host | what overwrites the disk | the safe path |
  |---|---|---|
  | **Ryzen laptop** (Firecracker) | `amd64/run-firecracker.sh` with no `DISK=` **rebuilds a fresh 128 MB `amd64-root.img` and scps it over `~/akuma/disk.img`** | `FC_KEEP_DISK=1`, which stages only the ELF and leaves `disk.img` and `akuma-vm.json` alone |
  | **trashcan, Ubuntu side** | `hpbox.restage_disk()` — `rsync -aH --delete` from `root.img` onto `sdb1` | only restage when you actually changed userspace, and read its excludes first |

  `DISK=none` is **not** the safe path on the Ryzen box: it means "no drive at
  all", so the guest boots with no rootfs. It is a different thing from "keep
  the one that is there".

  **What `FC_KEEP_DISK=1` guarantees**: the ELF is the *only* thing written to
  the host. `disk.img`, `akuma-vm.json` and `run.sh` are all left as they are,
  and the host's own `run.sh` is what launches the VM. It refuses if any of
  those three is missing rather than booting something subtly different — a host
  with no staged setup has nothing to keep, and "keep it" and "there is none"
  must not read alike.

  The corollary is that `VCPUS`, `MEMORY`, `INIT`, `FC_NET` and `DISK` are
  **ignored** in this mode, because the host's JSON is the configuration. The
  script prints a `note:` line for each one you set, so a value that is not
  being honoured says so instead of looking applied. To change any of them, edit
  the host's `akuma-vm.json`, or drop `FC_KEEP_DISK` and pass the full set.

  This matters more than it sounds: the default `INIT` is `/bin/paws`, so a
  herd-supervised host restaged by the default path comes back running the wrong
  init. Read the host's config before you touch anything:

  ```sh
  ssh "$FC_HOST" 'cat ~/akuma/akuma-vm.json'
  ```

  `restage_disk` already excludes `/src`, `/root`, `/usr/local` and `/boot` —
  those excludes exist because a restage once deleted the box's whole
  development environment *and* the kernel the default GRUB entry loads.
  Everything outside them is still deleted, including anything you added to
  `/bin` or `/etc` by hand. `keep_keys=True` rescues exactly one file,
  `etc/sshd/authorized_keys`, and nothing else.

- **A Firecracker guest flushes dirty pages to its backing file when it stops,
  so restoring that file under a running VM does not stick.** Measured
  2026-09-20: `cp backup disk.img` while the VM was live, then `kill -TERM`, and
  the file no longer matched the backup — the guest's page cache landed on top
  of the restore. Order is **stop the VM, then restore, then verify by md5**:

  ```sh
  kill -TERM "$(pgrep -f 'firecracker.*akuma-vm.json')"
  cd ~/akuma && cp -f disk.img.bak-<stamp> disk.img && sync
  md5sum disk.img disk.img.bak-<stamp>     # must match before you boot
  ```

  Restoring while it runs is also actively harmful — you are rewriting the
  backing file of a VM that has it open and is still serving.

- **Back up the *running* artefact before you replace it, not the one on disk
  with a plausible name.** `~/akuma/akuma-amd64.bak-<stamp>` on the Ryzen box was
  hours older than the kernel the live VM had actually booted, and overwriting
  `akuma-amd64` without a fresh copy destroyed the only way to A/B a regression
  against the kernel that had been running. One `cp -f akuma-amd64
  akuma-amd64.prev` first is the whole fix. The metal has the same shape and the
  same answer: `cp -f /boot/akuma-amd64 /boot/akuma-amd64.prev` before pushing.


- **Before you reboot out of Ubuntu, prove the laptop's key is in the
  *persistent root's* `authorized_keys`.** Three files drift apart and only one
  of them is the one sshd reads:

  | file | who reads it |
  |---|---|
  | the local checkout's `target/…/amd64-ssh-test-key` | the laptop's `~/.ssh/config` `akuma` alias — and `target/` cleaning silently regenerates it |
  | the RAM image's `/etc/sshd/authorized_keys` | only when `root=/dev/sda1` is absent or the USB root fails to mount |
  | **`sdb1`'s `/etc/sshd/authorized_keys`** | **sshd, whenever `root=/dev/sda1` boots** |

  Check by string, not by assumption, with Ubuntu still up:

  ```sh
  K=/root/akuma/target/x86_64-unknown-none/release/amd64-ssh-test-key
  mount /dev/sdb1 /mnt/ak
  grep -qF "$(ssh-keygen -y -f $K | awk '{print $2}')" /mnt/ak/etc/sshd/authorized_keys && echo OK
  ```

  Get it wrong and port 2222 answers `SSH-2.0-Akuma_0.1` while nothing can log
  in, with Ubuntu down and no way back but the power button. That is survivable
  — `grub-reboot` arms a **one-shot** entry, so the next boot returns to Ubuntu
  on its own — but it costs a trip to the machine. Happened 2026-09-18 with a key
  whose private half existed only on the box's Ubuntu disk.

- **Staging the bare-metal root for a self-host build: source from git,
  `vendor/` from `cargo vendor`, toolchain from the Firecracker image.** Two
  things bite here. The toolchain on `sdb1` shipped only
  `x86_64-unknown-linux-musl`, so `cargo build -p akuma` died at the second
  crate with `E0463: can't find crate for core` — and the rlibs must come from
  the *same* rustc build, so a laptop's nightly will not do. And **`vendor/` and
  the `replace-with = "vendored-sources"` block are not in git**: copy a tree out
  of the image and you import the image's `Cargo.lock` with it, which will not
  match a freshly vendored set (measured: syn 2.0.114 in the image against
  2.0.111 in the checkout). Vendor against the checkout instead — the box has
  network. With Ubuntu up:

  ```sh
  mount /dev/sdb1 /mnt/ak
  mount -o loop /root/akuma-fc-rust.img /mnt/fcrust
  rsync -a --delete --exclude target --exclude .git --exclude vendor \
        /root/akuma/ /mnt/ak/root/akuma/
  cd /root/akuma && cargo vendor --versioned-dirs /mnt/ak/root/akuma/vendor
  # append [source.crates-io] replace-with = "vendored-sources" to
  # /mnt/ak/root/akuma/.cargo/config.toml, then the toolchain:
  rsync -a /mnt/fcrust/usr/local/rust/ /mnt/ak/usr/local/rust/
  umount /mnt/fcrust /mnt/ak
  ```

- **Build the kernel on the metal with `nosmp`.** A clean 95-crate
  `cargo build -p akuma -j1` completes in **22 m 54 s** at one core
  (`kbuild -c`). At SMP=4 it does not complete at all — see the next rule. For
  reference the same build is **3 m 43 s** in the Firecracker guest at SMP=1;
  that gap is storage, not the CPU (it is the same machine — the guest's root is
  a file on Ubuntu's SSD with the host page cache in front of it, the metal's is
  a USB disk).

- **Building the kernel on the metal needs `--threads=1` for LLD while SMP is
  on.** `rust-lld` is multi-threaded by default and SIGSEGVs linking this kernel
  at SMP>1 — deterministically, 3/3, at the very end of a ~20 minute build. It is
  not the linker's 158 MB size: replaying the same invocation with `--threads=1`
  links cleanly. `/root/akuma/.cargo/config.toml` on the bare-metal root carries
  it in the `x86_64-unknown-none` rustflags. Run builds with `kbuild` (on the
  box, `/bin/kbuild`), which sets the rest of the environment.

  It is also the cheapest known harness for the SMP concurrency bug: one
  multi-threaded process, a deterministic crash, and LLD prints its own argv in
  the crash dump so the failing command can be replayed straight from the build
  log.

- **Test a rootfs change by `chroot`, not by rebooting.** Mount an executable
  copy of the Firecracker image, bind-mount the bare-metal tree into it, and
  build one crate. That catches a broken vendor set or a missing target in
  seconds, where a reboot costs a GRUB round trip — and a walk to the machine if
  the ssh key turns out wrong. (`sdb1`'s own files carry no exec bit, because
  Akuma's ext2 ignores modes, so you cannot `chroot` into it directly.)

- **The USB disk must be in a USB 3.0 socket.** This kernel's BOT-over-xHCI
  path works at **SuperSpeed** and has never worked at High Speed. In a USB 2.0
  socket the drive enumerates fine and `READ CAPACITY` returns the right sector
  count — then the first 512-byte `READ(10)` times out, `fs: /dev/sda MBR check
  failed`, and the box silently falls back to the RAM image. Nothing in the log
  says "wrong socket". The tell is one line:

  | | good | bad |
  |---|---|---|
  | | `[xhci] port 21 USB3 connected` | `[xhci] port 3 USB2 connected` |
  | | `[xhci] port 21 enabled, speed 4` | `[xhci] port 3 enabled, speed 3` |
  | | `fs: ext2 mounted on /dev/sda1` | `fs: USB root unavailable — using the RAM image` |

  Cross-check from Ubuntu: `lsusb -t` must show the drive on the **`5000M`**
  xHCI bus, not on an `ehci-pci` bus at `480M`. A USB 2.0 *cable* into a blue
  socket looks the same as the wrong socket. Cost of learning this the hard
  way: an evening, and every physical explanation ruled out one at a time
  (`docs/archive/AKUMA_AMD64_USB_XHCI.md` § 2026-09-10).

  **The socket fixes the boot, not the device.** On SuperSpeed the root mounts
  and the suite goes green; a bulk transfer may still stall later. Until
  2026-09-12 the driver could not recover from one — `[xhci] transfer
  timeout: CBW` forever after, every read off the root failing, `sshd` unable
  to read `authorized_keys` — which is why the RAM image path exists. The
  recovery is now real (Stop Endpoint / Reset Endpoint, a Set TR Dequeue
  Pointer that is actually type 16, BOT reset, `REQUEST SENSE` retries, a
  10 s budget in real seconds); the log vocabulary for reading it is in
  `docs/archive/AKUMA_AMD64_USB_XHCI.md` § 2026-09-12, later. A `transfer
  timeout` followed by `stop ep` / `set tr dequeue` and a served command is
  the good outcome; `short transfer: device moved` or `check condition` is
  the disk saying no and worth a look.
- **A persistent root that locks you out means the mount worked.** With
  `root=/dev/sda1` really mounted, `sshd` reads
  `etc/sshd/authorized_keys` **from the partition**, not from the RAM image. A
  partition that has been sitting unused has a stale copy, so a perfectly
  healthy box answers on 2222 with `Akuma_0.1` in the banner and refuses your
  key. Run `hpbox.restage_disk(keep_keys=True)` from Ubuntu *before* the first
  boot onto a persistent root you have not staged recently. Diagnostic: if the
  key that worked on every RAM-image boot suddenly does not, do not go looking
  for a boot failure — you succeeded.
- **The fast lane cannot see a multiboot2 bug.** QEMU and Firecracker both
  enter via **PVH** (`kmain`); GRUB — the metal, and `/root/ovmf5.sh` — enters
  via **multiboot2** (`kmain_mb2`). A step added to one entry point and not the
  other is green on both fast-lane rigs and dead on the metal. Measured
  2026-09-07: `exec_runtime::init()` went into `kmain` only, and the first
  syscall folded into `akuma-syscalls-glue` panicked with
  `akuma-exec: ExecConfig not registered` on the box alone. **When a change
  touches boot order, run `ovmf5.sh` too** — it is the multiboot2 path under
  KVM, costs no reboot, and reproduced that panic in ten seconds. The durable
  fix is a shared function (`boot::early_init`, `boot::install_shared_sinks`),
  never a second copy of the step.
- **Never copy the whole tree.** Vendored submodules make it ~37 GB. Use
  `hpbox.deploy()`, which moves a commit id and a patch — bytes, not gigabytes.
- **`pkill -f <pattern>` over ssh kills your own session** when the pattern
  appears in the script you sent — it is in the argv. Use
  `for p in $(pgrep -x qemu-system-x86); do kill -9 $p; done` (comm truncates
  to 15 chars, so `-x qemu-system-x86` is the whole name).
- **The box's source tree is a snapshot, not a checkout.** It drifts. If a
  build fails on a symbol you just added, sync the crate, not just the file.
- **`cargo … | tail -3 && echo OK` always prints OK** — the pipeline's status is
  `tail`'s. Grep for `^error` instead.
- **cargo's freshness check reads mtimes**, so any transport that preserves the
  laptop's mtimes will lie to it.
  Syncing a file whose laptop mtime is *older* than the box's existing build
  artifacts leaves cargo convinced nothing changed, so it links the stale rlib.
  Measured 2026-09-06: `crates/akuma-cpu/src/lib.rs` was byte-identical on both
  sides (`md5sum` agreed) and visibly contained `pub fn invlpg`, and the build
  still failed with `cannot find function invlpg in module akuma_cpu::tlb` —
  because the *compiled* `akuma-cpu` was from before it existed. A source file
  you can `grep` for the symbol is not evidence the symbol is in the rlib.
  After any sync: `find crates amd64 -type f \( -name '*.rs' -o -name '*.toml' \)
  -exec touch {} +`.
- **The Akuma client key lives in `target/`, which is disposable.**
  `amd64/mkdisk.sh` generates `target/x86_64-unknown-none/release/amd64-ssh-test-key`
  once and stages its `.pub` into the image as `etc/sshd/authorized_keys`. So the
  key that opens a running Akuma is **whichever machine built that image** — and
  the box builds its own. A laptop `cargo clean` (or a first build on a new
  machine) silently regenerates the laptop's key and locks it out of the image on
  the box, with no symptom but `Permission denied (publickey)` from a host whose
  sshd is plainly answering. It is not a key you can re-derive: fetch the box's
  copy from `/root/akuma/target/x86_64-unknown-none/release/amd64-ssh-test-key`
  while Ubuntu is up. If Akuma is up and rejecting you, that file is unreachable
  and the only way back is a reboot into Ubuntu.
- **Firecracker's VM json can point at a tap that does not exist**, and the only
  symptom is one failed self-test: `net: the netpoll daemon is being scheduled`.
  Check `ip link show tap0` before believing a networking regression; the
  documented no-NIC baseline simply drops `network-interfaces`.

## Rigs on the box (no reboot needed)

Both run under KVM and exercise the *same* code, so most changes can be
validated without touching the metal at all:

- `/root/ovmf5.sh "<cmdline>"` — OVMF+GRUB q35, the **multiboot2 (bare-metal)**
  path. Serial to `/tmp/ovmf-serial.log`.
- `/root/qrun2.sh <log> "<cmdline>" [smp]` — microvm, the **PVH** path.
- `/root/taprun.sh <log> "<cmdline>" [smp]` — microvm on a **real tap**
  (`aktap0`, host `10.0.2.1/24`, guest `10.0.2.15`). The only way to test
  whether the kernel answers ARP/ICMP: QEMU's `-netdev user` cannot be pinged
  from the host at all. The tap has one consumer — kill the previous VM first.

What the rigs **cannot** test: the Realtek NIC (nothing emulates an RTL8168g),
and the PIT-based clock calibration on real timing.

## Boot options

```
multiboot2 /boot/akuma/akuma-amd64 init=/bin/herd netprobe
```

| token | effect |
|---|---|
| `init=<path>` | what runs after the self-tests. **`/bin/herd` since 2026-09-19** (was `/bin/sshd` direct) — herd is now the default GRUB entry's init, supervising `sshd` (restart on crash/exit) with `httpd` staged `available` but not enabled. The original reason for going direct — herd drains a service's stdout into a log file, so a supervised sshd's crash doesn't show up on the framebuffer — is still true, but it isn't a dead end: `/var/log/herd/sshd.log` sits on the same ext2 partition (`sdb1` from Ubuntu), so a crash is readable by rebooting to Ubuntu and mounting it, with no working ssh required. `INIT=/bin/sshd` still boots the old direct way for a one-off if herd itself is under suspicion |
| `skiptests` | skip the ~200-check self-test suite, go straight to `init`. Still does the `init_*` calls the suite happens to also perform. For a trusted build, cuts a chunk off every reboot |
| `netprobe` | a live NIC status line every 2 s from inside the netpoll daemon. **Off by default now — `dmesg` over ssh replaces it and it scrolled the TV** |
| `nosmp` | single core. Quietens the `[BKL] stuck: cpu N …` chatter while cornering something |
| `ip=<addr>[/<prefix>][,<gw>[,<dns>]]` | override the built-in `192.168.1.220` for one boot |
| `strace` | trace every syscall (framebuffer only) |
| `strace_err` | one `[sc!]` line per **failing** syscall: pid, x86_64 nr, decoded path arguments, errno — [`trace-failing-syscalls-amd64.md`](trace-failing-syscalls-amd64.md) |
| `strace_nr=<n,…>` | with or without `strace_err`: also print every call (successful too) of those x86_64 numbers; `readlink`/`readlinkat` show the returned target |
| `quiet` | show the boot **splash** (the glowing Akuma mark, banner, `uname`, kernel version, latest boot line) instead of the scrolling log, for any build; **on by default for a `no-tests` build**. A crash, a `halt`, or 90 s with no console shell brings the log back — [`amd64-console-shell.md`](amd64-console-shell.md) § "Quiet boot" |
| `fbverbose` | (also turns the quiet-boot splash **off**) keep kernel and service diagnostics (`[herd]`, `[BKL]`, `[PSTATS]`, `[probe]`) **on the TV** even with a console shell running. Off by default since 2026-10-01: once `herd`'s `console` service spawns, `serial::set_fb_quiet` keeps the framebuffer for the shell and its echo, and a panic or fatal exception reopens it. `dmesg` always has everything. Use this when the TV is the only way to see a hang — [`amd64-console-shell.md`](amd64-console-shell.md) |
| `serial_quiet` | keep kernel and service diagnostics **off the UART**: they still go to `dmesg`, and console traffic (a shell, its echo, program output) still reaches the serial line. A panic, a fatal exception or an allocation failure turns the UART back on before it prints. Used by the QEMU self-hosting demo (`overlays/devbox-amd64/selfhost.sh`), whose terminal is the serial port — [`../../overlays/devbox-amd64/README.md`](../../overlays/devbox-amd64/README.md) |
| `pci` + `usbroot` | **PVH/QEMU only** (`-M q35`): scan PCI, and mount `/dev/sda1` from the xHCI USB disk the way `root=/dev/sda1` does on the metal. With `-device qemu-xhci -device usb-storage -device usb-kbd` this is the only off-metal rig for the USB stack and keyboard — `scripts/utils/amd64_console_probe.py --usb` |
| `fbtrace` | PVH only: send what the framebuffer *would* show to QEMU's port-`0xE9` debug console (`FBTRACE=<file> sh amd64/run.sh`), because that machine has no framebuffer and the quiet policy is otherwise unobservable |
| `root=/dev/nvme0n1pN` | **multiboot2 only** (2026-10-06): drive the NVMe SSD (`crates/akuma-drivers-amd64/src/nvme.rs`) and mount GPT partition N as the root. Only that partition's LBA range is ever read or written, and both GPT CRCs must check. A partition without ext2 is refused before any write, and the boot falls back to the RAM image. Built for ryzen (`overlays/ryzen/`, p3); the trashcan has no NVMe |
| `wdt` / `wdt=<s>` | arm the **AMD FCH hardware watchdog** (`crates/akuma-kernel-amd64/src/watchdog.rs`, default 60 s, 10–65535): reset the machine if the BSP takes no timer interrupt for that long. Gated on the chipset (`1022:790b` rev ≥ `0x51`), so the trashcan's Intel board logs "not armed". Stopped before an orderly reset |
| `wdttest` | arm the watchdog, then wedge with interrupts off instead of starting `init`, to prove the reset fires. **Refuses** (and boots normally) if the watchdog did not arm |
| `nofb` | do not touch the framebuffer: boot headless, everything to `dmesg`. A framebuffer that cannot be used (none, not direct-colour, unmapped) now also means headless rather than a halt |
| `rtw89` | (multiboot2, after the root mount) bring ryzen's **RTL8852CE** up to running firmware and shut it down again — wifi stage W1; `[rtw]` lines say how far it got — [`../reference/subsystems/wifi.md`](../reference/subsystems/wifi.md) |
| `wifisim` | register the **simulated wifi radio** behind `/dev/wifi0` (PVH and multiboot2), for testing the `wifi` tool without hardware — [`../reference/subsystems/wifi.md`](../reference/subsystems/wifi.md) |
| `powersim` | serve a **simulated battery** at `/proc/power` (a 120 s discharge/charge cycle in real EC bytes), for testing the battery path where there is no battery — QEMU, the trashcan — [`../archive/AKUMA_ACPI_POWER.md`](../archive/AKUMA_ACPI_POWER.md) |
| `ecram=0x<pa>` | read the battery from an EC memory window the AML scan did not find (or to investigate a machine); same layout, `valid=0` if it is not an EC — same doc |
| `idlesleep` / `idlesleep=<ticks>` | let an idle core take **one one-shot of up to 100 ticks (1 s)** instead of waking every periodic tick, ramping with consecutive quiet laps and floored by the first busy wake; every skipped tick is credited back to the kernel clock (`[IDLESTAT] shot_ticks_credited=`). **Off by default** — the metal A/B in `proposals/RYZEN_POWERSAVE_DEMON.md` decides the default. Sub-tick futex deadlines still wake exactly (`lapic::arm_deadline` wins over the long shot, always) |
| `idlemwait` | idle with `sti; mwait; cli` instead of `sti; hlt; cli` (CPUID-gated, hints pinned to 0). An experiment arm for the same A/B — both are C1-class on Zen until measured otherwise |

`root=/dev/sda1` needs the drive in a **USB 3.0** socket — see the first rule in
"Rules that cost time to learn". Without that it silently boots the RAM image
instead, and every later "why is my file not there" is downstream of it.

Read the kernel log over ssh: `ssh akuma "dmesg"` (a 64 KiB ring in `serial.rs`,
served by `syslog(2)`). The `mem: heap …/… KiB, pmm … MiB free` line every 10 s
is in there, not on the TV. **Pipe on the laptop, not the guest** — `cmd | cmd`
still fails on the box — so `ssh akuma "dmesg" | grep mem:`.

Until 2026-09-06 this **silently returned only the last 4 KiB**: `sys_syslog`
clamped every read to its staging buffer while `SIZE_BUFFER` advertised the full
ring, so `dmesg` asked for 64 KiB, got 4 KiB, and reported no short read. Fifteen
sixteenths of every boot was unreachable, and the `[rtl]` stall dumps push a lot
of bytes — a whole xHCI bring-up trace fitted inside what had already been lost.
If a diagnostic you know was printed is missing from `dmesg`, check you are
running a kernel newer than that before believing the kernel never printed it.

**Boot output is what fills the ring.** 64 KiB is roughly one boot; a long-running
box with a stalling NIC overwrites the boot in minutes. Read `dmesg` early, or
`ssh akuma "dmesg" > boot.log` on the laptop before poking at anything.

There is **exactly one** Akuma GRUB entry (`/etc/grub.d/45_akuma`), on purpose:
with three of them, a `grub-reboot` armed for one booted another, and the
`next_entry` was set *and* consumed. One entry means a one-shot resolves to it
or to Ubuntu, and the screen says which.

## Reading the probe

```
[probe] t=14s ticks=1484(cal) link=up/1000M/full ip=192.168.1.123/24 dhcp=leased
[probe]   rx=19 tx=4 drop=0 isr=0x4085 dry=0 kicks=1 polls=8 posted=0 rxfail=0 irq=0 laps=2837558
```

- `(cal)` vs `(GUESS)` — whether the LAPIC was calibrated against the PIT. A
  `GUESS` clock is ~6x fast and every network timeout is scaled by it.
- `ticks` frozen while `laps` climbs = the clock stopped; `laps` frozen = the
  scheduler stopped running netpoll; neither = the kernel died. Those three are
  indistinguishable without both numbers.
- `rx` stuck at exactly **16** is the known receive stall (16 = `RING_LEN`).
- `kicks=N` climbing means the machine is reachable **despite** that bug.

**Do not use `busybox ifconfig` to answer a network question here.** Its packet
counters come from `/proc/net/dev`, which this kernel fills with literal zeros —
it reads identically on a dead NIC and a busy one.

## The userspace probes — and why they are the ones to reach for

`userspace/probes/forktest/c_stress/` holds ~40 small static C probes that have been
**calibrated against real Linux**: each one's header says what a correct kernel
prints, and most carry a `docker run --platform linux/arm64 … alpine /<probe>`
line so the same binary can be run on Linux and on Akuma and the two answers
compared. That is what makes them worth more than anything written fresh for a
bug — they encode what "correct" is, they were each written because something
here was silently wrong, and their verdicts are already known-good on two
kernels.

**They are architecture-neutral C.** Not one contains an `asm` block, a page-size
constant or a syscall number, so the only aarch64-specific thing about them was
the compiler name in the runner. Build them for this target with
`x86_64-linux-musl-gcc`; `scripts/mem_suite.py --arch x86_64` does it for you and
writes the binaries to `c_stress/x86_64/` (per-architecture subdirectories, so
the two arches cannot silently run each other's build).

Two transports, because this box has two rigs and they differ in what the guest
can reach:

```bash
# ssh transport — the QEMU guest, and the aarch64 devbox
SMP=1 SSH_PORT=2244 INIT=/bin/sshd sh amd64/run.sh &
python3 scripts/mem_suite.py --port 2244 --arch x86_64 \
    -i target/x86_64-unknown-none/release/amd64-ssh-test-key

# console transport — QEMU **and** the box's Firecracker, in parallel
python3 scripts/utils/amd64_mem_trials.py
python3 scripts/utils/amd64_mem_trials.py --smp 4 --only mmap_stress,cowstale
```

`hpbox.firecracker` boots with `"network-interfaces": []`, so **there is nothing
to ssh to on that arm** — the probes ride in on the disk image (`debugfs` writes
them to `/probes/`) and report on the serial console.
`scripts/utils/amd64_mem_trials.py` does that on both machines at once and
imports `mem_suite.verdict` rather than re-deriving it, so "did this probe pass"
has one definition across both transports. In particular a **silent probe is
never a pass** — that rule was learned the hard way and a second copy of it is a
second place to get it wrong.

### The SMP=4 `-j4` build wedge — the cheap repro

**Status (2026-10-23): historical.** This wedge was root-caused and fixed (a group-fatal kill that could not reach a leader parked in an untimed `FUTEX_WAIT`, 2026-09-18; the rest of the `-j4` family is closed in [`AMD64_J4_BUILD_CRASH_HUNT.md`](../archive/AMD64_J4_BUILD_CRASH_HUNT.md)); `kbuild -j 4` has been stable for weeks. The harness below remains the regression gate: a cell that WEDGEs again is news.

The wedge that blocks a fast in-guest build reproduces on **one crate**, not
on the 95-crate build it was found with, and it is deterministic:

```bash
scripts/benchmarks/amd64_fc_build_matrix.py                 # 1x1, 1x4, 4x1, 4x4
scripts/benchmarks/amd64_fc_build_matrix.py --cells 4x4     # just the bad cell
```

Measured 2026-09-18 (`AKUMA_AMD64_SELFHOST_BUILD_SLOWNESS.md` §12): `zerocopy`
builds fine at **vcpu=1 `-j4`** and at **vcpu=4 `-j1`**, and wedges at
**vcpu=4 `-j4`**. Several processes and several cores are each necessary and
neither is sufficient, so any probe living in a single process — which is all
of `mtstress` below — cannot reach it.

At the wedge, `ps` in the guest shows `cargo` with CPU time and every `rustc`
and every one of their threads at **0:00**: created, never scheduled. Do not
go looking for a `[BKL] stuck` storm; there is not one, and its absence is
what tells this apart from the ssh/apk wedge in the table above.

The harness reports a cell that does not finish as **WEDGE**, never as a slow
pass, and collects the evidence on the spot from a second connection: the
host-side vCPU busy fraction (~7 %, i.e. nothing is running rather than
something spinning), the guest's `ps`, the console tail and a grep of `dmesg`
for the switch/BKL/trampoline tripwires.

### `mtstress` — the multi-threaded probe

```bash
scripts/benchmarks/amd64_mtstress_run.py                 # linux, then vcpu 1 and 4
scripts/benchmarks/amd64_mtstress_run.py --modes p       # corruption arm alone
```

One process, many threads, one address space: pointer integrity (self-pointers,
reported as ASCII as well as hex, because the bare-metal `cr2` *was* text),
shootdown churn, thread-pool churn, a heartbeat watchdog, and a fault-kill
reaping arm. It runs the same static musl binary **on the box's Ubuntu first**
and refuses to report on Akuma if that arm does not pass — which caught its own
startup race on the first run, in exactly the shape of the bug being hunted.

As of 2026-09-18 it passes on Linux and on Akuma at vcpu=1 and vcpu=4. It is a
regression gate and an eliminator, not a reproducer.

### The PMM forensics build

```bash
cargo build -p akuma --target x86_64-unknown-none --release \
      --features pmm-forensics
```

Turns on `[PMM-UAF]` (quarantine: every freed frame poisoned, parked and
verified on the way out), `[PMM-PREMATURE]` and `[PMM-RESURRECT]`, plus the
CoW ledger that lets those reports name a culprit. This is the instrument that
cracked the analogous AArch64 `-j4` corruption (`SELFHOST_ZERO_PAGE_HUNT.md`
§8). Off by default because every free now poisons a page and parks it.

The boot log says `pmm: forensics ON (...)`, which is how a run proves which
kernel it was — worth checking, because the default and forensics builds write
the **same** binary path and cargo will not relink when you switch back if the
other feature set's artifact is still fresh.

### The ring-3 workload check

The boot suite runs under `BypassValidationGuard` on init's own task, so it
cannot prove a user-facing path. Every process-model change here has been signed
off with a second step — log in over ssh many times, run something that forks
and execs, read `free` either side — and that step is a program now:

```bash
python3 scripts/utils/amd64_ring3_check.py            # 40 sessions, SMP=1
python3 scripts/utils/amd64_ring3_check.py --smp 4    # the known-racy arm
python3 scripts/utils/amd64_ring3_check.py --keep     # leave the VM up to poke at
```

It runs `( ls /bin >/dev/null; ls /bin >/dev/null ); echo r$$` per session — the
subshell with **two** execs, i.e. a grandchild, which is the shape that used to
wedge this kernel — reads `free` and `ps | wc -l` either side, and finishes with
`/probes/grandfork`. Run it against a **known-good** tree once as well as your
own: a harness that has only ever seen the tree it was written for is not yet
evidence (`docs/archive/AKUMA_AMD64_STEP5B_SLICE4_PROCS.md`).

### The `^C`-over-ssh check

```bash
python3 scripts/utils/amd64_ctrlc_probe.py --port 2224                 # local QEMU
python3 scripts/utils/amd64_ctrlc_probe.py --host 192.168.1.123 --port 2222 -n 3
```

Whether a signal actually reaches a foreground job, timed rather than eyeballed:
`echo GO; sleep 30; echo NOTREACHED`, `0x03` after three seconds, then
`echo BACK` — which cannot be echoed until the shell is back in control. Expect
**~3.3 s**; a reading near the sleep duration means the job was never
interrupted. It drives a real `pty.fork()` because `ssh -tt`'s `pty-req` is what
sets `SPAWN_FLAG_PTY`, and without that the session has no terminal-backed
channel and the kernel's ISIG branch is unreachable.

**Always `-n 3`, never `-n 1`, and that is not belt-and-braces.** Each trial is
its own ssh session, and the bug this check exists for
(`AKUMA_AMD64_SELFHOST_BUILD_SLOWNESS.md` §16) made the **first session of a
boot pass and every later one fail** — sessions shared one `TerminalState` and
the first one left it in raw mode. A single trial after a reboot is the one
arrangement that cannot see it.

Two job shapes, and they fail differently: `--job sleep` (the default) is one
long park, `--job tail` is a `tail -f` poll loop. A third verdict, `NO-JOB`,
means the foreground command exited on its own and the trial scored nothing —
which is what happens when the file `tail` follows is absent, and what the probe
used to report as `KILLED`.

**Believe the metal, not QEMU, for anything timed in guest seconds.** This
target's `uptime_us` is `lapic::ticks() * 10_000`, and under TCG that counter
runs about **six times wall-clock** — measured 2026-09-11, guest `sleep 10`
returned in 1.69 s against 10.49 s on the box. A wall-clock threshold on an
emulated guest is comparing two clocks, and that is exactly how an
uninterruptible `nanosleep` passed this check for a day
(`docs/archive/AKUMA_AMD64_STALE_FALSE_HOOKS.md` §5).

### Timing anything from ring 3 does not work here

`userspace/probes/memprobe/c/`'s two instruments build and run on this target and
**measure nothing**: every arm is timed with `clock_gettime`, and this kernel's
clock has 10 ms granularity all the way down (`net::uptime_us` is
`lapic::ticks() * 10_000`). A 1000-iteration `mmap` control reads exactly one
tick; every 512-fault bracket reads zero.
`scripts/benchmarks/amd64_fault_cost.py` will show you that in one command, and
is the thing to re-run if the clock ever gets finer. Until then, time it from
the kernel with the TSC — `usermode::identity_cost_test` is the worked example.

### Reading a result on this target

The probes assume a Linux-complete guest, so several fail here for reasons that
have nothing to do with what they test. `amd64_mem_trials.py` carries that list
as `EXPECTED_FAIL` with a diagnosed reason for each, and reports a probe that
starts *passing* as a surprise rather than silently accepting it — an entry that
goes green means the gap it names has been closed and the entry should go.

As of 2026-09-07, after the six memory gaps were closed
(`docs/archive/AKUMA_AMD64_MEMORY_CLOSEOUT.md`) — **8/10, and 8 is the ceiling**:

| probe | verdict | why |
|---|---|---|
| `mmap_stress` | **PASS** | |
| `madvshared` | **PASS** | and no longer by *skipping* — `MADV_DONTNEED` is real, so all three sub-tests now run |
| `shmanon` | **PASS** | `MAP_SHARED\|MAP_ANONYMOUS` survives `fork` as one object |
| `cowstale` | **PASS** | |
| `mmapsum` | **PASS** | needed `pread64` **and** file-backed `mmap`; all four digests agree |
| `mmap_file` | **PASS** | `MAP_PRIVATE` file mappings are served from the file's bytes |
| `mremapmove` | **PASS** | `mremap` moves pages rather than copying them, so the sparse phase passes too |
| `smapsdirty` | **PASS** (2 DIVERGE) | one fewer divergence than aarch64 — `/proc/self/{maps,statm}` are served here |
| `mprotectlb` | known | needs a `SIGSEGV` handler; no signal delivery on this target |
| `eager_mprotect_probe` | known | a killed child exits `128+SIGSEGV` instead of reporting a *signalled* status, so its `WIFSIGNALED` check never fires |

The last two are worth reading twice, because both look like memory bugs and
neither is. `mprotect` **does** work here — verified directly:
`mmap` RW, touch, `mprotect(PROT_READ)`, write ⇒ the process dies with 139. What
those two probes actually need is *signals*, which is trunk A2. They are the only
two entries left in `amd64_mem_trials.py`'s `EXPECTED_FAIL`.

Still refused on this target, and stated so rather than served wrong: a
**writable `MAP_SHARED` file mapping** (`ENOSYS` — it needs a page cache, and a
private copy would accept the write and silently drop it) and
`/proc/<pid>/smaps` (absent on purpose: serving it badly makes `redis` report a
CoW corruption bug and exit, where absent makes it skip the check).

### Two port traps in this section's own commands

- **`scripts/utils/amd64_trials.py` forwards ssh on 2244**, the same port the
  `mem_suite` recipe above uses. Start a probe VM by hand on 2244 and the trials
  harness cannot bind: it reports `NO TALLY — the boot produced no self-test
  line` in about 6 seconds, which reads exactly like a kernel that died before
  printing anything. Use a different port for hand-run VMs (2255 works), and note
  the harness `pkill`s the forward on exit — so it will also kill a VM you left
  sitting on 2244.
- **`scripts/vm_ready.py` cannot reach this guest.** It takes no identity
  argument and the amd64 image authorises exactly one key, so `vm_ready.py 2244`
  never returns here however healthy the guest is. Poll with an
  `ssh -i target/x86_64-unknown-none/release/amd64-ssh-test-key … "echo ok"`
  loop instead.

### Two gaps in the guest shell that will bite any harness

Found while porting the suite, and neither is a memory bug:

- **`2>&1` fails.** Any command carrying it answers `/bin/sh: 1: Bad file
  descriptor` and returns 1, so a harness that appends it — as `mem_suite.py`
  used to — gets zero probes run and ten identical failures. The redirect was
  redundant anyway (both streams reach the same place); it is gone.
- **busybox here has no `base64` applet**, and the failure is silent in the worst
  way: `base64 -d > /tmp/x` leaves a **zero-byte** file, because the shell
  creates the redirect target before discovering the command does not exist.
  Every probe then "runs" and prints nothing. `mem_suite.push` probes for the
  applet once and sends raw bytes when it is missing — safe on both, since ssh
  with no `-t` allocates no pty and the channel is 8-bit clean.

There is also no `/dev` at all on this target, so `dd if=/dev/zero` cannot be
used to stage a test file; `mem_suite.stage` writes the bytes over the ssh
channel instead.

## Known-broken, so you do not rediscover them

| symptom | cause |
|---|---|
| `date` says 1970 → `apk`: *server certificate not trusted* | was: no wall clock. **Fixed** — `clock::sync_tick` keeps retrying SNTP until the clock sets itself. If `date` is still 1970, `ssh akuma "dmesg" \| grep clock:` for the reason |
| `cmd \| cmd`: *can't create pipe* | was: fds 0/1/2 were handled by number below `fd.rs`'s table (`FIRST_FILE_FD = 3`), so `dup2` onto them had nowhere to land — and `pipe`/`pipe2`/`dup2`/`dup3` were not dispatched at all. **Fixed 2026-09-06.** A bound 0/1/2 in the process's own descriptor row now wins over the by-number console default. Verified on the metal: a 20-stage pipeline runs |
| `ls`/`apk`: *Out of memory* | was: 64 MiB fixed heap, exhausted by `apk`'s file caches. **Raised to 512 MiB.** `ps`/`top` still need a real procfs; `free` works (`/proc/meminfo` is synthesised) |
| `wget https://` : *socketpair* | busybox shells out to `ssl_client`. Use `/bin/hget` instead — TLS in-process |
| `nslookup`: *Bad file descriptor* | `write()` on a connected UDP socket. **Do not read the old "DNS itself works" note here as reassurance** — on 2026-09-18 the reverse held: `nslookup` resolved perfectly while `curl` and `git` could not resolve at all, because they use **c-ares**, which `connect()`s its UDP socket where busybox and musl do not. Three resolvers, three syscall sequences; a pass from one says nothing about the others. Fixed (`send` on connected UDP answered `EBADF`; `getsockname`/`getpeername` answered `ENOSYS`) — [`../archive/AKUMA_AMD64_DNS_CONNECTED_UDP.md`](../archive/AKUMA_AMD64_DNS_CONNECTED_UDP.md) |
| pings to `192.168.1.220` time out | `.220` is only the **pre-DHCP fallback**; a lease overrides it. The probe line says the real address |
| every Akuma boot crashes before sshd — even a known-good kernel — after a driver touched a bus-master device | a device left **running with DMA active** (an xHCI/AHCI controller whose bring-up faulted mid-way) keeps scribbling on RAM across a warm `reboot`; UEFI does not fully re-init it. **Fix: full power cycle** (hold the power button ~5 s, or pull the plug). A PCI driver here must (a) mask legacy INTx (`pci::enable_full(.., mask_intx=true)`) — an unmasked INTx lands on an unhandled IDT vector — and (b) `HCRST` / halt the controller on **every** bring-up error path. Since 2026-09-06 the kernel also defends itself: `xhci::quiesce_all` clears `BUS_MASTER` on every boot right after the PCI scan, and `xhci::shutdown` runs before the machine reset. Neither can save the boot whose image was *already* corrupted during load, so the power cycle stays the recovery |
| the box wedges under ssh/apk bursts at SMP=4 — `[BKL] stuck` storm, then `[TLB] stuck: N peer(s) unacked`, then dead to ssh | not a lock bug: a ring-0 page fault inside `akuma_threading_x86_switch_context` kills one core, `fatal()` halts it, and the dead core never acknowledges the next TLB shootdown — the munmap sender then spins forever holding the BKL. `sshd: failed to spawn '/bin/sh'` (exec failing off a degraded transport) is the late-stage signature. Reproduced in QEMU (`SMP=4` + ring-3 churn); `fatal()` now dumps a 64-word stack for symbolization, and the metal's dump stays on the screen to photograph. **See `docs/archive/AKUMA_AMD64_SSH_WEDGE_CONTEXT_SWITCH_PF.md`** |
| `[TLB] stuck … missing=0x…` where the missing core is not a `[BKL] stuck` waiter, sender holds the BKL (`owner=` is aff0+1) | a peer spinning IRQ-masked on a process's address-space lock that the `munmap` sender holds (fork's BKL-free share pass). Fixed 2026-10-01 (`masked_spin_assist` in `ProcAddressSpace::lock`; `wait_for_acks` services its own mailbox), unverified on metal. If it recurs, photograph the top of the screen for a fatal dump first. **See `docs/archive/AMD64_TLB_STUCK_AS_LOCK.md`** |
| the whole machine dies mid-build — no ping, no ssh, and the last thing on the framebuffer is a truncated `[SWIT` | `[SWITCH FREED-CR3]`: a task slot's `space_root` named a page-table root the PMM already had back, and the switch installed it. **ROOT-CAUSED and FIXED 2026-09-18.** The free gate's saved-context arm was dead on this target — the x86 probe was registered into `akuma-threading` but `akuma-mmu` asks through a `SchedHooks` table that only `akuma_exec::init` registers, and **amd64 never calls it**, so the arm degraded to `None` on both the free and the drain path. Fixed by registering the table in `sched::register_hooks`. The tripwire is now survivable too: one `StackWriter` + a single flush, and the slot is demoted to the kernel root instead of the `mov cr3` that triple-faulted the box, so the next occurrence is readable over ssh rather than on a camera. Tell, if it comes back: a non-zero `debug: no switch installed a freed page-table root` in the boot tally. [`../archive/AKUMA_AMD64_SWITCH_FREED_CR3_UAF.md`](../archive/AKUMA_AMD64_SWITCH_FREED_CR3_UAF.md) |
| `tail -f <file>` ignores `^C` — the session is stuck until you kill it from another shell | **ROOT-CAUSED and FIXED 2026-09-18.** Not `tail`'s follow loop, and not signal delivery (`kill -INT` on a parked `sleep 60` kills it in 1.2 s). Every `sys_spawn` child was handed the **console's shared `TerminalState`** instead of a fresh one, because `register_exec_process` decided "is this the serial console?" from fd 0 alone and spawned children now carry `SharedFdTable::with_stdio()` (fd 0 = `Stdin`, the console's own spelling). `busybox`'s line editor goes raw per prompt and restores the flags it read **at startup**, so session 1 left the shared cell raw and session 2 adopted raw as its baseline — `ISIG` gone for the rest of the boot. That is also why the "`^C`-over-ssh check" above passed: it is run **once**, in the first session after a reboot. Fixed by `console_attached = channel.is_none() && …`; pinned by `session_terminal_is_private_test` in the boot suite. Tell, if it ever comes back: `[ISIG-MISS]` on the console with **no** `[ISIG]` line. `kbuild -w` is no longer needed for this reason (it is still the better way to watch a long build). [`../archive/AKUMA_AMD64_SELFHOST_BUILD_SLOWNESS.md`](../archive/AKUMA_AMD64_SELFHOST_BUILD_SLOWNESS.md) §16 |
| **OPEN (2026-09-18):** an interactive `ssh` session needs **one extra event to register the previous one** — you press Enter, nothing happens; the next keystroke makes the Enter take effect | Not root-caused. Observed on the metal at SMP=4 during a self-host build, so load is a suspected but unconfirmed factor. The input is not lost — it arrives one event late — and **two mechanisms produce exactly that symptom; do not assume either**. (a) *Lost wakeup*: the byte is queued but the reader is not woken by it, so it runs on the next event (the delayed-first-byte / unarmed-edge family in `docs/archive/`). (b) *Short drain*: the reader **is** woken and does read, but consumes less than is available and leaves a residue, so the pipeline sits permanently one event behind (the shape `sshd`'s aarch64 drain bug had). (c) *Contention, and no input bug at all*: it was seen while four cores were in a `[BKL] stuck` storm, and a reader simply scheduled late looks identical from a terminal. **Test (c) first — it is the only one that can make this a non-issue**, and the other two are only worth instrumenting if the symptom survives on an idle box. If it does, the cheap discriminator between (a) and (b) is to **paste several characters at once**: all landing together but one event late means the pipeline is one behind — a drain/latch problem; arriving one per subsequent keystroke means the reader consumes one unit per wake. Note this is a *different* fault from the `^C`/`ISIG` bug two rows up, which was fixed 2026-09-18 and was about `TerminalState` sharing, not readiness; do not assume that fix regressed. Cheapest next probes, in order: (1) does it reproduce on an **idle** box, which separates load from the mechanism; (2) does it reproduce under the **local QEMU / `qrun2.sh`** rigs, which costs no reboot; (3) `scripts/utils/amd64_ctrlc_probe.py --job tail`, whose poll-loop job shape is the one that exercises repeated readiness edges rather than one long park. Instrument where the wake is armed for the session channel's input side before reading anything else |
| a "disarmed" GRUB entry still drove the USB controller | until 2026-09-06 the xHCI self-test was gated only on the controller being *present*, so dropping `root=/dev/sda1` stopped the kernel mounting the disk but not bringing the controller up. There was no way to boot that kernel without driving it. **Fixed** — the bring-up now needs `usb` or `root=/dev/sda1` on the command line, and says so in the verdict when it skips |

## The spare disk (persistence — USB/xHCI, working)

`/dev/sda` is a spare 1 TB drive (Seagate ST1000LM035) in a **USB-to-SATA
enclosure** (ASMedia `174c:55aa`). The drive cannot move to SATA (screwed into a
caddy that will not open), so persistence is over USB. `sda1` (LBA 2048, 64 GiB)
is **ext2, label `AKUMA`** — formatted from Ubuntu 2026-09-06. Keep the enclosure
**off the USB hub** — straight into a rear port it does 134 MB/s and enumerates on
xHCI; behind the hub sustained writes drop it off the bus.

Driver: `akuma-xhci` + `akuma-usb-storage` (pure, host-tested) + `crates/akuma-drivers-amd64/src/xhci.rs`
(MMIO/DMA). Two command-line tokens, and the difference matters on a machine
that crash-loops when this goes wrong:

| token | effect |
|---|---|
| `usb` | bring the controller up and run the self-test (READ CAPACITY, the MBR, the `sda1` superblock, a `WRITE(10)` round trip into `sda2`). Root stays the RAM image, so sshd comes up either way and you can read `dmesg`. **Start here** |
| `root=/dev/sda1` | the above, plus mount `sda1` as the persistent root. Falls back to the RAM image on any probe failure |

Neither token: the controller is not touched at all.

Full plan: `docs/archive/AKUMA_SELF_HEALING_PORT.md` § "A proper disk".

### Iterating the USB driver

**Do not iterate this driver on the metal.** A wrong bring-up costs a cold
reboot and a power cycle, and the failure it produces — a box that restarts
before printing anything — carries no information. Use the QEMU rig:

```sh
amd64/run-xhci.sh                 # q35 + qemu-xhci + usb-storage, log in target/
EXTRA=skiptests amd64/run-xhci.sh # straight to init
```

It builds its own fixture (`amd64/mkusbdisk.py`: MBR, ext2 `sda1` at LBA 2048,
scratch `sda2` at LBA 134217728, sparse so 64 GiB costs ~256 MiB), so all four
disk checks are live rather than skipped. It found the bug that had survived a
whole session of metal reboots — a Configure Endpoint command that also claimed
EP0, which the controller answers with `TRB Error` — on its first run.

**Its blind spot is now pinned**: the failure/recovery path. `qemu-xhci`'s
usb-storage never stalls, so nothing down there is exercised — which is how
`ep_state`'s `(dw0 >> 2) & 0x7` decode (RUNNING read as Disabled, `halted`
unreachable, Reset Endpoint never once executing on the metal) survived a
week, and how a Set TR Dequeue Pointer encoded as TRB type 15 (Stop
Endpoint) survived from the first commit. That path is covered where it can
be: `cargo test -p akuma-xhci` runs `device::drive_command`'s sweep (19,683
scripted behaviors, termination + legality), the differential that
reproduces the misread wedge, and `trb_type_table_is_the_specs`, which pins
the TRB types as **literals** — a builder test that compares against the
crate's own constant is true for any value. Run it before every metal boot
of a recovery change. Full account:
`docs/archive/AKUMA_AMD64_USB_XHCI.md` § 2026-09-12 and § 2026-09-12, later.

**A byte-exact readback over ssh is impossible on this target**: the session
channel turns LF into CRLF on output (measured 2026-09-12: 25 165 824 bytes
on disk, 25 264 169 over `ssh akuma cat`, one extra byte per 256). Verify
disk contents with `/bin/busybox md5sum` *on the box*, never by hashing what
`cat` sends you.

What it models is a *correct* controller, so it catches every way the driver is
wrong about the spec and none of the ways a particular controller is wrong about
it. Past that, in increasing fidelity and all runnable on the box under KVM
without touching the metal's own boot:

| rig | what it adds | contained by |
|---|---|---|
| `-device qemu-xhci -device usb-storage,drive=/dev/sdb` | the **real partition table and filesystem** | the VM |
| `-device usb-host,vendorid=0x174c,productid=0x55aa` on `qemu-xhci` | the **real ASMedia enclosure** — its descriptors, stalls and quirks | the VM |
| `-device vfio-pci,host=00:14.0` | the **real Intel controller**, including the BIOS/SMM handoff | the IOMMU — which is strictly *more* protection than the metal has |

The last one needs VT-d on and the controller unbound from `xhci_hcd`, and is
the only rig that can reproduce a handoff or controller-quirk bug. It is also
the only one where a runaway DMA is caught rather than landing in RAM.

### Status on the metal (2026-09-06) — working

Bring-up **passes** on the real Intel controller: `209 passed, 0 failed`, and
with `root=/dev/sda1` the boot says `fs: ext2 mounted on sda1`. Persistence is
verified in both directions across a reboot — a file Ubuntu writes to
`/dev/sdb1` is read by Akuma, and a file Akuma writes is on the physical
partition when Ubuntu mounts it.

What had been wrong was the **port scan**, not the transport. `find_and_reset_port`
took the first connected port and stopped: on this box that is USB 2.0 port 8,
sitting in Polling with nothing usable on it, while the disk was on port 20,
connected and already enabled. It then tried to rescue port 8 with a **warm**
reset, a SuperSpeed-only bit that a USB 2.0 port ignores — hence a one-second
timeout and `port reset timeout` as the only symptom. Full account:
`docs/archive/AKUMA_AMD64_USB_XHCI.md`, last section.

Two userspace gaps stand between a persistent root and a comfortable one, and
**neither is a disk problem** — both fail the same way on the RAM image:

- ~~`echo x > file` returns ENOSYS and leaves a zero-length file.~~ **Fixed
  2026-09-06** with `dup2` — same fix as the `cmd | cmd` row above. `>>` was
  fixed with it and needed a second change: `open_flags` read neither
  `O_APPEND` nor `O_TRUNC`, so every `O_CREAT` open started from an empty
  buffer and `>>` silently behaved as `>`. That was unreachable while nothing
  could redirect, and a data-losing bug the moment something could.
- `mkdir` is ENOSYS — the syscall is not implemented. **Still open**, and now
  the most visible gap: `mkdirat` (258) *is* dispatched and works, so this is
  busybox calling the legacy `mkdir` (83), which is not in the table.

### Reading a bring-up that died

The verdict repeats every failed check by name under the tally (`FAILED: <name>`,
up to 16). That exists because this console has no scrollback: a suite of 200
checks scrolls the two that failed off the top long before the verdict appears,
and the tally alone says how many things are wrong and nothing about which.

`init` announces each step *before* it runs it (`[xhci] .. <step>`), because
several of them can take the machine down in a way that reaches no exception
handler: a config-space write can reset the box, the BIOS handoff can enter SMM,
and a wrong DMA address makes the controller scribble on the page tables. **The
last line printed is the diagnosis.** It also prints the physical address of
every DMA structure — all must be non-zero and below 4 GiB, and a value around
550 GiB means `virt_to_phys` translated a `.bss` static through the physmap
window instead of the kernel-image window.

A process stuck in `D` state on the enclosure cannot be killed — reboot the box.

## Background

`docs/archive/AKUMA_AMD64_ON_HP_500_502NJ.md` — the whole bring-up, including
the three wrong diagnoses of the receive stall and what finally settled it.
