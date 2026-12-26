//! Kernels for the Radeon 840M (gfx1153), launched by `gpu run <kernel>`.
//!
//! `iota`: the first program; every thread stores its own index.
#![no_std]
#![feature(abi_gpu_kernel, stdarch_amdgpu)]

use core::arch::amdgpu::{workgroup_id_x, workitem_id_x};

/// One thread per element: `out[i] = i`, with 64 threads to a workgroup.
#[unsafe(no_mangle)]
pub unsafe extern "gpu-kernel" fn iota(out: *mut u32) {
    let i = workgroup_id_x() * 64 + workitem_id_x();
    unsafe { out.add(i as usize).write(i) };
}

#[panic_handler]
fn panic(_: &core::panic::PanicInfo) -> ! {
    loop {}
}
