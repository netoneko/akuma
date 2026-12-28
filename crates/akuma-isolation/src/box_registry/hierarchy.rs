//! Box hierarchy operations.
//!
//! Pure logic for ancestry traversal, descendant enumeration, and
//! nested root validation. Fully host-testable - operates on a
//! BTreeMap snapshot rather than the global registry.

use alloc::collections::BTreeMap;
use alloc::vec::Vec;
use super::{BoxInfo, UnameRelease};

/// Get the ancestry chain from a box to the root (host).
/// Returns `[box_id, parent_id, grandparent_id, ..., 0]` where 0 is the host.
/// Returns an empty vec if `box_id` is not in the registry.
#[must_use]
pub fn get_ancestry_chain(registry: &BTreeMap<u64, BoxInfo>, box_id: u64) -> Vec<u64> {
    let mut chain = Vec::new();
    let mut current = box_id;

    loop {
        chain.push(current);
        if current == 0 {
            break;
        }
        match registry.get(&current) {
            Some(info) => if let Some(parent) = info.parent_box_id { current = parent } else {
                chain.push(0);
                break;
            },
            None => break,
        }
    }

    chain
}

/// Whether a process in box `source` may reach one in box `target`: the host
/// reaches everything, a box reaches itself and its descendants, nothing
/// reaches up or sideways.
///
/// The ancestry rule of `access::can_access_box` **without** its creator-pid
/// fallback, and without a `Vec`: it walks `target`'s parent chain in place, so
/// it can run under the registry lock on a hot path (`kill`). The walk stops at
/// [`MAX_BOX_DEPTH`]; registration cannot make a cycle, so the cap only bounds a
/// pathologically deep (caller-built) chain, and hitting it answers "no".
#[must_use]
pub fn reaches(registry: &BTreeMap<u64, BoxInfo>, source: u64, target: u64) -> bool {
    if source == 0 || source == target {
        return true;
    }
    let mut current = target;
    for _ in 0..MAX_BOX_DEPTH {
        match registry.get(&current).and_then(|b| b.parent_box_id) {
            Some(parent) if parent == source => return true,
            Some(0) | None => return false,
            Some(parent) => current = parent,
        }
    }
    false
}

/// The release `box_id`'s processes see in `uname -r`.
///
/// Its own setting, else the nearest ancestor's that is not [`UnameRelease::Inherit`]. `Inherit` means the host's (the kernel build's) answer. An unknown box, the host and a
/// chain deeper than [`MAX_BOX_DEPTH`] answer `Inherit`. No allocation, so it runs under the registry lock.
#[must_use]
pub fn uname_release(registry: &BTreeMap<u64, BoxInfo>, box_id: u64) -> UnameRelease {
    let mut current = box_id;
    for _ in 0..MAX_BOX_DEPTH {
        if current == 0 {
            return UnameRelease::Inherit;
        }
        let Some(info) = registry.get(&current) else { return UnameRelease::Inherit };
        if info.uname_release != UnameRelease::Inherit {
            return info.uname_release;
        }
        match info.parent_box_id {
            Some(parent) => current = parent,
            None => return UnameRelease::Inherit,
        }
    }
    UnameRelease::Inherit
}

/// How far [`reaches`] walks before giving up.
pub const MAX_BOX_DEPTH: usize = 64;

/// Check if `ancestor_id` is an ancestor of `box_id`.
#[must_use]
pub fn is_ancestor(registry: &BTreeMap<u64, BoxInfo>, box_id: u64, ancestor_id: u64) -> bool {
    if box_id == ancestor_id {
        return false;
    }
    let chain = get_ancestry_chain(registry, box_id);
    chain.contains(&ancestor_id)
}

/// Get all direct children of a box.
#[must_use]
pub fn get_children(registry: &BTreeMap<u64, BoxInfo>, parent_id: u64) -> Vec<u64> {
    registry.values()
        .filter(|b| b.parent_box_id == Some(parent_id) || (parent_id == 0 && b.parent_box_id.is_none() && b.id != 0))
        .map(|b| b.id)
        .collect()
}

/// Get all descendants (children, grandchildren, etc.) of a box.
#[must_use]
pub fn get_descendants(registry: &BTreeMap<u64, BoxInfo>, parent_id: u64) -> Vec<u64> {
    let mut result = Vec::new();
    let mut stack = get_children(registry, parent_id);

    while let Some(id) = stack.pop() {
        result.push(id);
        let children = get_children(registry, id);
        stack.extend(children);
    }

    result
}

