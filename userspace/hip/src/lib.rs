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
//! constructors before `main`) does not open the device: the registry starts outside the
//! runtime. The launch stack and the last error belong to the calling thread, as HIP has them: a
//! launch is a push, a pop and `hipLaunchKernel`, three calls, and two threads sharing one stack
//! would take each other's grid.

pub mod abi;
#[forbid(unsafe_code)]
pub mod props;
#[forbid(unsafe_code)]
pub mod runtime;

use std::cell::{Cell, RefCell};
use std::sync::Mutex;

use akuma_hip::{Configs, HipError, Registry};

use runtime::Runtime;

/// The device, once opened (or the error opening it gave, so it is not retried every call).
static RUNTIME: Mutex<Option<Result<Runtime, HipError>>> = Mutex::new(None);
/// Registrations before the device is open, moved into the runtime when it is.
static PENDING: Mutex<Option<Registry>> = Mutex::new(None);

std::thread_local! {
    static CONFIGS: RefCell<Configs> = const { RefCell::new(Configs::new()) };
    static LAST: Cell<i32> = const { Cell::new(0) };
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Run `f` on the runtime, opening the device first if needed.
pub(crate) fn with<T>(f: impl FnOnce(&mut Runtime) -> Result<T, HipError>) -> Result<T, HipError> {
    let mut g = lock(&RUNTIME);
    if g.is_none() {
        let mut rt = Runtime::init();
        if let Ok(rt) = rt.as_mut()
            && let Some(reg) = lock(&PENDING).take()
        {
            rt.registry = reg;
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
    f(p.get_or_insert_with(Registry::new))
}

/// Run `f` on this thread's launch-configuration stack.
pub(crate) fn configs<T>(f: impl FnOnce(&mut Configs) -> T) -> T {
    CONFIGS.with_borrow_mut(f)
}

pub(crate) fn set_last(e: HipError) {
    if e != HipError::Success {
        LAST.set(e as i32);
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
    from_i32(LAST.replace(0))
}

pub(crate) fn peek_last() -> HipError {
    from_i32(LAST.get())
}

#[cfg(test)]
mod tests {
    use akuma_hip::Config;

    /// Threads pushing and popping at once each get back their own shape, and keep their own last error.
    #[test]
    fn threads_do_not_take_each_others_launch_shapes() {
        let start = std::sync::Barrier::new(4);
        std::thread::scope(|s| {
            for t in 1..=4u32 {
                let start = &start;
                s.spawn(move || {
                    start.wait();
                    for i in 0..20_000 {
                        let c = Config { grid: [t, i, 1], block: [t, 1, 1], shared: 0, stream: 0 };
                        crate::configs(|s| s.push(c)).unwrap();
                        let got = crate::configs(akuma_hip::Configs::pop).unwrap();
                        assert_eq!((got.grid, got.block), ([t, i, 1], [t, 1, 1]));
                    }
                    assert_eq!(crate::peek_last(), akuma_hip::HipError::Success);
                    crate::set_last(akuma_hip::HipError::InvalidValue);
                    assert_eq!(crate::take_last(), akuma_hip::HipError::InvalidValue);
                });
            }
        });
    }
}
