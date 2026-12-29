# A silent reset on the yoga7, and what the amd64 kernel could not say (2026-12-29)

**Status:** the reporting gaps are fixed. **The cause of the reset is not known.** It is
repeatable under the same work, and it is not heat (below).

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

## It happened again, on the new kernel

The same matrix, resumed on 8774c20a with the GPU clock capped at 2400 MHz, stopped answering between 15:43:23 and
15:43:31. A copy of the kernel log was being taken every 3 s from another machine, so the end is known:

- **Not heat.** The SoC was at 48.8 C and the hottest core at 54.5 C at 15:43:23, with every throttle counter at 0.
- **Not a reset.** Five minutes later the machine answered on neither system. The old kernel's crash was back in Pop within
  15 s. So the CPU halted, which is what this kernel does after printing a fatal dump.
- **Where it was.** A task's box had just been killed at its 60 s limit: about 12 `goose` threads, bash and python3 gone,
  orphans reaped at 15:43:19. The task (`ic-1`, tool set `tasks`) had run `cat` over its own output file, so it left a very
  large file behind. The same task had survived two minutes earlier.
- No panic, canary, `[mca]` or `[SWITCH FREED-CR3]` line in the last copy.

### Heat, ruled out as the cause but real

Uncapped, the same work took the SoC to 100.9 C in about 90 s, and the thermal guard rebooted the machine. In the boot of
the first crash the firmware's counters were `thm_core:385, thm_soc:383`: it had hit both limits. Capped at 2400 MHz
(`smu=p:1b:960`, what the gym's `serve-gpu.sh` sets) it ran at 56-78 C.

## Open

- The cause: read the dump of the second crash.
- Taoxichuan, Shanghai and Denver still use bare heap stacks (`proposals/FUTURE_WORK.md` S6).
- An earlier unexplained reset read `0x00200800` (`proposals/FUTURE_WORK.md` P1). It is a different reason.
