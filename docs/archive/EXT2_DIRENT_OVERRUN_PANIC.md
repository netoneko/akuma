# ext2: an overrunning directory entry panicked the kernel (yoga7, 2026-12-13)

## Symptom

On yoga7 (all cores, `init=/bin/herd root=/dev/nvme0n1p5 mt7925wifi`, kernel `93c9b303`), scrolling a page in
`kiosk-chromium` stopped the machine twice in one afternoon. The panel showed

```
[PANIC] crates/akuma-ext2/src/ext2.rs:3329
        range end index 28690 out of range for slice of length 28672
[bkls>] core=5 ticket=1579098 serving=1579097 owner=10 spins=1048576
[BKL] stuck: owner=10 waiter=7 tag=203 serving=1579097 ...
```

and, on the first occurrence, only the aftermath: a TLB shootdown from core 1 that eleven cores never answered
(`[TLB] stuck: 11 peer(s) unacked ... missing=0xffd`, every core's `ticks=` frozen). Neither ssh (Akuma's on 2222)
nor anything else answered; it took the power button. Before the first crash the kiosk zoomed instead of scrolling
and Cmd+Q and Cmd+V did nothing (a modifier the input path thought was still held; not explained yet).

The panic text never reached p5: klogd writes through the same ext2 mount the panic was inside, so boot 82's
`/var/log/ryzen/klog-82.all` ends on ordinary activity. The photograph is the only record.

## Cause

`add_dir_entry` walks a directory's data looking for an entry whose `rec_len` leaves room for the new name, and
trusted `rec_len` as read from the disk. `remove_dir_entry` walked the same chain with the same trust. The read
paths (`parse_directory`, `find_in_dir`) already bounds-checked the name before slicing and only ever read, which
is why `ls` of the same directory worked.

The directory is `/tmp/kiosk-chromium/Default/Cache/Cache_Data` (inode 53721, 7 blocks), Chromium's disk cache.
`e2fsck -fn` from Pop: "Directory inode 53721, block #6, offset 4060: directory corrupted". `debugfs` shows block 6
intact except for one field: the last entry, `d0856a08125182ea_0` at offset 4060, has `rec_len` `0x56e3` (22243)
where the block's end calls for `0x0024` (36). Every other entry of the directory parses. Walking to it, the new
entry was placed at 4060 + 28 and its 18-byte name copied to `[28672, 28690)`: the panic's numbers exactly. So the
bad field was on disk before the panic, and the panic wrote nothing.

The panic happened on core 10 inside the big kernel lock, which the panic path does not release, so every other
core that next wanted the BKL spun on it forever with interrupts off. The TLB report is the same wedge seen from a
core that happened to be mid-shootdown.

**How two bytes became `0x56e3` is not known.** None of the driver's `rec_len` writes can produce it from a valid
directory: a split writes `actual_len` and `rec_len - actual_len` inside one valid record, a merge sums two records
of one block, a new block writes `block_size`. A torn write would not change two bytes in the middle of a sector.
That leaves a stray write into the cached block before it was flushed. The directory's mtime is 13:22 on
2026-12-13, inside boot 82, the first all-cores boot of `93c9b303` (wifi-fixes-2 with the large kernel stacks);
in boot 83 one ssh session failed with `incorrect signature` before a retry worked. Both are consistent with memory
corruption in that kernel and prove nothing on their own.

### The races `e2fsck` found next to it

The same `e2fsck` run reported `Duplicate entry 'e5436d55-...' found` in `/root/.claude/file-history`. That one is
the driver's: `write_file`, `create_dir` and `create_symlink` checked whether the name existed under a read hold,
dropped it, and added the entry under a later write hold, so two creators of one name could both add it. `link`
had been fixed for exactly this in 2026-10 and the others never were. `rename`, `remove_file`, `remove_dir`,
`chmod`, `chown`, `set_times` and `fallocate` resolved their path the same way, before the write hold: an unlink
racing a rename onto the same name removed the *new* entry and dropped a link of the old inode, which the rename
had already freed and which may have been reissued to another file. Chromium's cache renames to `todelete_*` and
unlinks in exactly that pattern.

## Fix

- `DirEntryRaw::parse_checked(data, offset, block_size)` is the entry the two editing walkers read: a nonzero
  `rec_len` must hold the header (and a live entry's name), be a multiple of 4, and stay inside both the data and
  its own block. Anything else is `FsError::Corrupt`, so the `openat(O_CREAT)` or `unlink` fails with an error
  instead of the kernel stopping. Nothing is repaired in place; that is `e2fsck`'s job.
- Every path that adds, removes or rewrites through a name resolves it under the write hold it then edits under
  (`lookup_path_internal` / `lookup_parent_internal`); the unlocked `lookup_parent` is gone.
- `add_dir_entry` refuses a name the directory already holds (`AlreadyExists`), whoever calls it.

## Verification

`akuma-ext2` host tests, 151 pass:

- `an_overrunning_dirent_is_corrupt_not_a_panic` stretches a directory's last entry 16 bytes past its block, then
  expects `Corrupt` from a create and from an unlink, and a working `read_dir`. With the old walk the create
  **succeeded**: it split the overrunning entry and wrote a new name into it, extending the damage.
- `concurrent_creates_of_one_name_leave_one_entry`: eight threads create the same file, 50 rounds. On the old
  `write_file` it failed with duplicate names; now each name appears once.
- `a_directory_never_gets_a_name_twice`: `add_dir_entry` with an existing name is `AlreadyExists`.

## Open

- The stray write (above). If it is the kernel, the next one lands somewhere else; watch for more `e2fsck` damage
  and checksum failures on yoga7's all-cores entry, and compare with the kernel before wifi-fixes-2.
- p5 still holds the damage: `e2fsck -fy /dev/nvme0n1p5` from Pop (p5 unmounted) clears `Cache_Data`'s bad block
  and the duplicate entry.
- A panic inside the BKL wedges every core and the panic text never reaches disk. The panic path should release
  or abandon the BKL and stop the other cores with an NMI/IPI, so the box resets (or `autoreboot` fires) instead
  of spinning, and print the panic once more after the stuck reports so it is not scrolled away.
- The kiosk's stuck-modifier behaviour before the first crash.
