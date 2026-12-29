# A symlink with a 60-byte target was stored in a way e2fsck rejects (2026-12-29)

**Symptom.** `e2fsck -p` on the ryzen box's Akuma partition stopped with
`Symlink /etc/ssl/certs/ca-cert-QuoVadis_Root_CA_3_G3.pem (inode #153419) is invalid` and exit code 4, so the partition
could not be mounted from Linux by a script that checks it first. The link's target,
`/usr/share/ca-certificates/mozilla/QuoVadis_Root_CA_3_G3.crt`, is exactly 60 bytes.

**Cause.** An ext2 inode has a 60-byte window for a short symlink target. The format keeps the last byte for a NUL, so
the longest inline target is 59 bytes and one of 60 takes a data block. `akuma-ext2` stored targets of up to and
including 60 bytes inline. Akuma read them back correctly, which is why nothing in the guest showed it; `e2fsck` calls
such a link invalid and, when allowed to repair, deletes it.

**Fix.** `create_symlink` stores a target inline only when it is shorter than `FAST_SYMLINK_MAX` (60). Reading and
deleting still accept a 60-byte inline target, because disks written by older kernels have them.

**Verified.** `a_60_byte_symlink_target_takes_a_block` (58, 59, 60 and 61 bytes) fails on the old rule and passes on the
new one; the crate's host tests pass. The error was reproduced on a scratch image built with `debugfs`.

**Still open.** Disks written before this fix keep their 60-byte links until they are recreated. Letting `e2fsck -y`
repair such a disk deletes them, so note each path and target first and recreate the links afterwards.
