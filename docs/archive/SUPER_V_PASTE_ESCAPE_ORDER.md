# Super+V reached herdr as `[118;9u` then `ESC` (2026-12-18)

Status: **fixed** (`crates/akuma-drivers-amd64/src/kbd.rs` `getb`, plus `overlays/yoga7/rootfs/usr/local/bin/herdr-super-paste`).
Verified on the yoga7: Super+V in a herdr pane runs the binding and pastes (`/tmp/herdr-super-paste.log`:
`pane=w1:p1 bytes=19 rc=0`), and herdr's client log stopped reporting a lone escape per press.

## Symptom

Super+V in herdr on the yoga7's built-in (i8042) keyboard pasted nothing (FUTURE_WORK F21). `herdr-paste --stdout`
printed the clipboard, so the copy side worked. Each press left
`herdr::raw_input: flushing lone escape after input timeout ... bytes=[27]` in `herdr-client.log`.

## Cause

The i8042 decoder emits a multi-byte key as its first byte plus the rest in a queue. `has_byte()` decodes ahead and
keeps that first byte in `pending`; it only decodes while the queue is empty, so `pending` is always the *first* byte
of the sequence it queued. `getb()` popped the queue before `pending`, so a poller that asked `has_byte()` first
(the console pump does) received `[118;9u` and then `ESC`. herdr saw literal text followed by a lone Escape, and
never matched `super+v`. Any other sequence that `has_byte()` decoded ahead (arrows, Home/End) could be reordered
the same way; that was not observed separately.

## Fix

`getb()` returns `pending` before the queue. The binding now runs `herdr-super-paste`, which types
`herdr-paste --stdout` into the focused pane with `herdr pane send-text` (the path that worked by hand) and logs each
run; it replaced `/bin/herdr-paste` in `/root/.config/herdr/config.toml` on the yoga7.

## Open

- `herdr-super-paste` passes the clipboard on `herdr pane send-text`'s command line, so it is visible in
  `/proc/<pid>/cmdline` while that runs, and a multi-line paste is typed line by line (no bracketed paste). Why
  `herdr-paste`'s own `pane.paste` request stopped working was not found.

## Background

- `docs/reference/subsystems/drivers/` (keyboard), `userspace/copypaste/README.md`, commit `adf004ba` (Super+key as CSI u).
