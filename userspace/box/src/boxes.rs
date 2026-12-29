//! Reading `/proc/boxes` — the kernel's list of live boxes.
//!
//! The file is a header line followed by one CSV row per box:
//!
//! ```text
//! ID,NAME,ROOT,CREATOR,PRIMARY
//! 12345,web,/var/lib/box/containers/web,3,17
//! ```
//!
//! Only box 0 (the host) can read it; inside a box it does not exist. Parsing
//! is separate from reading so the lookups `box use`, `box show`, `box close`
//! and `box ps` all share one interpretation of the table.

use alloc::string::String;
use alloc::vec::Vec;

/// One row of `/proc/boxes`.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct BoxEntry {
    pub id: u64,
    pub name: String,
    pub root: String,
    pub creator: String,
    pub primary: String,
}

/// Digits only, ignoring anything else — the ids the kernel writes are plain
/// decimal, and a row that somehow is not stays readable rather than
/// disappearing from `box ps`.
fn digits_to_u64(s: &str) -> u64 {
    let mut n = 0u64;
    for b in s.as_bytes() {
        if b.is_ascii_digit() {
            n = n.wrapping_mul(10).wrapping_add(u64::from(*b - b'0'));
        }
    }
    n
}

/// Parse the whole table, skipping the header line.
pub fn parse(content: &str) -> Vec<BoxEntry> {
    content
        .lines()
        .skip(1)
        .filter(|line| !line.trim().is_empty())
        .map(|line| {
            let mut parts = line.split(',');
            BoxEntry {
                id: digits_to_u64(parts.next().unwrap_or("")),
                name: String::from(parts.next().unwrap_or("")),
                root: String::from(parts.next().unwrap_or("")),
                creator: String::from(parts.next().unwrap_or("")),
                primary: String::from(parts.next().unwrap_or("-")),
            }
        })
        .collect()
}

/// One line of `box ls`.
#[derive(Debug, PartialEq, Eq)]
pub struct Listed {
    pub name: String,
    pub running: bool,
    /// Has a directory of its own, which a later `box run --name` continues from.
    pub kept: bool,
}

/// Every box there is, by name: the running ones of `/proc/boxes` (without the host) and the containers on disk.
pub fn list_all(running: &[BoxEntry], containers: Vec<String>) -> Vec<Listed> {
    let mut all: Vec<Listed> = containers
        .into_iter()
        .map(|name| Listed { running: running.iter().any(|b| b.id != 0 && b.name == name), name, kept: true })
        .collect();
    for b in running.iter().filter(|b| b.id != 0) {
        if !all.iter().any(|l| l.name == b.name) {
            all.push(Listed { name: b.name.clone(), running: true, kept: false });
        }
    }
    all.sort_by(|a, b| a.name.cmp(&b.name));
    all
}

/// A box id written *unambiguously*: `0x1f4` or `500`. `None` for anything
/// else — including bare hex, which cannot be told apart from a name here (see
/// [`resolve`]).
pub fn parse_id(target: &str) -> Option<u64> {
    if let Some(hex) = target.strip_prefix("0x") {
        return parse_hex(hex);
    }

    if target.is_empty() || !target.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some(digits_to_u64(target))
}

/// Hex digits with no prefix. `None` on a non-hex byte or on overflow —
/// wrapping would resolve to some unrelated box rather than failing.
fn parse_hex(hex: &str) -> Option<u64> {
    if hex.is_empty() {
        return None;
    }
    let mut id = 0u64;
    for b in hex.as_bytes() {
        let digit = match *b {
            b'0'..=b'9' => *b - b'0',
            b'a'..=b'f' => *b - b'a' + 10,
            b'A'..=b'F' => *b - b'A' + 10,
            _ => return None,
        };
        id = id.checked_mul(16)?.checked_add(u64::from(digit))?;
    }
    Some(id)
}

