#!/bin/bash
# QEMU runner for `cargo run`. Accepts the kernel ELF path as $1.
#
# Env vars:
#   MEMORY    - RAM size, default 256M (e.g. MEMORY=512M cargo run --release)
#   GDB       - if set, exposes a gdbstub on :$GDB_PORT (-s)
#   GDB_WAIT  - if set, also halts the CPU at reset until gdb attaches (-S).
#               Implies GDB.
#   GDB_PORT  - gdbstub TCP port. Default: 1234 + INSTANCE.
#   INSTANCE  - integer 0..98. Shifts every host-side port so multiple
#               QEMUs can run in parallel for hang-hunting:
#                 ssh   2222 + 100*INSTANCE
#                 http  8080 + 100*INSTANCE
#                 tel   2323 + 100*INSTANCE
#                 :44   44   + 100*INSTANCE   (skipped if would collide w/ low port)
#                 :4444 4444 + 100*INSTANCE
#                 gdb   1234 + INSTANCE
#               Defaults to 0 (legacy ports unchanged). With INSTANCE>0 the
#               disk is auto-snapshotted (writes discarded) to avoid the
#               concurrent-mount corruption that two raw mounts would cause.
#   SNAPSHOT  - "1" forces snapshot=on regardless of INSTANCE.
#               "0" forces it off (DANGEROUS with parallel runs).
#   DISK      - path to disk image. Default: ./disk.img.
#   SOUND     - virtio-sound output backend on virtio-mmio-bus.3:
#                 none      (default) no audio device
#                 coreaudio audible playback on the host (macOS)
#                 wav       dump guest audio to a WAV file (CI/headless-gradeable)
#               SOUND_WAV  - output path for SOUND=wav. Default: ./qemu_audio.wav.
#
# Parallel hunt example (build once, then launch N boots in parallel —
# don't call `cargo run` N times, it would serialize on the build lock):
#   cargo build --release
#   ELF=target/aarch64-unknown-none/release/akuma
#   for i in 0 1 2 3; do
#     INSTANCE=$i GDB=1 scripts/cargo_runner.sh "$ELF" \
#       2>&1 | tee logs/daif/hunt-$i.log &
#   done; wait
#
# Attach with:
#   aarch64-elf-gdb target/aarch64-unknown-none/release/akuma \
#     -ex "target remote :$((1234 + INSTANCE))"
set -e

MEMORY="${MEMORY:-256M}"
INSTANCE="${INSTANCE:-0}"
# Number of CPUs QEMU exposes (-smp N). Default 1 so ordinary `cargo run`/`run
# --release` stays single-CPU; the multikernel build sets SMP=2+ (scripts/run_smp.sh)
# to wake secondaries via PSCI CPU_ON. With a single-core kernel, extra CPUs simply
# stay PSCI-powered-off and idle — harmless — so the gate is convention, not safety.
SMP="${SMP:-1}"
ELF="$1"
BIN="${ELF}.bin"

if ! [[ "$SMP" =~ ^[0-9]+$ ]] || [ "$SMP" -lt 1 ]; then
  echo "[cargo_runner] SMP must be a positive integer (got '$SMP')" >&2
  exit 1
fi

if ! [[ "$INSTANCE" =~ ^[0-9]+$ ]] || [ "$INSTANCE" -gt 98 ]; then
  echo "[cargo_runner] INSTANCE must be an integer 0..98 (got '$INSTANCE')" >&2
  exit 1
fi

PORT_SHIFT=$((100 * INSTANCE))
SSH_PORT=$((2222 + PORT_SHIFT))
HTTP_PORT=$((8080 + PORT_SHIFT))
MODEL_PORT=$((21434 + PORT_SHIFT))
TEL_PORT=$((2323 + PORT_SHIFT))
P44_PORT=$((44 + PORT_SHIFT))
P4444_PORT=$((4444 + PORT_SHIFT))
GDB_PORT="${GDB_PORT:-$((1234 + INSTANCE))}"

