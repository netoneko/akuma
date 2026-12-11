# tcc port: removed 2026-12-11

**Removed 2026-12-11.** `userspace/tcc` (a Rust wrapper over the `tinycc` submodule, with an
amd64 shim standing in for `libakuma`) is gone, along with the submodule. Alpine's `tcc`
(community repo, both architectures) does the same job: `apk add tcc tcc-libs-static`, or
`scripts/populate_disk.sh --with-musl-dev`, which installs it with `musl-dev`. The port's
pinned tinycc commit had already vanished from repo.or.cz (`mob` was force-pushed), so the
yoga7/ryzen builds needed a hand-made git bundle to build it at all.

What changed with it:

- `amd64/mkdisk.sh` no longer builds or stages tcc, `libtcc1`, the two probe C files, or
  musl. It used to unpack `libc.a`, the crt objects and the headers from the `musl-dev`
  apk tcc's `build.rs` downloaded, writing them with `debugfs` where apk did not record
  them (a later `apk add musl-dev` overwrote untracked files; `apk del` could not remove
  them). A box that compiles C runs `apk add musl-dev tcc tcc-libs-static` (or `gcc`).
- `scripts/populate_disk.sh --with-musl-dev` installs `tcc` and `tcc-libs-static` with
  `musl-dev` instead of extracting `libtcc1.tar`.
- `userspace/build.sh` no longer builds tcc or copies `libtcc1.tar`; it writes
  `bootstrap/hello.c` itself.
- The overlay builds (`overlays/{ryzen,yoga7}/build.sh`) no longer restore the tinycc bundle.

The sources are in git history: the last commit with them is `0ec191be`.

The rest of this page is the port's description as it stood before removal.

---

Docs lived at `userspace/tcc/docs/` (see `0ec191be`):
- `IMPLEMENTATION_PLAN.md`, `IMPLEMENTATION_DETAILS.md`.
- `DISTRIBUTION_PLAN.md` — packaging tcc for the disk image.
- `LIBTCC1.md` — the `libtcc1.a` runtime support library.

See also: `archive/TCC_LOW_MEMORY.md`,
[`../runbooks/selfhost-kernel-build.md`](../runbooks/selfhost-kernel-build.md).

## amd64

Ported to `x86_64-unknown-none` 2026-09-04 — `userspace/tcc/src/amd64_shim.rs`
stands in for `libakuma` (which does not build for that target), and
`build.rs` branches on the target triple for `TCC_TARGET_X86_64` vs
`_ARM64` and an x86_64 `setjmp`/`longjmp`. Built and staged by
`amd64/mkdisk.sh` the same way as `paws`/`httpd`/`sshd`.

A real musl static libc followed the same day: `mkdisk.sh` unpacks
`usr/lib`/`usr/include` from the same Alpine `musl-dev` apk `build.rs` already
downloads for tcc's own build headers (the identical package `apk add
musl-dev` installs on the AArch64 image) — so `-static` there means a real
libc now, and the AArch64 acceptance tests' own `tcc -static -B /usr/lib/tcc
-o /tmp/hello_c /tmp/hello.c` on their own `hello.c` runs unmodified, printing
`Hello, Akuma!`. See `docs/archive/AKUMA_FIRECRACKER_AMD64.md` §3.27–§3.28 for
the full account.
