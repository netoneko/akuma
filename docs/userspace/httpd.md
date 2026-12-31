# httpd

Userspace HTTP server: one single-threaded `poll` loop over a fixed 64-slot
connection table (`src/conn.rs` holds the per-connection state machine and
limits; `src/main.rs` the event loop). Static files, CGI, GET/HEAD/POST.

Docs live at [`userspace/httpd/README.md`](../../userspace/httpd/README.md)
(architecture, limits, build, host tests); `docs/` beside the source:
- `TIMESTAMPS.md` — HTTP date header handling.
