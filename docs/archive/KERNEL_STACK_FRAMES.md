# Kernel stack frames: the audit, the ratchet and large-stack tasks (2026-12-13)

## What started it

Boot 80 on the yoga7 (`WIFI_RX_STALL.md` § Boot 80) never joined the home network: the
24-entry wifi scan table filled with 2.4 GHz access points before the sweep reached any
5 GHz channel, so the home AP was never in it. The fix (`dbff3ba6`) made a full table evict
its weakest entry that is not of the wanted network, and the follow-up (`dce64383`) raised
the table to 256 entries.

At 256 entries `[Bss; MAX_BSS]` and `[Extra; MAX_BSS]` are about 11 KiB each, and the code
that built the table kept both on the stack: a local in the scan loop of the MT7925 daemon
and the rtw89 sweep, and copies in `write_status`. On amd64 a kernel thread's stack is
32 KiB (`akuma_kernel_amd64::sched::STACK_SIZE`), allocated from the heap, **with no guard
page**: an overflow writes over whatever heap allocation sits below the stack, and nothing
faults. `dce64383` moved the tables into statics and renders the status page in place.

The user's question was the right one: *does this pattern exist elsewhere?* A function
reserves its whole frame in its prologue, so a by-value struct, a fixed array local or a
struct-update temporary (`Slot { .., ..EMPTY }`) costs its full size on every call, and
nothing in the source shows it.

## How it was measured

Disassemble each built kernel with the pinned toolchain's `llvm-objdump` and read each
function's prologue:

- amd64: the pushes plus `sub $N, %rsp`. A frame over a page is a stack-probe loop
  (`mov %rsp,%r11; sub $N,%r11; sub $0x1000,%rsp; ...; cmp %r11,%rsp`); its size is the
  `%r11` bound, not the page steps (counting the steps overstated fbcon by 4 KiB).
- aarch64: pre-indexed `stp/str ..., [sp, #-N]!` plus `sub sp, sp, #N(, lsl #12)`, with
  `ldr xzr, [sp]` probes. Shrink-wrapping can put the prologue after an early-return
  branch, so the scan does not stop at the first branch.

Direct `call`/`bl` edges give call chains whose frame sum is a **lower bound** on the stack a
path needs: indirect calls, trait objects and an interrupt frame on top are not counted.

That is now `scripts/check_stack_frames.py` (`38f4a8e6`), with the rule in
[`../reference/stack-frames.md`](../reference/stack-frames.md).

## What it found (17 gate kernels, branch `wifi-fixes-2`)

96 frames of 2 KiB or more on amd64, 56 on aarch64. The ones that matter are the frames on
a 32 KiB amd64 stack:

| frame | bytes | runs on |
|---|---:|---|
| `akuma_kvm_amd64::linux::machine::run` | 22664 | the VM task (32 KiB) |
| rtw89 `bring_up` (also the `Card::restart` path) | ~10500 | boot thread; the daemon on restart |
| `mt7925_sta::daemon` | 8424 | the MT7925 daemon (32 KiB) |
| `akuma_seccomp::check_scratch` (`[u16; MAX_INSNS]`) | 8216 | any syscall's thread (`seccomp(2)`) |
| kvm `tun::open`, `api::destroy_vm`, `take_gateway` | ~7200 each | syscall / VM task |
| `rtw89_sta::daemon` | 6360 | the rtw89 daemon (32 KiB) |
| `thread::drain` | 6224 | exit path |
| `pend_signal_to_group`, `live_group_threads` (two `[_; MAX_PROCESSES]` arrays, 512 slots) | 6208 | `kill(2)`, group exit |
| `Process::fresh`, `fork_process_into`, `vfork_process` (a `Process` by value) | ~5500 | `fork`/`vfork`/`clone` |

Chains, amd64:

- **`ctl::vm_task -> machine::run -> serve -> Relay::poll -> shuttle -> ...` = 33544 B**, over
  the VM task's 32 KiB before any indirect call. This was a real overflow, not a margin
  problem: a service guest with a relay could write past its stack into the heap.
- `rtw89_sta::daemon -> join_wanted -> sweep -> ...` = 30528 B, inside 32 KiB by under 2 KiB.
- The deepest syscall chain is about 20 KiB.

Boot-only frames run on the 256 KiB boot stack and are not a risk today: fbcon
`init_console` (100360 B), `wifi::init`, `hda::init`, `mt7925::init`, `kmain`. On aarch64,
system and user-thread kernel stacks are 512 KiB (`src/config.rs`), so the same frames there
(seccomp 8240, `fork_process_into` 5712, smoltcp init 5728) have room.

## What changed

1. **The ratchet** (`38f4a8e6`): `scripts/check_stack_frames.py` holds every frame of 2 KiB
   or more to `docs/reference/stack-budget.json`; `scripts/gate.py` runs it as
   `static:check_stack_frames` over every kernel it builds.
2. **Large-stack tasks (amd64).** `akuma-sched-amd64` gives a slot a second, set-once stack
   pair of `Platform::LARGE_STACK_SIZE` (128 KiB, kernel and trap stack each) the first
   time a large task lands on it; `Machine::active_stacks` names the pair in use, and the
   canary checks and stack tops read through it. The kernel exports `spawn_daemon_large`
   and `spawn_daemon_on_large` to the drivers. On them now: the KVM VM task (`ctl.rs`), its
   vCPU workers (`linux/machine.rs`), and both wifi daemons (`mt7925_sta`, `rtw89_sta`).
   Only those slots pay the 256 KiB; every other thread keeps 32 KiB. The user chose this
   over raising `STACK_SIZE` for everything when `kvm` is built in, which would have cost
   every slot and put a driver `cfg` in the machine half.

## Verification

- The amd64 kernels that use `akuma-sched-amd64` built: headless, ryzen (with `kvm` and
  `wifi`), taoxichuan, shanghai, denver-jvm; `akuma-sched-amd64` host tests pass.
- `scripts/check_stack_frames.py` is green over all 17 gate kernels.
- Not yet booted with a service guest on the ryzen, which is the only place the 33.5 KiB chain runs.

## Still open

The large stacks treat the symptom for the tasks that need them; the frames themselves are
still large. In order of exposure (each is in `proposals/FUTURE_WORK.md` § Kernel stack frames):

- `machine::run` builds `Platform`, the `[VcpuCtl; 4]` array and `Shared` on the stack
  before moving them into an `Arc`; building them in place takes ~20 KiB off the VM task.
- `seccomp::check_scratch` (8 KiB on a syscall's 32 KiB stack): a per-thread or locked
  static scratch.
- `for_each_live_group_thread`'s two 512-entry arrays (6 KiB, on `kill(2)`): a static
  under the process-table lock, or two passes with no buffer.
- `Process::fresh` returns a `Process` by value and the fork paths move it into a box:
  build it in the box.
- `thread::drain`, kvm `tun::open`/`destroy_vm`/`take_gateway`, `rtw89 bring_up` on the
  restart path.
- amd64 kernel stacks have no guard page; a guard page per stack would turn every one of
  these into a fault instead of heap corruption.

## Background

- [`WIFI_RX_STALL.md`](WIFI_RX_STALL.md) § Boot 80, the scan-table incident that led here.
- [`../reference/stack-frames.md`](../reference/stack-frames.md), the rule and the ratchet.
