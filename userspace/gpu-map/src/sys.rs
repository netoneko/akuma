//! The handful of system calls the GPU driver makes, made directly (`syscall`).
//!
//! The crate needs neither `libakuma` nor a libc: the same code runs in Akuma's static tools and inside a
//! musl process that loaded the HIP shim. Akuma's amd64 kernel takes Linux's x86_64 numbers.
//!
//! Each wrapper is safe because what the kernel may write is bounded by what it is handed: a
//! path is copied into a NUL-terminated stack buffer, a read gets a `&mut [u8]` and its length,
//! and the one `ioctl` is [`gpu_info`], whose request fixes the size it writes to exactly
//! [`Info`].

use akuma_gpudev::{GPU_IOC_INFO, Info};

/// A positive errno.
pub type Errno = u64;

const READ: u64 = 0;
const WRITE: u64 = 1;
const CLOSE: u64 = 3;
pub(crate) const MMAP: u64 = 9;
pub(crate) const MUNMAP: u64 = 11;
const IOCTL: u64 = 16;
const CLOCK_GETTIME: u64 = 228;
const OPENAT: u64 = 257;
const AT_FDCWD: u64 = (-100i64) as u64;
const CLOCK_MONOTONIC: u64 = 1;
const ENAMETOOLONG: Errno = 36;
const EINVAL: Errno = 22;

pub const O_RDONLY: u32 = 0;
pub const O_WRONLY: u32 = 1;
pub const O_RDWR: u32 = 2;
pub const O_CREAT: u32 = 0o100;
pub const O_APPEND: u32 = 0o2000;
pub const O_CLOEXEC: u32 = 0o2_000_000;

/// `syscall` with six arguments; the kernel's raw return (`-errno` on failure).
///
/// # Safety
/// Whatever the call does with its arguments: pointers among them must be valid for what the
/// kernel reads or writes through them.
pub(crate) unsafe fn syscall6(n: u64, a: [u64; 6]) -> u64 {
    let ret: u64;
    // SAFETY: the caller's contract; `syscall` clobbers rcx and r11 and nothing else here.
    unsafe {
        core::arch::asm!(
            "syscall",
            inlateout("rax") n => ret,
            in("rdi") a[0], in("rsi") a[1], in("rdx") a[2],
            in("r10") a[3], in("r8") a[4], in("r9") a[5],
            lateout("rcx") _, lateout("r11") _,
            options(nostack),
        );
    }
    ret
}

/// The kernel's return as a result: errors are `-4095..=-1`.
pub(crate) fn result(ret: u64) -> Result<u64, Errno> {
    if ret > u64::MAX - 4095 { Err(ret.wrapping_neg()) } else { Ok(ret) }
}

/// An open file descriptor, closed on drop.
#[derive(Debug)]
pub struct Fd(i32);

impl Fd {
    /// `openat(AT_FDCWD, path, flags, 0o644)`.
    ///
    /// # Errors
    /// The kernel's errno; `ENAMETOOLONG` past 255 bytes, `EINVAL` for an interior NUL.
    pub fn open(path: &str, flags: u32) -> Result<Self, Errno> {
        let mut buf = [0u8; 256];
        let p = path.as_bytes();
        if p.len() >= buf.len() {
            return Err(ENAMETOOLONG);
        }
        if p.contains(&0) {
            return Err(EINVAL);
        }
        buf[..p.len()].copy_from_slice(p);
        // SAFETY: `buf` is NUL-terminated and lives across the call; the kernel only reads it.
        let r = unsafe { syscall6(OPENAT, [AT_FDCWD, buf.as_ptr() as u64, u64::from(flags), 0o644, 0, 0]) };
        Ok(Self(i32::try_from(result(r)?).map_err(|_| EINVAL)?))
    }

    #[must_use]
    pub const fn raw(&self) -> i32 {
        self.0
    }

