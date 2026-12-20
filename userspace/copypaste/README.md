# copypaste: copy and paste on the Akuma console

The Akuma console has no window system, so there is no desktop clipboard. This
package is one: `wl-copy` and `wl-paste` with the same command lines as the
Wayland tools, keeping the text in a file, plus `herdr-paste`, which types it into
herdr. The kernel's only part is reporting the keys: Super+V reaches programs as
`ESC [118;9u` (`crates/akuma-keys/src/csiu.rs`).

## Using it

**In herdr** (the console's usual setup):

| to | do |
|---|---|
| copy | select text with the mouse (or touchpad); herdr copies on release (`copy_on_select`). Copy mode (`keys.copy_mode`) copies too |
| paste | **Super+V**: the text goes to the focused pane. A mouse selection focuses the pane it was made in, so click the target pane first |
| paste into herdr's own fields (rename, search) | Ctrl+V |

**In hx**: yank to the system clipboard with `space y` (or `"+y`), paste with
`space p` (`"+p`). hx finds `wl-copy`/`wl-paste` the same way herdr does. With a
stock herdr, Super+V into hx works only in insert mode (`i` first): in normal
mode the text arrives as keys and runs as commands (`hello` moves the cursor and
`o` opens a line). `space p` has no such trap.

**In a shell or a script:**

```sh
echo hello | wl-copy          # copy stdin
wl-copy some words            # copy the arguments, joined by spaces
wl-paste                      # print it (a newline is added if it has none)
wl-paste -n                   # print it exactly
herdr-paste --stdout          # the same: print it, type nothing
wl-copy -p text; wl-paste -p  # the primary selection, a second clipboard
wl-copy --clear               # empty it
git diff | wl-copy            # then Super+V in another pane
```

**Over ssh**, herdr copies to *your* terminal's clipboard with OSC 52, not to this
one (it prefers that whenever `SSH_CONNECTION` is set), and you paste with your
terminal's own paste key. `wl-copy`/`wl-paste` typed in an ssh session still use
the box's clipboard.

## How it is wired

Three things, all in the images `amd64/mkdisk.sh` makes. On yoga7 they are on p5,
shipped by `overlays/yoga7/cycle.py`:

1. `/bin/wl-copy`, `/bin/wl-paste`, `/bin/herdr-paste`, built from this package.
2. `env = WAYLAND_DISPLAY=akuma-console` in the console's herd service
   (`/etc/herd/enabled/console.conf`, and `herdr-kiosk.conf` on yoga7). There is
   no such socket. The variable is only what makes herdr and hx call
   `wl-copy`/`wl-paste` instead of falling back to OSC 52, which the console
   ignores.
3. In `/root/.config/herdr/config.toml` (from `overlays/ryzen/rootfs`):

   ```toml
   [[keys.command]]
   key = "super+v"
   type = "shell"
   command = "/bin/herdr-paste"
   description = "paste the clipboard"
   ```

   herdr has no paste action of its own (a desktop terminal pastes for it), so
   Super+V runs `herdr-paste`. It sends herdr a `pane.paste` request for
   `$HERDR_ACTIVE_PANE_ID` on herdr's API socket (`$HERDR_SOCKET_PATH`, else
   `~/.config/herdr/herdr.sock`), with line breaks typed as CR, as Enter sends
   them. `pane.paste` exists only in our herdr: the fork
   [netoneko/herdr](https://github.com/netoneko/herdr), branch
   `akuma-pane-paste-master` (tag `akuma-pane-paste-1` is the build on yoga7's
   p5), also kept here as [`herdr-pane-paste.patch`](herdr-pane-paste.patch)
   with its build line. It calls herdr's own `Pane::try_send_paste`, which
   brackets the text when the pane's program turned bracketed paste on. A stock
   herdr answers `unknown variant`, and `herdr-paste` sends the text again as
   `pane.send_text`, typed keys. herdr sets the variables for a `shell` keybinding. Typed by hand in a
   pane, `herdr-paste` pastes into that pane (`HERDR_PANE_ID`). It does not run
   `herdr pane send-text <text>`: the text would be an argument, readable by
   every process through `ps` while the CLI runs.

The text is in `$XDG_RUNTIME_DIR/akuma-clipboard` (`/tmp/akuma-clipboard` on
Akuma, which has no `XDG_RUNTIME_DIR`), and `-primary` beside it. It is mode 600,
written beside the file and renamed over it, so a reader never sees half a copy.
It survives a reboot, since `/tmp` is on disk. It holds at most 1 MiB, what herdr
reads back. A bigger copy is refused, never cut short.

## Limits

- **With a stock herdr the paste is not bracketed.** `send_text` cannot see
  whether the pane asked for bracketed paste (mode 2004), and herdr's API does
  not report it, so a multi-line paste into a shell runs line by line, and hx
  receives it as typed keys (in normal mode, as commands). The patched herdr's
  `pane.paste` fixes it. Building it needs Zig 0.16.0 on `PATH` (for
  `libghostty-vt`) and a musl cross compiler; the build line is in the patch.
- Text only: `wl-paste -t image/png` (herdr's and Claude Code's image paste)
  finds nothing, as on a desktop with only text copied.
- Super+C and Super+X are not bound: selecting already copies.
- `wl-copy --paste-once`, `--foreground` and `--seat` are accepted and do nothing.
  `wl-paste --watch` is refused.

## When it does not work

| symptom | check |
|---|---|
| Super+V does nothing in herdr | `cat -v` outside herdr, then Super+V: it must print `^[[118;9u`. Nothing printed means the kernel is too old (before `adf004ba`). If it prints, check the `super+v` block in herdr's config, and `herdr server reload-config` or restart herdr |
| a selection is not copied | `echo $WAYLAND_DISPLAY` in a pane: it must say `akuma-console`. herdr reads it at start, so restart herdr after changing the service. `ls -l /tmp/akuma-clipboard` must change after a selection |
| `wl-paste` says `Nothing is copied` | the clipboard is empty: nothing was copied since it was cleared, or the copy was refused (too big) |
| Super+V into hx mangles the file | hx was in normal mode and herdr is stock (see Limits): undo with `u`, press `i`, paste again |
| the paste lands in the other pane | the mouse selection focused the pane it was made in: click the target pane first |
| `herdr-paste: not in a herdr pane` | it was run outside herdr. In a pane it pastes into that pane (`HERDR_PANE_ID`); outside one, `wl-paste` prints the clipboard |

## Building and testing

```bash
cd userspace
cargo build -p copypaste --target x86_64-unknown-none --release
cargo test -p copypaste --lib --no-default-features --target $(rustc -vV | sed -n 's/^host: //p')
```

The pure half (`src/lib.rs`: option parsing, newline rules, the store path, how
a paste is typed) is host-tested. `src/sys.rs` and `src/bin/` are the effects.

**Verify** on a box: `echo hi | wl-copy && wl-paste` prints `hi`, and so does
`herdr-paste --stdout` (without the newline). In herdr, select text with the
mouse, click another pane, then Super+V types it there.

Driven remotely (no hands at the keyboard): run `herdr` in a pty over ssh with
`WAYLAND_DISPLAY=akuma-console` and `SSH_CONNECTION` unset, so it attaches to the
console's server; type `ESC [118;9u` for Super+V and `ESC [<0;col;rowM` ...
`ESC [<0;col;rowm` for a mouse drag, and read the panes with `herdr pane read`.
