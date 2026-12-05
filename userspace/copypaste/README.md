# copypaste: a clipboard for the console

`wl-copy`, `wl-paste` and `herdr-paste` for an Akuma box with no Wayland
compositor. The clipboard is userland's: the kernel only reports keys (Super+V
arrives as `ESC [118;9u`, `akuma_keys::csiu`).

| binary | does |
|---|---|
| `wl-copy` | stores its arguments, or stdin, as the clipboard. `-p` primary, `-n` trim one newline, `-c` clear, `-t <text type>`; `-o`/`-f`/`-s` accepted and ignored |
| `wl-paste` | prints it. A newline is appended unless the text ends in one or `-n` is given. `-l` lists `text/plain`. A non-text `-t` (an image) finds nothing |
| `herdr-paste` | types it into herdr's focused pane: `$HERDR_BIN_PATH pane send-text $HERDR_ACTIVE_PANE_ID <text>`, line breaks as CR |

The text is in `$XDG_RUNTIME_DIR/akuma-clipboard` (`/tmp` without one),
`-primary` beside it. It is written beside the file, made mode 600, and renamed
over it, so a reader never sees half a copy. At most 1 MiB, which is what herdr
reads back. Anything past that is refused rather than cut short.

## How programs find it

herdr (`src/platform/linux.rs`) and hx call `wl-copy`/`wl-paste` when
`WAYLAND_DISPLAY` is set. The console service sets it to `akuma-console`, a
socket that does not exist (`amd64/mkdisk.sh`'s `console.conf`, the ryzen
overlay's, yoga7's `herdr-kiosk.conf`). Over ssh herdr still copies with OSC 52
to the client's own terminal (it prefers that when `SSH_CONNECTION` is set).

herdr has no paste action: on a desktop the outer terminal pastes for it. So
its config binds Super+V to this one:

```toml
[[keys.command]]
key = "super+v"
type = "shell"
command = "/bin/herdr-paste"
```

`send-text` writes raw bytes and cannot see the pane's mode 2004, so the paste
is not bracketed: a multi-line paste into a shell runs line by line, as in a
terminal with bracketed paste off. A herdr `paste` action using its own
`Pane::try_send_paste` would fix that, and would need a herdr fork.

## Tests

```bash
cd userspace && cargo test -p copypaste --lib --no-default-features --target $(rustc -vV | sed -n 's/^host: //p')
```

Verify on a box: `echo hi | wl-copy && wl-paste` prints `hi`. In herdr, select
text with the mouse, then press Super+V in another pane: the text is typed there.
