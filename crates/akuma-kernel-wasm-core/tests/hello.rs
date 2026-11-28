// SPDX-License-Identifier: BSD-2-Clause
// Copyright (C) 2026 Akuma contributors
//! Load an image, `write` a string out of its data segment, `exit_group`: ELF loading, the address space, the
//! syscall path, the console and the exit status.

mod common;
use common::{DATA, Insn, boot, nr, stdout, svc};

static PROGRAM: [Insn; 3] = [
    |r| svc(r, nr::WRITE, &[1, DATA, 6]),
    // write returned the count
    |r| if r.x[0] == 6 { svc(r, nr::EXIT_GROUP, &[42]) } else { svc(r, nr::EXIT_GROUP, &[1]) },
    |_| unreachable!("exit_group returned"),
];

#[test]
fn write_then_exit() {
    assert_eq!(boot(&PROGRAM, b"hello\n"), 42);
    assert_eq!(stdout(), b"hello\n");
}