    /// `read` into `buf`; the byte count (0 at end of file).
    ///
    /// # Errors
    /// The kernel's errno.
    pub fn read(&self, buf: &mut [u8]) -> Result<usize, Errno> {
        // SAFETY: the kernel writes at most `buf.len()` bytes into `buf`.
        let r = unsafe { syscall6(READ, [self.0 as u64, buf.as_mut_ptr() as u64, buf.len() as u64, 0, 0, 0]) };
        Ok(result(r)? as usize)
    }

    /// `write` from `buf`; the byte count.
    ///
    /// # Errors
    /// The kernel's errno.
    pub fn write(&self, buf: &[u8]) -> Result<usize, Errno> {
        // SAFETY: the kernel reads at most `buf.len()` bytes of `buf`.
        let r = unsafe { syscall6(WRITE, [self.0 as u64, buf.as_ptr() as u64, buf.len() as u64, 0, 0, 0]) };
        Ok(result(r)? as usize)
    }
}

impl Drop for Fd {
    fn drop(&mut self) {
        // SAFETY: closing a descriptor this value owns; no memory is involved.
        let _ = unsafe { syscall6(CLOSE, [self.0 as u64, 0, 0, 0, 0, 0]) };
    }
}

/// Write `bytes` to standard error, ignoring failure (it is the reporting path).
pub fn write_stderr(bytes: &[u8]) {
    // SAFETY: the kernel reads at most `bytes.len()` bytes of `bytes`; fd 2 is not owned here,
    // so it is not wrapped in an `Fd` (which would close it).
    let _ = unsafe { syscall6(WRITE, [2, bytes.as_ptr() as u64, bytes.len() as u64, 0, 0, 0]) };
}

/// `ioctl(fd, GPU_IOC_INFO)`: the device's ids, BARs and reserved ranges.
///
/// # Errors
/// The kernel's errno (`ENOTTY` if `fd` is not `/dev/gpu0`).
pub fn gpu_info(fd: &Fd) -> Result<Info, Errno> {
    let mut info = Info::default();
    let buf = akuma_pod::bytes_of_mut(&mut info);
    // SAFETY: `GPU_IOC_INFO` writes exactly `size_of::<Info>()` bytes, which `buf` is, and
    // `Info` is `Pod`, so any bytes the kernel writes are a valid value.
    let r = unsafe { syscall6(IOCTL, [fd.0 as u64, u64::from(GPU_IOC_INFO), buf.as_mut_ptr() as u64, 0, 0, 0]) };
    result(r)?;
    Ok(info)
}

/// Microseconds on the monotonic clock.
#[must_use]
pub fn monotonic_us() -> u64 {
    let mut ts = [0u64; 2];
    // SAFETY: the kernel writes one `struct timespec` (16 bytes) into `ts`.
    let r = unsafe { syscall6(CLOCK_GETTIME, [CLOCK_MONOTONIC, ts.as_mut_ptr() as u64, 0, 0, 0, 0]) };
    if result(r).is_err() {
        return 0;
    }
    ts[0] * 1_000_000 + ts[1] / 1000
}

/// Append `bytes` to the file at `path`, creating it.
///
/// # Errors
/// The kernel's errno.
pub fn append(path: &str, bytes: &[u8]) -> Result<(), Errno> {
    let f = Fd::open(path, O_WRONLY | O_CREAT | O_APPEND | O_CLOEXEC)?;
    f.write(bytes)?;
    Ok(())
}

/// The whole file at `path`.
///
/// # Errors
/// The kernel's errno.
pub fn read_file(path: &str) -> Result<alloc::vec::Vec<u8>, Errno> {
    let f = Fd::open(path, O_RDONLY | O_CLOEXEC)?;
    let mut out = alloc::vec::Vec::new();
    let mut chunk = [0u8; 16384];
    loop {
        let n = f.read(&mut chunk)?;
        if n == 0 {
            return Ok(out);
        }
        out.extend_from_slice(&chunk[..n]);
    }
}
