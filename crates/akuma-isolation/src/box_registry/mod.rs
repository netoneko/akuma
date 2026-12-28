//! Box (container) registry
//!
//! Tracks active boxes and their metadata: `BoxInfo` here, the live registry
//! in `registry` (global, under a spinlock with IRQs disabled for safe access
//! from syscall and interrupt context).
//!
//! # Why this lives in `akuma-isolation`
//!
//! It was `akuma_exec::box_registry` until 2026-08-30. Nothing in it is about
//! *executing* anything: a `BoxInfo` is an id, a name, a root directory and two
//! pids, and the `hierarchy`/`access` halves are a tree walk and a permission
//! predicate over that. What it *is* about is the container identity sitting
//! directly on top of this crate's mount and network namespaces — the same
//! subsystem (`docs/reference/subsystems/containers.md`), split across two crates
//! for no reason but where the first caller happened to be.
//!
//! Moving it here cost no `cargo tree` edge, because `akuma-exec` already
//! depended on `akuma-isolation`, and it brought 496 lines (55% of them test)
//! inside this crate's `#![forbid(unsafe_code)]`. `akuma_exec::box_registry` and
//! `akuma_exec::process::box_*` remain as re-exports, so no call site moved.
//! Survey and rationale: `docs/archive/AKUMA_EXEC_SPLIT_AGAIN.md` §3.1.
//!
//! # Without `containers`
//!
//! A kernel built without the crate's `containers` feature has exactly one box,
//! the host, and nothing can create another (the box syscalls are behind
//! `sc-containers`). It gets [`host_only`] instead of the live registry: the
//! same functions, answered for box 0 by construction, with no table, no lock
//! and none of the `hierarchy`/`access` tree walks. `akuma-exec`, which cannot
//! see this crate's features, calls the same names either way.

#[cfg(feature = "containers")]
pub mod hierarchy;
#[cfg(feature = "containers")]
pub mod access;
#[cfg(feature = "containers")]
mod registry;
#[cfg(feature = "containers")]
pub use registry::*;
#[cfg(not(feature = "containers"))]
pub mod host_only;
#[cfg(not(feature = "containers"))]
pub use host_only::*;

use alloc::string::String;

use akuma_primitives::Pid;

/// A box's id. `0` is the host, and only that: spawn's "inherit the caller's box" is [`SpawnBox::Inherit`], never a
/// `BoxId`.
#[derive(Clone, Copy, PartialEq, Eq, Debug, PartialOrd, Ord, Hash)]
pub struct BoxId(pub u64);

impl BoxId {
    pub const HOST: Self = Self(0);
}

/// The box a *caller* is in, as distinct from the box it is acting on.
///
/// The access rule is directional (an ancestor may
/// act on a descendant, not the reverse), so `can_access_box(source, target)` with its two ids swapped used to compile
/// and silently invert the policy; they are different types now.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub struct CallerBox(pub BoxId);

/// Where a spawn puts the child: the caller's own box, or a named one. `SpawnOptions::box_id == 0` means the first;
/// before this type it was the same `0` that means "the host" everywhere else.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SpawnBox {
    Inherit,
    Into(BoxId),
}

impl SpawnBox {
    /// Decode the raw `box_id` field of a spawn request.
    #[must_use]
    pub const fn from_raw(raw: u64) -> Self {
        if raw == 0 { Self::Inherit } else { Self::Into(BoxId(raw)) }
    }
}


/// Information about an active box (container)
#[derive(Debug, Clone)]
pub struct BoxInfo {
    pub id: u64,
    pub name: String,
    pub root_dir: String,
    pub creator_pid: Pid,
    pub primary_pid: Pid,
    /// Parent box ID. None for top-level boxes (direct children of the host).
    pub parent_box_id: Option<u64>,
    /// What `uname -r` answers inside the box ([`hierarchy::uname_release`] resolves `Inherit`).
    pub uname_release: UnameRelease,
}

