# Zero-length I/O with Rust's dangling pointer answered EFAULT (2026-12-25)

Closes `proposals/FUTURE_WORK.md` K3. Both main kernels and every kernel that runs glue (the check is in
`akuma-user-access`).

## Symptom

`write(fd, (void *)1, 0)` answered `-EFAULT` on Akuma and `0` on Linux, for pipes, regular files and `/dev/null`;
so did `pwrite64`, a zero-length `send`/`recv` on an AF_UNIX datagram socket, `getdents64(fd, 1, 0)` (Linux:
`ENOTDIR` for a file) and `getcwd(1, 0)` (Linux: `ERANGE`). Address 1 is what Rust passes for every empty slice
(`NonNull::dangling`), so `file.write(&[])` and `socket.send(&[])` failed. `read` already answered 0: its arm
checks the length first. `sys_getrandom` had been fixed alone for the same reason.

## Cause

glue validates a syscall's buffer with `validate_user_ptr` before running the call, and its body,
`akuma_user_access::validate_user_range`, judged the pointer even for a zero-length range: `user_range_ok` refuses the
null page, and address 1 is in it.

## Fix

`validate_user_range` returns `true` for `len == 0` before any check: nothing will be read or written through the
range. `user_range_ok`, the side-effect-free half the copy helpers use, still judges the pointer (its own test pins
that), and the amd64 `uaccess` copies already return early for an empty copy. Host test:
`validating_a_zero_length_range_never_fails`.

## Verification

`userspace/probes/forktest/c_stress/zerolen.c` issues 27 zero-length calls with address 1 and prints each result;
Linux is the reference. Before: 9 differ. After, on amd64 under KVM: every call Akuma serves matches Linux
(read/write/pread/pwrite on a pipe, a file and `/dev/null`, readv/writev, send/recv/sendto/recvfrom/sendmsg/recvmsg
on a stream socket, getrandom, getdents64, readlink, getcwd), and a zero-length read consumes no data. amd64 boot
suite 858/0, AArch64 boot suite 302 passed, none failed.

## Still open

The probe found calls amd64 does not serve at all (`FUTURE_WORK` K5): `socketpair(AF_UNIX, SOCK_DGRAM)` answers
`EAFNOSUPPORT` (the probe's datagram lines report `ENOTSOCK` on the fds it never got), and `preadv`, `pwritev` and
`copy_file_range` are `ENOSYS`.
