//! The build identity every Akuma kernel stamps into `uname`.
//!
//! The commit (`AKUMA_GIT_SHA`), the build id `uname -v` reports (`AKUMA_BUILD_ID`: the commit, plus the cargo
//! profile when it is not a release build) and the kernel release (`AKUMA_KERNEL_VERSION`, the workspace root's
//! `[package] version`), emitted as `cargo:rustc-env` from a build script. Every kernel reports
//! `Akuma <node> <release> <build id> <machine>` from these three, so `uname` cannot differ between kernels. A **build-dependency** only (std; it never reaches a kernel). Moved out of `akuma-syscalls-glue`'s
//! `build.rs` (2026-11-29) when the wasm kernel (`akuma-kernel-wasm-core`, which cannot depend on glue) needed the
//! same two values: one derivation, so `uname -r`/`-v` cannot disagree between kernels.
//!
//! ```ignore
//! // build.rs, in crates/<name>/
//! fn main() { akuma_build_identity::emit("../../Cargo.toml"); }
//! ```

#![forbid(unsafe_code)]

use std::path::Path;

/// Emit `AKUMA_GIT_SHA`, `AKUMA_BUILD_ID`, `AKUMA_KERNEL_VERSION` and `AKUMA_LINUX_COMPAT_RELEASE` for the calling
/// build script.
///
/// Also the rerun triggers that keep the SHA fresh. `workspace_manifest` is the root `Cargo.toml`, relative to the calling crate's manifest dir.
pub fn emit(workspace_manifest: impl AsRef<Path>) {
    let workspace_manifest = workspace_manifest.as_ref();
    // ---- build identity -------------------------------------------------
    //
    // `version.rs` and `proc.rs` (uname) read these. They used to come from the
    // **binary's** build.rs, but `cargo:rustc-env` does not propagate across
    // crates, so they stopped resolving the moment this became a crate.
    //
    // The derivation moved down here rather than the binary computing a value and
    // handing it back through a hook: that would have been the binary deriving
    // something purely so a crate could read it, and nothing else in the tree
    // reads either variable. There is still exactly one `git rev-parse` in the
    // build — the binary's emission was deleted in the same change.
    // `AKUMA_SHA_OVERRIDE` wins, for a tree that has no `.git` to ask.
    //
    // The bare-metal amd64 root stages its sources with `--exclude .git`
    // (`docs/archive/AKUMA_AMD64_SELFHOST_BUILD_SLOWNESS.md` §11), so a kernel
    // the box builds *itself* reported `unknown` and lost its provenance — `git`
    // is installed there, the repository simply is not.
    //
    // **It must be a value that is constant for a given source tree, not a
    // build counter.** Self-hosting is verified by building the kernel inside
    // itself and comparing md5 with the generation that built it; anything that
    // changes between two builds of the same source — a generation number, a
    // timestamp, a live `HEAD` that moved — makes those bytes differ by design
    // and turns the fixed-point test into a false negative. Stamp the commit the
    // sources came from, and nothing else.
    let git_sha = std::env::var("AKUMA_SHA_OVERRIDE")
        .ok()
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty())
        .or_else(|| {
            std::process::Command::new("git")
                .args(["rev-parse", "--short", "HEAD"])
                .output()
                .ok()
                .filter(|o| o.status.success())
                .and_then(|o| String::from_utf8(o.stdout).ok())
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "unknown".to_string());
    println!("cargo:rerun-if-env-changed=AKUMA_SHA_OVERRIDE");
    println!("cargo:rustc-env=AKUMA_GIT_SHA={git_sha}");
    // `uname -v`: the commit, and the profile only when it is not a release build. Cargo sets both variables
    // for every build script, and a profile change rebuilds into another target directory, so no rerun trigger.
    let profile = std::env::var("PROFILE").unwrap_or_default();
    let opt_level = std::env::var("OPT_LEVEL").unwrap_or_default();
    match profile_suffix(&profile, &opt_level) {
        None => println!("cargo:rustc-env=AKUMA_BUILD_ID={git_sha}"),
        Some(suffix) => println!("cargo:rustc-env=AKUMA_BUILD_ID={git_sha}-{suffix}"),
    }

    // Re-run when HEAD moves, so the SHA cannot go stale behind a cache hit.
    // Paths are relative to the CALLING crate's manifest dir (a build script's cwd), not the workspace root —
    // `.git/HEAD` there would name `crates/<crate>/.git/HEAD`, which
    // does not exist, and the staleness would be silent.
    //
    // `.git/HEAD` only changes on a checkout, and the branch ref is only tracked
    // when it is a LOOSE file at the moment this script runs — cargo freezes the
    // path list it saw. A ref that was in `packed-refs` then (as it can be right
    // after a `git gc`/clone) left HEAD as the sole trigger, so every later
    // commit was invisible and a kernel kept reporting a day-old SHA
    // (2026-10-02: `uname -v` said 6d9017b1 for e40e50a0). The reflog is appended
    // to by every commit, checkout and reset, so it is the trigger that cannot go
    // missing; `packed-refs` covers `git pack-refs`/`gc` rewriting the ref.
    //
    // **Ask git where those files are; do not assume `../../.git` is a
    // directory.** In a `git worktree` it is a one-line *file* (`gitdir: …`):
    // HEAD and the reflog live in `<common>/worktrees/<name>/`, the refs and
    // `packed-refs` in the common dir. The hard-coded paths matched nothing
    // there, no rerun trigger was emitted at all, and cargo kept the first
    // build's SHA forever — kernels built in a worktree on 2026-10-17 all said
    // `c0002a3e` across three later commits. `../../.git` stays as the fallback
    // for a tree where `git` itself cannot run.
    let git_path = |arg: &str| {
        std::process::Command::new("git")
            .args(["rev-parse", "--path-format=absolute", arg])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| String::from_utf8(o.stdout).ok())
            .map(|s| std::path::PathBuf::from(s.trim()))
            .filter(|p| p.is_dir())
    };
    let fallback = std::path::PathBuf::from("../../.git");
    let head_dir = git_path("--git-dir").unwrap_or_else(|| fallback.clone());
    let common_dir = git_path("--git-common-dir").unwrap_or_else(|| head_dir.clone());
    let track = |p: std::path::PathBuf| {
        if p.exists() {
            println!("cargo:rerun-if-changed={}", p.display());
        }
    };
    track(head_dir.join("logs/HEAD"));
    track(common_dir.join("packed-refs"));
    track(head_dir.join("HEAD"));
    if let Ok(head) = std::fs::read_to_string(head_dir.join("HEAD"))
        && let Some(refname) = head.strip_prefix("ref: ").map(str::trim)
    {
        track(common_dir.join(refname));
    }

    // The **kernel's** version, read out of the workspace root's `[package]`
    // section — the same manifest `cargo` builds the kernel from.
    //
    // Not `CARGO_PKG_VERSION`, and that is the whole point: that macro expands
    // to *the crate it is written in*, so `uname -r` reported `0.1.0` (this
    // crate) instead of the kernel from the moment `src/syscall/` became a
    // crate on 2026-09-01. Same class as `AKUMA_GIT_SHA` above — `rustc-env`
    // does not propagate across crates — and fixed in the same place, because
    // a crate has no other way to see the version of the binary linking it.
    //
    // Not a literal here either. A literal that happens to match the manifest
    // is indistinguishable from one that has drifted, which is exactly the
    // failure being closed; reading the file means a `cargo` bump moves
    // `uname -r` and nothing has to remember to.
    println!("cargo:rerun-if-changed={}", workspace_manifest.display());
    let kernel_version = std::fs::read_to_string(workspace_manifest)
        .ok()
        .and_then(|t| package_version(&t))
        // Unreachable in a build that got this far; `0.0.0` is at least
        // visibly not a release rather than a plausible wrong one.
        .unwrap_or_else(|| "0.0.0".to_string());
    println!("cargo:rustc-env=AKUMA_KERNEL_VERSION={kernel_version}");
    println!("cargo:rustc-env=AKUMA_LINUX_COMPAT_RELEASE={LINUX_COMPAT_VERSION}-akuma-{kernel_version}");
}

