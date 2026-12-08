# bubblewrap 0.13: `openat2` and `mount_setattr` were `ENOSYS`

**2026-12-08, amd64 under KVM (and every Akuma kernel: neither call existed in glue).**

## Symptom

`scripts/bwrap_suite.py` against a KVM guest: 10 of 12 cases fail, every one with

```
bwrap: Can't open source /: Function not implemented
```

The same suite on the kernel from before the day's changes failed identically, so it was not a regression of them.
The yoga7's glycin loaders run a different bwrap and were unaffected.

## Cause

With `strace_err` the guest logged `no row for x86_64 nr=437 — returning ENOSYS`. 437 is `openat2`. bubblewrap
0.13.1 opens bind-mount sources through `safe_openat`, which calls `openat2(..., RESOLVE_IN_ROOT |
RESOLVE_NO_MAGICLINKS)` and falls back to a userspace walk on `ENOSYS`, but only when built with
`USE_OPENAT_FALLBACK` (an assumed kernel older than the call). This build is not, so `ENOSYS` is fatal. Glue had no
`openat2` on either architecture.

## Fix 1: `openat2`

- `akuma_syscalls_linux::flags::openat2`: `struct open_how` (a layout test) and the `RESOLVE_*` bits;
  `nr::OPENAT2 = 437`.
- `akuma_vfs::resolve_scoped`: the scoped walk, host-tested (absolute paths, `..` and absolute link targets kept in
  the root by `IN_ROOT` and refused by `BENEATH`; `..` after a link leaves the target, as on Linux; `NO_SYMLINKS`,
  `NO_MAGICLINKS`, the last component, loops).
- Glue: `read_open_how`, `sys_openat2`, `openat2_how`; x86_64 through `akuma-syscalls-glue-amd64::openat2` (the
  flag word's four permuted bits) and the amd64 dispatcher's 437 arm.

**Verified:** a static probe (`openat2.c`, 21 checks: each scope, the size and mode rules, `O_CREAT` under the root,
`O_DIRECTORY` through the permuted bit) passes on the Linux host and on Akuma under KVM with the same output.

## Fix 2: `mount_setattr`

With `openat2` in, bwrap stopped at `mount_setattr() failed at "/newroot": Function not implemented` (442). It sets
`NOSUID|NODEV` (and `RDONLY` for `--ro-bind`) on each bind, recursively, and this build (an assumed kernel of 5.12
or later) has no `mount(MS_REMOUNT)` fallback either.

- `akuma_syscalls_linux::flags::mount_attr`: `struct mount_attr` (layout test), the `MOUNT_ATTR_*` bits;
  `nr::MOUNT_SETATTR = 442`.
- `akuma_vfs::MountSet::set_readonly`: set or clear `MS_RDONLY` on one mount or, recursively, on every mount below
  it, all or nothing; host-tested (a path-component prefix, so `/ab` is not under `/a`).
- Glue: `container::sys_mount_setattr` (the private namespace's builder, the host, or `EPERM`), sharing
  `fs::read_extensible` with `openat2`; the amd64 dispatcher's 442 arm.

**Verified:** `scripts/bwrap_suite.py` on a KVM guest: 11 pass, 0 fail, 1 skip (no codex on the image), from 1 pass
and 10 fail. Two of the eleven needed `/work`, which the suite documents as a prerequisite and the test image lacked.
amd64 boot suite 770/0 (four spawn checks skip when the child exits before its table is read; they skip at random).

## Still open

- `RESOLVE_NO_XDEV` answers `EINVAL`; `NOSUID`/`NODEV`/`NOEXEC` are accepted and not stored.
- x86_64 `sendfile` (40) answered `ENOSYS`: fixed, [`SENDFILE_MISSING.md`](SENDFILE_MISSING.md).
