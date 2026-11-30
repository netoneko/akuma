# kami (紙, "paper")

> **Retired 2026-11-30.** `userspace/kami` was removed on branch `kiosk-rs-fb` once Chromium ran
> as a native Wayland client of the kiosk compositor on the yoga's metal
> ([`KIOSK_RS_WGPU_FRAMEBUFFER.md`](KIOSK_RS_WGPU_FRAMEBUFFER.md), FUTURE_WORK F4). This was its
> README; relative paths below (`src/`, `probe/`) name files in that tree, which `git log` still has
> (last commit with it: the parent of the removal).

A headless Chromium on the Linux framebuffer. Chromium renders in software and
sends a PNG screencast over the DevTools Protocol, and `kami` blits each frame
onto `/dev/fb0`. Keys typed on the tty go back as CDP input events.

It is a static x86_64 musl binary with no dependencies beyond `libc` and
`miniz_oxide` (both already in `userspace/Cargo.lock`). The PNG decoder and the
JSON field scanning are hand-written. It talks to Chromium over
`--remote-debugging-pipe` (fds 3/4), not TCP, so it needs pipes, a unix socket
and `/dev/fb0`, and nothing else from the kernel.

```sh
./build.sh                                   # -> target/x86_64-unknown-linux-musl/release/kami
kami https://en.wikipedia.org/wiki/Paper     # first run starts Chromium
kami                                         # later sessions reattach to the same tab
kami --kill                                  # stop Chromium
```

With no URL, a fresh tab opens the home page, `https://www.tumblr.com/` (the
`HOME` constant in `src/main.rs`). Reattaching with no URL keeps whatever the
tab is showing.

**Page size.** The page is as big as the screen allows: `--scale` defaults to
auto (`display::auto_scale`), the largest scale (at most 2) that still leaves a
1280x720 page, minus the status bar. The 1920x1200 laptop gets scale 1 and a
1920x1176 page; a 4K panel gets scale 2 and 1920x1068. (It was a fixed 2, which
left the laptop a 960x588 page; example.com's link sat below the fold of that
and link hints found nothing.)

## Keys

Keys are modal, like vim (`src/nav.rs`, host-tested).

- **Normal** (start): `j`/`k` scroll, `d`/`u` half a page, `gg`/`G` top/bottom,
  `H`/`L` back/forward, `r` reload, `f` link hints, `i` insert mode. Other
  letters are swallowed. Arrows, PgUp/PgDn, Home/End, Enter, Tab, Backspace
  and Esc still pass to the page (Esc closes a page's own dialog).
- **Link hints** (`f`): every visible clickable element (links, buttons,
  inputs, `role=button`, `cursor:pointer` leaves; through open shadow roots
  and same-origin iframes) gets a yellow letter label (home row `asdfghjkl`,
  fixed width). Type the label to click it with a real mouse event; Esc
  cancels, Backspace un-types. Clicking a text field enters insert mode.
  Cross-origin iframes get no hints. When nothing is found the page helper
  says why in the input log (`hints: nothing found; {matched, small, off,
  hidden, ...}`).
- **Insert** (`i`): all keys go to the page; Esc blurs and returns to Normal.
- **Images** (`v`, `kami tui` only): label the images on screen; the label
  opens one full screen (see `kami tui` below).
- Ctrl-R reloads; **Ctrl-Q or Ctrl-C quits** (any mode, even when Chromium is
  not answering: a separate input thread watches for them).

Verified 2026-10-09 on the ryzen laptop, over an ssh pty so the tty and the
input thread were real: `j`/`k` scroll (a new frame each), `H` goes back,
`f` finds example.com's link, its label clicks it and Chromium starts
navigating, Ctrl-Q exits and the daemon detaches the session. Not yet tried
from the console keyboard itself, and not against Tumblr's cookie notice (it
did not appear in the frames captured; see Known gaps).

## `kami tui`: the page in a terminal (2026-10-10)

`kami tui [--page-fonts] [URL]` paints the page's *layout* into the terminal
with ratatui instead of blitting pixels to `/dev/fb0`, so it works over ssh, in
a rio pane, or in any terminal. kami works over the TUI,
and you can log into Tumblr from it. It is a build option, **off by default**:

```sh
./build.sh --features tui              # x86_64 musl, as above (1.28 MB vs 0.90 MB)
cargo build --release --features tui --target $(rustc -vV | sed -n 's/^host: //p')   # this machine
```

Without the feature `kami tui` says so and exits. It shares everything but the
output with the framebuffer kami: the daemon, the tab (a `kami tui` and a
`kami` can take turns on the same page), the keys, link hints and status line.

How it works (`src/tui/`, the layout half of `src/machine.rs`):

- **No screencast.** The machine runs in layout mode (`Output::Layout`): every
  250 ms it asks the page whether it changed (`layout.js`, a counter bumped by a
  `MutationObserver` and by scroll/resize/load/font events), and when it did,
  it requests `DOMSnapshot.captureSnapshot`. That is Chromium's own layout:
  every box and every line of text with its document position, the computed
  colours and weights, and the paint order. Pages that keep changing are
  snapshotted at most every 500 ms, and input skips the wait.
- **Terminal cells.** `cells.js` gives all text one monospace face at 16 px, so
  every character is one advance (9.63 CSS px in Menlo/DejaVu Sans Mono), and
  the viewport is `cols x 9.63` px wide. Chromium's line breaking then matches
  the terminal's columns. The grid measures the real advance from the page's own
  text rather than trusting the constant. `--page-fonts` turns it off: text then
  keeps its proportional fonts and long runs push later text to the right.
- **Rows come from the text, not from dividing y.** Line boxes whose middles
  fall in the current line join it, and a vertical gap of most of a row (a
  paragraph margin) becomes up to 3 blank rows (`grid.rs`). Backgrounds then
  cover the rows of the lines inside them, in paint order, on the page's
  canvas colour (root/body background, else white).
- **Three layers:** the document (scrolls); `position:fixed` content (stays
  on its screen row: headers, cookie bars); and link-hint labels, drawn last on
  the rows of what they label, pushed apart when they would overlap.
- **Local scrolling.** The whole document is in the grid, so `j`/`k`
  (3 rows), `d`/`u`, `gg`/`G` and, in Normal mode, the arrows/PgUp/PgDn/Home/End
  move the view with no round-trip to Chromium. The page is then scrolled to
  match (`window.scrollTo`), so lazy content loads and `f` labels what is on
  screen. When the page scrolls itself (navigation, an anchor, its own script),
  the view follows, except for a snapshot asked for before kami's own last
  scroll.