/// The Linux version a `linux-compat` kernel's `uname -r` starts with (`AKUMA_LINUX_COMPAT_RELEASE` is
/// `<this>-akuma-<kernel version>`).
///
/// glibc refuses to start (`FATAL: kernel too old`) when the leading `X.Y.Z` of `uname -r` is below the minimum it
/// was built for (3.2.0 for the common static builds), and other Linux software compares the same numbers. Akuma's
/// own `0.0.x` is below every such minimum. 6.6.6 is a real release (the 6.6 LTS series, December 2023), chosen over
/// 6.6.0 for the theme; the suffix keeps the Akuma version visible (`docs/archive/UNAME_LINUX_COMPAT_RELEASE.md`).
pub const LINUX_COMPAT_VERSION: &str = "6.6.6";

/// What the build id `uname -v` reports appends to the commit: nothing for a release build, the profile otherwise
/// (`AKUMA_BUILD_ID` is `<sha>` or `<sha>-<suffix>`).
///
/// `profile` and `opt_level` are cargo's `PROFILE` (`release` or `debug`, by which profile the build's inherits
/// from) and `OPT_LEVEL`. `extreme-size` inherits `release`, so it is told apart by its `opt-level = "z"`.
/// `release-debug` is the release codegen with debug info and reports as a release.
///
/// This replaced a label made from feature flags (`release-smp-shared`, `release`, `release-wasm64`): it named
/// a feature removed on 2026-11-11, called a debug build `release`, and differed between kernels built from
/// the same commit (`docs/archive/UNAME_BUILD_IDENTITY.md`).
#[must_use]
pub fn profile_suffix<'a>(profile: &'a str, opt_level: &str) -> Option<&'a str> {
    if opt_level == "z" {
        Some("extreme-size")
    } else if profile == "release" {
        None
    } else if profile.is_empty() {
        Some("unknown")
    } else {
        Some(profile)
    }
}