/// Resolve what the user typed — an id or a name — against the table.
///
/// An explicit id is taken literally without consulting the table, so
/// `box close 500` works even for a box that has already lost its row.
///
/// Three forms are accepted, in this order, because `ps` and `/proc/boxes`
/// disagree about base: `ps` prints the id as **bare hex** while `/proc/boxes`
/// writes **decimal**, so which one a user copies depends on where they copied it
/// from. Pasting the hex `ps` shows used to fall through to a name lookup and
/// miss (`docs/archive/RUMP_SYSPROXY.md`).
///
/// | Input | Read as | Why |
/// |---|---|---|
/// | `0x185c61f8b7` | hex id | explicit prefix, unambiguous |
/// | `104629139639` | decimal id | all digits — `/proc/boxes`'s own format |
/// | `db` | **name** | a live box is named that |
/// | `185c61f8b7` | hex id | valid hex and no box is named that |
///
/// **The name lookup runs before bare hex, and that order is load-bearing.**
/// Plenty of ordinary names are also valid hex — `db`, `ace`, `cafe`, `add` —
/// and reading `box use db` as id 219 rather than the box called `db` would be
/// both wrong and baffling. Bare hex is therefore a last resort: it only applies
/// when nothing answers to that name.
///
/// One case stays ambiguous: a hex id that is all digits, e.g. `ps` showing
/// `3039` for decimal 12345, still reads as decimal. Only `ps` printing a `0x`
/// prefix can fix that, which is a kernel-side change; use `0x3039` meanwhile.
pub fn resolve(target: &str, content: &str) -> Option<u64> {
    if let Some(id) = parse_id(target) {
        return Some(id);
    }

    if let Some(id) = parse(content)
        .into_iter()
        .find(|e| e.name == target)
        .map(|e| e.id)
    {
        return Some(id);
    }

    // Last resort: the bare hex `ps` prints, now that no name has claimed it.
    parse_hex(target)
}

