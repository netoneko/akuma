# httpd - HTTP Server for Akuma

A single-threaded HTTP/1.0 server that serves static files from `/public`,
runs CGI scripts from `/public/cgi-bin/`, and serves **many visitors at once
from one loop over a fixed connection table** — no fork per visitor, no fork
per slow client.

## Features

- Static file serving from `/public`
- CGI script execution from `/public/cgi-bin/`, output streamed through the
  same event loop as every socket (a slow script never blocks anyone else)
- GET, HEAD, and POST methods
- MIME type detection
- Directory traversal protection (`..` is refused with 403, never resolved)
- 403 for paths that do not fit the path buffer (refused, never truncated)
- Large files streamed in 4 KiB pieces — never read whole into memory
- Fixed table of 64 connections; no allocation per visitor beyond the slot's
  own buffers, which live for the life of the server

## Limits (as the code has them, `src/conn.rs` unless noted)

| limit | value | what happens |
|---|---|---|
| connections at once | 64 (`table::MAX_CONNS`) | the next visitor is answered **503 Service Unavailable** and closed |
| request head buffer | 4 KiB per slot (`conn::REQ_BUF`) | no terminator when full → 400 |
| request path | 512 bytes (`parse::PATH_BUF`) | longer → 403 |
| POST body | 64 KiB (`conn::POST_BODY_MAX`) | larger `Content-Length` → 413 |
| CGI header scan | 4 KiB (`conn::CGI_HEADER_SCAN`) | no boundary by then → everything is body |
| visitor silent at connect, or stalled mid-request | 10 s (`conn::HEAD_IDLE_MS`) | connection closed, no response |
| visitor stops reading mid-response | 60 s (`conn::SEND_IDLE_MS`) | connection closed; while a CGI is still producing, the CGI idle clock governs instead and this fires only if staged bytes sit undelivered |
| any connection | 10 min wall clock (`conn::WALL_MS`) | closed; a CGI that never answered gets 504 first |
| CGI idle (no output) | 3 min (`conn::CGI_IDLE_MS`) | child killed, 504 if nothing reached the client yet |
| CGI wall clock | 10 min (`conn::CGI_WALL_MS`) | same as above (same value as the generic wall) |

Every CGI child is killed (SIGKILL) and reaped on its slot's teardown, and the
loop reaps all exited children (`wait_any`) at the top of every round — no
zombies, no orphans.

## Configuration

The listen port: `HTTP_PORT` env var, else the first CLI argument, else 8080
(`DEFAULT_HTTP_PORT` in `src/main.rs`). The limits above are constants in
`src/conn.rs`. Diagnostics: `HTTPD_STATS=1` for the phase-timing report
(every `HTTPD_STATS_EVERY` requests), `HTTPD_QUIET=1` to drop the per-request
log lines, and the `cgi-log` feature (on by default) writes each CGI child's
raw output to `/tmp/cgi_<pid>.out`.

## Usage

```bash
# Fetch static file
curl http://localhost:8080/index.html

# Fetch CGI script
curl http://localhost:8080/cgi-bin/hello.js

# POST to CGI script
curl -X POST -d "data=test" http://localhost:8080/cgi-bin/hello.js
```

The server starts automatically and listens on port 8080.

## Static Files

Place files in `/public/`:

```
/public/
├── index.html      -> http://localhost:8080/
├── style.css       -> http://localhost:8080/style.css
└── images/
    └── logo.png    -> http://localhost:8080/images/logo.png
```

A query string (`/index.html?x=1`) is stripped before the path is built — the
old server looked for a file literally named `index.html?x`.

Supported MIME types:
- `.html`, `.htm` - text/html
- `.css` - text/css
- `.js` - application/javascript
- `.json` - application/json
- `.txt` - text/plain
- `.png`, `.jpg`, `.gif`, `.svg`, `.ico` - image/*

## CGI Scripts

Place scripts in `/public/cgi-bin/`:

```
/public/cgi-bin/
├── hello.js        -> http://localhost:8080/cgi-bin/hello.js
└── api             -> http://localhost:8080/cgi-bin/api (ELF binary)
```

`.js` scripts run under `/bin/qjs`; anything else is exec'd directly. The
child gets `REQUEST_METHOD` and `QUERY_STRING` in its environment, a POST
body on stdin, and its stdout is scanned for a CGI header/body boundary
(`Content-Type:` is forwarded; output past the boundary streams to the client
as it arrives). A script that never produced headers has its whole output
treated as body, as before.

### JavaScript CGI Example

```javascript
// Read POST data
var postData = readStdin();

// Output headers
console.log("Content-Type: text/html");
console.log("");

// Output body
console.log("<h1>Hello!</h1>");
```

## Architecture

One `poll()` round trip per event-loop iteration (`src/main.rs`):

```
loop:
  reap exited CGI children (wait_any)
  try_accept until WouldBlock (503 when the table is full)
  build pollfds: listener + per-slot client fd (POLLIN while reading /
                 POLLOUT while sending) + per-slot CGI stdout (POLLIN while
                 the pipe has room)
  poll until the nearest per-slot deadline (capped at 500 ms)
  dispatch events in slot order:
    readable   -> feed the head buffer / POST body / CGI scan
    writable   -> flush staged response bytes, stream the next file chunk
  sweep timeouts (head idle, send idle, wall clock, CGI idle/wall)
```

Each connection is a slot in `src/conn.rs` (`Conn`): plain data — phase, two
fixed buffers (4 KiB head, 4 KiB staging), a staged response-head block, and
its timers. All the *decisions* are methods on `Conn` with no syscalls in
sight, which is what makes them host-testable; `main.rs` owns the fds and
translates between poll events and those methods. Response bytes are never
built with `format!` on the hot path (`src/resp.rs`): error responses are
compile-time constants, 200 headers are written into a stack buffer, and the
`Date` header is cached per second.

## Why `poll` and not epoll

The kernel serves epoll too, but libakuma has no wrapper for it. At 64
connections, `poll` is one syscall per round over ~1 KB of `pollfd`s, so the
wrapper is not worth adding today; revisit if the table grows or a wrapper
lands in libakuma.

## Building and testing

```bash
# AArch64 (the Akuma target, what bootstrap/bin gets):
cd userspace && cargo build --release --offline -p httpd
# ...or the full build script, which also copies it:
userspace/build.sh --httpd-only

# amd64 images (the way amd64/mkdisk.sh builds userspace):
cd userspace && cargo build --release --offline -p httpd --target x86_64-unknown-none

# Host tests of the pure logic (parsing, connection state machine, CGI scan,
# timeouts, table) — no_default_features drops libakuma, --lib skips the
# no_main binary:
cd userspace && cargo test -p httpd --lib --no-default-features \
    --target $(rustc -vV | grep '^host:' | cut -d' ' -f2)
```

The binary itself (`#![no_std]`, `#![no_main]`, Akuma's syscall ABI) cannot
run on a plain Linux host; only the library half is host-testable.

## Dependencies

- `libakuma` - syscalls, sockets, `poll`, spawn/wait (binary only)
