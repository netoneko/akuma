//! `reboot(2)` — the ABI decode is shared, the machine reset is x86-specific.
//!
//! `akuma-boot` already turns `(magic1, magic2, cmd)` into an [`Action`], and
//! host-tests that against the values musl actually sends — the aarch64
//! kernel's `sc-reboot` uses it, and so does this. What `akuma-boot` also has,
//! `system_reset`, is a PSCI `smc`: an AArch64 firmware call that does nothing
//! on x86. So the *action* is shared and the *effect* is here.
//!
//! Four ways to reset an x86 PC, tried in order — each is a fallback for the
//! last failing silently:
//!
//! 0. **The FADT's reset register** ([`init`] reads it at boot), when it is one of
//!    the two ports `akuma-port` reaches: `0xCF9` with the firmware's value, or
//!    `SMI_CMD` (`0xB0`), where the value is a firmware command (yoga7: `0xFB`) and
//!    the firmware resets the machine itself. A `0xCF9` full reset passes through
//!    power-on, and Lenovo's firmware (yoga7) then stops at its charging screen
//!    when the charger is in and the battery low, which looked like a dead machine
//!    (`docs/archive/POWER_EXPERIMENT_YOGA7.md`).
//! 1. **`0xCF9`, the reset-control register.** `0x0E` = full reset. Every Intel
//!    PCH and most others honour it; it is what the reference machine needs.
//! 2. **The i8042 pulse.** `0xFE` to port `0x64` pulses the CPU's RESET line —
//!    the fallback from the AT.
//! 3. **A triple fault.** Load a zero-length IDT and raise `#BP`; with no
//!    handler and no way to escalate, the CPU resets. Always works.
//!
//! Verified without rebooting by [`smoke_test`] (the decode + the syscall's
//! `EINVAL` path); the reset itself is checked by hand on the box through a
//! GRUB entry that runs `busybox reboot`.

use akuma_boot::{Action, decode};
#[cfg(not(feature = "no-tests"))]
use akuma_selftest::Suite;

use core::sync::atomic::{AtomicU16, Ordering};

use akuma_ryzen_amd64::MachineDescription;
use akuma_ryzen_amd64::acpi::{self, GAS_SYSTEM_IO};

use crate::fd::errno;
use crate::serial;

/// The FADT's `RESET_VALUE`, with [`VIA_CF9`] or [`VIA_SMI`] saying which port
/// its `RESET_REG` is; 0 when there is none to use.
static FIRMWARE_RESET: AtomicU16 = AtomicU16::new(0);
const VIA_CF9: u16 = 0x100;
const VIA_SMI: u16 = 0x200;

/// Read the FADT's reset register once, at boot. Only a system-I/O register at
/// `0xCF9` or `SMI_CMD` is used: those are the ports `akuma-port` reaches, and
/// what PC firmware names.
pub fn init(machine: &MachineDescription) {
    let reg = machine.rsdp.as_ref().and_then(|r| acpi::reset_reg(&crate::machine::Physmap, r));
    let port = |via: u16| match via {
        VIA_CF9 => "0xCF9",
        _ => "SMI_CMD 0xB0",
    };
    let via = reg.filter(|r| r.space == GAS_SYSTEM_IO).and_then(|r| match r.address {
        a if a == u64::from(akuma_port::ResetControl::PORT) => Some(VIA_CF9),
        a if a == u64::from(akuma_port::AcpiModePorts::SMI_CMD) => Some(VIA_SMI),
        _ => None,
    });
    match (reg, via) {
        (Some(r), Some(via)) => {
            FIRMWARE_RESET.store(via | u16::from(r.value), Ordering::Relaxed);
            serial::puts("  [reboot] FADT reset: ");
            serial::puts(port(via));
            serial::puts(" <- ");
            serial::put_hexn(u64::from(r.value), 2);
            serial::puts("\n");
        }
        (Some(r), None) => {
            // Logged whole, so the next step is known (another port, MMIO, PCI config).
            serial::puts("  [reboot] FADT reset register is not 0xCF9 (space ");
            serial::put_dec(u64::from(r.space));
            serial::puts(" address 0x");
            serial::put_hex(r.address);
            serial::puts(" value 0x");
            serial::put_hexn(u64::from(r.value), 2);
            serial::puts("); full reset only\n");
        }
        (None, _) => serial::puts("  [reboot] no FADT reset register; full reset only\n"),
    }
}


