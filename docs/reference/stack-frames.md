# Kernel stack frames

**Grade B** — the ratchet is enforced by the gate; the large frames it tracks are still
being reduced (`proposals/FUTURE_WORK.md` § Kernel stack frames).

## The stacks

| kernel | thread | size | guard page |
|---|---|---:|---|
| amd64 | every task slot (kernel and trap stack each) | 32 KiB (`sched::STACK_SIZE`) | none |
| amd64 | a large task (`spawn_daemon_large`, `spawn_daemon_on_large`) | 128 KiB (`Platform::LARGE_STACK_SIZE`) | none |
| amd64 | boot thread | 256 KiB | none |
| aarch64 | system and user-thread kernel stacks | 512 KiB (`src/config.rs`) | canary only |

A stack with no guard page does not fault on overflow; it writes over the heap below it.

## Rules

- **Keep a buffer or table of more than a few hundred bytes off the stack.** Put it in a
  static (behind its lock), a per-slot static, or the heap object that owns it, and borrow it.
  A function reserves its whole frame in its prologue on every call, whether or not the
  branch that uses the buffer runs.
- **Do not build a big struct by value and then move it.** `Process::fresh() -> Self`,
  `Arc::new(Shared { .. })` and `*slot = EMPTY_SLOT` each put a full copy in the caller's
  frame. Write fields in place.
- **A daemon whose chains need more than 32 KiB runs on a large stack** (amd64
  `sched::spawn_daemon_large` / `spawn_daemon_on_large`). On them: the KVM VM task and vCPU
  workers, the MT7925 and rtw89 wifi daemons. Measure before choosing
  (`--chains`, below); a large stack is per slot, set once and kept, so only the slots that
  run a large task pay for it. Every reader of a slot's stacks goes through
  `Machine::active_stacks`.

## The gate: `scripts/check_stack_frames.py`

Disassembles built kernel images (both architectures) with the pinned toolchain's
`llvm-objdump`, measures each function's frame from its prologue, and holds every frame of
2 KiB or more to `docs/reference/stack-budget.json`. A new frame over the threshold, or a
frame over its budget, fails. `scripts/gate.py` runs it as `static:check_stack_frames` over
every kernel it builds.

```bash
python3 scripts/check_stack_frames.py                  # check $GATE_DIR/kernels/* (gate output)
python3 scripts/check_stack_frames.py IMAGE...         # check given images
python3 scripts/check_stack_frames.py --update         # rewrite the budget; a decrease ratchets down
python3 scripts/check_stack_frames.py --report 25 IMG  # the 25 largest frames
python3 scripts/check_stack_frames.py --chains 5 IMG   # the 5 deepest direct-call chains
```

- Only the full set of gate kernels reports a frame as smaller or gone; a subset of images
  checks growth only, and `--update` on a subset changes only the functions it measured.
- Chains follow direct calls only, so a chain's total is a **lower bound** on the stack a
  path needs; indirect calls and the interrupt frame come on top.
- To land a frame that has to grow, run `--update` so the budget diff carries the increase
  into review, with the reason in the commit message.

## Background

- [`../archive/KERNEL_STACK_FRAMES.md`](../archive/KERNEL_STACK_FRAMES.md): the audit, the
  KVM VM task's 33.5 KiB chain on a 32 KiB stack, and what is still open.
