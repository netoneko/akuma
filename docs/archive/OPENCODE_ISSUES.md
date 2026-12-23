# OpenCode / Bun runtime failures on Akuma x86_64 — missing io_uring syscall family

- **Date:** 2026-12-19
- **Kernel:** `6.6.6-akuma-0.0.10 2a734a98` (x86_64)
- **Userspace:** musl libc (`/lib/ld-musl-x86_64.so.1`), busybox userland, no glibc
- **Affected software:** opencode v2.6.4 (bundles Bun runtime), uv / ddgs, glibc-linked Node.js
- **Status:** root cause identified (missing `io_uring_setup`); opencode unusable for interactive use; workarounds in place

## Summary

Installing and running opencode (https://opencode.ai, Bun-based coding agent) on Akuma
failed in four distinct ways. Three of them are Akuma-specific environment gaps; the
blocking one is that Akuma does not implement the `io_uring` syscall family, which the
Bun runtime hard-depends on for its async I/O. The result is that opencode's server can
*start* and even *answer HTTP*, but every Bun client-side socket operation
(`fetch`) and `bun:sqlite` write hangs forever, making the CLI and TUI unusable.

An unrelated symptom (`uname -s` reporting `Akuma` instead of `Linux`) breaks
userland installers that do OS detection by kernel name (opencode's install
script, `uv`, possibly others).

## Findings

### 1. `uname -s` = `Akuma` breaks OS-detecting installers

- opencode official installer: `Unsupported OS/Arch: akuma/x64`
- `uv` / `ddgs`: `Can't use Python ... cause: Unknown operating system: akuma`
- Both gate on `uname -s` ∈ {Linux, Darwin, ...}. Musl toolchains and other
  software (Go, curl, git, python3) do not care and work fine.

**Repro:** `uname -s` → `Akuma`; `curl -fsSL https://opencode.ai/install | bash`

**Fix options:** report the standard `Linux` from `uname -s` (keep `Akuma` in
`uname -n`/`uname -r` branding), or ship an `uname` shim. Note git/busybox and
GitHub release downloads also key off the hostname string only cosmetically —
only `uname -s`-based detection is affected.

### 2. glibc-linked Node.js binaries cannot load (separate, pre-existing)

- `node: Error relocating ... fcntl64: symbol not found`, `__res_init: symbol not found`
- The installed node v26.15.0 is a glibc build; Akuma userland is musl-only.
  `npm` is therefore unavailable. **Not caused by io_uring.** musl builds of
  each tool work.

### 3. ROOT CAUSE: `io_uring_setup` returns `ENOSYS`

Direct syscall probe (x86_64 syscall 425, no liburing involved):

```
$ python3 -c "... libc.syscall(425, 4, params, 0,0,0,0) ..."
io_uring_setup: -1 | errno: 38 - Function not implemented
```

- `/proc/sys/kernel/io_uring_disabled` is absent → the sysctl only exists when
  io_uring is compiled in; combined with `ENOSYS` this means **io_uring is not
  compiled into the kernel** (`CONFIG_IO_URING=n`), not merely sysctl-disabled.
- Consequences for Bun: its Linux async I/O requires io_uring. Observed split
  behavior on `6.6.6-akuma-0.0.10`:
  - Bun **server** sockets (inbound HTTP, `opencode serve`): work.
  - Bun **client** sockets (`fetch`, used by every CLI↔server and
    agent↔LLM-API request): hang until killed. See finding 4.
  - `bun:sqlite`: first write wedges the whole server (see finding 5).

### 4. opencode CLI/TUI hangs: every client-side HTTP call times out

Symptoms, all traced to Bun `fetch`:

- `opencode auth import ...` (any auth/subcommand needing the server): hangs,
  killed only by external SIGTERM; bun then logs `received SIGTERM again during
  shutdown; exiting. Still pending: nothing tracked; the stuck finalizer is
  outside any LayerNode layer`.
- `opencode auth import --server http://127.0.0.1:49500` →
  `Could not reach server ... The operation timed out` **while**
  `curl -u opencode:$PASS http://127.0.0.1:49500/api/info` → `HTTP 200` against
  the *same URL at the same moment*. This is the decisive differential test:
  server fine, Bun fetch broken.
- `opencode models` (fetches models.dev): hangs.
- Background-service health log lines:
  `WARN Background service is unresponsive; recovery cannot preserve persistent terminals`.

### 5. `bun:sqlite` write wedges the opencode server process

- Server started manually (`opencode serve --port 49500`, plain mode) becomes
  fully ready and answers `GET /api/info` with 200 + JSON.
- `POST /api/credential` (credential write → drizzle/bun:sqlite) returns empty;
  afterwards the process is alive (`pgrep` OK) but the TCP listener refuses
  connections (`curl` exit 7). Server is wedged; only kill+restart helps.
- Differential: inserting the identical row with python3's `sqlite3` module
  (own VFS, plain pread/pwrite) into `~/.local/share/opencode/opencode.db`
  succeeds instantly and is visible to the server afterwards.
- Consistent with Bun's sqlite VFS using io_uring on Linux.

### 6. opencode `--service` mode never reaches ready (lifecycle hang)

- `opencode serve --service` binds HTTP and serves `GET /api/info → 503
  (service_starting)` forever; log shows nothing after "cli starting". The
  ready flip happens after `lifecycle.onListen` (restart-continuity +
  persistent-PTY handoff) and the route-layer build.
- Plain `opencode serve --port N` (no lifecycle) reaches ready immediately on
  the same kernel, isolating the hang to the `--service` lifecycle path.
- Exact stuck syscall unknown — no `strace` on the box. PTY allocation
  (`/dev/ptmx`) is a suspect given the persistent-terminal handoff, but
  unproven; io_uring-dependent paths inside the handoff are equally likely.
- The CLI's on-demand spawn of `serve --stdio` children hangs the same way
  (child alive 119.6 s, parent never proceeds) — consistent with the parent's
  fetch-based handshake failing (finding 4), independent of the lifecycle hang.

## Differential test matrix

| Test | Result |
|---|---|
| `io_uring_setup` syscall (425) | `ENOSYS` (38) |
| `curl` → plain `opencode serve` `/api/info` | `200` + JSON |
| Bun `fetch` (CLI `--server`) → same server | timeout |
| `opencode serve` plain mode → ready | yes (seconds) |
| `opencode serve --service` → ready | never (503 loop) |
| `bun:sqlite` write via `POST /api/credential` | wedges server |
| python3 `sqlite3` write to same DB | instant, correct |
| `curl` to z.ai API (LLM call, system curl) | works |
| glibc node binary load | relocation errors (musl gap, unrelated) |

## Workarounds shipped on this box

- `/root/.akuma/oc-serve.sh [start|stop|status]` — runs plain-mode server on
  port 49500 with the configured password, waits for ready, and writes the
  service registration file `~/.local/state/opencode/service.json` so CLI
  discovery finds it. Must be re-run after reboot (not supervised).
- `/root/.akuma/oc-kill.sh` — kills hung `opencode serve` processes.
- `~/.local/share/opencode/opencode.db`: z.ai credential inserted directly
  (integration `zai-coding-plan`, credential id `cred_zai_primary`, active).
- `~/.config/opencode/opencode.json`: default model `zai-coding-plan/glm-5.3`.
- `~/.akuma/oc-cred.json` (mode 600): portable credential file;
  `opencode auth import ~/.akuma/oc-cred.json` re-imports on any working host.
- Binary: `/usr/local/bin/opencode` v2.6.4 from
  `anomalyco/opencode` release `opencode-linux-x64-musl.tar.gz` (repo moved
  from `sst/opencode`; the install script also failed on `uname -s`, hence
  manual download).

**Verified working:** z.ai token against `https://api.z.ai/api/coding/paas/v4`
chat completions with `glm-5.3` (real completion returned, 1M-ctx models
available: `glm-5.3-flash`, `glm-5.3`, `glm-5.4`).

**Still broken:** any interactive opencode use on this kernel (TUI/CLI cannot
reach its own server or the LLM API through Bun fetch).

## Recommendations

1. **Kernel fix (proper):** build with `CONFIG_IO_URING=y` and expose syscalls
   425–427 (`io_uring_setup`, `io_uring_enter`, `io_uring_register`) on
   x86_64. This class of failure hits every Bun-based product (opencode, and
   anything else on Bun ≥1.x), not just opencode. If io_uring is intentionally
   absent (hardened/simplified build), consider a minimal epoll-backed shim or
   at least `-ENOTSUPP`-style documentation, since Bun fails silently (hangs)
   rather than erroring on missing syscalls — a loud failure mode would make
   diagnosis trivial.
2. **Quick unblock:** run opencode inside a VM/container with a stock kernel
   (the box has no docker/podman installed — none found on PATH).
3. **Installer hygiene:** `uname -s` should report `Linux` on
   Linux-compatible builds, or ship an `uname` wrapper; several mainstream
   installers (opencode, astral `uv`) hard-fail on custom values.
4. **musl note:** prefer musl builds of tools on Akuma (opencode ships musl
   tarballs; node glibc build in `/usr/local/lib/nodejs` is dead weight and
   should be replaced with a musl build if node is needed).
