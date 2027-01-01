# A path through a regular file was "no such file", and `statfs` answered for paths that are not there

Found 2026-12-31 by the test of a file-editing tool on the yoga7: it expects `ENOTDIR` for `t/x` with `t` a regular
file, and Akuma said `ENOENT`. **Status: FIXED** in `akuma-syscalls-glue` (every kernel).

## Symptom

`tt` is a regular file, `ln` a link to it, `gone` does not exist. The same script on Linux 7.2 and on Akuma 0.0.10 (ext2
and the memory filesystem alike):

| call | Linux, `tt/x` `tt/x/y` `ln/x` | Akuma 0.0.10 |
|---|---|---|
| `stat`, `lstat`, `open`, `opendir`, `access`, `readlink`, `utimensat`, `chown` | `ENOTDIR` | `ENOENT` |
| `open(O_CREAT)` | `ENOTDIR` | `ENOTDIR` for `tt/x`, `ENOENT` for `tt/x/y` |
| `statfs` | `ENOTDIR`; `ENOENT` for `gone/x` | success, for all of them |
| `unlink`, `mkdir`, `rmdir`, `rename`, `link`, `symlink`, `chmod`, `truncate`, `chdir`, `execve` | `ENOTDIR` | `ENOTDIR` |

`ENOENT` tells a program to make the missing part and try again; `ENOTDIR` tells it that can never work.

## Cause

The filesystems were right: ext2's and the memory filesystem's walks return `NotADirectory` for a component that is
not a directory. The handlers in the first rows asked `exists()`, which is a `bool`, or dropped the error of
`metadata()`, and then returned a fixed `ENOENT`. `statfs` asked only which mount the path would be on.

## Fix

`fs::missing(path)` looks a path up once more after a miss and says why it is not there. All the handlers that returned
the fixed `ENOENT` return it: `openat` (the file and its parent), `newfstatat`, `statx`, `faccessat2`, `readlinkat`,
`fchownat`, `utimensat`, `linkat`, `chroot`. A path that is there costs nothing more. `statfs` resolves links and
refuses a path that is not there.

## Verification

`scripts/gate/gateprobe` has a check, `path_errors`: seven calls on five paths, and three creates. It passes on Linux, and
`scripts/gate.py` runs it on every amd64 kernel.

## Open

A trailing slash on a regular file (`tt/`) is dropped when the path is made canonical, so `stat`, `open`, `unlink` and
others act on `tt`. Linux answers `ENOTDIR` (`EISDIR` for `open(O_CREAT)`). `proposals/FUTURE_WORK.md` PL1.
