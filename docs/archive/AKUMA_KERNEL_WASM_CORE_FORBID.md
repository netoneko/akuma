# akuma-kernel-wasm-core forbids unsafe (2026-12-05)

The wasm kernel's core held 2 production `unsafe` sites, both in `mem::Global<T>`: an `UnsafeCell` with
`unsafe impl Sync` and a `get(&self) -> &mut T`. Every kernel static (the process table, the root file system,
the socket table, the terminal, the event counter, the kernel itself) went through it, and several accessors
returned `&'static mut` (`disk()`, `sock(id)`, `kernel::get()`, `image_scratch()`). Nothing stopped two of
those from being live at once. The crate now carries `#![forbid(unsafe_code)]`; the tree went 334 -> 333 sites
(`akuma-kernel-wasm` +1, below), 120 forbid crates.

## What replaced it

- **`mem::Global<T>` is a checked cell** over `spinning_top::Spinlock`: `get()` returns a guard and **panics**
  ("a kernel static was borrowed twice (re-entered)", `#[track_caller]`) if the static is already borrowed. The
  kernel is single-threaded and the host never re-enters it, so the lock is never contended: the check only
  catches the kernel aliasing itself. `addr()` (for buffers the host writes between calls) is `data_ptr()`.
- **Buffers lent for the program's life are `TakeOnce`**: the process table (`kernel::start`), the boot
  archive (`rootfs::buf` takes it, `mount` downgrades it to the `&'static [u8]` `RootFs` keeps), and in
  `akuma-kernel-wasm` the CPU. A second `start` is refused (`-3`) instead of aliasing the table.
- The `&'static mut` accessors became guards (`disk()`, `sock()`, `tty()`) or a closure (`kernel::with`).
  `image_bytes`/`interp_for` borrow a caller's scratch guard instead of returning `&'static [u8]` out of one.
- `machine::Cpu: Send` (a static needs it); `akuma-kernel-wasm` states it for `kw::Cpu`, whose raw pointer
  names the one storage block in a single-threaded module: its one new `unsafe impl`.

## The bug the check found

`net::send` on a datagram socket held `s = sock(id)` (a `&'static mut Socket`) and called `ephemeral(id)`,
which took a **second** `&mut` to the same socket to allocate the local port: undefined behaviour under the old
cell, invisible because it happened to work. With the checked cell, `nettest.elf` panicked at the second borrow.
The port is now bound through the held borrow (`Socket::bind_ephemeral`). Two other sites (`fs::openat`'s
`match disk().lookup(..)` and `match disk().kind(..)`) held a borrow in a `match` scrutinee across arms that
borrowed again; they now bind the value first. `fstest`, `dyntest` and `shell.html` panicked there.

## Verified

Host tests (`tests/`: hello, fork_wait, pipe_restart) and clippy (host and wasm64) pass, and
`poc/akuma/build.sh test` in `unkernel` (headless Chrome) passes 17/17.

## Background

- `docs/archive/UNSAFE_BOUNDARIES.md`: why each `unsafe` should be one stated claim in the crate that owns it.
- `docs/archive/AKUMA_NET_NIC_FORBID.md`: the same day's networking work.
