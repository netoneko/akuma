# pip install fails with "Function not implemented" (amd64 xattr syscalls)

On 2026-12-01, `pip install flask` into a Python 3.14.8 venv on Akuma amd64
(0.0.9) failed while building markupsafe:

```
error: [('.../MarkupSafe.egg-info/SOURCES.txt', '.../MarkupSafe.egg-info.__bkp__/SOURCES.txt',
  "[Errno 38] Function not implemented: '.../MarkupSafe.egg-info/SOURCES.txt'"), ...]
```

This is not a C build failure. markupsafe's sdist is pure Python at the
metadata step, and the error comes from a filesystem call.

## Cause

1. setuptools' `dist_info` command backs up the `.egg-info` directory with
   `shutil.copytree`, which calls `shutil.copystat` on every file.
2. On Linux, `copystat` calls `os.listxattr` (`_copyxattr`). It tolerates
   `ENOTSUP`, `ENODATA` and `EINVAL`, but not `ENOSYS`, so `ENOSYS` escapes.
3. The amd64 kernel returns `ENOSYS` for `listxattr` (194). Plain
   `os.rename`, `os.link`, `os.utime` and `os.chmod` all work; only
   `listxattr` and the calls built on it (`shutil.copy2`, `copystat`,
   `copytree`) fail.

Minimal reproducer, no pip needed:

```python
import os, shutil
open('a', 'w').write('x')
os.listxattr('a')            # OSError: [Errno 38] Function not implemented
shutil.copy2('a', 'b')       # same
```

Why it is only markupsafe: pip rejects every prebuilt wheel. The platform tag
is `akuma_0_0_9_x86_64`, so the compatible tags are only
`cp314-*-akuma_0_0_9_x86_64`, and no `manylinux`/`musllinux` wheel matches.
Packages that need a build step (sdist only on this tag) hit the `copytree`
path; Flask's other dependencies are pure-Python wheels (`py3-none-any`) and
never do.

## Kernel state

`crates/akuma-syscalls-glue/src/lib.rs` already stubs the xattr family with
`EOPNOTSUPP`, but the range is `nr::SETXATTR..=nr::FREMOVEXATTR` = 5..=16.
That is the AArch64 numbering. On x86_64 the family is:

| call | nr | | call | nr |
|---|---|---|---|---|
| setxattr | 188 | | listxattr | 194 |
| lsetxattr | 189 | | llistxattr | 195 |
| fsetxattr | 190 | | flistxattr | 196 |
| getxattr | 191 | | removexattr | 197 |
| lgetxattr | 192 | | lremovexattr | 198 |
| fgetxattr | 193 | | fremovexattr | 199 |

`crates/akuma-syscalls-glue-amd64` has no xattr handling, so all twelve fall
through to the `unwrap_or(errno::ENOSYS)` in
`crates/akuma-kernel-amd64/src/fd.rs`.

## Fix

Return `-EOPNOTSUPP` (`-95`, `negated::EOPNOTSUPP`, never `!95`) for 188..=199
in the amd64 dispatch, matching the AArch64 arm. Libc and Python callers
already treat `EOPNOTSUPP` as "no xattrs here". Add an amd64 case beside
`syscall_errno_compliance` that pins the numbers, and add the x86_64 numbers
to `akuma-syscalls-linux`'s `nr` table with a range test like
`xattr_range_is_exactly_twelve_calls`.

A real implementation (ext2 `COMPAT_SUPPORTED` already advertises xattr
support) is not needed for this.

## Workaround until then

Make `shutil` ignore `ENOSYS` from `_copyxattr`, and build without isolation
so the shim is loaded (pip's isolated build env overrides `PYTHONPATH`):

```python
# sitecustomize.py, put its directory on PYTHONPATH
import shutil, errno
_orig = shutil._copyxattr
def _copyxattr(src, dst, *, follow_symlinks=True):
    try: _orig(src, dst, follow_symlinks=follow_symlinks)
    except OSError as e:
        if e.errno != errno.ENOSYS: raise
shutil._copyxattr = _copyxattr
```

```sh
venv/bin/python -m pip install setuptools
PYTHONPATH=/path/to/shim venv/bin/python -m pip install --no-build-isolation -r requirements.txt
```

Verified: this installed flask 3.1.3, werkzeug 3.1.9, jinja2 3.1.6, click
8.5.1, itsdangerous 2.2.0, blinker 1.9.0 and markupsafe 3.0.4. markupsafe was
built as a pure-Python wheel (no C speedups).

## Not done

The kernel fix above is not implemented or tested here; this doc records the
diagnosis. The amd64 syscall numbers come from the Linux x86_64 table, not
from a run on Akuma. The `ENOSYS` result for `listxattr` was observed on the
failing machine; the other eleven calls are assumed to behave the same
because the amd64 glue has no arm for them.

Related: [Linux compatibility issues](LINUX_COMPATIBILITY_ISSUES.md).
