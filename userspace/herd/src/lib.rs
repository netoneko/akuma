//! Library half of the herd supervisor, holding the parts that are pure enough
//! to unit-test on the host.
//!
//! The binary (`main.rs`) is `no_std` + `no_main` for `aarch64-unknown-none` and
//! links `libakuma`, whose `#[panic_handler]` / `#[global_allocator]` make it
//! unlinkable against a std target — so the binary itself can never be
//! host-tested. Anything that is just a decision over values belongs here
//! instead, behind a feature gate that leaves `libakuma` out:
//!
//! ```text
//! cargo test -p herd --lib --no-default-features --target $(rustc -vV | grep '^host:' | cut -d' ' -f2)
//! ```
//!
//! `no_std` is dropped under `cfg(test)` so the test harness can link std.
//!
//! Same arrangement as `userspace/sshd/src/lib.rs`, for the same reason.

#![cfg_attr(not(test), no_std)]

extern crate alloc;

pub mod exit;
pub mod vm;

/// Called after dispatch has selected daemon mode. The first enabled directory
/// wins, and explicit service files override the directory scan.
pub fn uses_default_services<'a>(mut args: impl Iterator<Item = &'a str>, default: &str) -> bool {
    let mut dir = None;
    while let Some(arg) = args.next() {
        match arg {
            "--service" => return false,
            "--enabled-dir" if dir.is_none() => dir = args.next(),
            _ => {}
        }
    }
    dir.unwrap_or(default) == default
}

#[test]
fn default_service_selection() {
    let check = |args: &[&str]| uses_default_services(args.iter().copied(), "/default");
    assert!(check(&[]));
    for alias in ["daemon", "run", "foreground", "fg"] {
        assert!(check(&[alias]));
        assert!(!check(&[alias, "--service", "one.conf"]));
    }
    assert!(check(&["--enabled-dir", "/default"]));
    assert!(!check(&["--enabled-dir", "/other"]));
    assert!(!check(&["--service", "one.conf"]));
}
