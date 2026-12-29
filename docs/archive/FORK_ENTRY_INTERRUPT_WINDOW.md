# A new process entered user mode with interrupts on (2026-12-29)

**Status:** fixed. Reproduced and verified under KVM.

## Symptom

The yoga7 died twice while Goose tasks ran in boxes, each of which starts dozens of processes and threads:

- 14:47, kernel 8650e626: a silent reset. Linux read `0x00800800`, "internal CPU shutdown event".
- 17:04, kernel 8774c20a, after about 250 tasks: a halt, with this on the screen. That kernel was the first to give `#DF`
  a stack of its own ([KERNEL_STACK_GUARD_PAGES](KERNEL_STACK_GUARD_PAGES.md)).

```
[EXCEPTION] #DF double fault err=0
  rip=0xffffffff8058a74c rsp=0x0000000118842168
  cs=0x8 rflags=0x10246
  cr2=0x0000000118842158 core=4 task_slot=88
```

`rip` is the `sysretq` of `enter_user_mode_forked`. `rsp` is a user address, `cs` is the kernel's, and `rflags` has `IF` set.

## Cause

`enter_user_mode` and `enter_user_mode_forked` load the user's `rsp`, then run up to four more instructions in ring 0.
Neither turned interrupts off. Ring 0 does not switch stacks for an interrupt, so a timer tick or a cross-core interrupt in
that window pushes its frame onto user memory. SMAP refuses the push, the page fault's own push fails the same way, and the
core double-faults. `cr2` is the first push: `rsp` aligned down to 16, less 8.

The syscall, `execve` and signal returns were never exposed: `syscall_handler` turns interrupts off before it returns.

The window is a few instructions wide and is crossed once for each new process or thread, so only a load that starts very
many of them meets it.

## Fix

`cli` as the first instruction of both stubs. `r11` turns interrupts back on in ring 3. Taoxichuan's `enter_user`
(`akuma-ring3-amd64`) had the same shape and got the same line; its window was not reproduced.

**Rule: in ring 0, `IF` is clear from the moment `rsp` holds a user address.**

## Verified

A loop of 100,000 `pause` was put inside the window of `enter_user_mode_forked`, and the boot suite was run with a disk:

| Kernel | 1 core | 2 cores |
|---|---|---|
| Wide window, no fix | the same `#DF`, within 5 s | the same `#DF`, within 5 s |
| Wide window, with `cli` | 853 passed, 0 failed | 863 passed, 0 failed |

Without a disk the suite starts no process, and both kernels pass.

## Open

- The 14:47 reset is very likely the same fault: the same load, and a double fault with no stack of its own is a triple
  fault. That kernel left no record, so it is not proven.
- There is no permanent regression test. The window is too narrow to hit on purpose without the loop.
