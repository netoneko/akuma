# Paths through a symlinked directory

2026-12-28, both architectures (shared glue). Found by building RustPython in a `box`: a macro lists `crates/pylib/Lib`, a link to `../../Lib/`, and got `Not a directory`.

**Two faults.**

1. `open(link, O_DIRECTORY)` was `ENOTDIR` for a link to a directory, so `ls link/`, `opendir`, Python's `os.listdir` and Rust's `read_dir` failed. `open_refusal` (2026-11-11, `aaeea625`) judged the link and not its target. Also
   `O_CREAT` on a link to a directory gave a descriptor instead of `EISDIR`, and a dangling link `ENOTDIR` instead of `ENOENT`.
2. A call that must not follow the **last** component did not follow links in the **middle** either: `lstat`, `statx` and `utimensat` with `AT_SYMLINK_NOFOLLOW`, `lchown`, `readlink`, `mkdir`, `rmdir`, `unlink`, `rename`, `symlink`,
   `link`, `mkfifo` all failed with `ENOENT` or `ENOTDIR`. `open(l/f, O_CREAT|O_EXCL)` on a file that exists **succeeded**, so two programs could both hold a lock file. `chdir` to a link was `ENOENT`.
   The filesystems' own lookups follow nothing, and these calls handed them the path as it was. Older than the first fault; Alpine has few links to directories.

**Fix.** `akuma_vfs_glue::resolve_parent` follows every component but the last and is used by each of those calls. A path without links costs one more lookup, of its parent. `open_refusal` looks through a final link unless `O_NOFOLLOW` or
`O_EXCL` is set. `chdir` stores the resolved directory, so `getcwd` answers as on Linux, and a file is `ENOTDIR`.

**Verified.** `c_stress/fdrefuse.c` (eight new lines) and `c_stress/midlink.c` (38 lines) print the same on Linux and on Akuma; before, 23 of the 34 lines `midlink` then had were wrong.

**Cost.** Following links asked the filesystem about every prefix of a path, although nearly no path has a link. `names_no_link` now asks about the whole path first: if it is there and not a link, no filesystem went through one. Medians
of two runs in QEMU/KVM, nine components on ext2: `stat` 19.0 -> 5.7 us, `open`+`close` 25.6 -> 12.9, a file that is not there 20.7 -> 10.0; through a link 22 -> 25; `lstat` 5.8 -> 8.0 (its parent check, new).
Found from cargo in a box, all of whose time was in the kernel: 0.75 ms a `stat`, 1.9 ms an `open`.

**Open.** `OverlayFs::find` still asks each layer about each prefix, three questions a time. `..` after a link is still resolved by the text of the path (`l/..` is the directory holding `l`, on Linux the one holding its target).
