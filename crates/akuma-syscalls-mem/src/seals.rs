//! memfd file seals: which seals a new memfd starts with, whether `F_ADD_SEALS` may add more, and whether a write,
//! truncate, `fallocate` or shared-writable `mmap` may proceed under a file's seals.
//!
//! Seals belong to the file, not to one descriptor: every `dup`, `fork` and `SCM_RIGHTS` copy reads and adds to the
//! same set. Where that set lives (the descriptor's shared cell) and the file size each check needs are the
//! kernel's; this module only decides. A file with no seal set (anything but a memfd) answers `EINVAL` to both
//! `fcntl` commands, as a non-shmem file does on Linux.
//!
//! Firefox is the first program here that reads the seals back: its parent seals the shared memory it hands a
//! child (`F_SEAL_SHRINK | F_SEAL_GROW`, then `F_SEAL_FUTURE_WRITE` for a read-only copy), and the child refuses to
//! map memory whose `F_GET_SEALS` does not show them ("Shared memory PlatformHandle is not safe to map").
//!
//! # Known divergences from Linux
//!
//! 1. Adding `F_SEAL_WRITE` while a shared writable mapping of the file exists succeeds; Linux answers `EBUSY`. The
//!    kernel does not count a file's writable mappings, so the caller cannot ask. `F_SEAL_FUTURE_WRITE` (what
//!    Firefox and other recent users take) has no such check on Linux either.
//! 2. `mprotect` adding `PROT_WRITE` to an existing shared mapping of a write-sealed memfd is not refused here.

use akuma_primitives::errno::negated::{EINVAL, EPERM};
use akuma_syscalls_linux::flags::fcntl::seal::{
    ALL, F_SEAL_EXEC, F_SEAL_FUTURE_WRITE, F_SEAL_GROW, F_SEAL_SEAL, F_SEAL_SHRINK, F_SEAL_WRITE,
};
use akuma_syscalls_linux::flags::falloc::{FALLOC_FL_KEEP_SIZE, FALLOC_FL_PUNCH_HOLE};
use akuma_syscalls_linux::flags::memfd::{MFD_ALLOW_SEALING, MFD_NOEXEC_SEAL};

/// Seals that stop the contents changing through a write or a new shared-writable mapping.
const NO_WRITE: u32 = F_SEAL_WRITE | F_SEAL_FUTURE_WRITE;

/// The seals a memfd made with `memfd_create(.., flags)` starts with.
///
/// Without `MFD_ALLOW_SEALING` it is born sealed against sealing, so `F_ADD_SEALS` answers `EPERM` and
/// `F_GET_SEALS` reports `F_SEAL_SEAL`. `MFD_NOEXEC_SEAL` implies `MFD_ALLOW_SEALING` and adds `F_SEAL_EXEC`.
#[must_use]
pub const fn initial(memfd_flags: u32) -> u32 {
    if memfd_flags & MFD_NOEXEC_SEAL != 0 {
        F_SEAL_EXEC
    } else if memfd_flags & MFD_ALLOW_SEALING != 0 {
        0
    } else {
        F_SEAL_SEAL
    }
}

/// `F_ADD_SEALS`: the file's seals after adding `requested` to `current`.
///
/// # Errors
/// `EINVAL` (negated, in syscall-return form) for a bit Linux does not define; `EPERM` once `F_SEAL_SEAL` is set.
pub const fn add(current: u32, requested: u64) -> Result<u32, u64> {
    if requested & !(ALL as u64) != 0 {
        return Err(EINVAL);
    }
    if current & F_SEAL_SEAL != 0 {
        return Err(EPERM);
    }
    Ok(current | requested as u32)
}

/// `write`/`pwrite` of bytes ending at `end` into a file `size` bytes long.
///
/// # Errors
/// `EPERM` under a write seal, or under `F_SEAL_GROW` when the write would extend the file. The whole write is
/// refused, as on Linux, not shortened to the old end.
pub const fn write(seals: u32, end: u64, size: u64) -> Result<(), u64> {
    if seals & NO_WRITE != 0 || (seals & F_SEAL_GROW != 0 && end > size) {
        Err(EPERM)
    } else {
        Ok(())
    }
}

/// `ftruncate` of a file `size` bytes long to `len`.
///
/// # Errors
/// `EPERM` when the change is a shrink under `F_SEAL_SHRINK` or a growth under `F_SEAL_GROW`.
pub const fn truncate(seals: u32, size: u64, len: u64) -> Result<(), u64> {
    if (len < size && seals & F_SEAL_SHRINK != 0) || (len > size && seals & F_SEAL_GROW != 0) {
        Err(EPERM)
    } else {
        Ok(())
    }
}