# Convert ELF to flat binary, and enforce the size ceiling.
#
# ALWAYS regenerate. This used to be guarded by `[ "$ELF" -nt "$BIN" ]`, which is
# unsound: cargo *uplifts* a cached artifact into target/ when you switch back to a
# previously-built feature set, and the uplifted ELF can carry an mtime OLDER than the
# .bin left behind by the feature set you built in between. The guard then skipped
# objcopy and QEMU booted the OTHER feature set's kernel — silently, with a "Finished
# in 0.1s" cargo line that looks like a normal cache hit.
#
# That breaks exactly the workflow this repo relies on most: a same-source A/B that
# alternates feature sets (e.g. `--features …,bkl-profile` vs without, or any
# measurement build). Observed 2026-07-31: a `devbox-smoltcp` boot whose ELF had the
# in-kernel SSH server compiled OUT still printed "[Main] Spawning built-in SSH server
# thread" and served the in-kernel banner, because the .bin was from a plain
# `smp-shared` build minutes earlier.
#
# scripts/link_kernel.sh (the `-C linker=` wrapper) now also writes this .bin at link
# time, so a plain `cargo build` leaves a current one. That does NOT make the
# regeneration here redundant: on an uplift-from-cache there is no link, so the wrapper
# does not run. objcopy on a 4 MB image is ~50 ms, so unconditional regeneration costs
# nothing and is the only thing that closes the uplift hole.
mkbin_out=$(scripts/mkbin.sh "$ELF" "$BIN" --enforce-size)
BIN_BYTES=${mkbin_out%% *}
SIZE_LIMIT=${mkbin_out##* }

GDB_ARGS=()
if [ -n "$GDB_WAIT" ]; then
  GDB_ARGS+=(-gdb "tcp::$GDB_PORT" -S)
  echo "[cargo_runner] instance=$INSTANCE gdbstub on :$GDB_PORT, CPU halted — attach gdb to start" >&2
elif [ -n "$GDB" ]; then
  GDB_ARGS+=(-gdb "tcp::$GDB_PORT")
  echo "[cargo_runner] instance=$INSTANCE gdbstub on :$GDB_PORT (kernel runs; attach any time)" >&2
fi

# Default: snapshot the disk if INSTANCE>0 so parallel boots don't corrupt disk.img.
if [ -z "$SNAPSHOT" ]; then
  if [ "$INSTANCE" -gt 0 ]; then SNAPSHOT=1; else SNAPSHOT=0; fi
fi
DISK_PATH="${DISK:-disk.img}"
DRIVE_OPTS="file=${DISK_PATH},if=none,format=raw,id=hd0"
if [ "$SNAPSHOT" = "1" ]; then
  DRIVE_OPTS="$DRIVE_OPTS,snapshot=on"
  echo "[cargo_runner] $DISK_PATH mounted snapshot=on (writes discarded)" >&2
fi

echo "[cargo_runner] instance=$INSTANCE ssh=$SSH_PORT http=$HTTP_PORT model=$MODEL_PORT tel=$TEL_PORT disk=$DISK_PATH" >&2

# Optional virtio-sound device on bus 3 (slot free; net/blk/rng take 0/1/2).
SOUND="${SOUND:-none}"
SOUND_ARGS=()
case "$SOUND" in
  none)
    ;;
  coreaudio|wav)
    if [ "$SOUND" = "wav" ]; then
      SOUND_WAV="${SOUND_WAV:-qemu_audio.wav}"
      SOUND_ARGS+=(-audiodev "wav,id=snd0,path=${SOUND_WAV}")
      echo "[cargo_runner] virtio-sound: dumping guest audio to ${SOUND_WAV}" >&2
    else
      SOUND_ARGS+=(-audiodev "coreaudio,id=snd0")
      echo "[cargo_runner] virtio-sound: audible via coreaudio" >&2
    fi
    SOUND_ARGS+=(-device "virtio-sound-device,audiodev=snd0,bus=virtio-mmio-bus.3")
    ;;
  *)
    echo "[cargo_runner] ERROR: SOUND must be none|coreaudio|wav (got '$SOUND')" >&2
    exit 1
    ;;
esac