- **Real images with the kitty graphics protocol** where the terminal has it:
  Ghostty, kitty, WezTerm and rio (its CPU renderer too, so the Akuma
  framebuffer build). Named terminals are recognised from `TERM`/
  `TERM_PROGRAM`/`KITTY_WINDOW_ID`; otherwise kami asks, once at startup
  before its input thread owns the tty: kitty's 1x1 query plus Primary Device
  Attributes, `OK` before the attributes meaning yes, at most 500 ms. That is
  what makes it work over ssh, where only `TERM` crosses and rio says
  `xterm-256color` wherever there is no `xterm-rio` terminfo (Akuma, most
  servers). `--images kitty|blocks` or `KAMI_IMAGES` overrides. Verified on
  Ghostty 1.3.1 by hand (2026-10-10); rio's support read from its source
  (`rio-vt/src/ansi/kitty_graphics_protocol.rs`: PNG, chunking, cropped
  placements, `z<0` under text) but not yet run.
  Each image on screen is captured on its own as a PNG at about the
  terminal's pixel density (`TIOCGWINSZ` gives the cell size) and sent to the
  terminal once, as is (`f=100`: the terminal decodes it); every frame then
  drops all placements and places the visible ones, cropped to the rows
  shown, under the text (`z=-1`) so captions stay readable, and kept off rows
  where a fixed header crosses the image. An image a fixed box covers is not
  captured until the view has moved off it (a capture is of what is painted,
  and Tumblr's sign-up bar was baked into its post images). Until an image is
  captured, and for images taller than the viewport, half blocks as below.
- **`v` opens an image up close**: the images on screen get letter labels
  (one image opens at once); the label opens it full screen, as large as the
  screen allows with its aspect, the alt text as a caption; Esc, `q` or `v`
  closes it and the view is where it was. It is re-captured for the viewer
  at the screen's resolution (`captureBeyondViewport`, so a tall image comes
  whole), as kitty pixels or, without kitty, half blocks resampled to the
  whole screen. The viewer can only be as sharp as what the page loaded: a
  250 px thumbnail stays a thumbnail.
- **Images are pixels** even without kitty, as `▀` half blocks (upper pixel foreground, lower
  background), in any truecolour terminal. After each snapshot kami captures the
  page's viewport at about 2 px per cell (`Page.captureScreenshot` with a clip
  inside the viewport: a 100-column view is a ~240x150 PNG, 30-50 ms on a Mac)
  and samples every image on screen from it into a per-image cell cache,
  keyed by source and box, so pixels survive scrolling and relayout. An
  `<img>`/`<video>`/`<canvas>`/`<svg>` of 24 px or more gets rows for its
  height (text floated beside it shares them) and shows `[alt text]` on grey
  until pixels arrive. CSS `background-image`s and gradients fill in behind
  text and never cover it. No `captureBeyondViewport`: it resizes the page
  for the capture (two `resize` events, a reflow, 0.9 s) and lazy images
  below the fold are not loaded anyway; they fill in as the view reaches them.
- **Iframes** (same-origin and, with kami's site-isolation flags, cross-origin
  too) come as further snapshot documents; each is placed at its iframe's box,
  clipped to it, on the iframe's layer. Tumblr's cookie notice is one: before
  this it was an empty white box over the page. `cells.js` and the change
  counter reach into same-origin frames as well (a script-built
  `about:blank` frame never runs a new-document script).
