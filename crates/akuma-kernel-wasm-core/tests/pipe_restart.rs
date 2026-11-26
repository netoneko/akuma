// SPDX-License-Identifier: BSD-2-Clause
// Copyright (C) 2026 Akuma contributors
//! Blocking is a restart: the parent `read`s an empty pipe before the child has written, blocks, and the kernel
//! rewinds `pc` onto the `SVC`; once the child writes, the same instruction runs again and returns the bytes.

use std::sync::atomic::{AtomicU32, Ordering};

mod common;
use akuma_kernel_wasm_core::machine::Event;
use common::{DATA, Insn, SCRATCH, boot, goto, nr, stdout, svc};

const SIGCHLD: u64 = 17;
const CHILD: usize = 8;
/// `pipe2` hands out the lowest free fds; 0..2 are the console.
const RD: u64 = 3;
const WR: u64 = 4;
const BUF: u64 = SCRATCH + 0x100;

static READS: AtomicU32 = AtomicU32::new(0);

static PROGRAM: [Insn; 10] = [
    |r| svc(r, nr::PIPE2, &[SCRATCH, 0]),
    |r| if r.x[0] == 0 { svc(r, nr::CLONE, &[SIGCHLD, 0, 0, 0, 0]) } else { svc(r, nr::EXIT_GROUP, &[1]) },
    |r| {
        if r.x[0] == 0 {
            goto(r, CHILD);
            return Event::Budget;
        }
        r.pc += 4;
        Event::Budget
    },
    // The parent runs first (slot order) and finds the pipe empty.
    |r| {
        READS.fetch_add(1, Ordering::Relaxed);
        svc(r, nr::READ, &[RD, BUF, 16])
    },
    |r| if r.x[0] == 5 { svc(r, nr::WRITE, &[1, BUF, 5]) } else { svc(r, nr::EXIT_GROUP, &[2]) },
    |r| svc(r, nr::WAIT4, &[u64::MAX, 0, 0, 0]),
    |r| svc(r, nr::EXIT_GROUP, &[0]),
    |_| unreachable!(),
    // The child.
    |r| svc(r, nr::WRITE, &[WR, DATA, 5]),
    |r| svc(r, nr::EXIT, &[0]),
];

#[test]
fn blocked_read_restarts() {
    assert_eq!(boot(&PROGRAM, b"pipe!"), 0);
    assert_eq!(stdout(), b"pipe!");
    assert!(READS.load(Ordering::Relaxed) >= 2, "the read never blocked: {} runs", READS.load(Ordering::Relaxed));
}