# RUMP_NIC - second virtio-net device (NIC1) on virtio-mmio-bus.4, for the kernel
#            `rump` feature's raw L2 tap path (/dev/net/tap0). Its own isolated
#            -netdev user SLIRP gives the rump stack DHCP + a 10.0.2.2 gateway,
#            independent of NIC0 (which stays on the native smoltcp stack).
#              0 (default) no second NIC; /dev/net/tap0 stays ENODEV
#              1           add NIC1 → rump tap usable
RUMP_NIC="${RUMP_NIC:-0}"
RUMP_NIC_ARGS=()
case "$RUMP_NIC" in
  0|off|no|false|FALSE)
    ;;
  1|on|yes|true|TRUE)
    # RUMP_SSH_PORT - host port forwarded to :22 on the RUMP stack's SLIRP (net1),
    #                 so you can `ssh -p <port> root@localhost` straight into a
    #                 box whose sshd listens on the NetBSD stack (docs/archive/ACCEPTANCE_11_NETBSD_RUMPKERNEL_IRC.md).
    #                 Distinct from NIC0/smoltcp's 2222 (Akuma's own sshd). Default
    #                 2223; set empty to disable the forward.
    RUMP_SSH_PORT="${RUMP_SSH_PORT:-2223}"
    if [ -n "$RUMP_SSH_PORT" ]; then
      RUMP_NIC_ARGS+=(-netdev "user,id=net1,hostfwd=tcp::${RUMP_SSH_PORT}-:22")
      echo "[cargo_runner] rump: NIC1 (net1) → /dev/net/tap0; ssh box via host :${RUMP_SSH_PORT} → rump:22" >&2
    else
      RUMP_NIC_ARGS+=(-netdev "user,id=net1")
      echo "[cargo_runner] rump: NIC1 (net1) on virtio-mmio-bus.4 → /dev/net/tap0" >&2
    fi
    RUMP_NIC_ARGS+=(-device "virtio-net-device,netdev=net1,bus=virtio-mmio-bus.4")
    ;;
  *)
    echo "[cargo_runner] ERROR: RUMP_NIC must be 0|1 (got '$RUMP_NIC')" >&2
    exit 1
    ;;
esac

# Accelerator. Defaults to HVF (Apple Hypervisor.framework, near-native AArch64
# execution) on Apple Silicon where it is available, falling back to TCG (portable
# software emulation, ~3000x slower for NEON) elsewhere. Override with HVF=1 to
# force it on, or HVF=0 to force TCG (e.g. for deterministic gdb crash repro — HVF
# runs on real hardware timing and is non-deterministic).
#
# HVF notes (see docs/QEMU_HVF_ISV_BUG.md):
#   - Requires -cpu host (HVF rejects -cpu max).
#   - The default kernel build uses the GICv3 driver, which is why -machine virt
#     carries gic-version=3 below; HVF only supports GICv3 anyway. A kernel built
#     with --features gic-v2 needs gic-version=2 and will NOT run under HVF.
HVF="${HVF:-auto}"
use_hvf=0
case "$HVF" in
  1|on|yes|true|TRUE) use_hvf=1 ;;
  0|off|no|false|FALSE) use_hvf=0 ;;
  auto|*)
    if [ "$(uname -s)" = "Darwin" ] && [ "$(uname -m)" = "arm64" ] \
       && qemu-system-aarch64 -accel help 2>/dev/null | grep -qw hvf; then
      use_hvf=1
    fi
    ;;
esac

# KVM, where there is one. On an aarch64 Linux guest with nested virtualisation
# — the Lima VM on an Apple Silicon laptop is the case this exists for — QEMU
# can use KVM, and that is the only fast *and* correct option here:
#
#   - HVF is macOS-only, and on this suite it asserts (`Assertion failed:
#     (isv)`) partway through the user-copy EFAULT probe, because the faulting
#     instruction is an LDP, which carries no syndrome. See "HVF notes" above.
#   - TCG is correct and far too slow to sit inside an edit-run loop.
#
# So the laptop builds and Lima runs. Checked before HVF is even considered
# because the two are mutually exclusive by platform: HVF needs Darwin, KVM
# needs `/dev/kvm`, and no machine offers both.
use_kvm=0
if [ "$use_hvf" != "1" ] && [ -w /dev/kvm ] \
   && qemu-system-aarch64 -accel help 2>/dev/null | grep -qw kvm; then
  case "$HVF" in
    0|off|no|false|FALSE) ;;   # an explicit HVF=0 means "software", so honour it
    *) use_kvm=1 ;;
  esac
fi

if [ "$use_kvm" = "1" ]; then
  # `-cpu host` for the same reason HVF needs it: a virtualised CPU cannot be a
  # model the host does not implement.
  ACCEL_ARGS=(-accel kvm -cpu host)
  echo "[cargo_runner] accelerator: KVM (-accel kvm -cpu host). HVF=0 to force TCG." >&2