/// The row for a box id, if it is still listed.
pub fn find(content: &str, id: u64) -> Option<BoxEntry> {
    parse(content).into_iter().find(|e| e.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TABLE: &str = "ID,NAME,ROOT,CREATOR,PRIMARY\n\
        12345,web,/var/lib/box/containers/web,3,17\n\
        678,db,/var/lib/box/containers/db,3,21\n";

    #[test]
    fn lists_running_boxes_and_stopped_containers_once_each() {
        let table = format!("{TABLE}0,host,/,0,1\n");
        let names = |v: &[&str]| v.iter().map(|s| String::from(*s)).collect::<Vec<_>>();
        let l = |name: &str, running, kept| Listed { name: String::from(name), running, kept };
        assert_eq!(
            list_all(&parse(&table), names(&["web", "albert"])),
            [l("albert", false, true), l("db", true, false), l("web", true, true)]
        );
        assert!(list_all(&[], Vec::new()).is_empty());
    }

    #[test]
    fn parses_rows_and_skips_the_header() {
        let entries = parse(TABLE);
        assert_eq!(entries.len(), 2);
        assert_eq!(
            entries[0],
            BoxEntry {
                id: 12345,
                name: String::from("web"),
                root: String::from("/var/lib/box/containers/web"),
                creator: String::from("3"),
                primary: String::from("17"),
            }
        );
        assert_eq!(entries[1].name, "db");
    }

    #[test]
    fn bare_hex_from_ps_resolves() {
        // The reported gotcha: `ps` prints 185c61f8b7, `/proc/boxes` says
        // 104629139639, and pasting the former used to miss entirely.
        assert_eq!(resolve("185c61f8b7", TABLE), Some(104_629_139_639));
        assert_eq!(resolve("0x185c61f8b7", TABLE), Some(104_629_139_639));
        assert_eq!(resolve("104629139639", TABLE), Some(104_629_139_639));
        assert_eq!(resolve("185C61F8B7", TABLE), Some(104_629_139_639));
    }

    #[test]
    fn a_name_that_is_also_valid_hex_stays_a_name() {
        // `db` is 0xdb = 219, and also the name of a real box in TABLE. The name
        // must win, or `box use db` silently targets box 219.
        assert_eq!(resolve("db", TABLE), Some(678));
        // With no box of that name, the same string is read as the hex `ps` prints.
        assert_eq!(resolve("db", "ID,NAME,ROOT,CREATOR,PRIMARY\n"), Some(0xdb));
    }

    #[test]
    fn all_digit_input_stays_decimal() {
        // /proc/boxes writes decimal, so an all-digit id must not become hex --
        // that would break every script pasting from that file.
        assert_eq!(parse_id("500"), Some(500));
        assert_eq!(parse_id("0x500"), Some(0x500));
        assert_eq!(parse_id("3039"), Some(3039));
    }

    #[test]
    fn rejects_junk_and_refuses_to_wrap() {
        assert_eq!(parse_id(""), None);
        assert_eq!(parse_id("0x"), None);
        assert_eq!(parse_id("rumpnet"), None);
        assert_eq!(parse_id("12g4"), None);
        assert_eq!(resolve("rumpnet", TABLE), None);
        // Overflow must fail rather than wrap into an unrelated box id.
        assert_eq!(parse_id("0xffffffffffffffffff"), None);
        assert_eq!(resolve("ffffffffffffffffff", TABLE), None);
    }

    #[test]
    fn an_empty_table_has_no_rows() {
        assert!(parse("ID,NAME,ROOT,CREATOR,PRIMARY\n").is_empty());
        // A short read that caught only part of the header is not a box.
        assert!(parse("").is_empty());
        assert!(parse("ID,NAME,ROOT,CREATOR,PRIMARY").is_empty());
    }

    #[test]
    fn a_truncated_row_keeps_the_fields_it_has() {
        let entries = parse("ID,NAME,ROOT,CREATOR,PRIMARY\n7,partial\n");
        assert_eq!(entries[0].id, 7);
        assert_eq!(entries[0].name, "partial");
        assert_eq!(entries[0].root, "");
        assert_eq!(entries[0].primary, "-");
    }

    #[test]
    fn parses_decimal_and_hex_ids() {
        assert_eq!(parse_id("500"), Some(500));
        assert_eq!(parse_id("0x1f4"), Some(500));
        assert_eq!(parse_id("0X1F4"), None); // only the lowercase prefix
        assert_eq!(parse_id("0x1F4"), Some(500));
        assert_eq!(parse_id("0"), Some(0));
    }

    #[test]
    fn a_name_is_not_an_id() {
        assert_eq!(parse_id("web"), None);
        assert_eq!(parse_id("web2"), None);
        assert_eq!(parse_id("2web"), None);
        assert_eq!(parse_id(""), None);
        assert_eq!(parse_id("0x"), None);
        assert_eq!(parse_id("0xzz"), None);
    }

    #[test]
    fn resolves_names_through_the_table() {
        assert_eq!(resolve("web", TABLE), Some(12345));
        assert_eq!(resolve("db", TABLE), Some(678));
        assert_eq!(resolve("nope", TABLE), None);
    }

    #[test]
    fn resolves_ids_without_the_table() {
        // A box that has already been closed can still be named by id.
        assert_eq!(resolve("999", ""), Some(999));
        assert_eq!(resolve("0x3e7", ""), Some(999));
    }

    #[test]
    fn a_numeric_name_resolves_as_an_id_not_a_name() {
        // Documented consequence of ids winning: naming a box `12345` when a
        // different box already has that id makes the name unreachable.
        let table = "ID,NAME,ROOT,CREATOR,PRIMARY\n42,12345,/,3,9\n";
        assert_eq!(resolve("12345", table), Some(12345));
    }

    #[test]
    fn finds_a_row_by_id() {
        assert_eq!(find(TABLE, 678).unwrap().name, "db");
        assert_eq!(find(TABLE, 678).unwrap().root, "/var/lib/box/containers/db");
        assert_eq!(find(TABLE, 1), None);
    }
}
