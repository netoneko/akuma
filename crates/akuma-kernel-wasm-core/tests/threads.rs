// SPDX-License-Identifier: BSD-2-Clause
// Copyright (C) 2026 Akuma contributors
//! `pthread_create`'s clone and `pthread_join`'s wait: a thread on its own stack and TLS with its own tid and the
//! group's pid, `CLONE_PARENT_SETTID`, and at its `exit` the `CLONE_CHILD_CLEARTID` zero and futex wake that ends the
//! parent's `FUTEX_WAIT` (or makes it `EAGAIN` when the thread was first). The process lives on after the thread.

mod common;
use common::{Insn, SCRATCH, boot, goto, nr, stdout, svc};

const FUTEX: u64 = 98;
const GETTID: u64 = 178;
const FUTEX_WAIT_PRIVATE: u64 = 128;
/// What musl's `pthread_create` passes.
const FLAGS: u64 = 0x7d0f00; // VM FS FILES SIGHAND THREAD SYSVSEM SETTLS PARENT_SETTID CHILD_CLEARTID DETACHED
const STACK: u64 = SCRATCH + 0x800;
const TLS: u64 = 0x1234_5000;
/// The tid word: `CLONE_PARENT_SETTID` writes it, the thread's exit clears it.
const TID: u64 = SCRATCH + 0x100;
const THREAD: usize = 8;
const EAGAIN: i64 = 11;

static PROGRAM: [Insn; 12] = [
    |r| svc(r, nr::CLONE, &[FLAGS, STACK, TID, TLS, TID]),
    |r| {
        match r.x[0].cast_signed() {
            0 => goto(r, THREAD),
            ..0 => return svc(r, nr::EXIT_GROUP, &[3]),
            tid => return svc(r, FUTEX, &[TID, FUTEX_WAIT_PRIVATE, tid.cast_unsigned(), 0, 0, 0]),
        }
        akuma_kernel_wasm_core::machine::Event::Budget
    },
    |r| {
        let ret = r.x[0].cast_signed();
        if ret != 0 && ret != -EAGAIN {
            return svc(r, nr::EXIT_GROUP, &[4]);
        }
        svc(r, nr::WRITE, &[1, TID, 4]) // the cleared word
    },
    |r| svc(r, nr::GETPID, &[]),
    |r| if r.x[0] == 1 { svc(r, nr::EXIT_GROUP, &[0]) } else { svc(r, nr::EXIT_GROUP, &[5]) },
    |_| unreachable!(),
    |_| unreachable!(),
    |_| unreachable!(),
    // The thread: on its stack and TLS, the same pid, its own tid; prints the tid word, then `exit` (not the group).
    |r| {
        if r.sp != STACK || r.tpidr_el0 != TLS {
            return svc(r, nr::EXIT_GROUP, &[6]);
        }
        svc(r, GETTID, &[])
    },
    |r| if r.x[0] > 1 { svc(r, nr::GETPID, &[]) } else { svc(r, nr::EXIT_GROUP, &[7]) },
    |r| if r.x[0] == 1 { svc(r, nr::WRITE, &[1, TID, 4]) } else { svc(r, nr::EXIT_GROUP, &[8]) },
    |r| svc(r, nr::EXIT, &[0]),
];

#[test]
fn thread_runs_exits_and_wakes_the_joiner() {
    assert_eq!(boot(&PROGRAM, b""), 0);
    // The thread printed its tid (2) from the word `CLONE_PARENT_SETTID` wrote; the parent, after the join, zero.
    assert_eq!(stdout(), [2, 0, 0, 0, 0, 0, 0, 0]);
}
