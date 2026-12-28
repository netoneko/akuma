# Merge gate on a fresh checkout and parallel ext2 tests

Date 2026-12-28.

## Root image probes

On a fresh checkout the Akuma root-image job could start after building
`gateprobe` alone. It searched the checkout's default Cargo build directory
for `hello.elf`, `fdprobe.elf` and `isoprobe.elf`, while the gate built the
kernel in its own target directory. A populated checkout could hide the problem.

Root prep now depends on the amd64 headless build. The gate takes the three
ELFs from the kernel crate's Cargo build-script output and supplies their
directory to `amd64/mkdisk.sh`. `scripts/gate.py --list` shows the dependency.
An explicitly supplied directory missing probes produces an error before
image construction.

## ext2 fixture isolation

G7's warm-cache test sometimes issued device reads after a write. The tiny
cache-cap test wrote to a process-wide cap and left it set. Each of these tests
now chooses its cache cap through the per-mount construction path, keeping
the zero-read and 64-slot assertions.

Repetition also caught an inode-free notification test missing the deferred
notification. The socket and FIFO fixtures obtain pins in the same
process-wide table, which keys by inode number. Those fixtures now take the
same test lock as the explicit pin tests. The filesystem paths and assertions
are the same.

With both fixes, ten runs of the ext2 suite with `slow-tests` and eight test
threads passed 157 tests each.
