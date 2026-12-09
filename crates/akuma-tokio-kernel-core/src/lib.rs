//! The arch-neutral half of `akuma-tokio-kernel` (B21, `docs/archive/TAOXICHUAN_B21_AARCH64.md`).
//!
//! What a tokio kernel decides without naming its machine. The machine halves
//! (`akuma-tokio-kernel-amd64`, and the aarch64 one to come) build on it; nothing here
//! reads a register, a page table or a device. It moves in from the amd64 half one piece
//! at a time, starting with the pieces that never touched the machine at all.

#![no_std]
#![forbid(unsafe_code)]

#[cfg(feature = "lazy")]
extern crate alloc;

/// Whether this crate was built with its `middleware` feature.
///
/// The loader and `mmap`/`mprotect` ask the exec policy only then. A kernel that offers middleware asserts it, so a miswired
/// feature is a build error and not an exec policy that is silently never asked.
pub const MIDDLEWARE: bool = cfg!(feature = "middleware");

pub mod cmdline;
#[cfg(feature = "lazy")]
pub mod cow;
pub mod init;
#[cfg(feature = "lazy")]
pub mod lazy;
#[cfg(feature = "lazy")]
pub mod loader;
pub mod bkl;
#[cfg(feature = "net")]
pub mod net;
#[cfg(feature = "process")]
pub mod proc;
#[cfg(feature = "process")]
pub mod signal;
pub mod lazy_record;
#[cfg(feature = "lazy")]
pub mod mm;
pub mod mmu;
pub mod nosys;
pub mod ring;
pub mod task;
#[cfg(feature = "shmpages")]
pub mod shmpages;
#[cfg(feature = "lazy")]
pub mod tree;

/// Who the kernel is: its name on the console, its node name in `uname`, its banner.
///
/// Set once at the top of the boot from the `Kernel` the root built. The release and build id are
/// Akuma's (`akuma_syscalls_glue::version::{RELEASE, BUILD_ID}`), the same on every kernel.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Identity {
    pub name: &'static str,
    pub nodename: &'static str,
    pub art: &'static str,
}

impl Identity {
    /// The identity before the root has set one.
    pub const DEFAULT: Self = Self { name: "akuma", nodename: "akuma", art: "" };
}

static IDENTITY: akuma_primitives::OnceCopy<Identity> = akuma_primitives::OnceCopy::new();

/// Set the kernel's identity (once, at the top of the boot).
pub fn set_identity(id: Identity) {
    IDENTITY.set(id);
}

/// The kernel's identity, or [`Identity::DEFAULT`] before [`set_identity`].
#[must_use]
pub fn identity() -> Identity {
    IDENTITY.get().unwrap_or(Identity::DEFAULT)
}
