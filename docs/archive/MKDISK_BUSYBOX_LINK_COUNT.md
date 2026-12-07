# amd64 root images carried 400 BusyBox names on an inode counted once (2026-12-07)

**Status:** fixed in the image builder. Kernel ext2 was correct. Images already built are still wrong; see
**Existing images** below.

## Symptom

`apk add --initdb firefox` on the amd64 kernel under KVM (the Firefox run of 2026-12-06, see
`FIREFOX_MEMFD_SEALS.md`):

- It installed all 140 packages, then reported 7 errors.
- `/bin/sh` had become a **directory**, so `execve("/bin/sh")` returned `EISDIR`.
- 399 BusyBox applet names were stale.

## Cause

`amd64/mkdisk.sh` gives every BusyBox applet its own `/bin` name with `debugfs -w -R "ln /bin/busybox /bin/<applet>"`.
Unlike `link(2)`, `debugfs ln` adds only a directory entry: it does not raise the inode's `i_links_count`. Every
image the script built therefore had about 400 names on an inode whose count said 1. On a fresh image,
`e2fsck -fn` reports:

```text
Inode 13 ref count is 1, should be 400.  Fix? no
```

The first time anything removes or replaces one of those names (apk installing Alpine's BusyBox renames over
`/bin/busybox`), the kernel does exactly what the count says. It drops the last link and frees the inode with
hundreds of directory entries still naming it. The next `mkdir` reuses the inode, and every surviving applet name,
`/bin/sh` included, now names a directory.

The Firefox image was ext2, so no ext4 path was involved. Akuma's link, unlink and rename-over code handles a
correctly counted file properly. The new tests cover both cases.

`scripts/codex/denver-tool-probe.sh` linked `/bin/sh` the same way.

## Fix

- **Link helper:** `scripts/debugfs-link.sh DEBUGFS IMAGE SOURCE DEST` makes an offline hard link. It refuses an
  existing destination, adds the entry, checks that the destination names the source's inode, raises
  `links_count` by one with `set_inode_field`, and reads the count back. `debugfs` often exits 0 when a command
  failed, so every step is checked.
- **`amd64/mkdisk.sh`:** the applet loop uses the helper. It skips names that already have a dedicated binary
  (`klogd`), where the old loop silently failed on them.
- **`scripts/codex/denver-tool-probe.sh`:** its `/bin/sh` link uses the helper.
- **Regression test:** `crates/akuma-ext2/src/tests/hard_links.rs`, a host test against a real `mke2fs` image (it
  skips without e2fsprogs).
  - With uncounted `debugfs ln` links, an unlink or a rename-over through Akuma's ext2 frees the inode and the next
    `mkdir` reuses it.
  - With counted links, the same operations keep every alias a file and `e2fsck -fn` stays clean.

Found and fixed by a Codex investigation (OpenAI's filter cut off its final report; the reproduction, patch and
logs were complete).

## Verified

- `cargo test -p akuma-ext2`: 146 passed, 1 ignored. The new test fails against the old raw `debugfs ln` loop and
  passes with the helper.
- The full applet loop on a fresh image:
  - Before: `e2fsck` says "ref count is 1, should be 400".
  - After: `e2fsck -fn` is clean.

## Existing images

Every root image `amd64/mkdisk.sh` built before this change is affected. That includes the yoga7
(`overlays/yoga7/build.sh`) and ryzen (`overlays/ryzen/build.sh`) roots, unless their BusyBox names were replaced
since.

- **Check** with the filesystem offline: `e2fsck -fn <device or image>`. A "ref count is 1, should be N" line on the
  BusyBox inode is this bug.
- **Repair:** `e2fsck -fy` sets the count to N. Do this before any package manager replaces BusyBox on that root.
- **Already hit:** if the count was already dropped and the inode reused, the applet names point at a directory.
  Restore them as fresh links or symlinks, as the Firefox image was repaired (`restore-shell.debugfs`).

`overlays/ryzen/build.sh` also `debugfs rm`s overlay paths. Removing an overlay file that shares the BusyBox name
could have freed BusyBox at build time on the old images.

## Background

- `docs/archive/FIREFOX_MEMFD_SEALS.md`: the Firefox run that surfaced it.
