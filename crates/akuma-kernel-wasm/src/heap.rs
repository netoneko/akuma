// SPDX-License-Identifier: GPL-2.0-or-later
// Copyright (C) 2026 Akuma contributors
//! The kernel heap: a linked-list allocator over one static arena.
//!
//! Most of the kernel allocates nothing (static tables; see `docs/reference/subsystems/wasm.md`). The heap exists so
//! the tree's alloc-based crates (`akuma-pipes`, ...) can be used unchanged instead of being rewritten. An allocation
//! that does not fit is an error the caller sees (`try_reserve`) or, through the default handler, a panic that ends
//! the module; the arena is sized well above what those crates hold.

use core::ptr::addr_of_mut;

use linked_list_allocator::LockedHeap;

/// Heap size: static, in the module's linear memory (zero-initialised, so it costs no file size).
const HEAP_BYTES: usize = 8 << 20;

static mut ARENA: [u8; HEAP_BYTES] = [0; HEAP_BYTES];

#[global_allocator]
static ALLOC: LockedHeap = LockedHeap::empty();

/// Hands the arena to the allocator. Once, before the first allocation; later calls do nothing.
pub fn init() {
    let mut heap = ALLOC.lock();
    if heap.size() != 0 {
        return;
    }
    // SAFETY: `ARENA` is a static used for nothing else, and the `size() != 0` check above makes this the only
    // initialisation, so the allocator owns the region exclusively for the life of the module.
    unsafe { heap.init(addr_of_mut!(ARENA).cast::<u8>(), HEAP_BYTES) };
}
