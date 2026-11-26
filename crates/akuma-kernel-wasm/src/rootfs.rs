// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! The wasm host's boot-image buffer and the frame backend for akuma-rootfs.

use crate::mem::{self, Global};
use akuma_primitives::addr::PhysAddr;
use akuma_rootfs::{Frames, Kind, ROOT, RootFs};
use akuma_vfs::dev::{self, DevProbe};

pub const DEV_NULL: u64 = 1;
pub const DEV_ZERO: u64 = 2;
pub const DEV_RANDOM: u64 = 3;
pub const DEV_TTY: u64 = 4;

/// Largest image the host may hand over.
pub const ROOTFS_MAX: usize = 48 << 20;

static BLOB: Global<[u8; ROOTFS_MAX]> = Global::new([0; ROOTFS_MAX]);
static LEN: Global<usize> = Global::new(0);
static ROOTFS: Global<RootFs<'static, WasmFrames>> = Global::new(RootFs::EMPTY);

pub struct WasmFrames;

impl Frames for WasmFrames {
    const INITIAL: Self = Self;

    fn alloc_frame(&self) -> Option<PhysAddr> { mem::alloc_frame() }
    fn free_frame(&self, frame: PhysAddr) { mem::free_frame(frame); }
    fn read64(&self, at: PhysAddr) -> Option<u64> { mem::read64(at) }
    fn write64(&self, at: PhysAddr, value: u64) -> bool { mem::write64(at, value) }
    fn read_bytes(&self, at: PhysAddr, out: &mut [u8]) -> bool { mem::read_bytes(at, out) }
    fn write_bytes(&self, at: PhysAddr, data: &[u8]) -> bool { mem::write_bytes(at, data) }
}

pub fn disk() -> &'static mut RootFs<'static, WasmFrames> {
    ROOTFS.get()
}

/// Where the host writes the archive; 0 if `len` does not fit.
pub fn buf(len: usize) -> usize {
    if len > ROOTFS_MAX {
        return 0;
    }
    *LEN.get() = len;
    BLOB.addr()
}

pub fn mount(now: u64) -> usize {
    let fs = disk();
    fs.mount(&BLOB.get()[..*LEN.get()], now) + devices(fs, now)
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
