# Console (UART) I/O

The kernel's console output/input chokepoint (`src/console.rs`) over the PL011
UART driver (`crates/akuma-uart`).

> **Stability: B (watch).** The device half moved to its own crate 2026-08-31
> ([`AKUMA_UART_EXTRACTION.md`](../../archive/AKUMA_UART_EXTRACTION.md)); the
> policy half is otherwise dormant since March 2026 (`extract akuma-exec`).

## UART driver

`crates/akuma-uart` wraps the PL011's two registers at
`akuma_primitives::addr::DEV_UART_VA` (remapped VA for physical `0x0900_0000`)
and exposes three operations: `write_byte`/`read_byte` hit the data register
(`+0x00`), `has_data()` checks the flag register's `RXFE` bit (`+0x18`).

The split is **device below, policy above**. The crate holds the one `unsafe`
that vouches for the register window and nothing else; `src/console.rs` keeps IRQ
masking, the opt-in cross-core `Spinlock`, the `MULTICORE` gate and all
formatting — and carries `#![forbid(unsafe_code)]` as a result. The policy half
stayed in the bin because it is gated on `cfg(kernel_console_lock)` (a crate only
sees cfgs its own `build.rs` emits) and needs `akuma_exec::bkl::current_core_id`.

`write_byte` does **not** wait for space in the transmit FIFO: the console's value
is that it still emits while the kernel is failing, and a `TXFF` spin is a place
to hang while trying to report why. A full FIFO drops the byte.
One `static UART: Uart` (`:60`) instance; there is no lock around it.

## Output: the `emit()` chokepoint

Every print helper (`print`, `print_char`, `print_hex`, `print_dec`,
`print_u64`, `StackWriter::flush`) funnels through `emit(bytes: &[u8])`,
which writes the UART directly with IRQs disabled on the current core
(`irq::with_irqs_disabled`) so a timer preemption can't interleave two
*threads on the same core's* output mid-message.

> **Cross-core serialization (shipped 2026-08-11):** a `Spinlock<()>` +
> owner-core-ID reentrancy guard around the loop body is **default-on in
> `release`** (cfg `kernel_console_lock`, gated by `OPT_LEVEL != "z"` in
> `build.rs`). With it on, the whole per-call byte sequence is atomic
> across cores, and a panic / sync exception landing while this core
> already holds the lock takes the reentrant fast path instead of
> self-deadlocking. On in every build; opt out with `CONSOLE_LOCK=0`. Background and verification:
> `docs/archive/UART_SMP_INTERLEAVE_FIX.md`.

## Console history (`dmesg`)

