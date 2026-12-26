//! The C entry points: the only `unsafe` in the shim.
//!
//! Each function turns the C caller's raw pointers into Rust values and hands them to the
//! [`Runtime`](crate::runtime::Runtime). What C cannot let us check is stated once per function
//! as its `SAFETY` argument: that the caller's host pointers are valid for the length it says.
//! Device pointers are not taken on faith: the runtime checks them against the live
//! allocations before anything is copied.

#![allow(clippy::missing_safety_doc)]

use core::ffi::{CStr, c_char, c_int, c_uint, c_void};
use std::slice;

use akuma_hip::{Config, HipError};

use std::sync::atomic::AtomicBool;

use crate::runtime::{self, Handle, refuse, refuse_once};
use crate::{set_last, with};

/// `dim3` / `uint3`.
#[repr(C)]
#[derive(Clone, Copy, Debug)]
pub struct Dim3 {
    pub x: u32,
    pub y: u32,
    pub z: u32,
}

impl Dim3 {
    const fn arr(self) -> [u32; 3] {
        [self.x, self.y, self.z]
    }
}

/// The wrapper clang emits in `.hipFatBinSegment` (`CGCUDANV.cpp`, Apache-2.0).
#[repr(C)]
pub struct FatBinWrapper {
    magic: u32,
    version: u32,
    binary: *const u8,
    unused: *const c_void,
}

/// `"HIPF"`.
const FATBIN_MAGIC: u32 = 0x4849_5046;

/// `hipMemcpyKind`.
const HOST_TO_HOST: c_int = 0;
const HOST_TO_DEVICE: c_int = 1;
const DEVICE_TO_HOST: c_int = 2;
const DEVICE_TO_DEVICE: c_int = 3;
const DEFAULT: c_int = 4;