/// Validate that `child_root_dir` is within the parent's visible namespace.
/// A child's root must be the parent's root itself or a directory under it.
///
/// `child_root_dir` must already be canonical — the caller normalizes at the
/// syscall boundary, because an unresolved `..` would make the prefix test below
/// meaningless. An unresolved component is rejected rather than trusted.
pub fn validate_nested_root(parent_info: &BoxInfo, child_root_dir: &str) -> Result<(), &'static str> {
    if child_root_dir.is_empty() {
        return Err("Child root_dir is empty");
    }
    if !child_root_dir.starts_with('/') {
        return Err("Child root_dir is not absolute");
    }
    if child_root_dir.split('/').any(|c| c == ".." || c == ".") {
        return Err("Child root_dir has an unresolved . or .. component");
    }

    // "/" trims to "", and every absolute path is under the host's root.
    let parent_root = parent_info.root_dir.trim_end_matches('/');
    if parent_root.is_empty() {
        return Ok(());
    }

    let child = child_root_dir.trim_end_matches('/');
    if child == parent_root {
        return Ok(());
    }

    // The match must land on a path-component boundary: `/containers/box10` is a
    // *sibling* of `/containers/box1`, and a bare `starts_with` would take it for
    // a child and hand the caller a jail overlapping someone else's.
    if child.len() > parent_root.len()
        && child.starts_with(parent_root)
        && child.as_bytes()[parent_root.len()] == b'/'
    {
        Ok(())
    } else {
        Err("Child root_dir is not within parent's namespace")
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_box_with_no_setting_answers_like_the_host() {
        let reg = crate::box_registry::make_test_registry();
        assert_eq!(super::uname_release(&reg, 0), UnameRelease::Inherit);
        assert_eq!(super::uname_release(&reg, 1), UnameRelease::Inherit);
        assert_eq!(super::uname_release(&reg, 2), UnameRelease::Inherit);
    }

    #[test]
    fn a_nested_box_inherits_its_parents_release_unless_it_sets_its_own() {
        let mut reg = crate::box_registry::make_test_registry();
        reg.get_mut(&1).unwrap().uname_release = UnameRelease::Linux;
        assert_eq!(super::uname_release(&reg, 2), UnameRelease::Linux, "nested inherits box1");
        assert_eq!(super::uname_release(&reg, 3), UnameRelease::Inherit, "a sibling does not");
        reg.get_mut(&2).unwrap().uname_release = UnameRelease::Akuma;
        assert_eq!(super::uname_release(&reg, 2), UnameRelease::Akuma, "its own setting wins");
        assert_eq!(super::uname_release(&reg, 1), UnameRelease::Linux, "a child does not change its parent");
    }

    #[test]
    fn an_unknown_box_answers_like_the_host() {
        let reg = crate::box_registry::make_test_registry();
        assert_eq!(super::uname_release(&reg, 99), UnameRelease::Inherit);
    }

    #[test]
    fn raw_values_outside_the_three_modes_are_refused() {
        assert_eq!(UnameRelease::from_raw(0), Some(UnameRelease::Inherit));
        assert_eq!(UnameRelease::from_raw(2), Some(UnameRelease::Linux));
        assert_eq!(UnameRelease::from_raw(3), None);
    }

    #[test]
    fn box_options_decode_only_what_exists() {
        use super::super::BoxOption;
        assert_eq!(BoxOption::from_raw(1, 2), Some(BoxOption::Uname(UnameRelease::Linux)));
        assert_eq!(BoxOption::from_raw(1, 3), None, "a value uname does not take");
        assert_eq!(BoxOption::from_raw(0, 0), None, "option 0 is never assigned");
        assert_eq!(BoxOption::from_raw(2, 0), None);
        assert_eq!(BoxOption::from_raw(u64::MAX, 0), None);
    }

    use super::*;
    // The registry fixture both this module and its sibling assert against lives
    // one level up, in `box_mod` itself — see `make_test_registry`'s doc comment.
    use super::super::make_test_registry;

    #[test]
    fn test_get_ancestry_chain_host() {
        let reg = make_test_registry();
        assert_eq!(get_ancestry_chain(&reg, 0), [0]);
    }

    #[test]
    fn test_get_ancestry_chain_direct_child() {
        let reg = make_test_registry();
        assert_eq!(get_ancestry_chain(&reg, 1), [1, 0]);
    }

    #[test]
    fn test_get_ancestry_chain_grandchild() {
        let reg = make_test_registry();
        assert_eq!(get_ancestry_chain(&reg, 2), [2, 1, 0]);
    }

    #[test]
    fn test_get_ancestry_chain_missing_box() {
        let reg = make_test_registry();
        assert_eq!(get_ancestry_chain(&reg, 99), [99]);
    }

    #[test]
    fn test_is_ancestor_parent_of_child() {
        let reg = make_test_registry();
        assert!(is_ancestor(&reg, 2, 1));
        assert!(is_ancestor(&reg, 1, 0));
    }

    #[test]
    fn test_is_ancestor_host_of_all() {
        let reg = make_test_registry();
        assert!(is_ancestor(&reg, 1, 0));
        assert!(is_ancestor(&reg, 2, 0));
        assert!(is_ancestor(&reg, 3, 0));
    }

    #[test]
    fn test_is_ancestor_not_self() {
        let reg = make_test_registry();
        assert!(!is_ancestor(&reg, 1, 1));
        assert!(!is_ancestor(&reg, 0, 0));
    }

    #[test]
    fn test_get_children_host() {
        let reg = make_test_registry();
        let children = get_children(&reg, 0);
        assert!(children.contains(&1));
        assert!(children.contains(&3));
        assert_eq!(children.len(), 2);
    }

    #[test]
    fn test_get_children_child_box() {
        let reg = make_test_registry();
        let children = get_children(&reg, 1);
        assert_eq!(children, [2]);
    }

    #[test]
    fn test_get_children_leaf_box() {
        let reg = make_test_registry();
        let children = get_children(&reg, 2);
        assert!(children.is_empty());
        let children = get_children(&reg, 3);
        assert!(children.is_empty());
    }

    #[test]
    fn test_get_descendants_host() {
        let reg = make_test_registry();
        let descendants = get_descendants(&reg, 0);
        assert_eq!(descendants.len(), 3);
        assert!(descendants.contains(&1));
        assert!(descendants.contains(&2));
        assert!(descendants.contains(&3));
    }

    #[test]
    fn test_validate_nested_root_valid() {
        let reg = make_test_registry();
        let parent = reg.get(&1).unwrap();
        assert!(validate_nested_root(parent, "/containers/box1/nested").is_ok());
        assert!(validate_nested_root(parent, "/containers/box1/sub").is_ok());
    }

    #[test]
    fn test_validate_nested_root_invalid() {
        let reg = make_test_registry();
        let parent = reg.get(&1).unwrap();
        assert!(validate_nested_root(parent, "/containers/box3").is_err());
        assert!(validate_nested_root(parent, "/other").is_err());
    }

    #[test]
    fn test_validate_nested_root_rejects_sibling_sharing_a_prefix() {
        let reg = make_test_registry();
        let parent = reg.get(&1).unwrap(); // root_dir "/containers/box1"
        // Not a child: the prefix match must stop at a component boundary.
        assert!(validate_nested_root(parent, "/containers/box10").is_err());
        assert!(validate_nested_root(parent, "/containers/box1suffix").is_err());
        // The boundary case that *is* a child.
        assert!(validate_nested_root(parent, "/containers/box1/x").is_ok());
        // Trailing slashes must not change the verdict either way.
        assert!(validate_nested_root(parent, "/containers/box1/").is_ok());
        assert!(validate_nested_root(parent, "/containers/box10/").is_err());
    }

    #[test]
    fn test_validate_nested_root_rejects_unresolved_traversal() {
        let reg = make_test_registry();
        let parent = reg.get(&1).unwrap();
        // Would pass a bare starts_with test and then escape the parent's jail.
        assert!(validate_nested_root(parent, "/containers/box1/../box3").is_err());
        assert!(validate_nested_root(parent, "/containers/box1/./sub").is_err());
        // Even against the permissive host parent, an unresolved path is refused.
        let host = reg.get(&0).unwrap();
        assert!(validate_nested_root(host, "/srv/../etc").is_err());
    }

    #[test]
    fn test_validate_nested_root_rejects_relative() {
        let reg = make_test_registry();
        let parent = reg.get(&1).unwrap();
        assert!(validate_nested_root(parent, "containers/box1/sub").is_err());
    }

    #[test]
    fn test_validate_nested_root_empty() {
        let reg = make_test_registry();
        let parent = reg.get(&1).unwrap();
        assert!(validate_nested_root(parent, "").is_err());
    }

    #[test]
    fn test_validate_nested_root_parent_root_slash() {
        let reg = make_test_registry();
        let parent = reg.get(&0).unwrap(); // host has root_dir "/"
        assert!(validate_nested_root(parent, "/containers/box1").is_ok());
        assert!(validate_nested_root(parent, "/anything").is_ok());
    }

    #[test]
    fn reaches_is_self_and_descendants_only() {
        let reg = crate::box_registry::make_test_registry();
        // host(0) -> box1(1) -> nested(2); box3(3) under the host.
        assert!(reaches(&reg, 0, 2), "host reaches everything");
        assert!(reaches(&reg, 1, 1), "self");
        assert!(reaches(&reg, 1, 2), "child");
        assert!(!reaches(&reg, 2, 1), "not up");
        assert!(!reaches(&reg, 1, 3), "not sideways");
        assert!(!reaches(&reg, 1, 0), "a box never reaches the host");
        assert!(!reaches(&reg, 1, 99), "an unknown target is unreachable");
    }

    #[test]
    fn reaches_gives_up_on_an_overdeep_chain() {
        let mut reg = crate::box_registry::make_test_registry();
        let base = reg.get(&1).unwrap().clone();
        let mut parent = 1u64;
        for id in 100..100 + MAX_BOX_DEPTH as u64 + 5 {
            let mut b = base.clone();
            b.id = id;
            b.parent_box_id = Some(parent);
            reg.insert(id, b);
            parent = id;
        }
        assert!(reaches(&reg, 100, 101));
        assert!(!reaches(&reg, 1, parent), "past MAX_BOX_DEPTH the answer is no");
    }
}
