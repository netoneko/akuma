//! `/dev/input/kbd0`: every key press and release as evdev codes (`akuma-keys`).
//!
//! The keyboards feed two streams from the same scancodes and reports: terminal
//! bytes for the console (`input::getb`, unchanged) and these records, for a
//! program that needs keys rather than text — the Wayland kiosk's `wl_keyboard`.
//! Both are filled when the console pump drains a keyboard, so the queue fills
//! whether or not anyone has the node open; a reader that falls behind loses the
//! oldest events (`KeyQueue`'s rule), never the newest. No repeat: the reader
//! repeats on its own clock.

use core::sync::atomic::{AtomicBool, Ordering};

use akuma_keys::{EVENT_BYTES, KeyEvent, KeyQueue};
use akuma_kernel_amd64::drivers::services::{errno, uaccess};
use spinning_top::Spinlock;

/// About ten seconds of fast typing (a press and a release per key).
const CAP: usize = 256;

static UP: AtomicBool = AtomicBool::new(false);
static QUEUE: Spinlock<KeyQueue<CAP>> = Spinlock::new(KeyQueue::new());

/// A keyboard came up: the node exists from now on.
pub fn mark_up() {
    UP.store(true, Ordering::Release);
}

/// Queue one event (the drivers' poll paths).
pub fn push(ev: KeyEvent) {
    let _irq = akuma_primitives::irq::IrqGuard::new();
    QUEUE.lock().push(ev);
}

#[must_use]
pub fn present() -> bool {
    UP.load(Ordering::Acquire)
}

#[must_use]
pub fn pending() -> bool {
    if !present() {
        return false;
    }
    let _irq = akuma_primitives::irq::IrqGuard::new();
    QUEUE.try_lock().is_some_and(|q| q.pending())
}

/// `read(fd)` on `/dev/input/kbd0`: whole records, as many as fit and are
/// waiting; `EAGAIN` when none are (readers poll).
pub fn dev_read(buf: u64, len: usize) -> u64 {
    const MAX_RECORDS: usize = 32;
    if len < EVENT_BYTES {
        return errno::EINVAL;
    }
    let mut out = [0u8; MAX_RECORDS * EVENT_BYTES];
    let want = len.min(out.len()) / EVENT_BYTES * EVENT_BYTES;
    let n = {
        let _irq = akuma_primitives::irq::IrqGuard::new();
        QUEUE.lock().read_records(&mut out[..want])
    };
    if n == 0 {
        return errno::EAGAIN;
    }
    if !uaccess::write_bytes(buf, &out[..n]) {
        return errno::EFAULT;
    }
    n as u64
}
