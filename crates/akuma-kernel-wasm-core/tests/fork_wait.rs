// SPDX-License-Identifier: BSD-2-Clause
// Copyright (C) 2026 Akuma contributors
//! `clone(SIGCHLD)` then `wait4`: the eager address-space copy, the child's 0 return, the zombie, and the status
//! word copied out to the parent's memory (printed so the test can see it).

mod common;
use common::{Insn, SCRATCH, boot, goto, nr, stdout, svc};

const SIGCHLD: u64 = 17;
const CHILD: usize = 5;

static PROGRAM: [Insn; 6] = [
    |r| svc(r, nr::CLONE, &[SIGCHLD, 0, 0, 0, 0]),
    |r| {
        if r.x[0] == 0 {
            goto(r, CHILD);
            return akuma_kernel_wasm_core::machine::Event::Budget;
        }
        svc(r, nr::WAIT4, &[u64::MAX, SCRATCH, 0, 0]) // wait4(-1, &status, 0, NULL)
    },
    |r| if r.x[0].cast_signed() > 1 { svc(r, nr::WRITE, &[1, SCRATCH, 4]) } else { svc(r, nr::EXIT_GROUP, &[1]) },
    |r| svc(r, nr::EXIT_GROUP, &[0]),
    |_| unreachable!(),
    // The child.
    |r| svc(r, nr::EXIT, &[7]),
];

#[test]
fn fork_exit_wait() {
    assert_eq!(boot(&PROGRAM, b""), 0);
    // WEXITSTATUS 7: `7 << 8`, little-endian.
    assert_eq!(stdout(), [0, 7, 0, 0]);
}