- **Occlusion**: items and backgrounds carry Chromium's paint order (per
  document, nested under the host iframe's), and text behind a box painted
  after it does not show through (Tumblr's sign-up bar under its own dialog).
- Images show as `[alt text]` inside their box. Inputs show their value,
  underlined (placeholders dimmed, passwords masked), checkboxes as `[x]`/`[ ]`,
  selects as the chosen option. Text in a 1x1 px element (screen-reader-only
  skip links, hidden button labels) and icon-font glyphs (private-use code
  points) are dropped.

Debugging: `KAMI_TUI_DUMP=<path>` writes the screen after every draw, as plain
text to `<path>` and with colour (truecolour SGR) to `<path>.ans`, so a run
with no human at the terminal can still be checked;
`KAMI_SNAPSHOT_DUMP=<path>` keeps the latest raw snapshot reply (that is how
`testdata/tui/test-snapshot.json` was made). The input log gets one line per
snapshot (`layout: snapshot 88 ms, 1121 KB`) and per layout (`1649 items, 78
fills -> 652 rows at 9.63 px/col in 0 ms`).

Checked 2026-10-10 against Chrome on macOS (kami builds and runs natively on
the Mac; the socket path must stay under macOS's 104-byte limit), in a pty
driven by `script` with keys fed on stdin:

| page | snapshot | result |
|---|---|---|
| `testdata/tui/test.html` | 10 KB, 1-5 ms | fixed header, wrapping, flex columns, table, input, image alt and list all placed; the script's change at 1.5 s re-snapshotted at 2.6 s; `j`/`G`/`gg` scroll locally; `f` labels and Esc |
| lkml.org | 82 KB, 7-10 ms | two-column message tables and kernel table as on the site. Needs a desktop user agent: lkml is behind Anubis, which refuses `HeadlessChrome` (`--chrome-arg --user-agent=...`) |
| en.wikipedia.org/wiki/Paper | 1.1 MB, 88 ms, parsed in 5 ms | TOC column, article beside the infobox, appearance sidebar, 652 rows |
| news.ycombinator.com | | the story list as on the site; 87 hints; `f` + `aad` clicked `new` and the view followed to `/newest` |
| www.tumblr.com | 1.4 MB, 110-125 ms | the cookie notice (an iframe) readable and clickable; trending cards, masonry posts with their images, avatars, tags and counts, the fixed sign-up bar. **Logging in works** (2026-10-11): the login form fills and Tumblr accepts the sign-in. An earlier attempt got "Your email or password were incorrect" twice; that is superseded |

**Deploying to ryzen Akuma (2026-10-10).** Built on the box itself, inside
Akuma, as the ryzen rule goes: the in-Akuma toolchain (`/etc/akuma-dev.env`:
nightly rustc with the `x86_64-unknown-linux-musl` std, its self-contained
crt, `gcc`) builds kami natively, since kami is its own workspace and needs
nothing else from the tree.

```sh
# Mac: ship a commit's kami tree (no target/) to /src/kami-tui
git archive --format=tar --prefix=kami-tui/ HEAD:userspace/kami | ssh -p 2222 root@<ryzen> 'rm -rf /src/kami-tui && cd /src && tar -xf -'
# ryzen Akuma (ssh drops on long commands over the wifi: run detached, poll the log)
. /etc/akuma-dev.env; cd /src/kami-tui
cargo fetch                                   # first time: ratatui/crossterm/miniz_oxide come over the wifi
cargo build --release --offline --features tui -j 4    # 61 s cold
cp /bin/kami /bin/kami.bak                    # once
cp target/release/kami /bin/kami.new && chmod +x /bin/kami.new && mv /bin/kami.new /bin/kami
```

The box answers ssh on 2222 at its wifi lease (`overlays/ryzen/wifi-ssh.py`
finds it; it was 192.168.1.159) with `~/.ssh/id_ed25519`, not the image's
`amd64-ssh-test-key`. Smoke test there, on its own socket and profile so a
running kami is left alone:
`kami tui --sock /tmp/kami-tui.sock --chrome-arg --user-data-dir=/tmp/kami-tui-profile file:///src/kami-tui/testdata/tui/test.html`.
Measured on the first run: Chromium answering after 5.6 s, the first snapshot
in 113 ms, later ones 1-2 ms for the test page. That run found a pty reporting
0x0 (`ssh -tt` with no terminal behind it) and ratatui then drawing nothing;
kami now draws at its own size (80x24 when the pty says 0).

A saved snapshot can be inspected with kami's own parser:
`KAMI_SNAPSHOT=<file> cargo test --features tui dump_snapshot -- --ignored --nocapture`
(`KAMI_SNAPSHOT_GREP=Fixed` narrows it).

**Privacy:** the input log records every tty chunk and every decoded input,
so text typed in insert mode (passwords included) lands in
`/tmp/kami-input.log` in clear. True of the framebuffer kami as well. Open:
log insert-mode text as its length only.

Next:

- **An edit line for form fields.** A hint that lands on a text field,
  password, textarea, checkbox, radio or `<select>` should open kami's own
  editor on the status line (instant local echo, no snapshot per keystroke;
  Enter commits with select-all + `Input.insertText`, Esc cancels);
  checkboxes and radios toggle; a `<select>` lists its options to pick from
  and commits with `value` + a `change` event. Headless Chromium draws no
  native `<select>` popup at all, so today a dropdown cannot be used.
- **A layout test suite from the W3C web-platform-tests**, once kami moves to
  its own repo: run WPT's CSS layout tests (flow, floats, tables, flexbox,
  grid, positioning, overflow, iframes) through `kami tui` and compare the
  cell grid against what the snapshot says, so layout regressions show up as
  test failures rather than in a screenshot.
- Borders (box drawing), scrolling *inside* an `overflow:auto` element,
  mouse clicks and wheel from the terminal, pixels in the fixed layer,
  sixel/iTerm2 images, and the viewer following an `<img>`'s `srcset` to its
  largest source for a sharper look than the page's thumbnail. Not yet run on
  Akuma.

## The status bar

`kami` draws the status bar itself, in the bottom 24 pixel rows of the
framebuffer, with a built-in 5x7 bitmap font (`src/bar.rs`; upper case, digits,
punctuation). It is not part of the page, so it shows when the page is blank,
loading, wedged, or has no fonts. It shows, in order: the startup stage with
elapsed seconds (`starting chromium`, `waiting for chromium to answer`,
`opening the tab`, `loading the page`, `waiting for the first frame`), then
the mode, a `[loading]` marker and the top frame's URL. Any Chromium request
unanswered for more than 4 s is appended: `!! no answer to Page.navigate for
12s`.

## Architecture

The session is a state machine with no I/O (`src/machine.rs`). `handle(Event)`
returns `Effect`s:

| Event in | Effect out |
|---|---|
| `Tick(ms)`, `Cdp(message)`, `Key(input)`, `Connected`/`ConnectFailed`, `DaemonGone`, `InputClosed`, `Presented{..}` | `TryConnect`, `Send(cdp message)`, `Present{png}`, `Status(text)`, `Log(line)`, `Done(error?)` |

It numbers its own requests, remembers which are outstanding and since when,
and never waits for a reply. The shell in `main.rs` only polls the daemon
socket and the tty, turns what arrives into events, and performs the effects
(socket write, PNG decode and blit, status draw, log line). Why: the code this
replaced blocked inside every CDP call, and while blocked it read no keys,
drew nothing and could not quit, so any Chromium stall looked like "kami hangs"
(measured 2026-10-09: a `Page.navigate` that never got a reply froze it for
the rest of the run). Everything in the machine (startup phases, retries,
navigate deadline, polling fallback, hints, stall reporting, quitting) is
host-tested with scripted events.

Other pure pieces: `nav.rs` (modes, keys to actions), `display.rs` (the
`Display` trait: `page_size`, `blit`, `status`; and `auto_scale`), `bar.rs`
(font and rendering). `fb.rs` is the framebuffer `Display`. **A rio pane is a
second `Display`**: frames out as an inline-image protocol, the status as an
ordinary text line, sized from `TIOCGWINSZ`; the machine does not change (see
"Future: kami in a rio split pane").

## Logs and telemetry

`/tmp/kami-input.log` (override with `KAMI_INPUT_LOG`; appended, one block per
session, seconds since launch in front of each line): the tty's termios before
and after raw mode, every raw chunk read in hex, each decoded input with the
mode and the actions it caused, the startup phases with their durations
(`startup: Target.getTargets: 3198 ms` ...), page lifecycle events, the top
frame's URL, every `captureScreenshot` call, every frame shown with decode and
blit times, the first-pixels marker, and the hint replies. When keys "do
nothing", the hex line says whether they reached kami at all.
Other knobs: `KAMI_DUMP=<path>` keeps the latest PNG shown. If the first
screencast frame is fully transparent (as Akuma's was before the GPU flags
below), kami switches to polling `Page.captureScreenshot` every 500 ms and
drops the screencast's frames (`--poll MS` forces it); a poll is ~0.2 s, so
that is a few fps, not 45.
`/tmp/kami.log` has Chromium's stderr plus the daemon's timestamped lines
(`+7540 ms: first message from chromium`). The timestamps come from per-core
clocks that differ by up to about a second on Akuma, so lines can look out of
order; the machine only ever uses the clock through a `max`.

## Tumblr: why scrolling stopped (2026-10-09, ryzen)

Telemetry from one `kami https://tumblr.com` session (`/tmp/kami-input.log`,
`/tmp/kami.log`):

- Cold Chromium: `Target.getTargets` answered 3.7-8.5 s after launch, every
  time (`first message from chromium` at +7.5 s). Navigation to `www.tumblr.com`
  committed after 4.6 s; first pixels at 25 s; `Page.loadEventFired` at 72 s.
- **The last frame was presented at 118 s.** For the next ~600 s `j`/`k`,
  ArrowDown, Tab and Enter reached kami (`tty chunk` -> `input` lines) and
  produced no frame at all. `ps` showed no `CrRendererMain`: the tab's renderer
  was gone and its CPU time was not moving.
- Cause, from `/tmp/kami.log` at +101 s: ~40 renderers had been forked (site
  isolation: one per cross-site iframe; pids 138 -> 400), then
  `[zygote_linux.cc:426] FATAL Check failed: Too many open files in system (23)`,
  `NOTREACHED hit. Did not receive ping from zygote child`, `Failed to send
  GetTerminationStatus message to zygote`. `ENFILE` is `crates/akuma-kernel-amd64/src/pipe.rs`'s
  machine-wide `MAX_PIPES` (256; a `socketpair` is two pipes). Raised to 2048.
  **Unverified live** until the kernel is rebuilt and tumblr reloaded.
- kami does not react to a dead renderer (`Inspector.targetCrashed` /
  `Target.targetCrashed` are not handled): the status bar says nothing and the
  user sees a frozen page. Open.
- Not the cause: the 990 ms `decode`/`blit` values in the log are the per-core
  clock skew described above (a thread migrating between cores), not stalls.
- **Fix 2 (kami only, verified live 2026-10-09, kernel still at the 256 cap):**
  `--disable-site-isolation-trials --renderer-process-limit=4` plus
  `IsolateOrigins,site-per-process` in `--disable-features`. Tumblr: 4 renderers
  instead of ~40, first pixels 15.6 s instead of 25.5 s, `loadEventFired` 31.8 s
  instead of 72.8 s, no zygote FATAL, frames still arriving at 90 s (n=1).
  `probe/page_try.py` printed `DIED` for it: its test is a substring match and
  the run had `session done: None`; ignore that label here.
- **Open (2026-10-09, after rebooting onto the pipe-cap kernel):** `https://www.tumblr.com`
  now commits its navigation (~2 s) and then paints **nothing**: no frame, no
  `loadEventFired`, no renderer thread seen; 3 runs. The same page loaded in
  32 s before the reboot. Not yet separated into kernel vs the new Chromium
  flags vs cold-start flakiness (about 1 in 4 cold starts has always been bad).
  A static local page (`file:///tmp/render.html`, 7200 px tall) renders 3 of 3
  and scrolls with a median 121 ms key->frame (`probe/scroll_try.py`), so the
  render path itself is fine; the failure is specific to loading Tumblr.
- **`Failed to adjust OOM score of renderer ...: No such file or directory`** is
  non-fatal and was **not** fixed by serving `/proc/<pid>/oom_score_adj` (Fix 28
  in the Chromium record): the pids it names are zygote children that had
  already exited. It marks child churn; it is not what stops the page.
- **What does stop Tumblr on the 2026-10-09 kernel:** `Network service crashed
  or was terminated, restarting service` ~3 s into the load (crashpad then logs
  `ptrace: Function not implemented`), and the restarted service logs
  `CreatePlatformSocket() failed: Address family not supported by protocol (97)`.
  Local `file://` pages never trigger it. The next experiment is to separate
  the kernel (AF_UNIX-park and kill-path commits are new on it) from the flags:
  boot the previous kernel with the current kami, or the current kernel with
  the previous flag set.
- **A wedged Chromium survives its client:** a Chromium left running by an
  earlier `page_try` could not navigate the next session
  (`arrived=false`, then `chromium has not answered for 45 s`) and the daemon
  could not restart it. Start probes from a cold Chromium (`scroll_try.py` and
  `page_try.py` do).
- Download speed, measured separately: 65 KB/s from a Mac on the LAN and 66 KB/s
  from the internet, so the link/driver is the ceiling (`/dev/wifi0` counters:
  `tx 3640, stack dropped 1556`, `retry-limit 54`). TLS/DNS setup is fine
  (`tls=0.3 s`). That is why tumblr's `loadEvent` takes 72 s; it is not what
  killed scrolling.

## Chromium flags, and what crashes it (2026-10-09, ryzen)

`daemon.rs::chromium_args` is the list.

- **No GPU process at all**: `--disable-gpu --disable-gpu-compositing
  --disable-software-rasterizer`. `--disable-gpu` alone still starts a GPU
  process for SwiftShader/ANGLE, which fails on every navigation here
  (`eglInitialize SwANGLE failed ... VK_KHR_surface not supported`, then
  `Exiting GPU process due to errors during initialization`) and respawns; after
  several the browser process aborted with SIGTRAP ~0.1 s after a navigation
  committed. With the three flags there were no GPU errors and the screencast
  frames are real (the first frame is no longer fully transparent, so the
  polling fallback below is not needed). Chromium's own headless guidance is
  `--disable-gpu --disable-software-rasterizer`, and the SwiftShader fallback
  is being phased out (opt-in from about Chrome 139). The exact "GPU process
  isn't usable" abort text was not confirmed in a source; the link between the
  respawning GPU process and the SIGTRAP is inference from the logs.
- **Slim set**: `--disable-background-networking --disable-sync
  --disable-extensions --disable-component-update --disable-default-apps
  --no-default-browser-check --disable-client-side-phishing-detection
  --disable-domain-reliability --disable-breakpad --disable-crash-reporter
  --disable-features=Translate,MediaRouter,OptimizationHints,BackForwardCache,
  AcceptCHFrame,InterestFeedContentSuggestions`. Measured with
  `probe/flags_ab.py` (4 cold starts per arm, 25 s hold): GPU flags only 3/4
  survived, slim 4/4, slim + crash flags 4/4; time to first pixels 8.6-12.8 s,
  10.0-13.7 s, 10.3-13.8 s. **Start-up time did not change and the stability
  difference is within noise at n=4**; the set stays for the background traffic
  it drops. The crashpad handlers still start despite the crash flags.
- **Still crashing**: Chromium's browser process still died on some cold starts
  after these flags (SIGSEGV on attach to a leftover instance, SIGSEGV loading
  `https://akuma.sh`, an earlier SIGTRAP with no GPU errors in the log). One in
  four or so; cause not found. When it dies the daemon exits and the next
  `kami` pays a 10-20 s cold start, which is most of "kami is slow to
  appear".
- **dbus**: Chromium tries the system bus on startup and keeps failing
  `NameHasOwner` calls (48 log lines in a session). `DBUS_SESSION_BUS_ADDRESS`
  and `DBUS_SYSTEM_BUS_ADDRESS` are set to `disabled:` for it; that changed the
  message ("Could not parse server address") and halved the count (24), but
  Chromium does not honour it fully. Harmless noise, not yet silenced.
- **Cleanup**: the daemon starts Chromium in its own process group and kills
  the group when the browser exits, so a crash no longer leaves zygotes, GPU
  processes and crashpad handlers behind (found: a GPU process from a crashed
  Chromium still alive hours later). It also detaches every CDP session a
  client attached and did not detach (a `kill -9`, or Ctrl-Q): left attached, a
  dead client's screencast waits for acks nobody sends and the next client's
  `Page.startScreencast` never gets a reply.
- **DNS**: `/etc/resolv.conf` listed the QEMU-only `10.0.2.3` first; every
  lookup paid for it on the wifi LAN (removed 2026-10-09).

## Chromium on Akuma can wedge the kernel (2026-10-09)

Twice in half an hour the ryzen box hung hard (needed bringing back by hand)
right after Chromium trees were killed: once inside a loop of cold starts that
`killall`ed Chromium between runs (`probe/flags_ab.py`), once straight after a
single `kill -9` of the browser process of a running session. The last klog
before the first hang ends in `[BKL] stuck: owner=2 waiter=7 tag=501 ...
spins=33554432`, next to `[TRAMP-MISMATCH] ... stale tid` and `killed by
signal 15`: the Big Kernel Lock held by the IRQ/scheduler bucket (tag 501) for
tens of millions of spins, the class of wedge in
`docs/archive/AKUMA_AMD64_SSH_WEDGE_CONTEXT_SWITCH_PF.md` and
`BKL_VFS_CARVE_OUT.md`. This is a kernel problem, not kami's; kami's part is
not to provoke it: the daemon now takes the group down with SIGTERM first (not
shown to help), and test loops that kill Chromium should be rare and spaced.
Until it is understood, treat "kill Chromium's tree" as a risky operation on
this kernel, and `kami --kill` too.

**Understood and fixed in the kernel, 2026-10-09** (`docs/archive/AKUMA_AMD64_SIGKILL_NATIVE_PATH.md`):
`kill(2)` on amd64 went through the AArch64 hard-kill path, which marks every
thread of the victim `TERMINATED` from the killer's core after a 2 s grace,
skipping the threads' own teardown; each `kill -9` of a Chromium tree leaked
~100 thread rows, and once the 448-row table was full the kernel sat in a
`[BKL] stuck` storm. Two things on kami's side were never doing what they
looked like: `kill(-pgid, …)` answered `ESRCH` on that kernel (the group
decode did not exist), so `kill_group`'s SIGTERM and SIGKILL reached nothing
and `group_alive` always said "gone"; the kill that actually landed was
`child.kill()` on the browser. Both work now, and the gentle order is fine to
keep.

## Known gaps

- **Japanese (CJK) fonts: unverified.** The Alpine rootfs on the Akuma
  partition has `font-noto` (Latin and other scripts, not CJK),
  `font-noto-emoji`, `-math`, `-symbols`, `font-dejavu`, `font-liberation`,
  `font-opensans` and `font-adobe-source-code-pro`, no CJK package. Yet
  `https://akuma.sh/` drew its 悪魔 heading correctly (frame captured
  2026-10-09), so either that page ships its own web font or something already
  covers those two kanji. Not tested with a page that relies on system fonts
  (a local `file://` page of mixed kana/kanji would settle it). If it fails,
  stage a Japanese-capable package (`font-noto-cjk`, or a smaller one such as
  `font-ipa`; check what `apk` offers) onto the partition.
- **Tumblr renders its skeleton** (header, nav, fonts, loading placeholders)
  but the feed did not fill in within 50 s over the wifi link (measured about
  110 KB/s earlier; the app is several MB of JavaScript). Not tested for longer.
  The cookie notice did not appear in the frames captured, so clicking it is
  untested.
- `https://akuma.sh` renders correctly (3 of 3 loads on 2026-10-09: the neon
  title, the 悪魔 heading, the terminal window with its ASCII art, the footer).
  One earlier load killed Chromium with SIGSEGV; that is the general crash rate
  above, not the page.
- The first blit after launch took 1 s once (page faults on the framebuffer
  mapping); later blits take 1-6 ms.
- Not tried from the console keyboard (only over an ssh pty).

## Probes (`probe/`)

- `keyprobe.py`: a local Chrome driven over `--remote-debugging-pipe` with
  kami's exact messages (Tab+Enter, hints, wheel). Needs Chrome on the
  machine; no network needed with a local page.
- `ssh_keys.py HOST URL --keys "j,f,a,CTRL-Q" [--env KAMI_DUMP=/tmp/x.png]`:
  runs kami on a live Akuma over an ssh pty, sends keys, prints the new
  input log. **It paints on `/dev/fb0` and takes the console from whoever is
  using it.**
- `scroll_try.py HOST URL [--slow N] [--burst N] [--gap S] [--settle S]`:
  runs `kami --fb none` over an ssh pty from a cold Chromium, sends `j` keys
  (one at 1 s spacing, then a burst) and reports the time from each key to the
  next presented frame and the frames per second. 2026-10-09 on a 7200 px local
  page: median 121 ms for an isolated key, ~9 frames/s and 42 ms in a burst.
- `stable_try.py HOST [URL] [--runs N]`: N cold starts of a local page, each
  scrolled; PASS means ready and a frame after every key. 2026-10-09 on
  `file:///tmp/render.html`: 6/8 before Fixes 29-30, 8/8 after. "A frame after
  the key" is decided in **line order** since the evening of 2026-10-09: the
  timestamp match it used before scored a delivered frame as missing whenever
  the frame's line carried an earlier clock than the key's (cross-core skew;
  one such false FAIL in an 8-run series, key 17.417 s, frame 16.529 s).
  Latencies still come from the timestamps, so a skewed pair shows as a
  negative value the median absorbs.
- `nav_try.py HOST [--hops N]`: two 40-row pages (`testdata/pageA.html`,
  `pageB.html`, copied to `/tmp/` on the box) that link to each other at the
  bottom. From a cold Chromium: `j` x3, `G`, `f`, `a`, wait for the other page,
  repeat. **2026-10-09: hops 1 and 2 landed in ~2 s and hop 3 never did (every
  run) until Fixes 29-30 of the Chromium record (the renderer was dying of an
  `mprotect` bug); since then 8 of 8 hops land, every input gets a frame.** The log at the hang: the third `G` produced no frame, `f`
  sent `__kami.collect()` and no reply came back (the first two hops' replies
  took 10 ms), so the page's renderer stopped answering CDP after the third
  document load; kami then sat in hint mode. Reproducible, which is the point
  of the pages. On failure it prints the per-thread state of the renderer.
- `page_try.py HOST URL --runs N`: loads a URL N times with the null display
  (`kami --fb none`: nothing is painted, the console and keyboard are left
  alone), reports survival and time to first pixels, and saves the final frame
  of each run as a PNG. Each run starts a cold Chromium unless `--keep`, which
  is the kill-the-tree pattern warned about above: use few runs.
- `flags_ab.py HOST --runs N`: cold-start A/B of Chromium flag sets (the table
  above). Owns the kami daemon on the box.

## Session management

The daemon (`kami --daemon`, started detached by the first `kami`) owns one
Chromium and supervises it; each `kami` is a client of it on `/tmp/kami.sock`.

- **One daemon, one Chromium.** A daemon first connects to the socket: if
  something answers, it is serving and the new one exits. It then reaps the
  previous generation (`/tmp/kami.sock.pid` holds `daemon-pid chromium-pgid`;
  the old group is killed and the profile's `Singleton*` files removed), so a
  crashed Chromium's zygotes, GPU process and crashpad handlers cannot pile up.
- **Supervised.** When Chromium exits (a crash) or closes its pipe, the daemon
  starts another on the same socket and sends the attached client a
  `Kami.chromiumRestarted` event. More than 5 restarts in a minute is a crash
  loop and the daemon stops. The group is taken down gently (SIGTERM, up to
  3 s, then SIGKILL).
- **Pinned.** The tab a session attaches to is written to
  `/tmp/kami.sock.target`; the next `kami` prefers it if it is still there,
  rather than the first page.
- **Recovery.** On `Kami.chromiumRestarted`, or when Chromium has not answered
  any request for 45 s (the client asks `Kami.restart`; if nothing happens 20 s
  later the session ends saying so), the client starts again from
  `Target.getTargets`, attaches to the new tab and navigates back to the URL it
  was on. If the daemon itself vanishes the client replaces it, up to 3 times.
  The status bar shows `(chromium restarted xN)`.
- **Introspection.** `Kami.hello` asks the daemon for its pid, Chromium's pid,
  generation, restart count and uptime (logged at connect). `Kami.shutdown` is
  what `kami --kill` sends: Chromium's group is stopped and the daemon exits
  (an older daemon does not know it and `kami --kill` falls back to
  `Browser.close`).
- **Detach.** The daemon detaches every CDP session a client attached and did
  not detach (a `kill -9`, Ctrl-Q): a dead client's screencast otherwise waits
  for acks nobody sends and the next client's `Page.startScreencast` never gets
  a reply.

The recovery path is covered by host tests with scripted events; it has not yet
been watched on the box (see "Chromium on Akuma can wedge the kernel" below).

## Measured (2026-10-07, the trashcan under Ubuntu 25.04, Alpine 3.22 container)

Alpine's `chromium` 142.0.7444.59 (musl), `--headless --disable-gpu`. The
panel is `nvidia-drmdrmfb` 3840×2160, 32 bpp, stride 15360.

| | PNG | PNG `optimizeForSpeed` | JPEG q90 |
|---|---|---|---|
| `captureScreenshot` Wikipedia 1080p | 191 ms, 379 KB | 124 ms, 458 KB | 96 ms, 358 KB |
| `captureScreenshot` Wikipedia 4K | 602 ms, 975 KB | 418 ms, 1.18 MB | 305 ms, 915 KB |
| screencast, animated page, 1080p | 45 fps | – | 60 fps |
| screencast, animated page, true 4K (`--force-device-scale-factor=2`) | 11.7 fps | – | 17.7 fps |

The screencast ignores `Emulation.setDeviceMetricsOverride`'s scale factor
and sends frames at window size; only `--force-device-scale-factor` gives
native 4K. In `kami`, a 1920×1080 Wikipedia frame decodes in about 18 ms, and
the 2x blit to the 4K mapping takes about 40 ms.

`probe/` holds the Python harness that produced these numbers: `cdp.py`, a
pipe-CDP client that runs inside the container from `probe/Dockerfile`, and
`analyze.py`, which summarises an `strace -f` log.

## Kernel status on Akuma (2026-10-08)

`userspace/forktest/c_stress/chromeprobe.c` checks each of the three things
below: `SCM_RIGHTS`, cross-process shared files, and the huge `PROT_NONE`
reservations. Run it on Linux first; that run is the control.

On Linux it passes **16/16**, and since 2026-10-08 it passes **16/16** on the
amd64 kernel under Firecracker too. Four fixes got it there:

- **`SCM_RIGHTS`** on `AF_UNIX` (`SOCK_STREAM`, `SOCK_SEQPACKET`,
  `SOCK_DGRAM`). See
  [`docs/reference/subsystems/syscalls/net.md`](../../docs/reference/subsystems/syscalls/net.md)
  § "SCM_RIGHTS".
- **amd64 `sendmsg`/`recvmsg` on a unix fd.** These go to glue now; before,
  they answered `ENOTSOCK`.
- **Write-back by inode.** A shared-writable mapping of an unlinked file now
  keeps a page written by a process that has since exited. See
  [`docs/reference/subsystems/amd64-shared-write-mmap.md`](../../docs/reference/subsystems/amd64-shared-write-mmap.md).
- **`ftruncate`/`fallocate` by inode.** Chromium creates its shared-memory
  file, unlinks it, and only then sizes it. Going by path, that sizing was
  `ENOENT`.

The 1324 GiB reservation works, but costs about 290 ms against Linux's 0.5 ms,
nearly all of it in `munmap`.

Chromium's runs on Akuma (2026-10-08) found and fixed, in order:

- `setsockopt` on a unix fd was `ENOTSOCK` on amd64, and crashpad
  `CHECK`-crashed on it.
- `execve` copied the whole 250 MB binary into the kernel heap. It streams
  now, so a 4 GiB guest is enough.
- `int3` arrived as `SIGSEGV`. It's `SIGTRAP` now, so a `CHECK` reads as one.
- Regular-file reads stopped at 64 KiB.
- `CLOCK_REALTIME` was frozen at 0 with no network. musl's `mkdtemp` then
  retried one name 100 times, which was the ProcessSingleton failure.
- `prctl(PR_SET_NAME)` rewrote `/proc/self/exe`, so Chromium looked for its
  crashpad handler, its V8 snapshot and itself in `""`.
- `/proc/<pid>/task` did not exist, and the zygote's sandbox helper counts
  threads there.
- `mkdir` ignored its mode, and the ProcessSingleton `CHECK`s that its
  socket directory is exactly 0700.
- `SO_PASSCRED` produced no `SCM_CREDENTIALS`, and the browser takes each
  zygote child's pid from them.
- x86_64 `capget`/`capset` had no row, so the `capset` every zygote child
  makes right after `fork` (inside a `CHECK`) was `ENOSYS`, and every child
  died before its ping. Gate `capprobe.c`.
- `mmap`/`mprotect` refused `PROT_WRITE|PROT_EXEC`, which V8 asks for on its
  512 MB code range; every renderer died on it. Gate `jitprobe.c`.
- The kernel held 64 non-main threads **system-wide**; the GPU process's
  sixth thread got `EAGAIN`. Now 448. Gate `thrprobe.c`.
- x86_64 `fallocate` had no row (Chromium's shared-memory sizing, 82 `ENOSYS`
  per run). Gate `fallocprobe.c`.

**Chromium on Akuma renders (2026-10-08).** `chrome-once.sh` under
Firecracker exits 0 in about 28 s of guest time and its screenshot reads
"JavaScript ran: 6 x 7 = 42". The open list (the 256-row process table, `gettid()` of a main thread not
being its pid) is in the record below. `kami` itself on the trashcan's metal
was staged 2026-10-08 (kernel, Chromium and `/bin/kami` on the Akuma
partition); first boot result is in the handoff.

Finding these took a trace of failing syscalls (`strace_err` on the kernel
command line):
[`docs/runbooks/trace-failing-syscalls-amd64.md`](../../docs/runbooks/trace-failing-syscalls-amd64.md).

Full record:
[`docs/archive/AKUMA_AMD64_CHROMIUM_KERNEL_WORK.md`](../../docs/archive/AKUMA_AMD64_CHROMIUM_KERNEL_WORK.md).

## Running Chromium on Akuma (`probe/akuma/`)

The rig that runs Alpine's Chromium on the amd64 kernel under Firecracker, on
the trashcan:

- `push.sh` (laptop) builds the static probes and copies the scripts to
  `/root/cdp-probe/akuma/`.
- `mkimg.sh` builds the 2 GiB ext2 image from `probe/Dockerfile`.
- `run-fc.sh` boots a copy of it with `kami-smoke.sh` as the init script and
  dumps any screenshot into `out/`.

Details are in the scripts' headers and in
[`KAMI_HANDOFF_ROUND4.md`](../KAMI_HANDOFF_ROUND4.md),
which is also where the remaining kernel work is laid out.

## Tumblr on the ryzen laptop (2026-10-08)

*2026-10-09 correction: the empty screencast and the polling described below
were the GPU-process problem (see "Chromium flags"). With
`--disable-gpu-compositing --disable-software-rasterizer` the screencast frames
are real.*

`kami https://www.tumblr.com/` renders on **ryzen's Akuma over wifi** (entry 12,
1920x1200 `/dev/fb0`, Alpine's `chromium` 142 staged onto p3 with
`apk.static --root`, `/bin/kami`). Confirmed by a captured frame and by a
photo of the panel: Tumblr's layout paints (header, buttons, a dialog card,
the loading placeholder).