The kernel keeps a 64 KiB ring of its own console output for `dmesg(1)` (`akuma-dmesg`; amd64
`serial::KLOG`), which `klogd` saves to disk every 2 s. **On amd64 only the kernel's own prints and init's
(pid 1's) console writes go into it**; other programs' console output (the console pump's `putb_tty`, a
process's `write` to the console fd) reaches the screen and serial port but not the ring. A full-screen program
on the console (herdr redrawing a pane) wraps 64 KiB in seconds, which pushed the kernel's lines out before
`klogd` could save them. A new writer of userspace bytes passes `log = false` to `serial::putb_console`.

## Formatting without heap allocation

`print_hex`/`print_dec`/`print_u64` (`:107-165`) format directly into a
fixed-size stack buffer, no `alloc`. `StackWriter<const N: usize>`
(`:173-209`) implements `core::fmt::Write` over a stack buffer for panic-safe
`write!()`-style formatting; `safe_print!`/`tprint!` wrap it — `tprint!`
additionally prepends a `[T<secs>.<cs>]` uptime stamp. These exist specifically
so kernel logging can't itself panic from an allocation failure while already
handling a fault.

**Both macros live in `crates/akuma-primitives/src/console.rs`** as of
2026-09-01; `src/console.rs` only re-exports `StackWriter`, and `src/main.rs`
re-exports both macros at the binary's crate root so `crate::safe_print!` and
`crate::tprint!` resolve unchanged. `tprint!` reads
`akuma_primitives::clock::uptime_us()`, the hook `akuma_exec::runtime::register`
installs from `ExecRuntime::uptime_us` — which the binary sets to
`timer::uptime_us`, the same function the macro used to call directly. Before
that registration it prints `[T0.00]` rather than failing, matching
`print_str`'s "unregistered is quiet, not fatal" contract.

`tprint!` stayed in `src/` for years on the stated grounds that "a leaf crate has
no clock", which had been false since `akuma_primitives::clock` was split out.
Moving it unpinned 112 call sites in `src/syscall/` from the binary crate — see
[`../../archive/SRC_SYSCALL_EXTRACTION.md`](../../archive/SRC_SYSCALL_EXTRACTION.md)
§4. **Check for an existing hook before adding one**: the first attempt at this
added a second, redundant uptime hook to `console.rs`.

## Printing rules (required)

**All kernel console output must go through `safe_print!` or `tprint!`.** The
heap must never be touched on a path that ends at the console. This is a hard
rule, not a style preference: the console is what you have left when the
allocator is the thing that broke, and a diagnostic that needs a healthy heap
to report allocator health is the wrong shape for the job. `ALLOC_PRINT_AUDIT.md`
found five violations of it, one of them inside the sync-EL1 crash handler,
where an `alloc::format!` one call-graph hop away could have re-entered the
TALC lock and hung the handler mid-dump.

Concretely:

- **Do** use `crate::safe_print!(N, "fmt\n", args…)` — or `tprint!` when you
  want the `[T<secs>.<cs>]` uptime stamp. Both are `#[macro_export]`ed from
  `akuma-primitives`, so any crate can reach them as
  `akuma_primitives::{safe_print,tprint}!`, and the binary re-exports both at its
  crate root. Calling `tprint!` unqualified from a submodule of the binary needs
  a `use crate::tprint;` — it is no longer textually in scope the way a local
  `macro_rules!` was.
- **Don't** hand-roll a `struct Buf([u8; N], usize)` + `impl core::fmt::Write`
  to do a single `write!` before flushing. That *is* the macro body, unrolled.
  The codebase had eight such reimplementations; the audit's remediation
  removed the redundant ones.
- **Don't** write `pub fn foo() -> alloc::string::String` for a "format some
  counters into one line" helper. The owned `String` return type is the tell —
  every caller discards it after one read, and it forces an allocation on a
  console path. Take `w: &mut dyn core::fmt::Write` and write into the
  caller's stack buffer instead. `pmm::dp_counters_line`,
  `file_page_cache::stats_line`, and `syscall::mem::dontneed_audit_line` are
  the worked examples.
- **Don't** assume `format_args!` is the risk. It isn't: constructing
  `Arguments` and rendering it via `core::fmt::write` into a stack sink is
  heap-free by construction, padding included. The risk is always an
  *argument expression* that allocates before formatting starts.

- **Don't** allocate while holding a console sink's lock. The allocator itself
  prints: `akuma-alloc`'s heap monitor reports a crossed threshold through
  `safe_print!`, and on amd64 every print reaches the framebuffer console's
  `CONSOLE` lock (`multiboot2::mirror_byte`). An allocation made under that lock
  that crosses a threshold re-enters the lock and spins forever. Size the
  allocation under the lock, drop the lock, allocate, then lock again to install
  it (`multiboot2::fb_enable_double_buffer`;
  [`AMD64_FB_BACK_BUFFER_DEADLOCK.md`](../../archive/AMD64_FB_BACK_BUFFER_DEADLOCK.md)).

Two narrow exemptions, both established by the audit rather than assumed:

1. **Genuinely variable-cardinality output** — a loop over a runtime-sized
   collection can't collapse into one macro call. Build it into a fixed stack
   buffer anyway (`console::StackWriter`, or `akuma-exec`'s `process::FmtBuf`,
   which borrows the caller's buffer), never a `String`. See
   `process::stats::dump()`'s per-syscall breakdown and
   `children::lazy_region_debug`'s region list. A multi-`write!` buffer flushed
   once is also what keeps a multi-field line from being interleaved by another
   core's output mid-message.
2. **Paths that may run with no runtime registered** — `sync.rs`'s
   `log_kernel_lock_stuck`/`log_kernel_lock_recovered` use
   `akuma_primitives::console::print_args_if_registered`, not `safe_print!`,
   because host unit tests drive `KernelLock` directly and `safe_print!`
   resolves `runtime()` unconditionally. `print_args_if_registered` probes
   `is_print_registered()` and skips the format-and-print entirely when unset.
   A diagnostic must never be the thing that panics.

Boot self-tests (`crates/akuma-kernel-tests-aarch64/src/tests.rs`, `crates/akuma-kernel-tests-aarch64/src/process_tests.rs`, `src/shell_tests.rs`)
are out of scope — they run in ordinary thread context at boot, never inside
IRQ/lock/allocator-reentrant code, and their `format!` calls mostly build test
fixture paths rather than console content. Likewise `/proc` file *contents*
(`src/vfs/proc.rs`, `src/syscall/log.rs`): heap allocation there is normal VFS
behavior, not a print-path violation.

Nothing enforces this mechanically yet — there is no clippy-adjacent hook, and
all five violations were found by hand. Until one exists, this section is the
enforcement.

## Input

Line discipline, termios and the raw/canonical bit live in `akuma-tty`: [`tty.md`](tty.md).

`has_char()`/`getchar()` (`:244-251`) are the non-blocking read primitives
(check `has_data()` before calling `getchar`). `getchar_blocking()` and
`read_line()` (`:255-277`, both `#[allow(dead_code)]`) are unused convenience
wrappers kept for callers outside the normal async SSH input path.

## Framebuffer console: font and pointer (amd64)

- **Resets.** RIS (`ESC c`) restores every mode a program can switch on and die holding:
  mouse reporting and SGR mouse, synchronized output (`2026`), the alternate screen, scroll
  region, pen, autowrap, cursor, saved cursor; it keeps only the console's own settings
  (margin `9001`, smoothing `9002`). DECSTR (`CSI ! p`) is the same minus the clear and the
  mouse/sync/alt modes. **A new private mode must be added to `Console::full_reset`**, or
  `reset` cannot undo it (`crates/akuma-fbcon/tests/reset.rs`,
  [`archive/YOGA7_SLOW_BOOT_AND_CONSOLE_RESET.md`](../../archive/YOGA7_SLOW_BOOT_AND_CONSOLE_RESET.md)).
- **Font.** `Console::choose_font` picks the baked IBM Plex Mono cut by screen
  height: 12x24 by default, **11x22 for scale-1 screens at least
  `FONT_22_MIN_HEIGHT` (1000) pixels tall** (2026-10-16, 10 % smaller — the
  ryzen's 1920x1200 panel), 20x40 where the default would be drawn at scale 2
  (4K), the Spleen fallback when 80 columns do not fit. `/etc/console.conf`'s
  `font = 20|22|24|32|40|48` overrides it (`20` is the 10x20 cut, added
  2026-10-16 and never a default).
- **Smooth text (2026-10-16).** The 10x20, 11x22 and 12x24 cuts carry a second,
  **subpixel** table for ASCII and Latin-1 (191 glyphs, ~140 KB a cut): the same
  outlines baked at 3x horizontal resolution with FreeType's FIR5 filter
  (`build.rs`, `rasterize_lcd`), one coverage per colour stripe, so a vertical stem
  lands on a third of a pixel instead of a whole one — most of what makes text on
  a ~140 ppi panel look even. Default on, RGB stripe order. `/etc/console.conf`
  `smooth = lcd|bgr|gray` sets it, and `CSI ? 9002 h` / `; 2 h` / `l` flips it live
  (RGB / BGR / gray) with a repaint, to compare on the screen: `printf '\e[?9002l'`.
  Every other code point, and the other cuts, stay gray. A wrong stripe order shows
  as colour fringes on the wrong side of each stem. Pinned by
  `crates/akuma-fbcon/tests/fallbacks.rs`; `tests/font_compare.rs` writes the
  zoomed comparison image.
- **Glyph fallbacks, so a missing character is not a box (2026-10-16).** For a code
  point the text font does not draw, in order: (1) a different spelling of one it
  does — typographic spaces `U+2000-200A 202F 205F` fold to a space; (2) Unifont's
  8x16 bitmap (Greek, Cyrillic, Latin Extended-B, and the **narrow symbols**:
  arrows, `⎿ ∗ ❯`, `◐◑◒◓`); (3) Unifont's 16x16 **symbol** (`⏺ ✻ ✽ ✶ ✳ ✢ ⏵ ➜ ⚠ ★`
  — the dingbats Claude Code draws), scaled down to the cell by area averaging so a
  1-pixel stroke stays a stroke (`unifont::paint_symbol`); (4) the code point in a
  box — four hex digits in 3x5 pixels, two rows of two in a one-column cell, one row
  of four across two — so the gap says *what* is missing. Both Unifont tables come
  from `scripts/bake_unifont.py` over the symbol blocks (`SYMBOLS` in
  `src/unifont.rs`: arrows, math operators, technical, shapes, miscellaneous
  symbols, dingbats, supplemental arrows, `U+2B00` block); the baked files are
  committed (`narrow-8.bin` 44 KB, `symbol-16.bin` 55 KB).
- **Mouse reporting.** The console records `CSI ? 1000/1002/1003 h` and
  `1006 h` (`Console::mouse_mode`) and exposes its cell grid
  (`Console::text_grid`); whoever owns a pointing device types the reports in.
  On the ryzen that is the touchpad bridge — see
  [`touchpad.md`](touchpad.md). `Console::set_pointer` marks the pointer's cell
  (inverted), drawn on the idle lap and undone by the next write.

## Background

- `docs/archive/ALLOC_PRINT_AUDIT.md` — the survey behind "Printing rules"
  above: every writer reimplementation and heap-on-console-path violation in
  `src/` and `crates/akuma-exec/src/`, with §7 recording the remediation.
- `docs/archive/SERIAL_TRACE_TRAFFIC_AUDIT.md` — the other half of console
  discipline: *volume*. Heap-free prints still saturate a 115200-baud UART and
  serialize every logging core on the console lock; per-event traces need a
  config flag with a live reader.
- `docs/archive/MULTIKERNEL.md` (§8.2) — the removed one-kernel-per-core
  design's per-core SPSC console ring, which `emit()` used to route through
  before the multikernel was removed (`docs/archive/TRIM_FAT_MULTIKERNEL.md`).