/// The `version = "..."` of a manifest's `[package]` section.
///
/// Hand-rolled rather than pulled in with a TOML crate: a build-script
/// dependency is a build of its own on every clean tree, and the shape being
/// read is two lines of a file this repo owns.
///
/// It looks for the `[package]` header first, and that is not defensiveness —
/// the root manifest has `[workspace]` **above** `[package]`, and
/// `[workspace.package]`, `[workspace.lints.*]` and every `[dependencies.*]`
/// table can carry a `version` key of their own. Taking the file's first
/// `version =` would read whichever of those came first.
#[must_use]
pub fn package_version(manifest: &str) -> Option<String> {
    let mut in_package = false;
    for line in manifest.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_package = line == "[package]";
            continue;
        }
        if in_package
            && let Some(rest) = line.strip_prefix("version")
            && let Some(rest) = rest.trim_start().strip_prefix('=')
        {
            return Some(rest.trim().trim_matches('"').to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::{package_version, profile_suffix};

    #[test]
    fn a_release_build_is_the_bare_commit() {
        assert_eq!(profile_suffix("release", "3"), None);
    }

    #[test]
    fn a_debug_build_says_so() {
        assert_eq!(profile_suffix("debug", "0"), Some("debug"));
    }

    #[test]
    fn extreme_size_is_told_apart_from_release_by_opt_level() {
        assert_eq!(profile_suffix("release", "z"), Some("extreme-size"));
    }

    #[test]
    fn a_build_with_no_profile_is_not_called_a_release() {
        assert_eq!(profile_suffix("", ""), Some("unknown"));
    }

    #[test]
    fn reads_the_package_section_not_the_first_version_key() {
        let m = "[workspace]\nmembers = []\n[workspace.package]\nversion = \"9.9.9\"\n\n[package]\nname = \"akuma\"\nversion = \"0.0.9\"\n[dependencies.x]\nversion = \"1\"\n";
        assert_eq!(package_version(m).as_deref(), Some("0.0.9"));
    }

    #[test]
    fn no_package_section_is_none() {
        assert_eq!(package_version("[workspace]\nversion = \"1\"\n"), None);
    }
}
