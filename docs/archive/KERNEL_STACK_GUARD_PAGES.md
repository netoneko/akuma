# A silent reset on the yoga7, and what the amd64 kernel could not say (2026-12-29)

**Status:** fixed. The new `#DF` report named the cause the next time it happened, at 17:04 the same day: a new process
entered user mode with interrupts on ([FORK_ENTRY_INTERRUPT_WINDOW](FORK_ENTRY_INTERRUPT_WINDOW.md)). Heat was not it.

## What happened

The yoga7 (kernel 8650e626) reset to Pop at about 14:47:25 while Codex ran Goose tasks with Ministral on the GPU.
Akuma's log ended without a panic or a canary warning. Linux read the reset reason as `0x00800800`, "internal CPU
shutdown event". Akuma's own reboots read `0x00080800`.

A CPU shuts down for one of two reasons:

1. **A triple fault**: an exception, then a double fault, and neither handler could start.
2. **A machine check on a core with `CR4.MCE` clear** (APM Vol. 2, 9.3.2).

## Why the kernel said nothing

- Kernel stacks were heap blocks with nothing below them. An overflow wrote over the neighbour.
- `#DF` had no interrupt stack. A double fault caused by the stack could not push its frame.
- Nothing set `CR4.MCE`. It is 0 on every secondary core after `INIT`, so a machine check there was a silent reset.

## What changed

| Change | Where |
|---|---|
| The page below every task, secondary-core and boot stack is unmapped | `akuma_boot_amd64::paging::{guard_page, guard_boot_stack}`, `sched::guarded_stack` |
| `#DF` and `#MC` run on their own 16 KiB stack on each core | `gdt::IST`, `Tss::set_ist`, `Idt::set_ist` |
| `#DF` names a stack overflow; `#MC` prints the error banks | `idt::{double_fault, machine_check}` |
| Every core sets `CR4.MCE`; bank errors left from before the boot are printed and cleared | `idt::{enable_machine_check, report_old_machine_checks}` |

Decisions worth keeping:

- **The guard is a hole in the physmap, not a separate stack window.** Drivers turn stack-buffer addresses into physical
  ones, and a stack mapped elsewhere would break that without a sound.
- **The table a 2 MiB split needs comes from the heap.** Taken from the page allocator it failed the boot suite's
  "teardown leaks nothing" checks by the one or two pages it kept.
- **The two handlers find their core from their own stack address.** They can arrive with the program's `gs`.

## Verified

Under KVM: the boot suite at 1 and 2 cores with a disk (0 failures), `crashtest=overflow`, `overflow-ap` and
`overflow-boot` (each prints `KERNEL STACK OVERFLOW` with core and task), and a machine check injected on core 1 from
QEMU's monitor (prints the bank). On the yoga7: boots on 1 and 12 cores
with wifi, ssh and the GPU up.

## The heat evidence

Heat was the suspect until the 17:04 report. It is a separate problem, and still a real one.

- In the boot that reset, the firmware's throttle counters were `thm_core:385, thm_soc:383`: it had reached both thermal
  limits. The one temperature reading kept, about 50 s before the reset, was 68 C SoC and 73 C core.
- The GPU ran uncapped in that session (`gfxclk:2742`). Whether a temperature guard was running is not known.
- The same work, started uncapped on the new kernel, took the SoC to 100.9 C in about 90 s, and the thermal guard rebooted
  the machine. Capped at 2400 MHz (`smu=p:1b:960`, what the gym's `serve-gpu.sh` sets) it ran at 56-78 C.
- Against it: Linux logged no leftover machine-check error on the next boot. The firmware may clear them, so this is weak.

## Correction (2026-12-29): there was no second crash

The first version of this page said the crash repeated at 15:43 on the new kernel and halted the CPU. That was wrong. The
machine stopped answering the network, and that was read as a halt. Its uptime later showed the same boot (304) had run
throughout: the access point had sent it away (`AP deauthentication, reason 7`) and it rejoined by itself. The test runner
had stopped separately, on a task setup that BusyBox `touch` rejects. **A silent network is not a dead kernel: check uptime
before calling it a crash.**

## Open

- How long the wifi was away on 2026-12-29, and why the access point dropped it.
- Taoxichuan, Shanghai and Denver still use bare heap stacks (`proposals/FUTURE_WORK.md` S6).
- An earlier unexplained reset read `0x00200800` (`proposals/FUTURE_WORK.md` P1). It is a different reason.