/// `fallocate(mode)` over `[offset, end)` of a file `size` bytes long.
///
/// # Errors
/// `EPERM` for a hole punch under a write seal (it changes the contents), and for an allocation that would extend
/// the file under `F_SEAL_GROW` (`FALLOC_FL_KEEP_SIZE` does not extend it).
pub const fn fallocate(seals: u32, mode: i32, end: u64, size: u64) -> Result<(), u64> {
    if mode & FALLOC_FL_PUNCH_HOLE != 0 {
        return if seals & NO_WRITE != 0 { Err(EPERM) } else { Ok(()) };
    }
    if seals & F_SEAL_GROW != 0 && mode & FALLOC_FL_KEEP_SIZE == 0 && end > size {
        Err(EPERM)
    } else {
        Ok(())
    }
}

/// A new `MAP_SHARED` mapping with `PROT_WRITE`.
///
/// # Errors
/// `EPERM` under a write seal (`F_SEAL_FUTURE_WRITE` too: it lets older mappings keep writing, not new ones).
pub const fn map_shared_writable(seals: u32) -> Result<(), u64> {
    if seals & NO_WRITE != 0 { Err(EPERM) } else { Ok(()) }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_memfd_without_allow_sealing_is_born_sealed() {
        assert_eq!(initial(0), F_SEAL_SEAL);
        assert_eq!(add(initial(0), u64::from(F_SEAL_GROW)), Err(EPERM));
    }

    #[test]
    fn allow_sealing_starts_empty_and_noexec_seal_starts_exec_sealed() {
        assert_eq!(initial(MFD_ALLOW_SEALING), 0);
        assert_eq!(initial(MFD_NOEXEC_SEAL), F_SEAL_EXEC);
        assert_eq!(initial(MFD_NOEXEC_SEAL | MFD_ALLOW_SEALING), F_SEAL_EXEC);
    }

    /// Firefox's sequence, as the Codex KVM trace recorded it: `F_ADD_SEALS(0x6)`, then `F_ADD_SEALS(0x17)`.
    #[test]
    fn firefox_sequence_accumulates_and_then_locks() {
        let s = add(0, 0x6).unwrap();
        assert_eq!(s, F_SEAL_SHRINK | F_SEAL_GROW);
        let s = add(s, 0x17).unwrap();
        assert_eq!(s, F_SEAL_SEAL | F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_FUTURE_WRITE);
        assert_eq!(add(s, 0), Err(EPERM));
    }

    #[test]
    fn unknown_bits_are_einval_even_on_a_sealed_file() {
        assert_eq!(add(0, 0x40), Err(EINVAL));
        assert_eq!(add(F_SEAL_SEAL, 1 << 32), Err(EINVAL));
    }

    #[test]
    fn grow_refuses_only_writes_past_the_end() {
        assert_eq!(write(F_SEAL_GROW, 4096, 4096), Ok(()));
        assert_eq!(write(F_SEAL_GROW, 4097, 4096), Err(EPERM));
        assert_eq!(write(F_SEAL_SHRINK, 1 << 20, 0), Ok(()));
    }

    #[test]
    fn write_seals_refuse_every_write_and_new_shared_writable_map() {
        for s in [F_SEAL_WRITE, F_SEAL_FUTURE_WRITE] {
            assert_eq!(write(s, 1, 4096), Err(EPERM));
            assert_eq!(map_shared_writable(s), Err(EPERM));
        }
        assert_eq!(map_shared_writable(F_SEAL_SHRINK | F_SEAL_GROW | F_SEAL_SEAL), Ok(()));
    }

    #[test]
    fn truncate_checks_direction() {
        assert_eq!(truncate(F_SEAL_SHRINK, 8192, 4096), Err(EPERM));
        assert_eq!(truncate(F_SEAL_SHRINK, 4096, 8192), Ok(()));
        assert_eq!(truncate(F_SEAL_GROW, 4096, 8192), Err(EPERM));
        assert_eq!(truncate(F_SEAL_GROW, 8192, 4096), Ok(()));
        assert_eq!(truncate(F_SEAL_SHRINK | F_SEAL_GROW, 4096, 4096), Ok(()));
        // Write seals do not stop a size change: Linux checks only SHRINK/GROW for `ftruncate`.
        assert_eq!(truncate(F_SEAL_WRITE, 4096, 0), Ok(()));
    }

    #[test]
    fn fallocate_punch_needs_no_write_seal_and_growth_needs_no_grow_seal() {
        assert_eq!(fallocate(F_SEAL_FUTURE_WRITE, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, 10, 4096), Err(EPERM));
        assert_eq!(fallocate(F_SEAL_GROW, FALLOC_FL_PUNCH_HOLE | FALLOC_FL_KEEP_SIZE, 10, 4096), Ok(()));
        assert_eq!(fallocate(F_SEAL_GROW, 0, 8192, 4096), Err(EPERM));
        assert_eq!(fallocate(F_SEAL_GROW, FALLOC_FL_KEEP_SIZE, 8192, 4096), Ok(()));
        assert_eq!(fallocate(F_SEAL_GROW, 0, 4096, 4096), Ok(()));
    }
}
