# Taoxichuan's `uname` said Akuma (2026-11-01)

**Stability: A**: fixed and verified on the Mac TCG rig.

## Symptom

Inside a Taoxichuan guest, `uname -a` answered `Akuma akuma 0.0.8 <sha>-release x86_64`, the AArch64 kernel's
identity, and GLM, asked what the kernel calls itself, said "Akuma". Noticed by the user while talking to goose in the
fixed point's K2 guest on the ryzen.

## Cause

`uname` moved from a Taoxichuan arm to `akuma-syscalls-glue` in the first glue batch (`74962ae5`, cleanup step 2c).
The arm had answered `Linux` / `taoxichuan` / `6.6.0-akuma` / `#1 SMP akuma-taoxichuan`; glue's `sys_uname` copies one
compile-time `UTSNAME` (`Akuma`, `akuma`, glue's release, the build's sha and profile), so every kernel on glue
answers Akuma. The change was recorded at the time, as intended: the 2c batch-A row of the cleanup plan says "`uname` now
says `Akuma akuma 0.0.8 <sha>-release x86_64`, as amd64 and AArch64 do". Nothing tests `uname` (the battery does not), and
nobody questioned it until the user did. A Linux-ABI kernel should say `Linux`: build systems, `./configure` and runtime
checks branch on `uname -s`.

## Fix

Glue has `proc::UtsIdentity` and `proc::set_uts_identity`: a kernel registers its `sysname`, default `nodename`,
`release` and `version` at init, and `sys_uname` writes them over the defaults field by field (whole fields, so a shorter
name leaves no tail). `machine` stays the compiled architecture's, and `sethostname`/`setdomainname` still override.
A kernel that registers nothing keeps glue's answer, so the AArch64 kernel and amd64 are unchanged. Taoxichuan
registers `Linux` / `taoxichuan` / `<version>-<sha>-taoxichuan` / `version::BUILD_ID`. The release was first restored as
the old arm's `6.6.0-akuma`, a Linux-looking number with no recorded reason; at the user's call it is now honest: the
crate's own `Cargo.toml` version and the commit (glue's `version::GIT_SHA`), assembled at init with `proc::uts_join`
(no allocation). The AArch64 kernel and amd64 move to the same shape later.

## Verified

Mac TCG rig: `uname -a` is `Linux taoxichuan 0.1.0-7bbf0c2c-taoxichuan 7bbf0c2c-release x86_64`, `uname -s` is `Linux`, `hostname`
is `taoxichuan` and `hostname tx2` then `uname -n` answers `tx2`. Battery 9/9, 0 faults. Glue host clippy, AArch64
release and amd64 builds clean.

Open: the K2 guest left running on the ryzen predates this and still answers Akuma until a newer kernel boots there.

## Superseded (2026-12-09)

At the user's call every kernel now reports one identity, `Akuma <node> <workspace version> <commit>`:
Taoxichuan, Shanghai and Denver answer `Akuma`, their package name as the node, and the workspace release, so
`uname -s` is `Akuma` on them again, as it is on the main kernels. The trade-off this doc's Cause names (programs
that branch on `uname -s` = `Linux`) was accepted. [`UNAME_BUILD_IDENTITY.md`](UNAME_BUILD_IDENTITY.md).

## Background

- [`TAOXICHUAN_CLEANUP_PLAN.md`](TAOXICHUAN_CLEANUP_PLAN.md): step 2c, the glue batches.