/// Reset the machine. Never returns.
pub fn perform_reset() -> ! {
    serial::puts("\n[reboot] resetting\n");

    // Media barrier before anything else: the ext2 write-back cache out, then
    // the disk's own volatile cache (`SYNCHRONIZE CACHE`). A drive that has
    // only *acknowledged* our WRITE(10)s loses them in its own order when the
    // reset cuts power — which is how 2026-10-05's `reboot -f` lost renames
    // and half-persisted a freed inode (corruption doc §11). Failures print
    // and the reset proceeds anyway: a wedged disk must not wedge the reboot
    // itself.
    serial::puts("[reboot] flushing filesystems\n");
    // Per-mount failures print inside ext2's flush path where they can; here
    // one line suffices. A failed sync must not strand the reboot — the data
    // is e2fsck-recoverable, and a wedged disk must not wedge the reset.
    if akuma_vfs_glue::sync_all_filesystems().is_err() {
        serial::puts("[reboot] fs sync failed; disk may need e2fsck\n");
    }
    let _ = crate::drivers::usb_flush();
    // NVMe: flush, normal shutdown, bus mastering off (the driver's `shutdown`).
    crate::drivers::nvme_shutdown();

    // Before the reset, not after: a reset does not stop a bus-master device.
    // An xHCI controller still running here keeps writing its rings into this
    // kernel's `.bss` while the firmware POSTs and the loader unpacks the next
    // kernel into the very same memory — which is how a box ends up
    // crash-looping on a kernel that is itself fine. UEFI does not re-initialise
    // a controller the OS claimed, so nothing downstream undoes this for us.
    crate::drivers::usb_shutdown();
    // The wifi card, if `rtw89wifi` kept it up: the same bus-master hazard.
    crate::drivers::wireless_shutdown_for_reset();

    // 1. Reset-control register. 0x02 selects "system reset" (vs. just CPU),
    //    0x0E requests a full hard reset.
    // The hardware watchdog must not outlive this kernel: still counting, it
    // would reset the firmware's POST or the next OS's boot. Stopped last, so
    // a reset that hangs before this point is still caught by it.
    crate::watchdog::stop();
    let firmware = FIRMWARE_RESET.load(Ordering::Relaxed);
    if firmware & (VIA_CF9 | VIA_SMI) != 0 {
        if firmware & VIA_SMI != 0 {
            akuma_port::ACPI_MODE.request_firmware_reset(firmware as u8);
        } else {
            akuma_port::RESET_CONTROL.request_firmware_reset(firmware as u8);
        }
        // The firmware's SMI handler resets the machine before the write returns;
        // give a slower one a moment before falling through.
        spin(1_000_000);
        serial::puts("[reboot] FADT reset did not take; full reset\n");
    }
    akuma_port::RESET_CONTROL.request_hard_reset();
    spin(100_000);

    // 2. i8042 pulse. Drain the input buffer first so the command is accepted.
    // `0xFE` is "pulse output line 0" (the RESET line).
    for _ in 0..100_000 {
        if akuma_port::I8042.status() & 0x02 == 0 {
            break;
        }
    }
    akuma_port::I8042.write_command(0xFE);
    spin(100_000);

    // 3. Triple fault.
    serial::puts("[reboot] port resets did not take; triple-faulting\n");
    akuma_idt_amd64::reset_by_triple_fault()
}

