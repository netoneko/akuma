// SPDX-License-Identifier: BSD-2-Clause
// Copyright (C) 2026 Akuma contributors
//! The wasm host's boot-image buffer and the frame backend for akuma-rootfs.

use crate::mem::{Global, Guard, TakeOnce};
use akuma_primitives::addr::PhysAddr;
use akuma_rootfs::{Frames, Kind, ROOT, RootFs};
use akuma_vfs::dev::{self, DevProbe};

pub const DEV_NULL: u64 = 1;
pub const DEV_ZERO: u64 = 2;
pub const DEV_RANDOM: u64 = 3;
pub const DEV_TTY: u64 = 4;

/// Largest image the host may hand over.
pub const ROOTFS_MAX: usize = 48 << 20;

/// The archive's storage. Mounted for the program's life, so it is lent once ([`buf`] takes it) and parked in
/// [`ARCHIVE`] while the host writes into it, until [`mount`] makes it the file system's `&'static [u8]`.
static BLOB: TakeOnce<[u8; ROOTFS_MAX]> = TakeOnce::new([0; ROOTFS_MAX]);
static ARCHIVE: Global<Option<&'static mut [u8; ROOTFS_MAX]>> = Global::new(None);
static LEN: Global<usize> = Global::new(0);
static ROOTFS: Global<RootFs<'static, WasmFrames>> = Global::new(RootFs::EMPTY);

pub struct WasmFrames;

impl Frames for WasmFrames {
    const INITIAL: Self = Self;

    fn alloc_frame(&self) -> Option<PhysAddr> { akuma_pmm::alloc_page_zeroed().map(|pa| PhysAddr::new(pa as u64)) }
    fn free_frame(&self, frame: PhysAddr) { akuma_pmm::free_page(frame.get() as usize, 0); }
    fn read64(&self, at: PhysAddr) -> Option<u64> {
        let mut word = [0; 8];
        self.read_bytes(at, &mut word).then(|| u64::from_le_bytes(word))
    }
    fn write64(&self, at: PhysAddr, value: u64) -> bool { self.write_bytes(at, &value.to_le_bytes()) }
    fn read_bytes(&self, at: PhysAddr, out: &mut [u8]) -> bool { akuma_mmu::copy_from_phys(at.get() as usize, out) }
    fn write_bytes(&self, at: PhysAddr, data: &[u8]) -> bool { akuma_mmu::copy_to_phys(at.get() as usize, data) }
}

pub fn disk() -> Guard<'static, RootFs<'static, WasmFrames>> {
    ROOTFS.get()
}

/// Where the host writes the archive; 0 if `len` does not fit.
pub fn buf(len: usize) -> usize {
    if len > ROOTFS_MAX {
        return 0;
    }
    *LEN.get() = len;
    let mut archive = ARCHIVE.get();
    if archive.is_none() {
        *archive = BLOB.take();
    }
    archive.as_ref().map_or(0, |b| b.as_ptr() as usize)
}

pub fn mount(now: u64) -> usize {
    let len = *LEN.get();
    let archive: &'static [u8] = match ARCHIVE.get().take() {
        Some(b) => {
            let b: &'static [u8] = b;
            &b[..len.min(b.len())]
        }
        None => &[],
    };
    let mut fs = disk();
    let made = fs.mount(archive, now) + devices(&mut fs, now);
    // The mount point `ls /` shows; what is under it is `crate::procfs`'s.
    if fs.lookup(ROOT, b"proc").is_none() {
        let _ = fs.create(ROOT, b"proc", Kind::Dir, 0o555, now);
    }
    made
}

/// Makes `/dev` and its character devices if the archive did not.
fn devices(fs: &mut RootFs<'_, WasmFrames>, now: u64) -> usize {
    let dir = fs.lookup(ROOT, b"dev").or_else(|| fs.create(ROOT, b"dev", Kind::Dir, 0o755, now).ok());
    let Some(dir) = dir else { return 0 };
    let mut made = 0;
    let mut add = |name: &str, perm, device| {
        let name = name.as_bytes();
        if fs.lookup(dir, name).is_none()
            && let Ok(ino) = fs.create(dir, name, Kind::Char, perm, now)
        {
            fs.get_mut(ino).size = device;
            made += 1;
        }
    };
    for node in dev::list(DevProbe::default()) {
        let device = match node.name {
            "null" => DEV_NULL,
            "zero" => DEV_ZERO,
            "random" | "urandom" => DEV_RANDOM,
            "tty" => DEV_TTY,
            _ => continue,
        };
        add(node.name, node.perm as u16, device);
        if device == DEV_TTY {
            add("console", node.perm as u16, device);
        }
    }
    made
}
