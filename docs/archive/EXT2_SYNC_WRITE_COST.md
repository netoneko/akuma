# Every ext2 write was a synchronous device write

## Symptom

On the yoga7, llama.cpp's model load and context creation were slow only when
the gym benchmark runner ran them. `gym speed` reported context creation at
0.060 s against Pop!_OS's 0.009 s, and load at 0.49–0.62 s against 0.26 s.
The same command run by hand over ssh, with output piped, took 0.012 s and
0.39 s.

## Cause

The runner (`experiments/record.sh`) sends stderr to a file on the ext2 root.
llama writes 1,127 lines (90 KB) there during load and context creation.
`Ext2Filesystem::write_inode_locked` ends every write with `flush_meta`,
which writes the dirty data block and the inode-table block to the device
before the syscall returns. The block cache is write-back
(`EXT2_WRITEBACK_DESIGN.md` D-1), but this per-operation flush keeps the
mount in the `-o sync` durability class.

Measured with `wprobe` (1,000 writes per row):

| Write | Akuma ext2, NVMe (yoga7) | Akuma ext2, virtio (KVM) | Akuma memfs | Linux ext4 |
|---|---:|---:|---:|---:|
| 80 B append | 132 µs | 62 µs | 1.5 µs | 1.3 µs |
| 80 B overwrite | 131 µs | 57 µs | 0.9 µs | 0.7 µs |
| 4 KiB append | 175 µs | 172 µs | 51 µs | 2.8 µs |

## Change

Deferred flushing is a runtime knob, `/dev/power` `ext2_flush_ms=<0..=60000>`.
It is off by default.

- **On:** a file write leaves its blocks dirty in the cache and raises
  `akuma_ext2::FLUSH_PENDING`.
  - The flusher daemon (`crates/akuma-kernel-amd64/src/fsflush.rs`), spawned
    the first time the knob is set, runs `sync_all_filesystems` once per
    period when that flag is up. That is the same flush, with the same
    media barrier, as `sync(2)`.
  - `fsync`, `syncfs`, `sync` and `reboot` flush at once, as before.
  - A crash loses at most one period of writes. That is the class of a
    default (non-`sync`) Linux ext2 mount.
  - The D-2 order (data before allocation metadata) still holds at every
    flush.
- **Off:** every write flushes per call, as before. Writing `0` syncs once,
  so nothing stays dirty.
- **Excluded:** journaled (ext4) mounts keep the per-operation flush.
- **Scope:** only file data writes defer. Creates, renames, truncates and
  other metadata operations still flush per call.

## Verified

- Host tests:
  - `akuma-ext2` `deferred_flush_leaves_writes_for_sync`: no device write
    while deferred, the cache serves the bytes, and `sync` writes them with
    one barrier; a fresh mount reads them back.
  - The 155 other ext2 tests pass, as do the `akuma-power` decode tests.
- KVM: `wprobe` drops from 57–172 µs per write to 1.3–2.5 µs with the knob
  on, and returns to the synchronous figures at `0`.
- yoga7, `gym speed` with stderr to a file, off/on/off/on (2 runs each):

  | | off | on (5000 ms) | Pop Balanced |
  |---|---:|---:|---:|
  | load_s, 1 thread | 0.616 | 0.382 | 0.261 |
  | context_s, 1 thread | 0.059 | 0.014 | 0.009 |
  | load_s, 4 threads | 0.514 | 0.376 | 0.261 |
  | context_s, 4 threads | 0.059 | 0.015 | 0.009 |

## Open

- The default stays synchronous until the user decides on the durability
  trade.
- Metadata operations (create, rename, unlink) still flush per call.
- memfs appends grow slower with file size (51 µs per 4 KiB append).
