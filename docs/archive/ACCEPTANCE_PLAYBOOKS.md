# The acceptance playbooks (retired 2026-12-11)

`acceptance/` held numbered end-to-end playbooks: a VM recipe, a task to drive (often an
agent asked to clone, compile and run `hello.c`), and a pass line. They were written between
June and August 2026, when an end-to-end demo was the only integration test there was.
Numbers 10, 11 and 13 were still listed as the live set; the rest had already moved to
`acceptance/archive/` (`TRIM_FAT_PROFILES_AND_ACCEPTANCE.md`). On 2026-12-11 the whole folder
moved here, one file per playbook, because nothing ran any of them any more:

- Their coverage is now `scripts/gate.py` (every kernel built and the amd64 kernels booted,
  with a capability matrix) and the targeted harnesses in `scripts/`
  (`run_selfhost_kernelbuild.py` for self-hosting, the `*_suite.py` correctness suites).
- Most of them build on things that are gone: the `extreme` 4 MB feature (removed
  2026-11-11), the multikernel (removed 2026-08-10), `nca` (retired 2026-11-09), the
  in-tree tcc port and the `apk-tools` bootstrap crate (both removed 2026-12-11).

| # | Playbook | What it proved | Last state |
|---|---|---|---|
| 01 | [Alpine apk bootstrap](ACCEPTANCE_01_VERIFY_APK_BOOTSTRAP.md) | `apk` works on a fresh empty disk, from the `apk-tools` crate's staged files | Superseded: images install apk with apk ([`APK_TOOLS_CRATE_REMOVAL.md`](APK_TOOLS_CRATE_REMOVAL.md)) |
| 02 | [Git clone, tcc compile, run](ACCEPTANCE_02_GIT_CLONE.md) | `git` and `tcc` from apk, an HTTPS clone, a C program compiled and run | Passed in 2026-06; the mini-shell notes in it are long gone |
| 03 | [Two-VM agent workflow](ACCEPTANCE_03_TWO_VMS_AGENT_WORKFLOW.md) | `meow` in a 64 MB VM compiles `hello.c` with tcc, driven by Qwen3.5-0.8B served from a second VM | Historical |
| 04 | [meow compiles hello.c with tcc](ACCEPTANCE_04_MEOW_TCC.md) | `meow -c` uses its shell tool to compile and run C against local Ollama; doubled as the minimum-RAM sweep | Historical |
| 05 | [meow + scratch + tcc at 4.0 MB](ACCEPTANCE_05_MEOW_TCC_EXTREME_4MB.md) | The full agent pipeline (clone with `scratch`, compile, run) on the `extreme` kernel at 4.0 MB | Archived 2026-11-11 with the `extreme` feature |
| 06 | [meow via CGI under httpd](ACCEPTANCE_06_MEOW_CGI.md) | The same task triggered by an HTTP POST to `httpd` under herd | Historical |
| 07 | [tcc -static prerequisites at 4 MB](ACCEPTANCE_07_TCC_STATIC_PREREQUISITES.md) | `tcc -static` with only pre-staged files (no `apk add` at runtime) at 4.0 MB | Historical; `extreme` and the tcc port are gone |
| 08 | [meow clone, compile, run at 4 MB](ACCEPTANCE_08_MEOW_CLONE_COMPILE_RUN.md) | 05's pipeline over userspace `sshd`; passed 2026-08-10 at 4.5 MB | Historical |
| 09 | [nca in a Docker chroot](ACCEPTANCE_09_NCA_DOCKER_CLONE_COMPILE_RUN.md) | `nca`'s agent pipeline in a memory-capped container chrooted into `disk.img`; passed down to 6 MB | `nca` retired 2026-11-09 |
| 10 | [Self-host: compile Akuma inside Akuma](ACCEPTANCE_10_SELFHOST_COMPILE_AKUMA.md) | `cargo build --release` of the kernel with the in-VM `rustc` | Covered by `scripts/run_selfhost_kernelbuild.py` and [`../runbooks/selfhost-kernel-build.md`](../runbooks/selfhost-kernel-build.md) |
| 11 | [NetBSD rump TCP/IP: IRC on #rumpkernel](ACCEPTANCE_11_NETBSD_RUMPKERNEL_IRC.md) | `sic` holds a live OFTC session entirely over the rump TCP/IP stack; passed 2026-06-23 | The rump stack is deferred (`RUMP_NIC=1`); record of the capstone |
| 12 | [Multikernel demo](ACCEPTANCE_12_MULTIKERNEL_DEMO.md) | One kernel per core, managed from userspace by herd | The multikernel was removed 2026-08-10 |
| 13 | [nca via `cargo install`](ACCEPTANCE_13_NCA_CARGO_INSTALL.md) | An unmodified upstream tokio/reqwest/ratatui CLI runs on Akuma and drives the compile-and-run task | `nca` retired 2026-11-09 (goose replaced it) |

The files are unchanged apart from their relative links, which were rewritten for the new
location. References elsewhere in the tree now point at these files; shorthand like
"`acceptance/05`" inside other archive docs is left as it was written.

## Background

- [`TRIM_FAT_PROFILES_AND_ACCEPTANCE.md`](TRIM_FAT_PROFILES_AND_ACCEPTANCE.md): why most
  playbooks went to `acceptance/archive/` on 2026-11-11.
- [`EXTREME_SIZE_BUILD.md`](EXTREME_SIZE_BUILD.md), [`TRIM_FAT_MULTIKERNEL.md`](TRIM_FAT_MULTIKERNEL.md),
  [`TCC_PORT_REMOVAL.md`](TCC_PORT_REMOVAL.md), [`APK_TOOLS_CRATE_REMOVAL.md`](APK_TOOLS_CRATE_REMOVAL.md).
