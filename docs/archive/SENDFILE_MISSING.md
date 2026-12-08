# `sendfile` did not exist on either kernel

**2026-12-08.**

## Symptom

During the bwrap suite on amd64 the kernel logged `no row for x86_64 nr=40 — returning ENOSYS`. 40 is `sendfile`.
Glue had no `sendfile` at all and `akuma-syscalls-linux::nr` had no `SENDFILE`, so AArch64 answered `ENOSYS` too.
Programs that use it (busybox `cat`, web servers, `cp` in several libcs, Python's `shutil` and `socket.sendfile`)
either fall back to read/write or fail; those that do not check `ENOSYS` fail outright.

## Fix

- `nr::SENDFILE = 71`, an `akuma-syscalls-abi` row (`Sendfile => SENDFILE = 40`), amd64's dispatcher arm, and a
  boot-suite check that 40 hops to 71.
- `fs::sys_sendfile`: reads the regular file `in_fd` through `read_at_open_file` (the `pread64` path) 64 KiB at a
  time and writes each chunk with `fs::write_from`.
- `fs::write_from` is `sys_write`'s body with a `WriteSrc` (user memory, or a kernel slice); `sys_write` validates
  the pointer and calls it, and `pty::write` takes the same source. Every descriptor kind `write` serves is therefore
  a valid `out_fd`; a kernel-served character device takes only user memory and answers `EINVAL` from a kernel source.
- Linux's refusals: `in_fd` not a regular file `EINVAL`, not readable `EBADF`; `out_fd` with `O_APPEND` `EINVAL`;
  a negative `*offset` `EINVAL`.

## Verified

A static probe (`sendfile.c`, 12 checks: file to file with the position advanced, the offset form into a pipe with
`*offset` advanced and the position not, EOF, 300 KB into a Unix socket drained by a child, the five refusals) passes
on the Linux host and on Akuma under KVM. busybox `cat` of a 3 MB file to a pipe and to a file matches its source.
amd64 boot suite green; aarch64 kernel builds.
