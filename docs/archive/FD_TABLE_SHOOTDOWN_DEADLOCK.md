# A core spinning on a process's fd table never acknowledged a TLB shootdown (2026-12-07)

**Status:** fixed. `SharedFdTable`'s locks service pending shootdowns while they spin.

## Symptom

A 4-vCPU KVM guest running Firefox froze completely: ssh stopped answering, and the console repeated:

```text
[TLB] stuck: 1 peer(s) unacked, generation=6230 sender=3 missing=0x0000000000000001
[TLB] core 0 task=13 idle=0 halted=0 ticks=36395
```

It was first seen once, in a debug build that printed a slot table under the BKL every 30 s, and set aside as
probably caused by that dump. It then reproduced on a plain `headless` kernel during repeated Firefox runs.

## Cause

Instruction pointers sampled with QEMU's monitor (`info registers -a`, three samples, symbolized with `nm`):

| core | where | state |
|------|-------|-------|
| 3 | `shootdown::wait_for_acks` | the sender, holding the BKL |
| 0 | `fd::poll_console_state` → `is_bound` → `cur_table().table.lock()` | the same `pause; load; test; jne` in every sample |
| 1 | `pid_address_space_file`, spinning on `mmap_regions` | an `AssistedSpinlock`, so it acked |
| 2 | the process-table walk, calling `service_pending` | acked |

Core 0 was spinning on a process's fd-table lock with interrupts off. `SharedFdTable` used plain
`spinning_top::Spinlock`s, which take no shootdown IPI and service no mailbox, so core 0 never acknowledged.

The rule was already written (`docs/reference/subsystems/memory.md`: an IRQ-masked wait must call the assist), and
`mmap_regions` had already been moved onto `AssistedSpinlock` for the same deadlock
(`AMD64_TLB_STUCK_MMAP_REGIONS.md`, Bun reading its own `maps`). The fd table, which `poll` reaches with
interrupts off, had not been.

## Fix

`SharedFdTable::{table, cloexec, nonblock}` are `AssistedSpinlock`s. Its `lock` services pending shootdowns on
every failed attempt; the guard type is unchanged. The amd64 kernel's boot-task `KERNEL_TABLE` is built from the
same type.

## Verified

- Firefox under KVM, three consecutive runs: all exited 0, with no `[TLB] stuck` in the log. Before the fix, the
  same two-run loop froze the guest.
- `cargo test -p akuma-exec -p akuma-threading`: pass.
- amd64 boot suite: 512 passed. The 3 failures are the disk tests, as on the baseline.

## Still open

Other `spinning_top::Spinlock`s in `akuma-exec` (`table.rs`, `children.rs`, `signal.rs`, `channel.rs`, ...) are
equally deaf. Each one taken with interrupts off on a path that can run while another core holds the BKL and
broadcasts is the same deadlock waiting for a workload. Moving all of them onto `AssistedSpinlock` is the general
fix.

## Background

- `docs/reference/subsystems/memory.md` § amd64 shootdown acks need a service point.
- `FIREFOX_PIPE2_NONBLOCK.md`: the Firefox runs that reproduced it.