**It first rendered with no text, images only** (system-font text missing
everywhere; web-font text such as Tumblr's own nav labels drew). Cause and fix:
Chromium 152's font service hands fonts to the renderer through an unlinked,
`MAP_SHARED` temp file, and four kernel gaps broke that on Akuma
(`docs/archive/AKUMA_AMD64_CHROMIUM_KERNEL_WORK.md` Fixes 21-24: `pwritev2`
`RWF_NOAPPEND`, writes to unlinked files, reopening `/proc/self/fd/N`, and
read-only mappings not seeing shared-writable pages). Diagnosis tools, all in
`probe/akuma/`: `fontcdp.py` (which platform font does Chromium pick?),
`fonttrace.py` (Chromium trace of the font service), and the C probes
`fontmapprobe.c`/`pwv2probe.c`/`shmregionprobe.c` in `forktest/c_stress`. Do
the work on ryzen's Firecracker, not by rebooting the laptop: a Chromium-**152**
image (Alpine `latest`) is the one that matters, because Alpine 3.22's 142
never used this path.

Other findings from the same session:

- `kami` polls `captureScreenshot` because the screencast is empty (see the
  archive record). Once polling, it **must not blit the empty screencast
  frames**: each one painted the screen white over the last screenshot (a
  white blink). Fixed in `src/main.rs`; `KAMI_DUMP` now keeps the latest
  frame, polled screenshots included.
- The first screencast frame is blank by design of the page load; judge a run by
  the latest frame, not the first.
- Chromium logs `pthread_getschedparam failed: 38` (a scheduler syscall
  answers `ENOSYS`), `CreatePlatformSocket() failed: Address family not
  supported` (IPv6) and the shared-memory `Corruption detected` line, all
  non-fatal so far.
- A `chromium --screenshot --virtual-time-budget` run of Tumblr never finishes
  (the page keeps timers alive); use `kami`/CDP for a screenshot of a live page.

## Tumblr on the metal, 2026-10-09 night: the network service's CHECK

ryzen boot 89 (kernel `9e2f4669`, `smp=8`, netwatch off): `page_try.py
https://www.tumblr.com/ --runs 3 --hold 90` -> 3/3 "survived", ready at ~23 s,
and 3/3 final frames **blank white**. Every Chromium start loses its network
service ~4 s in to one `int3` at the same address, a `CHECK(start <= end)` in
`HttpNetworkTransaction`'s stream-request timing; the cause is cross-core
`CLOCK_MONOTONIC` skew (up to ~1 s on this machine, none under KVM), which
also explains why Firecracker never reproduced it. Fixed in tree as Fix 32
(per-core TSC offset), with Fixes 33 (exec'd altstack) and 34 (timed waits) in
`docs/archive/AKUMA_AMD64_CHROMIUM_KERNEL_WORK.md`. **Verified on the fixed
kernel (boot 90):** tumblr committed, first pixels 9.3 s, `loadEventFired`
9.7 s, the Trending page painted, no network-service crash in two cold runs.
And key->frame on the local page is now **74-78 ms median** (`stable_try.py`
6/6; `scroll_try.py` bursts 73 ms, 9 frames/s), against 120 before and Linux's
72: the timed-wait fix (Fix 34) plus the wake IPI took the 50 ms. The
first metal death's shape, a Chromium idle for 12 minutes then asked to
navigate, did not reproduce either: idle 742 s, then tumblr committed in
0.8 s with `loadEventFired` at 3.1 s and no crash. **On the real panel and
keyboard** (the user, at the laptop's console, same boot 91 kernel): worked
fine. Still untested: hour-long sessions, killing a hung tree (reboot instead).

## Future: kami in a rio split pane

The goal is to run `kami` inside one of [rio](../rio/build.sh)'s split
panes, with a browser beside a shell on the same screen, instead of
`kami` taking over all of `/dev/fb0`. Today it cannot: rio owns `/dev/fb0`
(the device is single-open), and `kami` assumes it has the whole screen.

Two routes, cheapest first:

1. **An image protocol in the pane's pty.** Rio can draw images that a
   program prints into its terminal (sixel and the iTerm2 inline-image
   protocol; check which ones the Akuma build of rio supports). `kami` would
   get an output mode that skips the framebuffer and writes each screencast
   frame to stdout in one of those protocols, sized from `TIOCGWINSZ`
   (rows and columns, times the cell size in pixels). It would re-request the
   viewport when `SIGWINCH` says the pane was resized. Input already arrives
   on the tty. Nothing in rio changes. The cost is encoding and parsing every
   frame through the pty, so it suits reading more than video.
2. **A shared surface.** Rio composites a pixel buffer that `kami` shares with
   it, for example a `MAP_SHARED` file passed with `SCM_RIGHTS` (both now work
   on Akuma), plus a "frame ready" message. That means no encoding and full
   frame rate, but it needs a small protocol on rio's side, and the
   `sugarloaf` renderer would have to treat a pane as an image layer.

Route 1 is mostly `kami`-side work. Its prerequisites are the kernel's
`TIOCGWINSZ`/`SIGWINCH` and pty support (task 1 of
`docs/handoff-kernel-rio-support.md`).

## Future: reading mode (markdown TUI and `.md` output)

*`kami tui` (above) now covers the terminal half of this with the page's own
layout rather than Markdown; the `.md` output is still open.*

Not every use needs pixels. A reading mode would ask Chromium for the page's
content instead of a screencast, convert it to Markdown, and show it in a
simple text TUI on the tty, with no `/dev/fb0` (so it also works over ssh and
inside any terminal pane). The same conversion runs from the CLI with no
TUI, writing a `.md` file, for example `kami --md https://... > page.md` or
`kami --md -o page.md https://...`.

Sketch:

- **Extraction**: `Runtime.evaluate` of a small script that walks the
  readable part of the DOM (`<article>`/`<main>` first, else `<body>` minus
  `nav`/`header`/`footer`/`aside`/`script`/`style`) and returns a compact
  tree (headings, paragraphs, lists, links, code and `pre`, block quotes,
  tables, image alt text). The DOM is post-JavaScript, so pages that build
  themselves render too.
- **Conversion**: the tree to Markdown happens in `kami` (Rust, no new
  dependencies), so it can be host-tested on saved trees in `testdata/`.
- **TUI**: wrapped to the terminal width (`TIOCGWINSZ`), headings and
  emphasis via ANSI attributes, numbered links followable by typing the
  number, the existing scroll keys. It needs no framebuffer, so it is also
  the cheapest route into a rio pane (below).

## What Chromium asks of the kernel

From `probe/cdp.py strace` on one Wikipedia load plus a screenshot, in normal
multi-process mode (`--single-process --no-zygote` crashes at startup in this
build). This is the list Akuma has to cover:

- **fd passing**: 628 `SCM_RIGHTS` messages, over 41 `AF_UNIX`
  `SOCK_SEQPACKET` socketpairs plus `SOCK_STREAM` ones.
- **Processes**: about 120 threads and processes.
  - Two zygotes, which `fork()` 16 times.
  - Two crashpad handlers.
  - Utility processes started with `execve("/proc/self/exe")`.
  - The Alpine `chromium` wrapper script also runs `readlink`, `id` and `stat`.
- **Shared memory**: no `memfd_create`. With `--disable-dev-shm-usage` it
  opens 256 files `/tmp/.org.chromium.Chromium.*` (`O_CREAT|O_EXCL`), then
  `ftruncate`/`fallocate`s them and makes 621 `MAP_SHARED` mappings
  (528 `PROT_READ|PROT_WRITE`). These must stay coherent across processes.
- **Address-space reservations**, all `PROT_NONE`: one 1324 GiB (`MAP_NORESERVE`,
  the V8 sandbox), 32 GiB, 16 GiB, about 17 × 4 GiB and one 1 GiB. Also 786
  `mremap` calls, of which 31 return `ENOMEM` as Chromium expects.
- **Smaller items**:
  - `prctl` with `PR_SET_VMA` region names (52 calls), `PR_SET_NAME` and
    `PR_SET_NO_NEW_PRIVS`;
  - a `landlock_create_ruleset` probe, and `capset`;
  - netlink `RTM_GETADDR`;
  - `inotify`, `eventfd2`, `epoll_pwait`, `ppoll`;
  - heavy `futex` and `getrandom` use;
  - 286 reads of `/proc/<pid>/task/<tid>/status`, plus `/proc/self/exe`;
  - `/sys/bus/usb` enumeration, and an `open` of `/dev/dri/renderD128` that
    may fail.

## Stable on local files (2026-10-09)

After Fixes 29-30 (`mprotect` re-grant of pages a `PROT_NONE` had hidden; see
`docs/archive/AKUMA_AMD64_CHROMIUM_KERNEL_WORK.md`): `probe/nav_try.py --hops 8`
lands **8/8** with a frame after every input, `probe/stable_try.py --runs 8` is
**8/8** (median key->frame 119-144 ms), and the kernel logs no `[sig!]`/`[Fault]`.
`probe/akuma/decommitprobe` (the allocator's decommit/recommit cycle) pins it.

Re-run independently the same evening, from a second session against the same
ryzen boot (kernel `830f21e` + Fixes 29-30, `smp=8`, up 2 h, the earlier
session's Chromium still running when it started): `nav_try.py --hops 8`
**8/8** (every hop in 2.0-2.7 s; 48 inputs, 69 frames, none without a later
frame), `stable_try.py --runs 8` **8/8** by line order (one run was a
timestamp-skew false FAIL under the old scorer; medians 109-129 ms), no
`[sig!]`/`[Fault]` in the kernel ring. The ring did carry `[BKL] stuck`
lines during the cold starts (tags 501, 502, 11 and 35, 8M-67M spins, 8 cores),
every one of which resolved: the box stayed responsive throughout and no run
lost a frame to them. They are the `smp=8` long holds the menu table already
notes, not the kill-path wedge. Not run under Firecracker: both Firecracker
hosts (ryzen's Pop!_OS and the trashcan's Ubuntu) were booted into Akuma at the
time, and the Firecracker Chromium image carries no sshd, kami or NIC.

What is still not stable: `https://www.tumblr.com` paints one frame and stops.
The renderer lives; the **network service** dies ~3-5 s into each Chromium start
(one `Network service crashed or was terminated` per session, an `int3` CHECK in
the kernel log, `CreatePlatformSocket() ... (97)` beside it). Local pages never
need it. Next: name that CHECK.

When a run wedges, do not clean up a hung tree from a probe (`kami --kill;
killall chromium`): it wedged the box's userspace for 4 and 15+ minutes twice on
2026-10-09. Reboot instead.

## Frame latency: where the 120 ms goes (2026-10-09, evening)

*Resolved the same night: 74-78 ms median after Fix 34 (timed waits) and the
wake IPI; see "Tumblr on the metal, 2026-10-09 night" above.*

Same page (`render.html`, 7200 px), same `kami --fb none`, same `j` keys one
second apart, same Chromium 152 binary, same Ryzen 7 8845HS. Key -> next
presented frame, line-order match:

| where | key->frame (ms) | median |
|---|---|---|
| Linux (Pop!_OS, the Alpine image in Docker, `probe/akuma/kamitry.py`) | 58-97 | **72** |
| Akuma on the metal (`smp=8`, 8 cold starts x 4 keys) | 109-144 | **120** |
| Akuma under Firecracker/KVM on the same laptop (8 vCPUs) | 136-202 | **160** |

So about 70 ms is Chromium's own pipeline (BeginFrame cadence, raster, PNG
encode; kami's decode is 3-6 ms of it) and Akuma adds 50-90 ms. Two probes in
`userspace/forktest/c_stress/` say where (each run on Linux first, then on
Akuma; the same static binaries run on both):

- `wakelat.c`: a cross-thread wake is **not** the cost. futex / pipe / unix
  ping-pong is 3 us on Akuma (Linux 15 us, Akuma hands off on the waker's
  core). When the waker stays busy the woken thread waits 141 us median on the
  metal, p90 1.9 ms (Linux 5 us) — a halted core learns of work at its next
  tick (`crates/akuma-kernel-amd64/src/smp.rs`, "No wake IPI"); under KVM 1 us.
- `timerlat.c`: **timed waits are the cost.** A `FUTEX_WAIT_BITSET` with an
  absolute deadline (every `pthread_cond_timedwait`, so Chromium's compositor
  scheduler, thread pool and `WaitableEvent::TimedWait`) overshoots by a whole
  10 ms LAPIC tick: 1 ms requested -> 10.0 ms median (min 6.4), 5 ms -> 10.0,
  16 ms -> 26.3 (Linux: +0.12 ms). `nanosleep`/`epoll_pwait`/`ppoll` overshoot
  less (0.2-1.3 ms median, p90 up to 2.5 ms). Measured under Firecracker; on the
  metal only `wakelat` ran before the box rebooted (its `nanosleep(100 us)`
  there: 959 us median, 6.4 ms p90, 29 ms max). The path is
  `crates/akuma-kernel-amd64/src/futex.rs::wait` -> `sched::block_until_deadline`, whose doc says
  "resolution is the LAPIC tick (10 ms)"; the measurement says one tick *more*
  than the rounded-up deadline. A frame pipeline with several such waits is
  the 50-90 ms.
- `probe/castlat.py` was meant as the macOS Chrome baseline; Chrome refuses to
  start from this environment (mach bootstrap denied), so the Linux baseline
  above replaced it.

`wakelat` also shows the per-core clock: with 8 cores a 1 ms spin measured
between two `clock_gettime` calls on different cores came out as -1 011 819 us
and +1 019 192 us (`futex+busy` min/max). That is the "decode 1024 ms" and
the backwards log lines: one second of offset between cores, not a timeout.

## Tumblr under Firecracker: the rig, and what did not reproduce (2026-10-09)

`probe/akuma/run-net.sh` (installed at `/root/cdp-probe/new/run-tumblr.sh` on
the ryzen's Pop!_OS side, where `kami-root.img` is the Chromium-**152** Alpine
image) boots the guest with the tap NIC (`akuma-dnsmasq` gives it
192.168.1.50; the host needs `iptables -I FORWARD -i tap0 -j ACCEPT` and
`-o tap0` after a reboot, and the image a `/etc/resolv.conf`, which the
runner writes) and one of three in-guest scripts:

- `tumblr-once.sh` + `tumblr.py`: CDP over the pipe with kami's flags,
  navigates, screencasts, reports every target event, frame and how the
  browser ended; `--v=0` stderr and the kernel's `strace_err` trace are
  dumped to `out/`.
- `kami-once.sh` + `kamitry.py`: **kami itself** (daemon, screencast client,
  `--fb none`) on a pty, keys sent like `scroll_try.py`.
- `probes-once.sh`: `wakelat` + `timerlat` in the guest.

Six Tumblr runs on the HEAD kernel (4 and 8 vCPUs, with and without a
wifi-like `tc netem rate 600kbit delay 30ms loss 3%` on the tap, both drivers)
**loaded the page and killed nothing**: `loadEventFired`, 29-76 frames, the
ad-sync iframes, a 430 KB final screenshot, browser alive at the end. The
metal's deaths did not reproduce. What the metal's own logs say they were
(the user's console session, 2026-10-09 ~21:03, `/tmp/kami-input.log` on p3):
on `kami https://tumblr.com/` the 12-minute-idle browser left by the probes
died with `SIGSEGV` at the navigation; its replacement died with "exit status
191" 4 s after the page committed; the third stayed alive and presented **no
frame in 12 s** (the page had `frameStoppedLoading`). The kernel ring from
that minute holds a child of the second browser dying on a ring-3 `int3`
(a Chromium CHECK) whose crash-handler frame the kernel **declined** to write
(`[signal] sig 5 declined: frame write to 0x100002e38 failed` — the alternate
stack it computed lies in a read-only file mapping), and the box then
rebooted into Pop by `netwatch` (DNS unanswered 120 s).

Found by the trace and fixed in the tree: the network service took `EMFILE`
from `socket(2)` 200+ times in 15 s (`[sc!] nr=41 -> -24`) because
`crates/akuma-kernel-amd64/src/fd.rs` capped a process at **256** descriptors while `prlimit64`
reported 1024; now 1024 (Chromium record, Fix 31). Not isolated as the
metal's killer: two of the no-crash runs were on the 256 kernel.

Two Chromium-side facts from the same runs: `Page.frameNavigated` fires for
**subframes** too (every ad iframe starts as `about:blank`; kami filters on
`parentId`, `tumblr.py` does not), and `--disable-default-apps` still leaves
a "Google Hangouts" background page target.
