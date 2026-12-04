# yoga7: 7 s of the boot spent waiting on AP bring-up, a KVM boot stalled on an absent RTC, `reset` that left modes set

**Status (2026-12-03): fixed (three items below); wifi findings in § 4 are open.**

## 1. Boot: 667 ms per core of INIT delay

**Symptom.** The yoga7 (Ryzen, 12 cores) took 7-10 s from GRUB to a shell. The boot log
showed the SMP bring-up as the slow stretch: while the BSP started cores 2..11 one at a
time, the cores already online printed `[bkls>] ... spins=268435456` and `[BKL] stuck:
owner=1 ... tag=511` waiting for the BSP's hold (`klog-29.all` on p5).

**Cause.** `smp::start_secondaries` waited `lapic::delay_counts(AP_INIT_DELAY)` after INIT,
and again after a repeated STARTUP. `AP_INIT_DELAY` was a raw **1 000 000 LAPIC timer
counts** at divide-16, commented as "~16 ms on QEMU's 1 GHz APIC clock … only shorter on a
part whose clock is faster". The yoga7's APIC clock is slower, not faster: the boot line
reads `lapic: calibrated vs PIT: 15003 counts per 10000us (24 MHz)`, so 1 000 000 counts
is **667 ms**, paid once per AP: **11 × 667 ms = 7.3 s**.

**Fix.** `akuma_lapic_amd64::delay_us(us, uncalibrated)` scales microseconds by the PIT
calibration (`counts_for_us`, host-tested; the raw count is used only if calibration
failed). Bring-up waits `AP_INIT_DELAY_US = 10_000` (the architectural INIT minimum) and
`AP_STARTUP_RETRY_US = 10_000`, the same 10 ms the late-start path (`tsc_delay_us`)
already used. Expected on the yoga7: 11 × 10 ms = 110 ms, i.e. ~7.2 s off the boot.

**Verified.** KVM can't show the yoga7's number, because KVM's APIC timer runs at
1 GHz (`634915 counts per 10000us (1015 MHz)`) and the old constant was only ~16 ms
there. Bring-up of 11 APs under KVM (`-smp 12`, `headless,no-tests`, line-timestamped
serial) took 0.4-0.7 s with either kernel over four runs each: no difference beyond noise, as expected. The
yoga7 number is arithmetic from its own calibration line and still needs a metal boot.

## 2. KVM boot: a minute polling a CMOS RTC that is not there

**Symptom.** The amd64 kernel under `qemu -M microvm -accel kvm` printed `[power]
source=none` and nothing more for over a minute (both the old and new kernel; TCG got
past it). The QEMU monitor showed RIP in `akuma_cmos_rtc::read`.

**Cause.** `microvm` has no RTC unless `rtc=on`, so the CMOS ports float to `0xFF`. `read`
polled status A for UIP to clear up to `UIP_WAIT_READS = 1_000_000` times, and each read is
two port accesses, each a VM exit to QEMU.

**Fix.** Status A reading `0xFF` is the open bus (a running chip's divider bits are `010`):
`read` returns the new `Error::Absent` after one read, and `clock::seed_from_rtc` prints
`clock: no CMOS RTC; waiting for SNTP`. Host test `an_open_bus_is_absent_not_updating`.

**Verified.** Same KVM boot without `rtc=on`: `clock: no CMOS RTC` at 1.4 s, sshd started at
4.4 s. With `rtc=on`: `seeded from the CMOS RTC`, unchanged.

The KVM timeline after these fixes (no-tests, 12 vCPUs): QEMU to first line 0.9 s, kernel
to `12 cpus online` 2.0 s, a 1.1 s synchronous SNTP wait (virtio-net only; on wifi the clock
follows the join), herd 3.7 s, sshd 4.4 s.

## 3. `reset` on the framebuffer console left a program's modes set

**Symptom.** After herdr (or any full-screen program) exits without cleaning up, `reset`
does not fully restore the console.

**Cause.** `akuma-fbcon`'s RIS (`ESC c`) cleared the screen and restored autowrap, cursor
visibility and the main screen, but left set: **mouse reporting** (`1000/1002/1003`) and SGR
mouse (`1006`), so the touchpad kept typing reports into the shell; **synchronized output**
(`2026`), so nothing was presented until the timeout; and the saved cursor. DECSTR
(`CSI ! p`, the soft reset `reset`/`tput init` send) was dropped as an unknown intermediate.
RIS also replaced the parser from inside the parser's own dispatch, which was a no-op.

**Fix.** `Console::full_reset` (RIS) = clear + `soft_reset` + alt screen, mouse, SGR mouse,
sync update and emoji-joining state off. `soft_reset` (DECSTR) restores pen, autowrap,
cursor, scroll region and saved cursor and keeps the text. The console's own settings
(margin `CSI ? 9001`, smoothing `CSI ? 9002`) are kept. Tests: `crates/akuma-fbcon/tests/reset.rs`.

**Open.** Inside a herdr pane, `reset` is interpreted by herdr's own terminal emulator, not
by this console; this fix covers the console herdr runs on and the bare console.

## 4. Wifi on the yoga7 (2026-12-03, boot 29): findings, not fixed

From `/var/log/ryzen/klog-*.all` (the live `dmesg` ring was full of herdr's screen output):

- Boot 29 joined Onyxia on **ch 11 (2.4 GHz)**, DHCP leased `.183`, and then the station sent
  **nothing for three minutes**: `link:` reports went `tx 10 … rx data 111 → 131 → 165`
  (161 of the 165 received were group frames), `txq dropped 0`, `tokens held 0`. `curl` and
  `ssh` were run in that window (`.ash_history`), then `wifi disconnect` / `wifi connect`.
  So the stack above the driver queued no frames: the driver did not drop them, it never got
  them.
- The `deauthenticated from the access point` lines are the station's own leave on that
  `disconnect`, not the AP's. The rejoin to the same BSS on ch 11 then got `auth: tx acked,
  no answer` three times (the AP still held the old association for a moment), and the
  station fell back to ch 56 (5 GHz), where tx flowed normally.
- Earlier boots: 2.4 GHz joins that carried traffic showed `replayed` climbing steadily
  (klog-22: 50 → 400 over 8 min on ch 1; klog-27: 12), 5 GHz joins 1-16. `wifi.log` shows
  two joins that ended on the link-local address (`IPv4: 169.254.65.77`), i.e. DHCP never
  leased on that association.
- The tar of nine boot logs (~3 MB) over the link timed out at 190 s.

The 2.4 GHz join itself: `YOGA7_WIFI_PREFER_5GHZ.md` (the scan missed the 5 GHz AP; joins now prefer
5 GHz and look again). Next step for the stall: put netpoll's own counters (smoltcp polls, frames produced, last poll time) in
the `[mt7925] link:` report, so a flat `tx` says whether netpoll stopped polling or the
sockets stopped producing.

## Background

- `docs/archive/YOGA_WIFI_ALL_CORES.md`, `docs/archive/AKUMA_WIFI_MT7925.md`
- `docs/archive/KIOSK_HERDR_POINTER.md` (mouse reporting on the console)