fn spin(iterations: u32) {
    for _ in 0..iterations {
        core::hint::spin_loop();
    }
}

/// Who asked for the reset.
///
/// A reset is silent: `Ok(Some(Action::Restart))` goes straight to `0xCF9`, the
/// in-memory `dmesg` ring dies with the machine, and the only evidence left is
/// the *next* kernel's "software wrote 0xE" line, which names no one. This
/// records the caller (pid / tgid / name / argv, then each ancestor up to
/// [`TRACE_DEPTH`]) to the console — so the ring and any serial capture have
/// it — and appends it to [`TRACE_PATH`] so it survives the reset.
///
/// Allocation: none of its own — the line is rendered into a stack buffer and
/// names are copied out under the `image` lock. `fs::write_file` allocates
/// inside the VFS; that is one write on a terminal, once-per-boot path. Best-effort: a failed
/// write is reported on the console and the reset proceeds regardless.
mod trace {
    use crate::serial;

    pub const TRACE_PATH: &str = "/var/log/reboot-trace.log";
    const TRACE_DEPTH: usize = 6;
    const CAP: usize = 768;
    /// Longest `argv` rendering kept per process.
    const ARGV_MAX: usize = 96;

    struct Buf {
        b: [u8; CAP],
        n: usize,
    }

    impl Buf {
        fn push_bytes(&mut self, s: &[u8]) {
            let room = CAP - self.n;
            let k = s.len().min(room);
            self.b[self.n..self.n + k].copy_from_slice(&s[..k]);
            self.n += k;
        }
        fn push_str(&mut self, s: &str) {
            self.push_bytes(s.as_bytes());
        }
        fn push_dec(&mut self, mut v: u64) {
            let mut tmp = [0u8; 20];
            let mut i = tmp.len();
            loop {
                i -= 1;
                tmp[i] = b'0' + (v % 10) as u8;
                v /= 10;
                if v == 0 {
                    break;
                }
            }
            self.push_bytes(&tmp[i..]);
        }
        fn as_str(&self) -> &str {
            core::str::from_utf8(&self.b[..self.n]).unwrap_or("[reboot-trace] <non-utf8>\n")
        }
    }

    fn describe(buf: &mut Buf, p: &akuma_exec::process::Process) {
        buf.push_str(" pid=");
        buf.push_dec(u64::from(p.pid));
        buf.push_str(" tgid=");
        buf.push_dec(u64::from(p.tgid));
        buf.push_str(" ppid=");
        buf.push_dec(u64::from(p.parent_pid.get()));
        let img = p.image.lock();
        buf.push_str(" name=");
        buf.push_str(&img.name);
        buf.push_str(" argv=");
        let start = buf.n;
        for (i, a) in img.args.iter().enumerate() {
            if i != 0 {
                buf.push_str(" ");
            }
            buf.push_str(a);
            if buf.n - start >= ARGV_MAX {
                buf.n = start + ARGV_MAX;
                buf.push_str("...");
                break;
            }
        }
    }

    /// `cmd` is the raw `reboot(2)` command word.
    pub fn record(cmd: u64) {
        let mut buf = Buf { b: [0; CAP], n: 0 };
        buf.push_str("[reboot-trace] cmd=");
        buf.push_dec(cmd);
        match crate::usermode::current_process() {
            None => buf.push_str(" caller=<kernel/no process>"),
            Some(me) => {
                buf.push_str(" caller:");
                describe(&mut buf, me);
                let mut ppid = me.parent_pid.get();
                for _ in 0..TRACE_DEPTH {
                    if ppid == 0 {
                        break;
                    }
                    let Some(par) = akuma_exec::process::lookup_process_shared(ppid) else {
                        break;
                    };
                    buf.push_str("\n[reboot-trace]   <-");
                    describe(&mut buf, par);
                    if par.parent_pid.get() == ppid {
                        break;
                    }
                    ppid = par.parent_pid.get();
                }
            }
        }
        buf.push_str("\n");
        serial::puts(buf.as_str());

        // Append: size, then write at the end. A missing file is created.
        let res = match akuma_vfs_glue::fs::file_size(TRACE_PATH) {
            Ok(sz) => akuma_vfs_glue::fs::write_at(TRACE_PATH, sz as usize, buf.as_str().as_bytes())
                .map(|_| ()),
            Err(_) => akuma_vfs_glue::fs::write_file(TRACE_PATH, buf.as_str().as_bytes()),
        };
        if res.is_err() {
            serial::puts("[reboot-trace] could not write /var/log/reboot-trace.log\n");
        }
    }
}