fn ret(r: Result<(), HipError>) -> HipError {
    let e = r.err().unwrap_or(HipError::Success);
    set_last(e);
    e
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __hipRegisterFatBinary(data: *const FatBinWrapper) -> *mut *mut c_void {
    if data.is_null() {
        return core::ptr::null_mut();
    }
    // SAFETY: the compiler passes the address of its own wrapper, which lives as long as the
    // program.
    let w = unsafe { &*data };
    if w.magic != FATBIN_MAGIC || w.binary.is_null() {
        let _ = refuse(HipError::InvalidValue, &std::format!("__hipRegisterFatBinary: magic {:#x}", w.magic));
        return core::ptr::null_mut();
    }
    let base = w.binary;
    // SAFETY: `gather_bundle` asks only for the header and entry table first, which a bundle
    // has, and then for the length that table states, which is the bundle the compiler
    // embedded in the program's image.
    let bundle = runtime::gather_bundle(|n| unsafe { slice::from_raw_parts(base, n) }.to_vec());
    let Ok(bundle) = bundle else {
        let _ = refuse(HipError::InvalidValue, "__hipRegisterFatBinary: not an uncompressed offload bundle");
        return core::ptr::null_mut();
    };
    let m = crate::registry(|r| r.add_module(bundle));
    // The handle the compiler passes back: a heap cell holding the module index.
    Box::into_raw(Box::new(m)).cast()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __hipUnregisterFatBinary(modules: *mut *mut c_void) {
    if modules.is_null() {
        return;
    }
    // SAFETY: `modules` is a handle `__hipRegisterFatBinary` made with `Box::into_raw`, given
    // back once, at exit.
    let m = unsafe { Box::from_raw(modules.cast::<usize>()) };
    crate::registry(|r| r.remove_module(*m));
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __hipRegisterFunction(
    modules: *mut *mut c_void,
    host: *const c_void,
    _device_function: *mut c_char,
    device_name: *const c_char,
    _thread_limit: c_uint,
    _tid: *mut Dim3,
    _bid: *mut Dim3,
    _block: *mut Dim3,
    _grid: *mut Dim3,
    _wsize: *mut c_int,
) {
    if modules.is_null() || device_name.is_null() {
        return;
    }
    // SAFETY: a handle from `__hipRegisterFatBinary`, and the compiler's NUL-terminated name.
    let (m, name) = unsafe { (*modules.cast::<usize>(), CStr::from_ptr(device_name)) };
    let Ok(name) = name.to_str() else { return };
    if let Err(e) = crate::registry(|r| r.add_function(m, host as usize, name)) {
        let _ = refuse(e, &std::format!("__hipRegisterFunction({name})"));
    }
}

/// `__hipRegisterVar`: a `__device__` global. Not served yet; logged so a program that needs it
/// is found.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn __hipRegisterVar(
    _modules: *mut *mut c_void,
    _var: *mut c_void,
    _host_var: *mut c_char,
    device_var: *const c_char,
    _ext: c_int,
    _size: usize,
    _constant: c_int,
    _global: c_int,
) {
    // SAFETY: the compiler's NUL-terminated name, or null.
    let name = if device_var.is_null() { c"?" } else { unsafe { CStr::from_ptr(device_var) } };
    let _ = refuse(HipError::NotSupported, &std::format!("__hipRegisterVar({})", name.to_string_lossy()));
}

#[unsafe(no_mangle)]
pub extern "C" fn __hipPushCallConfiguration(grid: Dim3, block: Dim3, shared: usize, stream: *mut c_void) -> HipError {
    let c = Config { grid: grid.arr(), block: block.arr(), shared: shared as u64, stream: stream as usize };
    ret(crate::configs(|s| s.push(c)))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn __hipPopCallConfiguration(
    grid: *mut Dim3,
    block: *mut Dim3,
    shared: *mut usize,
    stream: *mut *mut c_void,
) -> HipError {
    let c = match crate::configs(akuma_hip::Configs::pop) {
        Ok(c) => c,
        Err(e) => return ret(Err(e)),
    };
    if grid.is_null() || block.is_null() || shared.is_null() || stream.is_null() {
        return ret(Err(HipError::InvalidValue));
    }
    // SAFETY: the compiler's launch stub passes four locals to fill.
    unsafe {
        *grid = Dim3 { x: c.grid[0], y: c.grid[1], z: c.grid[2] };
        *block = Dim3 { x: c.block[0], y: c.block[1], z: c.block[2] };
        *shared = c.shared as usize;
        *stream = c.stream as *mut c_void;
    }
    ret(Ok(()))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn hipLaunchKernel(
    function: *const c_void,
    grid: Dim3,
    block: Dim3,
    args: *mut *mut c_void,
    shared: usize,
    _stream: *mut c_void,
) -> HipError {
    let r = with(|rt| {
        rt.launch(function as usize, grid.arr(), block.arr(), shared as u64, |i, dst| {
            // SAFETY: HIP's contract for `args`: one pointer per kernel argument, in order, each
            // to a value of that argument's type, whose size the kernel's metadata gives as
            // `dst.len()`.
            unsafe {
                let p = *args.add(i);
                dst.copy_from_slice(slice::from_raw_parts(p.cast::<u8>(), dst.len()));
            }
        })
    });
    ret(r)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn hipMalloc(ptr: *mut *mut c_void, size: usize) -> HipError {
    if ptr.is_null() {
        return ret(Err(HipError::InvalidValue));
    }
    let r = if size == 0 { Ok(0) } else { with(|rt| rt.malloc(size as u64)) };
    // SAFETY: the caller's out-pointer.
    unsafe { *ptr = r.unwrap_or(0) as *mut c_void };
    ret(r.map(|_| ()))
}

#[unsafe(no_mangle)]
pub extern "C" fn hipFree(ptr: *mut c_void) -> HipError {
    if ptr.is_null() {
        return ret(Ok(()));
    }
    ret(with(|rt| rt.free(ptr as u64)))
}

/// One copy of `n` bytes, `kind` resolved; the body of every `hipMemcpy*`.
///
/// # Safety
/// Whichever of `dst`/`src` is host memory is valid for `n` bytes (the C caller's contract).
unsafe fn copy(dst: *mut c_void, src: *const c_void, n: usize, kind: c_int) -> Result<(), HipError> {
    if n == 0 {
        return Ok(());
    }
    if dst.is_null() || src.is_null() {
        return Err(HipError::InvalidValue);
    }
    with(|rt| {
        let (d, s) = (dst as u64, src as u64);
        let kind = match kind {
            DEFAULT => match (rt.is_device(d), rt.is_device(s)) {
                (true, true) => DEVICE_TO_DEVICE,
                (true, false) => HOST_TO_DEVICE,
                (false, true) => DEVICE_TO_HOST,
                (false, false) => HOST_TO_HOST,
            },
            k => k,
        };
        rt.timed_copy(n, |rt| match kind {
            // SAFETY: the caller's host source is valid for `n` bytes.
            HOST_TO_DEVICE => rt.to_device(d, unsafe { slice::from_raw_parts(src.cast::<u8>(), n) }),
            // SAFETY: the caller's host destination is valid for `n` bytes and not aliased.
            DEVICE_TO_HOST => rt.from_device(s, unsafe { slice::from_raw_parts_mut(dst.cast::<u8>(), n) }),
            DEVICE_TO_DEVICE => rt.device_to_device(d, s, n as u64),
            HOST_TO_HOST => {
                // SAFETY: both are the caller's host buffers of `n` bytes (`memcpy`'s contract).
                unsafe { core::ptr::copy(src.cast::<u8>(), dst.cast::<u8>(), n) };
                Ok(())
            }
            k => Err(refuse(HipError::InvalidValue, &std::format!("hipMemcpy kind {k}"))),
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn hipMemcpy(dst: *mut c_void, src: *const c_void, n: usize, kind: c_int) -> HipError {
    // SAFETY: passed through from the caller, whose contract `copy` states.
    ret(unsafe { copy(dst, src, n, kind) })
}

/// Check that `stream` is the null stream or a live one; the call that names it then runs now.
fn on_stream(stream: *mut c_void, what: &str) -> Result<(), HipError> {
    with(|rt| rt.check_handle(stream as u64, Handle::Stream, what))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn hipMemcpyAsync(dst: *mut c_void, src: *const c_void, n: usize, kind: c_int, stream: *mut c_void) -> HipError {
    // SAFETY: as `hipMemcpy`.
    ret(on_stream(stream, "hipMemcpyAsync").and_then(|()| unsafe { copy(dst, src, n, kind) }))
}

/// Peer copies between devices 0 and 0: a device-to-device copy.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hipMemcpyPeerAsync(
    dst: *mut c_void,
    dst_device: c_int,
    src: *const c_void,
    src_device: c_int,
    n: usize,
    stream: *mut c_void,
) -> HipError {
    if dst_device != 0 || src_device != 0 {
        return ret(Err(refuse(HipError::InvalidDevice, &std::format!("hipMemcpyPeerAsync({dst_device} <- {src_device})"))));
    }
    // SAFETY: as `hipMemcpy`, both sides device memory, which `copy` checks.
    ret(on_stream(stream, "hipMemcpyPeerAsync").and_then(|()| unsafe { copy(dst, src, n, DEVICE_TO_DEVICE) }))
}

/// `height` rows of `width` bytes, `dpitch`/`spitch` apart.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hipMemcpy2DAsync(
    dst: *mut c_void,
    dpitch: usize,
    src: *const c_void,
    spitch: usize,
    width: usize,
    height: usize,
    kind: c_int,
    stream: *mut c_void,
) -> HipError {
    if width > dpitch || width > spitch {
        return ret(Err(refuse(HipError::InvalidValue, &std::format!("hipMemcpy2DAsync: width {width} over pitch {dpitch}/{spitch}"))));
    }
    let r = on_stream(stream, "hipMemcpy2DAsync").and_then(|()| {
        for row in 0..height {
            let (d, s) = (dst as usize + row * dpitch, src as usize + row * spitch);
            // SAFETY: the caller's 2-D contract: each row of `width` bytes at these pitches is
            // valid; device rows are checked by `copy`.
            unsafe { copy(d as *mut c_void, s as *const c_void, width, kind)? };
        }
        Ok(())
    });
    ret(r)
}

#[unsafe(no_mangle)]
pub extern "C" fn hipMemset(dst: *mut c_void, value: c_int, n: usize) -> HipError {
    if n == 0 {
        return ret(Ok(()));
    }
    ret(with(|rt| rt.memset(dst as u64, value as u8, n as u64)))
}

#[unsafe(no_mangle)]
pub extern "C" fn hipMemsetAsync(dst: *mut c_void, value: c_int, n: usize, stream: *mut c_void) -> HipError {
    ret(on_stream(stream, "hipMemsetAsync").and_then(|()| if n == 0 { Ok(()) } else { with(|rt| rt.memset(dst as u64, value as u8, n as u64)) }))
}

#[unsafe(no_mangle)]
pub extern "C" fn hipDeviceSynchronize() -> HipError {
    // Launches are synchronous: nothing is outstanding. Still a HIP call, so it initializes.
    ret(with(runtime::Runtime::synchronize))
}

#[unsafe(no_mangle)]
pub extern "C" fn hipGetLastError() -> HipError {
    crate::take_last()
}

#[unsafe(no_mangle)]
pub extern "C" fn hipPeekAtLastError() -> HipError {
    crate::peek_last()
}

#[unsafe(no_mangle)]
pub extern "C" fn hipGetErrorName(e: HipError) -> *const c_char {
    error_cstr(e)
}

#[unsafe(no_mangle)]
pub extern "C" fn hipGetErrorString(e: HipError) -> *const c_char {
    error_cstr(e)
}

fn error_cstr(e: HipError) -> *const c_char {
    let s: &'static CStr = match e {
        HipError::Success => c"hipSuccess",
        HipError::InvalidValue => c"hipErrorInvalidValue",
        HipError::OutOfMemory => c"hipErrorOutOfMemory",
        HipError::NotInitialized => c"hipErrorNotInitialized",
        HipError::InvalidConfiguration => c"hipErrorInvalidConfiguration",
        HipError::InvalidDevicePointer => c"hipErrorInvalidDevicePointer",
        HipError::InvalidDeviceFunction => c"hipErrorInvalidDeviceFunction",
        HipError::NoDevice => c"hipErrorNoDevice",
        HipError::InvalidDevice => c"hipErrorInvalidDevice",
        HipError::InvalidHandle => c"hipErrorInvalidHandle",
        HipError::PeerAccessUnsupported => c"hipErrorPeerAccessUnsupported",
        HipError::LaunchFailure => c"hipErrorLaunchFailure",
        HipError::NotSupported => c"hipErrorNotSupported",
        HipError::Unknown => c"hipErrorUnknown",
    };
    s.as_ptr()
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn hipGetDeviceCount(count: *mut c_int) -> HipError {
    if count.is_null() {
        return ret(Err(HipError::InvalidValue));
    }
    let r = with(|_| Ok(()));
    // SAFETY: the caller's out-pointer.
    unsafe { *count = c_int::from(r.is_ok()) };
    ret(r)
}

#[unsafe(no_mangle)]
pub extern "C" fn hipSetDevice(device: c_int) -> HipError {
    ret(if device == 0 { with(|_| Ok(())) } else { Err(HipError::InvalidDevice) })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn hipGetDevice(device: *mut c_int) -> HipError {
    if device.is_null() {
        return ret(Err(HipError::InvalidValue));
    }
    // SAFETY: the caller's out-pointer.
    unsafe { *device = 0 };
    ret(Ok(()))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn hipMemGetInfo(free: *mut usize, total: *mut usize) -> HipError {
    if free.is_null() || total.is_null() {
        return ret(Err(HipError::InvalidValue));
    }
    let r = with(|rt| Ok(rt.mem_info()));
    let (f, t) = r.unwrap_or((0, 0));
    // SAFETY: the caller's out-pointers.
    unsafe {
        *free = f as usize;
        *total = t as usize;
    }
    ret(r.map(|_| ()))
}

// Streams and events. A launch has finished when it returns, so a stream never has work queued
// and an event is complete as soon as it is recorded; the handles are still checked.

#[unsafe(no_mangle)]
pub unsafe extern "C" fn hipStreamCreateWithFlags(stream: *mut *mut c_void, _flags: c_uint) -> HipError {
    if stream.is_null() {
        return ret(Err(HipError::InvalidValue));
    }
    let r = with(|rt| Ok(rt.new_handle(Handle::Stream)));
    // SAFETY: the caller's out-pointer.
    unsafe { *stream = r.unwrap_or(0) as *mut c_void };
    ret(r.map(|_| ()))
}

#[unsafe(no_mangle)]
pub extern "C" fn hipStreamDestroy(stream: *mut c_void) -> HipError {
    ret(with(|rt| rt.drop_handle(stream as u64, Handle::Stream, "hipStreamDestroy")))
}

#[unsafe(no_mangle)]
pub extern "C" fn hipStreamSynchronize(stream: *mut c_void) -> HipError {
    ret(on_stream(stream, "hipStreamSynchronize").and_then(|()| with(runtime::Runtime::synchronize)))
}

#[unsafe(no_mangle)]
pub extern "C" fn hipStreamWaitEvent(stream: *mut c_void, event: *mut c_void, _flags: c_uint) -> HipError {
    ret(on_stream(stream, "hipStreamWaitEvent").and_then(|()| with(|rt| rt.check_handle(event as u64, Handle::Event, "hipStreamWaitEvent"))))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn hipEventCreateWithFlags(event: *mut *mut c_void, _flags: c_uint) -> HipError {
    if event.is_null() {
        return ret(Err(HipError::InvalidValue));
    }
    let r = with(|rt| Ok(rt.new_handle(Handle::Event)));
    // SAFETY: the caller's out-pointer.
    unsafe { *event = r.unwrap_or(0) as *mut c_void };
    ret(r.map(|_| ()))
}

#[unsafe(no_mangle)]
pub extern "C" fn hipEventDestroy(event: *mut c_void) -> HipError {
    ret(with(|rt| rt.drop_handle(event as u64, Handle::Event, "hipEventDestroy")))
}

#[unsafe(no_mangle)]
pub extern "C" fn hipEventRecord(event: *mut c_void, stream: *mut c_void) -> HipError {
    ret(on_stream(stream, "hipEventRecord").and_then(|()| with(|rt| rt.check_handle(event as u64, Handle::Event, "hipEventRecord"))))
}

#[unsafe(no_mangle)]
pub extern "C" fn hipEventSynchronize(event: *mut c_void) -> HipError {
    ret(with(|rt| rt.check_handle(event as u64, Handle::Event, "hipEventSynchronize").and_then(|()| rt.synchronize())))
}

/// Runs `f(data)` now, after everything queued before it has finished.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hipLaunchHostFunc(stream: *mut c_void, f: Option<unsafe extern "C" fn(*mut c_void)>, data: *mut c_void) -> HipError {
    let Some(f) = f else { return ret(Err(HipError::InvalidValue)) };
    if let Err(e) = on_stream(stream, "hipLaunchHostFunc").and_then(|()| with(runtime::Runtime::synchronize)) {
        return ret(Err(e));
    }
    // SAFETY: the caller's host function and its argument, called as HIP would call it.
    unsafe { f(data) };
    ret(Ok(()))
}

static COOPERATIVE: AtomicBool = AtomicBool::new(false);

/// Not offered (`hipDeviceAttributeCooperativeLaunch` is 0): a grid-wide barrier needs every
/// workgroup resident at once, which nothing here arranges.
#[unsafe(no_mangle)]
pub extern "C" fn hipLaunchCooperativeKernel(
    _function: *const c_void,
    _grid: Dim3,
    _block: Dim3,
    _args: *mut *mut c_void,
    _shared: c_uint,
    _stream: *mut c_void,
) -> HipError {
    ret(Err(refuse_once(&COOPERATIVE, HipError::NotSupported, "hipLaunchCooperativeKernel")))
}

// Host memory. hipHostMalloc memory comes from the device arena, so it is mapped for the GPU at
// the same address; registering arbitrary host memory is not offered yet (the zero-copy work).

#[unsafe(no_mangle)]
pub unsafe extern "C" fn hipHostMalloc(ptr: *mut *mut c_void, size: usize, _flags: c_uint) -> HipError {
    // SAFETY: as `hipMalloc`.
    unsafe { hipMalloc(ptr, size) }
}

#[unsafe(no_mangle)]
pub extern "C" fn hipHostFree(ptr: *mut c_void) -> HipError {
    hipFree(ptr)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn hipMallocManaged(ptr: *mut *mut c_void, size: usize, _flags: c_uint) -> HipError {
    // SAFETY: as `hipMalloc`.
    unsafe { hipMalloc(ptr, size) }
}

#[unsafe(no_mangle)]
pub extern "C" fn hipMemAdvise(ptr: *const c_void, n: usize, _advice: c_int, device: c_int) -> HipError {
    if device != 0 {
        return ret(Err(HipError::InvalidDevice));
    }
    ret(with(|rt| rt.advise(ptr as u64, n as u64)))
}

static HOST_REGISTER: AtomicBool = AtomicBool::new(false);

#[unsafe(no_mangle)]
pub extern "C" fn hipHostRegister(_ptr: *mut c_void, _size: usize, _flags: c_uint) -> HipError {
    ret(Err(refuse_once(&HOST_REGISTER, HipError::NotSupported, "hipHostRegister")))
}

#[unsafe(no_mangle)]
pub extern "C" fn hipHostUnregister(_ptr: *mut c_void) -> HipError {
    ret(Err(HipError::InvalidValue))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn hipHostGetDevicePointer(dev: *mut *mut c_void, host: *mut c_void, _flags: c_uint) -> HipError {
    if dev.is_null() {
        return ret(Err(HipError::InvalidValue));
    }
    let r = with(|rt| rt.device_pointer(host as u64));
    // SAFETY: the caller's out-pointer.
    unsafe { *dev = r.unwrap_or(0) as *mut c_void };
    ret(r.map(|_| ()))
}

// The device.

#[unsafe(no_mangle)]
pub unsafe extern "C" fn hipGetDevicePropertiesR0600(prop: *mut c_void, device: c_int) -> HipError {
    if prop.is_null() {
        return ret(Err(HipError::InvalidValue));
    }
    if device != 0 {
        return ret(Err(HipError::InvalidDevice));
    }
    let mut b = [0u8; crate::props::off::SIZE];
    let r = with(|rt| {
        rt.properties(&mut b);
        Ok(())
    });
    if r.is_ok() {
        // SAFETY: the caller's `hipDeviceProp_tR0600`, `off::SIZE` bytes (its header's size).
        unsafe { core::ptr::copy_nonoverlapping(b.as_ptr(), prop.cast::<u8>(), b.len()) };
    }
    ret(r)
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn hipGetDeviceProperties(prop: *mut c_void, device: c_int) -> HipError {
    // SAFETY: the same struct since HIP 6.0.
    unsafe { hipGetDevicePropertiesR0600(prop, device) }
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn hipDeviceGetAttribute(value: *mut c_int, attribute: c_int, device: c_int) -> HipError {
    if value.is_null() {
        return ret(Err(HipError::InvalidValue));
    }
    if device != 0 {
        return ret(Err(HipError::InvalidDevice));
    }
    let Some(v) = crate::props::attribute(attribute) else {
        return ret(Err(refuse(HipError::InvalidValue, &std::format!("hipDeviceGetAttribute({attribute})"))));
    };
    // SAFETY: the caller's out-pointer.
    unsafe { *value = v };
    ret(with(|_| Ok(())))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn hipDeviceGetPCIBusId(out: *mut c_char, len: c_int, device: c_int) -> HipError {
    const ID: &[u8] = b"0000:c4:00.0\0";
    if out.is_null() || len < ID.len() as c_int {
        return ret(Err(HipError::InvalidValue));
    }
    if device != 0 {
        return ret(Err(HipError::InvalidDevice));
    }
    // SAFETY: the caller's buffer of `len` bytes, checked to hold the id.
    unsafe { core::ptr::copy_nonoverlapping(ID.as_ptr(), out.cast::<u8>(), ID.len()) };
    ret(Ok(()))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn hipDeviceCanAccessPeer(can: *mut c_int, _device: c_int, _peer: c_int) -> HipError {
    if can.is_null() {
        return ret(Err(HipError::InvalidValue));
    }
    // SAFETY: the caller's out-pointer.
    unsafe { *can = 0 };
    ret(Ok(()))
}

#[unsafe(no_mangle)]
pub extern "C" fn hipDeviceEnablePeerAccess(peer: c_int, _flags: c_uint) -> HipError {
    ret(Err(refuse(HipError::PeerAccessUnsupported, &std::format!("hipDeviceEnablePeerAccess({peer}): one device"))))
}

/// `hipFuncAttributeMaxDynamicSharedMemorySize`: checked against the 64 KiB a workgroup can
/// have; other attributes are accepted as hints.
#[unsafe(no_mangle)]
pub extern "C" fn hipFuncSetAttribute(function: *const c_void, attribute: c_int, value: c_int) -> HipError {
    const MAX_DYNAMIC_SHARED: c_int = 8;
    if attribute != MAX_DYNAMIC_SHARED {
        return ret(Ok(()));
    }
    ret(with(|rt| rt.allow_dynamic_lds(function as usize, i64::from(value))))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn hipOccupancyMaxActiveBlocksPerMultiprocessor(
    blocks: *mut c_int,
    function: *const c_void,
    block_size: c_int,
    dynamic_shared: usize,
) -> HipError {
    if blocks.is_null() || block_size <= 0 {
        return ret(Err(HipError::InvalidValue));
    }
    let r = with(|rt| rt.occupancy(function as usize, block_size as u32, dynamic_shared as u64));
    // SAFETY: the caller's out-pointer.
    unsafe { *blocks = r.map_or(0, |n| c_int::try_from(n).unwrap_or(c_int::MAX)) };
    ret(r.map(|_| ()))
}