elif [ "$use_hvf" = "1" ]; then
  ACCEL_ARGS=(-accel hvf -cpu host)
  echo "[cargo_runner] accelerator: HVF (-accel hvf -cpu host). HVF=0 to force TCG." >&2

  # HVF + a boot-test build + under 2 GB = `Assertion failed: (isv)` and QEMU
  # exits 134 before the suite finishes. `crates/akuma-kernel-tests-aarch64/src/tests.rs`'s user-copy trampoline
  # test deliberately runs a copy off the end of mapped kernel memory; below
  # 2048 that cliff lands where HVF cannot resolve the access as plain RAM, so
  # it reports ISV=0 and QEMU asserts instead of the guest taking the fault.
  # The faulting instruction is an LDP, which never carries a syndrome.
  #
  # Measured 2026-08-28 on an unmodified tree, SMP=4: 256M (this script's own
  # default), 512M and 1024M all assert; 2048M passes 316/0 and boots to SSH.
  # Warn rather than fail, because a `no-tests` build (the devboxes)
  # compiles none of that and is genuinely fine at 256M — and this script
  # cannot tell the two apart from the ELF alone.
  #
  # docs/archive/QEMU_HVF_ISV_BUG.md "Root cause 5".
  mem_mb="$MEMORY"
  case "$mem_mb" in
    *[Gg]) mem_mb=$(( ${mem_mb%[Gg]} * 1024 )) ;;
    *[Mm]) mem_mb=${mem_mb%[Mm]} ;;
  esac
  if [[ "$mem_mb" =~ ^[0-9]+$ ]] && [ "$mem_mb" -lt 2048 ]; then
    echo "[cargo_runner] WARNING: MEMORY=$MEMORY (<2048M) under HVF." >&2
    echo "[cargo_runner]   A build WITH boot tests will die here with" >&2
    echo "[cargo_runner]   'Assertion failed: (isv) ... hvf.c' and qemu exit 134 —" >&2
    echo "[cargo_runner]   that is this configuration, NOT a kernel bug." >&2
    echo "[cargo_runner]   Use MEMORY=2048M, or HVF=0 for TCG. A no-tests build" >&2
    echo "[cargo_runner]   (the devboxes) is unaffected; ignore this." >&2
    echo "[cargo_runner]   docs/archive/QEMU_HVF_ISV_BUG.md 'Root cause 5'." >&2
  fi
else
  ACCEL_ARGS=(-accel tcg -cpu max)
  echo "[cargo_runner] accelerator: TCG (software emulation)." >&2
fi

echo "[cargo_runner] -smp $SMP" >&2

# Optional second data disk (DISK2=path). Attached on virtio-mmio-bus.5 (buses:
# 0=net, 1=hd0, 2=rng, 3=sound, 4=rump-nic). The kernel registers every
# virtio-blk it finds (vda=hd0, vdb=this one); mount it in-guest with
#   mkdir /mnt && mount /dev/vdb /mnt -t ext2
# Build a data image with: DISK=disk_data.img scripts/create_disk.sh 64
DISK2="${DISK2:-}"
DISK2_ARGS=()
if [ -n "$DISK2" ]; then
  if [ ! -f "$DISK2" ]; then
    echo "[cargo_runner] ERROR: DISK2=$DISK2 not found" >&2
    exit 1
  fi
  DISK2_ARGS=(-drive "if=none,format=raw,file=$DISK2,id=hd1" \
              -device virtio-blk-device,drive=hd1,bus=virtio-mmio-bus.5)
  echo "[cargo_runner] data disk: $DISK2 -> /dev/vdb (virtio-mmio-bus.5)" >&2
fi

