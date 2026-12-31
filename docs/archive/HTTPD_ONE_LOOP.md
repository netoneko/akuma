# httpd: one loop for all visitors

30 December 2026, branch `httpd-poll`. Written by GLM (glm-5.3-flash, through goose), reviewed, corrected and measured by Claude.

**Before:** one connection at a time; whatever looked slow (a late request, a CGI script, a file over 64 KiB) went to a forked child, at most 32.
**Now:** one thread, one `poll` loop, a fixed table of 64 connections, CGI output in the same loop. No fork except for the script itself. The pure half is a library with 30 host tests. Limits: `userspace/httpd/README.md`.

## Found in review, fixed before the commit

- `POLLOUT` was asked for while a script had nothing to say yet. The answer is always "writable", so the loop would have spun for as long as the script thought. Now `Conn::has_output` decides, and a test holds it.
- A fast visitor with a large file kept the loop until its socket was full. Now at most 16 pieces of 4 KiB a round.
- A visitor who left while a script was thinking was not noticed, a failed read did not close the slot, the debug copy of CGI output went nowhere, and a lasting `accept` error spun.
- `libakuma::time()` used Akuma's private call, which the amd64 kernel does not have. The error was read as a time: `Date: Wed, 19 Jan 586524`. It falls back to `clock_gettime` now.

## Measured

amd64 kernel of `5350d274` under KVM, two cores, `scripts/benchmarks/httpd_visitors.py`, four visitors, 200 requests for a small page. New, old, new, with two more rounds of the old one before; the machine was also running a model on its GPU.

| Meanwhile | old, median (worst) | new, median (worst) |
|---|---|---|
| nobody else | 2.1 to 2.3 ms (17) | 1.2 to 2.8 ms (13) |
| 5 silent visitors | 3.2 to 3.6 ms (7) | 1.0 to 2.8 ms (9) |
| 1 slow reader of 3 MB | 1.8 to 3.3 ms (37) | 1.0 to 2.7 ms (8) |
| 5 scripts sleeping 3 s | 3.3 to 3.4 ms (10) | 1.1 to 2.5 ms (12) |
| 4 fast downloads of 3 MB | 2.9 to 10.7 ms (168) | 2.5 to 4.8 ms (92) |

**It is not clearly faster.** The spread between rounds is as large as the difference. What it brings is no fork for each slow visitor and room for 64 of them. No request was lost in either version. While three scripts slept, the new server used no measurable CPU.
Also checked: a request in single bytes, an endless header, no method, bytes that are no text, a silent visitor (dropped after 10.0 s).

## Still open

- **50 visitors at the same instant do not get in**, old or new: 11 to 21 of 50 (old) and 23 to 43 of 50 (new) were served. The kernel keeps `MAX_BACKLOG = 8` waiting connections for a listener (`crates/akuma-net/src/socket.rs`). A few were closed without an answer instead of a reset; not looked into.
- Killing a CGI script kills that process only. What it started itself runs on (seen with `sleep` under a shell script).
- Every connection ends after 10 minutes, so a very slow download of a large file is cut. The old server had no such limit for files.
- The table takes about 650 KiB. Not run on aarch64, only built.