/// `reboot(magic1, magic2, cmd, arg)` — x86_64 syscall 169.
///
/// `arg` (the `LINUX_REBOOT_CMD_RESTART2` string) is ignored: there is no
/// bootloader command to hand it to.
pub fn sys_reboot(magic1: u64, magic2: u64, cmd: u64, _arg: u64) -> u64 {
    // Host box and uid 0, as glue's `sys_reboot` asks on AArch64. This had no
    // gate at all: any process in any box could reset the machine.
    if akuma_exec::process::host_root().is_none() {
        return errno::EPERM;
    }
    let decoded = decode(magic1 as u32, magic2 as u32, cmd as u32);
    // Only a request that will actually act is worth a record: a rejected or
    // no-op call neither resets nor halts.
    if matches!(decoded, Ok(Some(Action::Restart | Action::PowerOff))) {
        trace::record(cmd);
    }
    match decoded {
        Err(_) | Ok(None) => errno::EINVAL,
        Ok(Some(Action::Noop)) => 0,
        Ok(Some(Action::PowerOff)) => {
            // No ACPI PM block on this target, so an honest power-off is a
            // halt — same choice `akuma-boot::Action` documents for aarch64's
            // `CMD_HALT`.
            serial::puts("\n[reboot] power-off requested — no ACPI here; halting\n");
            crate::halt();
        }
        Ok(Some(Action::Restart)) => perform_reset(),
    }
}

#[cfg(not(feature = "no-tests"))]
/// Verify the decode and the syscall's rejection path without rebooting.
pub fn smoke_test(t: &mut Suite) {
    use akuma_boot::{
        CMD_CAD_ON, CMD_HALT, CMD_POWER_OFF, CMD_RESTART, MAGIC1, MAGIC2, MAGIC2A,
    };

    t.check(
        "reboot: musl magic + CMD_RESTART -> Restart",
        decode(MAGIC1, MAGIC2, CMD_RESTART) == Ok(Some(Action::Restart)),
    );
    t.check(
        "reboot: an alternate magic2 is accepted",
        decode(MAGIC1, MAGIC2A, CMD_POWER_OFF) == Ok(Some(Action::PowerOff)),
    );
    t.check("reboot: bad magic1 is rejected", decode(0, MAGIC2, CMD_RESTART).is_err());
    t.check(
        "reboot: CMD_HALT is a no-op action",
        decode(MAGIC1, MAGIC2, CMD_HALT) == Ok(Some(Action::Noop)),
    );
    t.check(
        "reboot: an unknown cmd with good magic is None",
        matches!(decode(MAGIC1, MAGIC2, 0xdead_beef), Ok(None)),
    );

    // The syscall wiring: bad magic must be EINVAL and must not reset.
    t.check_eq(
        "reboot: sys_reboot rejects bad magic with EINVAL",
        sys_reboot(0, 0, u64::from(CMD_RESTART), 0),
        errno::EINVAL,
    );
    // A no-op command is safe to actually dispatch.
    t.check_eq(
        "reboot: sys_reboot(CMD_CAD_ON) returns 0",
        sys_reboot(u64::from(MAGIC1), u64::from(MAGIC2), u64::from(CMD_CAD_ON), 0),
        0,
    );
}