/// The release a box's processes see in `uname -r`, set with `SET_BOX_OPTION` ([`BoxOption::Uname`]).
///
/// The kernel owns both strings: `Akuma` is the plain kernel version (`0.0.10`), `Linux` the Linux-shaped
/// `6.6.6-akuma-0.0.10` that glibc's minimum-version check accepts (`docs/archive/UNAME_LINUX_COMPAT_RELEASE.md`).
/// A box cannot claim an arbitrary version.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum UnameRelease {
    /// The parent box's answer; the host's is the kernel build's (`linux-compat`).
    #[default]
    Inherit,
    /// Akuma's own version.
    Akuma,
    /// `6.6.6-akuma-<version>`.
    Linux,
}

impl UnameRelease {
    /// The option's value: 0 inherit, 1 Akuma, 2 Linux; anything else is `None` (`EINVAL`).
    #[must_use]
    pub const fn from_raw(raw: u64) -> Option<Self> {
        match raw {
            0 => Some(Self::Inherit),
            1 => Some(Self::Akuma),
            2 => Some(Self::Linux),
            _ => None,
        }
    }
}

/// One per-box setting of `SET_BOX_OPTION(box_id, option, value)`: which, and its checked value.
///
/// A new setting is a variant here, its number in [`BoxOption::from_raw`] and its arm in `registry::set_box_option`;
/// it needs no new syscall number. An option states a fact about the whole box; what belongs to one program goes in
/// `SPAWN_EXT`'s options.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BoxOption {
    /// Option 1: what `uname -r` answers inside the box.
    Uname(UnameRelease),
}

impl BoxOption {
    /// `None` (`EINVAL`) for an unknown option or a value the option does not take. Option 0 is never assigned, so a
    /// zeroed argument is an error.
    #[must_use]
    pub const fn from_raw(option: u64, value: u64) -> Option<Self> {
        match option {
            1 => match UnameRelease::from_raw(value) {
                Some(r) => Some(Self::Uname(r)),
                None => None,
            },
            _ => None,
        }
    }
}

/// The four-box registry both [`hierarchy`] and [`access`] test against:
/// host(0) → box1(1) → nested(2), plus box3(3) as a second child of the host.
///
/// It was defined byte-identically in each of those two files' `mod tests`, which
/// is the whole of what CPD reported as a 60-line clone between them — the two
/// *functions* the survey named (`cascade_kill_order`, `validate_nested_root`)
/// share no logic at all (`TRIM_FAT_EMBARASSING_DUPLICATIONS.md` §4).
///
/// The shape is load-bearing for both sides and neither can shrink it: `hierarchy`
/// needs depth ≥ 2 to distinguish an ancestry *chain* from a parent lookup, and a
/// sibling subtree (box3) so a descendant walk that over-collects is visible;
/// `access` needs the same two properties to tell "host reaches everything" apart
/// from "everyone reaches everything".
#[cfg(all(test, feature = "containers"))]
pub(crate) fn make_test_registry() -> alloc::collections::BTreeMap<u64, BoxInfo> {
    let mut reg = alloc::collections::BTreeMap::new();
    reg.insert(
        0,
        BoxInfo {
            id: 0,
            name: String::from("host"),
            root_dir: String::from("/"),
            creator_pid: 0,
            primary_pid: 1,
            parent_box_id: None,
            uname_release: UnameRelease::Inherit,
        },
    );
    reg.insert(
        1,
        BoxInfo {
            id: 1,
            name: String::from("box1"),
            root_dir: String::from("/containers/box1"),
            creator_pid: 100,
            primary_pid: 101,
            parent_box_id: Some(0),
            uname_release: UnameRelease::Inherit,
        },
    );
    reg.insert(
        2,
        BoxInfo {
            id: 2,
            name: String::from("nested"),
            root_dir: String::from("/containers/box1/nested"),
            creator_pid: 102,
            primary_pid: 103,
            parent_box_id: Some(1),
            uname_release: UnameRelease::Inherit,
        },
    );
    reg.insert(
        3,
        BoxInfo {
            id: 3,
            name: String::from("box3"),
            root_dir: String::from("/containers/box3"),
            creator_pid: 104,
            primary_pid: 105,
            parent_box_id: Some(0),
            uname_release: UnameRelease::Inherit,
        },
    );
    reg
}
