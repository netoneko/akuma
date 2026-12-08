// SPDX-License-Identifier: BSD-2-Clause
// Copyright (C) 2026 Akuma contributors
//! musl's `posix_spawn` child, `clone(CLONE_VM | CLONE_VFORK | SIGCHLD, stack)`: served as a fork whose child enters
//! on `stack` (MicroPython's `os.system` answered `ENOSYS` before), while a thread clone is still `ENOSYS`.

mod common;
use common::{Insn, SCRATCH, boot, goto, nr, stdout, svc};

const SIGCHLD: u64 = 17;
const CLONE_VM: u64 = 0x100;
const CLONE_SIGHAND: u64 = 0x800;
const CLONE_VFORK: u64 = 0x4000;
const CLONE_THREAD: u64 = 0x1_0000;
const ENOSYS: i64 = 38;
/// The child's stack: inside the image's writable scratch page, away from the status word at `SCRATCH`.
const STACK: u64 = SCRATCH + 0x800;
const WAIT: usize = 3;
const CHILD: usize = 7;

static PROGRAM: [Insn; 9] = [
    // A thread is not served.
    |r| svc(r, nr::CLONE, &[CLONE_VM | CLONE_SIGHAND | CLONE_THREAD, STACK, 0, 0, 0]),
    |r| {
        if r.x[0].cast_signed() != -ENOSYS {
            return svc(r, nr::EXIT_GROUP, &[2]);
        }
        svc(r, nr::CLONE, &[CLONE_VM | CLONE_VFORK | SIGCHLD, STACK, 0, 0, 0])
    },
    |r| {
        match r.x[0].cast_signed() {
            0 => goto(r, CHILD),
            ..0 => return svc(r, nr::EXIT_GROUP, &[3]),
            _ => goto(r, WAIT),
        }
        akuma_kernel_wasm_core::machine::Event::Budget
    },
    // Its own slot: a blocked `wait4` is restarted by running this slot again.
    |r| svc(r, nr::WAIT4, &[u64::MAX, SCRATCH, 0, 0]),
    |r| if r.x[0].cast_signed() > 1 { svc(r, nr::WRITE, &[1, SCRATCH, 4]) } else { svc(r, nr::EXIT_GROUP, &[1]) },
    |r| svc(r, nr::EXIT_GROUP, &[0]),
    |_| unreachable!(),
    // The child: on the stack it was given, it exits 7; anywhere else, 9.
    |r| {
        let status = if r.sp == STACK { 7 } else { 9 };
        svc(r, nr::EXIT, &[status])
    },
    |_| unreachable!(),
];

#[test]
fn spawn_clone_runs_on_its_stack_and_thread_is_enosys() {
    assert_eq!(boot(&PROGRAM, b""), 0);
    // WEXITSTATUS 7: the child ran on `STACK`.
    assert_eq!(stdout(), [0, 7, 0, 0]);
}