# KERNEL_DROPOFF=1 mounts $BIN itself as a second virtio-blk drive (bus.6, the
# next free slot after net/hd0/rng/sound/rump-nic/DISK2's 0-5), so a guest that
# rebuilds the kernel in-guest can `dd`/objcopy straight over the exact file
# this same invocation loaded via -kernel. -action reboot=shutdown makes a
# guest-triggered PSCI SYSTEM_RESET (sc-reboot's reboot(2), devbox-only) exit
# qemu instead of resetting in place — QEMU caches -kernel's bytes at process
# startup and does not re-read the file on an in-process reset, so picking up
# what the guest just wrote needs a real process relaunch. This script then
# loops: the guest's dd + reboot(2) cycle re-launches straight into the new
# build with no host-side extraction step and no manual `cargo run` per build.
# Off by default — every other invocation keeps the single exec below.
KERNEL_DROPOFF="${KERNEL_DROPOFF:-0}"
DROPOFF_ARGS=()
ACTION_ARGS=()
case "$KERNEL_DROPOFF" in
  0|off|no|false|FALSE) ;;
  1|on|yes|true|TRUE)
    # virtio-blk reports a FIXED capacity to the guest, set once from $BIN's byte
    # size at the moment QEMU opens it — it can't grow for the life of this qemu
    # process. Pad $BIN out to $SIZE_LIMIT (the same ceiling the size guard above
    # already enforces, so this never legitimizes an oversized kernel) so an
    # in-guest self-hosted rebuild that's merely bigger than *this boot's*
    # kernel — not bigger than the policy ceiling — still fits. Without this, a
    # `dd` of a larger-but-still-in-budget kernel ENOSPCs partway through and
    # corrupts the live $BIN (unsnapshotted, since /dev/vdb *is* this file) —
    # see docs/runbooks/selfhost-kernel-build.md §7. Trailing zero bytes past
    # the real kernel are harmless: -kernel loads them into RAM after the
    # image, and the kernel's own layout comes from linker symbols, not the
    # file's on-disk length.
    truncate -s "$SIZE_LIMIT" "$BIN"
    DROPOFF_ARGS=(-drive "file=${BIN},if=none,format=raw,id=kdrop" \
                  -device virtio-blk-device,drive=kdrop,bus=virtio-mmio-bus.6)
    ACTION_ARGS=(-action reboot=shutdown)
    echo "[cargo_runner] KERNEL_DROPOFF=1: $BIN padded to $((SIZE_LIMIT / 1024))KB and mounted as its own virtio-blk drive; a guest reboot(2) exits qemu and this script relaunches with the current $BIN" >&2
    ;;
  *)
    echo "[cargo_runner] ERROR: KERNEL_DROPOFF must be 0|1 (got '$KERNEL_DROPOFF')" >&2
    exit 1
    ;;
esac

# INIT / INITARGS: the kernel's `init=` / `initargs=` (comma-separated), passed as the DTB's
# `/chosen/bootargs`; APPEND adds any other words. Unset, the kernel starts `herd daemon`.
# The same names `amd64/run.sh` takes. `docs/reference/subsystems/boot.md` § Init.
BOOTARGS="${APPEND:-}"
[ -n "${INIT:-}" ] && BOOTARGS="$BOOTARGS init=$INIT"
[ -n "${INITARGS:-}" ] && BOOTARGS="$BOOTARGS initargs=$INITARGS"
BOOTARGS="${BOOTARGS# }"
APPEND_ARGS=()
[ -n "$BOOTARGS" ] && APPEND_ARGS=(-append "$BOOTARGS")

QEMU_ARGS=(
  -semihosting
  -machine virt,gic-version=3
  "${ACCEL_ARGS[@]}"
  -smp "$SMP"
  -m "$MEMORY"
  -serial mon:stdio
  -display none
  -netdev "user,id=net0,hostfwd=tcp::${TEL_PORT}-:23,hostfwd=tcp::${SSH_PORT}-:22,hostfwd=tcp::${HTTP_PORT}-:8080,hostfwd=tcp::${P44_PORT}-:44,hostfwd=tcp::${P4444_PORT}-:4444,hostfwd=tcp::${MODEL_PORT}-:11434"
  -global virtio-mmio.force-legacy=false
  -device virtio-net-device,netdev=net0,bus=virtio-mmio-bus.0
  -drive "$DRIVE_OPTS"
  -device virtio-blk-device,drive=hd0,bus=virtio-mmio-bus.1
  -device virtio-rng-device,bus=virtio-mmio-bus.2
  "${RUMP_NIC_ARGS[@]}"
  "${DISK2_ARGS[@]}"
  "${SOUND_ARGS[@]}"
  "${DROPOFF_ARGS[@]}"
  "${ACTION_ARGS[@]}"
  -kernel "$BIN"
  "${APPEND_ARGS[@]}"
  "${GDB_ARGS[@]}"
)

if [ "$KERNEL_DROPOFF" = "1" ] || [ "$KERNEL_DROPOFF" = "on" ] || [ "$KERNEL_DROPOFF" = "yes" ] || [ "$KERNEL_DROPOFF" = "true" ] || [ "$KERNEL_DROPOFF" = "TRUE" ]; then
  # No `exec`: this shell must survive qemu's exit to relaunch it. Never
  # re-runs objcopy (that would stomp the guest's dropped-off kernel with the
  # stale host-built $ELF again) — just restarts the same $BIN.
  while true; do
    rc=0
    qemu-system-aarch64 "${QEMU_ARGS[@]}" || rc=$?
    echo "[cargo_runner] qemu exited rc=$rc — relaunching with the current $BIN (KERNEL_DROPOFF loop; Ctrl-C to stop)" >&2
  done
else
  exec qemu-system-aarch64 "${QEMU_ARGS[@]}"
fi
