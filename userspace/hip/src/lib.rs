//! `libamdhip64.so` for Akuma: the HIP runtime surface a HIP program (and, later, llama.cpp's
//! `ggml-hip`) links against, over Akuma's userspace GPU driver.
//!
//! - [`runtime`]: the device, memory, modules and launches. No `unsafe`.
//! - [`abi`]: the C entry points, the only `unsafe`: turning C's raw pointers into values.
//! - The decisions (device-pointer checks, bundle length, the registry, argument packing) are
//!   `akuma-hip`'s, host-tested.
//!
//! State is one process-wide [`Runtime`](runtime::Runtime), made on the first call that needs
//! the device, behind a lock. Registration (`__hipRegisterFatBinary`, run by the program's
//! constructors before `main`) does not open the device: the registry and the launch stack
//! live outside the runtime.

pub mod abi;
#[forbid(unsafe_code)]
pub mod props;
#[forbid(unsafe_code)]
pub mod runtime;

use std::sync::Mutex;
use std::sync::atomic::{AtomicI32, Ordering};

use akuma_hip::{Configs, HipError, Registry};

use runtime::Runtime;

/// The device, once opened (or the error opening it gave, so it is not retried every call).
static RUNTIME: Mutex<Option<Result<Runtime, HipError>>> = Mutex::new(None);
/// Registrations before the device is open, moved into the runtime when it is.
static PENDING: Mutex<Option<(Registry, Configs)>> = Mutex::new(None);
static LAST: AtomicI32 = AtomicI32::new(0);

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Run `f` on the runtime, opening the device first if needed.
pub(crate) fn with<T>(f: impl FnOnce(&mut Runtime) -> Result<T, HipError>) -> Result<T, HipError> {
    let mut g = lock(&RUNTIME);
    if g.is_none() {
        let mut rt = Runtime::init();
        if let Ok(rt) = rt.as_mut()
            && let Some((reg, cfg)) = lock(&PENDING).take()
        {
            rt.registry = reg;
            rt.configs = cfg;
        }
        *g = Some(rt);
    }
    match g.as_mut() {
        Some(Ok(rt)) => f(rt),
        Some(Err(e)) => Err(*e),
        None => Err(HipError::NotInitialized),
    }
}

/// Run `f` on the registry, wherever it lives now.
pub(crate) fn registry<T>(f: impl FnOnce(&mut Registry) -> T) -> T {
    let mut g = lock(&RUNTIME);
    if let Some(Ok(rt)) = g.as_mut() {
        return f(&mut rt.registry);
    }
    drop(g);
    let mut p = lock(&PENDING);
    f(&mut p.get_or_insert_with(|| (Registry::new(), Configs::new())).0)
}

/// Run `f` on the launch-configuration stack, wherever it lives now.
pub(crate) fn configs<T>(f: impl FnOnce(&mut Configs) -> T) -> T {
    let mut g = lock(&RUNTIME);
    if let Some(Ok(rt)) = g.as_mut() {
        return f(&mut rt.configs);
    }
    drop(g);
    let mut p = lock(&PENDING);
    f(&mut p.get_or_insert_with(|| (Registry::new(), Configs::new())).1)
}

pub(crate) fn set_last(e: HipError) {
    if e != HipError::Success {
        LAST.store(e as i32, Ordering::Relaxed);
    }
}

fn from_i32(v: i32) -> HipError {
    use HipError::*;
    [
        Success,
        InvalidValue,
        OutOfMemory,
        NotInitialized,
        InvalidConfiguration,
        InvalidDevicePointer,
        InvalidDeviceFunction,
        NoDevice,
        InvalidDevice,
        InvalidHandle,
        PeerAccessUnsupported,
        LaunchFailure,
        NotSupported,
    ]
    .into_iter()
    .find(|e| *e as i32 == v)
    .unwrap_or(Unknown)
}

pub(crate) fn take_last() -> HipError {
    from_i32(LAST.swap(0, Ordering::Relaxed))
}

pub(crate) fn peek_last() -> HipError {
    from_i32(LAST.load(Ordering::Relaxed))
}
