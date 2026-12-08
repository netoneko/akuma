# Akuma's ext2 wrote over Linux's htree indexes (2026-12-07)

**Status:** fixed in `akuma-ext2`. Roots that are already damaged need an offline `e2fsck -fy`.

## Symptom

`e2fsck -fn` of the yoga7 Akuma root (`nvme0n1p5`, run from Pop after `reboot -f`) reported three corrupt indexed
directories. Every one was a big directory that Akuma's own `cargo` or `go` had written into:

- `/root/.cargo/registry/cache/index.crates.io-*` and `/root/.cargo/registry/src/index.crates.io-*`
- `/usr/lib/go/src/syscall`

```text
HTREE directory inode 5259375 has an invalid root node.
HTREE directory inode 5259375 has an unsupported hash version (28)
HTREE directory inode 5259375 has a tree depth (18) which is too big
Problem in HTREE directory inode 5259375: block #1 has invalid depth (19)
```

The same check found thousands of leaked blocks and inodes and one duplicate entry in `/root/.claude/file-history`.
Those are separate findings and not explained here.

## Cause

- **Who set the flag:** the filesystem has `dir_index`. When Linux writes into a directory larger than one block, it
  converts it to an htree and sets `EXT2_INDEX_FL` (0x1000). The yoga root is written by Linux too: the image
  build and `cycle.py`'s rootfs copy both run from Pop.
- **How Akuma broke it:** Akuma's ext2 keeps directories linear and never looked at the flag.
  - An htree root keeps its index in the slack of block 0's `..` entry, whose `rec_len` covers the rest of the
    block.
  - An inner index block is a single empty entry spanning the block.
  - `add_dir_entry` looks for free space with a linear scan, so it split `..` and wrote the new entry over the
    index root. Its other choice was to fill an index block's empty entry.
- **The result:** the flag still said "indexed", so `e2fsck` and Linux read the new entry's bytes as the index
  (hash version 28 is a byte of a file name), and Linux could miss names during lookups.
- **Not affected:** the journaled ext4 path already refuses inodes with 0x1000 (`unsupported_flags` in
  `read_inode`).

## Fix

`write_dir_range`, through which every directory edit goes (`add_dir_entry`, `remove_dir_entry`), clears
`EXT2_INDEX_FL` when it writes the directory inode back. An unindexed directory is read linearly, and its old index
blocks read as empty entries, so the directory stays valid. Linux rebuilds an index the next time the directory
grows past a block.

## Verified

- New test `crates/akuma-ext2/src/tests/htree.rs`, a host test on a real `mke2fs` image that skips without
  e2fsprogs:
  1. Akuma fills a directory with 300 entries.
  2. `e2fsck -fyD` indexes it.
  3. Akuma adds 40 entries and removes 43.
  4. `e2fsck -fn` must be clean, the flag must be gone, and every name must resolve after a remount.
- Before the fix the test reproduced the yoga's errors: "unsupported hash version (44)", "tree depth (33)".
- `cargo test -p akuma-ext2`: 147 passed, 1 ignored. Clippy shows no new warnings.

## Still open

- **The yoga root's existing damage** needs an offline `e2fsck -fy` from Pop. It clears the three broken indexes
  (the directories stay as linear directories) and returns the leaked blocks and inodes.
- **The leaked blocks and inodes** need their own cause.
- **The duplicate entry** in `/root/.claude/file-history` needs its own cause.
- **Directory `rename`** does not rewrite a moved directory's `..` entry. That was seen while reading this code and
  has not been checked yet.

## Background

- `docs/archive/MKDISK_BUSYBOX_LINK_COUNT.md`: the other offline-image ext2 finding from the same day.
