use crate::cfg::{is_excluded, is_test_gate, World};
use regex::Regex;
use std::collections::BTreeSet;
use std::path::Path;
use std::sync::OnceLock;

#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Metrics {
    pub blank: usize,
    pub comment: usize,
    pub code: usize,
    pub test_blank: usize,
    pub test_comment: usize,
    pub test_code: usize,
    pub unsafe_sites: usize,
    pub test_unsafe_sites: usize,
    pub unsafe_code: usize,
    pub test_unsafe_code: usize,
    pub copy_sites: usize,
    pub test_copy_sites: usize,
    pub mut_sites: usize,
    pub test_mut_sites: usize,
    pub whole_file_test: bool,
    pub forbids_unsafe: bool,
    pub forbid_production_only: bool,
    pub arches: BTreeSet<String>,
}
#[derive(Clone)]
struct Span {
    start: usize,
    depth: usize,
    pdepth: usize,
    brace: bool,
    kind: u8,
}
fn is_ident(c: char) -> bool {
    c.is_alphanumeric() || c == '_'
}
fn char_at(s: &str, i: usize) -> Option<char> {
    s.get(i..)?.chars().next()
}
fn mark(set: &mut [bool], from: usize, to: usize) {
    for v in &mut set[from..=to] {
        *v = true;
    }
}
fn test_path(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    if path.parent().is_some_and(|p| {
        p.components()
            .any(|c| c.as_os_str() == "tests" || c.as_os_str() == "benches")
    }) {
        return true;
    }
    matches!(name, "tests.rs" | "test.rs" | "test_support.rs")
        || name.strip_suffix(".rs").is_some_and(|s| {
            s.ends_with("_tests") || s.ends_with("_test") || s.starts_with("test_")
        })
}
fn close_unbraced(
    spans: &mut Vec<Span>,
    test: &mut [bool],
    line: usize,
    depth: usize,
    pdepth: usize,
    comma: bool,
) {
    while let Some(sp) = spans.last() {
        let outer = sp.depth > depth || (sp.depth == depth && sp.pdepth > pdepth);
        let comma = comma && sp.kind == 2 && sp.depth == depth && sp.pdepth == pdepth;
        if sp.brace || !(outer || comma) {
            break;
        }
        let sp = spans.pop().unwrap();
        mark(test, sp.start, line);
    }
}
fn item(s: &str) -> bool {
    matches!(
        s,
        "fn" | "impl"
            | "struct"
            | "enum"
            | "trait"
            | "mod"
            | "type"
            | "const"
            | "static"
            | "use"
            | "extern"
            | "unsafe"
            | "async"
            | "macro_rules"
            | "union"
            | "let"
            | "auto"
            | "default"
    )
}

pub fn scan(text: &str, path: &Path, kernel_gate: bool) -> Metrics {
    scan_world(text, path, kernel_gate, None, true).0
}
pub fn scan_world(
    text: &str,
    path: &Path,
    kernel_gate: bool,
    world: Option<&World>,
    filename_tests: bool,
) -> (Metrics, BTreeSet<usize>, BTreeSet<usize>) {
    let b = text.as_bytes();
    let n = b.len();
    let lines =
        b.iter().filter(|c| **c == b'\n').count() + usize::from(!b.is_empty() && b[n - 1] != b'\n');
    // A spare sentinel line lets a terminating newline be recorded safely.
    let mut code = vec![false; lines + 2];
    let mut comment = code.clone();
    let mut test = code.clone();
    let mut unsafe_span = code.clone();
    let mut arches = BTreeSet::new();
    let mut unsafe_lines = Vec::new();
    let mut copy_lines = Vec::new();
    let mut mut_lines = Vec::new();
    let (mut i, mut line, mut depth, mut pdepth) = (0, 1, 0usize, 0usize);
    let mut spans: Vec<Span> = Vec::new();
    let mut unsafe_spans: Vec<(usize, usize)> = Vec::new();
    let (mut pending, mut pending_line, mut whole, mut unsafe_pending) = (false, 0, false, false);
    let mut unsafe_watch = 0;
    let mut last_ident = "";
    while i < n {
        let c = b[i];
        if c == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if c.is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if c >= 128 {
            if let Some(ch) = text
                .get(i..)
                .and_then(|s| s.chars().next())
                .filter(|ch| ch.is_whitespace())
            {
                i += ch.len_utf8();
                continue;
            }
        }
        if b[i..].starts_with(b"//") {
            comment[line] = true;
            while i < n && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b[i..].starts_with(b"/*") {
            comment[line] = true;
            i += 2;
            let mut d = 1;
            while i < n && d > 0 {
                if b[i] == b'\n' {
                    line += 1;
                    comment[line] = true;
                    i += 1;
                } else if b[i..].starts_with(b"/*") {
                    d += 1;
                    i += 2;
                } else if b[i..].starts_with(b"*/") {
                    d -= 1;
                    i += 2;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        if b[i..].starts_with(b"#[") || b[i..].starts_with(b"#![") {
            let inner = b[i..].starts_with(b"#![");
            let attr_line = line;
            let start = i + if inner { 3 } else { 2 };
            let mut j = start;
            let mut d = 1;
            while j < n && d > 0 {
                match b[j] {
                    b'\n' => {
                        code[line] = true;
                        line += 1;
                    }
                    b'"' => {
                        j += 1;
                        while j < n && b[j] != b'"' {
                            if b[j] == b'\\' {
                                j += 1;
                            }
                            if j < n && b[j] == b'\n' {
                                code[line] = true;
                                line += 1;
                            }
                            j += 1;
                        }
                    }
                    b'[' => d += 1,
                    b']' => {
                        d -= 1;
                        if d == 0 {
                            break;
                        }
                    }
                    _ => {}
                }
                j += 1;
            }
            code[line] = true;
            static ARCH: OnceLock<Regex> = OnceLock::new();
            let attr = &text[start..j.min(n)];
            if attr.contains("target_arch") {
                for m in ARCH
                    .get_or_init(|| Regex::new(r#"\btarget_arch\s*=\s*"([a-z0-9_]+)""#).unwrap())
                    .captures_iter(attr)
                {
                    arches.insert(m[1].to_string());
                }
            }
            if world.map_or_else(|| is_test_gate(attr, kernel_gate), |w| is_excluded(attr, w)) {
                if inner {
                    whole = true;
                } else {
                    if !pending {
                        pending_line = attr_line;
                    }
                    pending = true;
                }
            }
            i = (j + 1).min(n);
            continue;
        }
        code[line] = true;
        if pending {
            spans.push(Span {
                start: pending_line,
                depth,
                pdepth,
                brace: false,
                kind: 0,
            });
            pending = false;
        }
        if (c == b'r' || c == b'b')
            && (i == 0 || !text[..i].chars().next_back().is_some_and(is_ident))
        {
            let mut j = i;
            if c == b'b' && j + 1 < n && b[j + 1] == b'r' {
                j += 1;
            }
            if b[j] == b'r' {
                let mut k = j + 1;
                while k < n && b[k] == b'#' {
                    k += 1;
                }
                let hashes = k - j - 1;
                if k < n && b[k] == b'"' {
                    let open_line = line;
                    let start = k + 1;
                    k = start;
                    while k < n
                        && !(b[k] == b'"'
                            && k + 1 + hashes <= n
                            && b[k + 1..k + 1 + hashes].iter().all(|v| *v == b'#'))
                    {
                        if b[k] == b'\n' {
                            line += 1;
                            code[line] = true;
                        }
                        k += 1;
                    }
                    if matches!(last_ident, "asm" | "global_asm" | "naked_asm")
                        && line > open_line
                    {
                        for v in &mut code[open_line + 1..line] {
                            *v = false;
                        }
                        let mut block = false;
                        for (off, seg) in text[start..k]
                            .split('\n')
                            .enumerate()
                            .skip(1)
                            .take(line - open_line - 1)
                        {
                            let ln = open_line + off;
                            let s = seg.trim();
                            if block {
                                comment[ln] = true;
                                if let Some((_, tail)) = s.split_once("*/") {
                                    block = false;
                                    let tail = tail.trim();
                                    if !tail.is_empty() && !tail.starts_with("//") {
                                        code[ln] = true;
                                    }
                                }
                            } else if s.is_empty() {
                            } else if s.starts_with("//") {
                                comment[ln] = true;
                            } else if s.starts_with("/*") {
                                comment[ln] = true;
                                block = !s.contains("*/");
                            } else {
                                code[ln] = true;
                                if let Some((_, tail)) = s.split_once("/*") {
                                    block = !tail.contains("*/");
                                }
                            }
                        }
                        code[line] = true;
                    }
                    i = (k + 1 + hashes).min(n);
                    continue;
                }
                if hashes > 0 && char_at(text, k).is_some_and(|c| is_ident(c) && !c.is_numeric()) {
                    while let Some(ch) = char_at(text, k).filter(|c| is_ident(*c)) {
                        k += ch.len_utf8();
                    }
                    last_ident = "";
                    i = k;
                    continue;
                }
            }
        }
        if c == b'"' {
            i += 1;
            while i < n && b[i] != b'"' {
                if b[i] == b'\\' {
                    i += 1;
                }
                if i < n && b[i] == b'\n' {
                    line += 1;
                    code[line] = true;
                }
                i += 1;
            }
            i = (i + 1).min(n);
            continue;
        }
        if c == b'\'' {
            if i + 1 < n && b[i + 1] == b'\\' {
                let mut j = i + 2;
                while j < n && b[j] != b'\'' {
                    j += 1;
                }
                i = (j + 1).min(n);
                continue;
            }
            if let Some(ch) = text.get(i + 1..).and_then(|s| s.chars().next()) {
                let end = i + 1 + ch.len_utf8();
                if end < n && b[end] == b'\'' {
                    i = end + 1;
                    continue;
                }
            }
            i += 1;
            continue;
        }
        if char_at(text, i).is_some_and(|c| is_ident(c) && !c.is_numeric()) {
            let start = i;
            while let Some(ch) = char_at(text, i).filter(|c| is_ident(*c)) {
                i += ch.len_utf8();
            }
            let prev = last_ident;
            last_ident = &text[start..i];
            if last_ident == "mut" {
                mut_lines.push(line);
            } else if matches!(
                last_ident,
                "clone" | "cloned" | "to_vec" | "to_owned" | "to_string" | "get_fd" | "table_get"
            ) {
                let mut k = i;
                while k < n && (b[k] == b' ' || b[k] == b'\t') {
                    k += 1;
                }
                let fd = matches!(last_ident, "get_fd" | "table_get");
                if k < n
                    && b[k] == b'('
                    && ((fd && prev != "fn")
                        || (!fd && (start == 0 || b[start - 1] == b'.' || b[start - 1] == b':')))
                {
                    copy_lines.push(line);
                }
            }
            if let Some(sp) = spans.last_mut() {
                if !sp.brace
                    && sp.kind == 0
                    && sp.depth == depth
                    && sp.pdepth == pdepth
                    && last_ident != "pub"
                {
                    sp.kind = if item(last_ident) { 1 } else { 2 };
                }
            }
            if unsafe_watch != 0 && last_ident != "unsafe" {
                if last_ident == "extern" && unsafe_watch == 1 {
                    unsafe_watch = 2;
                } else {
                    if last_ident == "fn" {
                        let mut k = i;
                        while k < n && b[k].is_ascii_whitespace() {
                            k += 1;
                        }
                        if k < n && b[k] == b'(' {
                            if let Some(ln) = unsafe_lines.pop() {
                                if !unsafe_lines.contains(&ln) {
                                    unsafe_span[ln] = false;
                                }
                            }
                        }
                    }
                    unsafe_watch = 0;
                }
            }
            if last_ident != "unsafe" && unsafe_pending {
                unsafe_pending = false;
            }
            if last_ident == "unsafe" {
                unsafe_lines.push(line);
                unsafe_span[line] = true;
                unsafe_pending = true;
                unsafe_watch = 1;
            }
            continue;
        }
        match c {
            b'{' => {
                if let Some(sp) = spans.last_mut() {
                    if !sp.brace && sp.depth == depth {
                        sp.brace = true;
                    }
                }
                if unsafe_pending {
                    unsafe_spans.push((line, depth));
                    unsafe_pending = false;
                }
                depth += 1;
            }
            b'}' => {
                depth = depth.saturating_sub(1);
                close_unbraced(&mut spans, &mut test, line, depth, pdepth, false);
                while spans.last().is_some_and(|s| s.brace && s.depth == depth) {
                    let sp = spans.pop().unwrap();
                    mark(&mut test, sp.start, line);
                }
                while unsafe_spans.last().is_some_and(|s| s.1 == depth) {
                    let (start, _) = unsafe_spans.pop().unwrap();
                    mark(&mut unsafe_span, start, line);
                }
            }
            b'(' => {
                unsafe_pending = false;
                pdepth += 1;
            }
            b'[' => pdepth += 1,
            b')' | b']' => {
                pdepth = pdepth.saturating_sub(1);
                close_unbraced(&mut spans, &mut test, line, depth, pdepth, false);
            }
            b',' => close_unbraced(&mut spans, &mut test, line, depth, pdepth, true),
            b';' => {
                unsafe_pending = false;
                if spans
                    .last()
                    .is_some_and(|s| !s.brace && s.depth == depth && s.pdepth == pdepth)
                {
                    let sp = spans.pop().unwrap();
                    mark(&mut test, sp.start, line);
                }
            }
            _ => {}
        }
        i += char_at(text, i).map_or(1, |c| c.len_utf8());
    }
    for sp in spans {
        mark(&mut test, sp.start, line);
    }
    for (start, _) in unsafe_spans {
        mark(&mut unsafe_span, start, line);
    }
    whole |= filename_tests && test_path(path);
    let mut live = BTreeSet::new();
    let mut live_unsafe = BTreeSet::new();
    static FORBID: OnceLock<Regex> = OnceLock::new();
    let root = path
        .file_name()
        .is_some_and(|n| n == "lib.rs" || n == "main.rs");
    let caps = if root && text.contains("unsafe_code") {
        FORBID.get_or_init(|| Regex::new(r#"(?m)^\s*#!\[(cfg_attr\(\s*feature\s*=\s*"no-tests"\s*,\s*)?forbid\([^)]*\bunsafe_code\b"#).unwrap()).captures(text)
    } else {
        None
    };
    let mut out = Metrics {
        whole_file_test: whole,
        forbids_unsafe: root && caps.is_some(),
        forbid_production_only: root && caps.as_ref().is_some_and(|c| c.get(1).is_some()),
        arches,
        ..Metrics::default()
    };
    for ln in 1..=lines {
        let t = whole || test[ln];
        match (code[ln], comment[ln], t) {
            (true, _, false) => out.code += 1,
            (true, _, true) => out.test_code += 1,
            (false, true, false) => out.comment += 1,
            (false, true, true) => out.test_comment += 1,
            (false, false, false) => out.blank += 1,
            (false, false, true) => out.test_blank += 1,
        }
        if world.is_some() && code[ln] && !t {
            live.insert(ln);
            if unsafe_span[ln] {
                live_unsafe.insert(ln);
            }
        }
        if code[ln] && unsafe_span[ln] {
            if t {
                out.test_unsafe_code += 1
            } else {
                out.unsafe_code += 1
            }
        }
    }
    for (list, p, t) in [
        (
            unsafe_lines,
            &mut out.unsafe_sites,
            &mut out.test_unsafe_sites,
        ),
        (copy_lines, &mut out.copy_sites, &mut out.test_copy_sites),
        (mut_lines, &mut out.mut_sites, &mut out.test_mut_sites),
    ] {
        for ln in list {
            if whole || test[ln] {
                *t += 1
            } else {
                *p += 1
            }
        }
    }
    (out, live, live_unsafe)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn closed_world_excludes_disabled_features_and_keeps_live_lines() {
        let src = "#[cfg(feature = \"enabled\")]\nfn live() { unsafe { f() } }\n#[cfg(feature = \"disabled\")]\nfn dead() { unsafe { f() } }\n";
        let mut world = World::new();
        world.insert(("feature".into(), Some("enabled".into())));
        let (m, live, uns) = scan_world(src, Path::new("test.rs"), true, Some(&world), false);
        assert_eq!(m.code, 2);
        assert_eq!(m.test_code, 2);
        assert_eq!(m.unsafe_sites, 1);
        assert_eq!(live, [1, 2].into_iter().collect());
        assert_eq!(uns, [2].into_iter().collect());
    }
    #[test]
    fn non_rust_comments_and_chars() {
        let (m, live) = scan_other_world(
            "#include <x>\n/* comment\n\n*/\nchar x = '\"'; // tail\n",
            Path::new("f.c"),
            false,
        );
        assert_eq!((m.code, m.comment, m.blank), (2, 3, 0));
        assert_eq!(live, [1, 5].into_iter().collect());
    }
    #[test]
    fn closed_world_matches_python_for_macro_metavariables() {
        let source = "macro_rules! x {\n (\n if #[cfg( $($i_meta:tt)+ )] { $( $i_tokens:tt )* }\n ) => {\n #[cfg(all(\n $( $($yes)+ , )?\n not(any( $( $($no)+ ),* ))\n ))]\n $crate::foo! { @group $( $tokens )* }\n };\n}\n";
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../scripts/cloc_akuma.py");
        let py = std::process::Command::new("python3").arg("-c").arg("import json,runpy,sys;m=runpy.run_path(sys.argv[1]);live=set();m['count_text'](sys.argv[2],'probe.rs',m['RUST'],m['CfgWorld'](set()),filename_tests=False,live=live);print(json.dumps(sorted(live)))").arg(script).arg(source).output().unwrap();
        assert!(py.status.success());
        let expected: Vec<usize> = serde_json::from_slice(&py.stdout).unwrap();
        let (_, actual, _) = scan_world(
            source,
            Path::new("probe.rs"),
            true,
            Some(&World::new()),
            false,
        );
        assert_eq!(actual.into_iter().collect::<Vec<_>>(), expected);
    }
    #[test]
    fn matches_python_safety_fixtures() {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("../../../scripts/cloc_akuma.py");
        let output = std::process::Command::new("python3").arg("-c").arg(r#"import json,runpy,sys
m=runpy.run_path(sys.argv[1]); out=[]
for case in m['UNSAFE_CASES']+m['COPY_MUT_CASES']:
 name,src,*_=case; c=m['count_text'](src,'probe.rs',m['RUST'],True)
 out.append([name,src,{k:getattr(c,k) for k in ('blank','comment','code','test_blank','test_comment','test_code','unsafe_sites','test_unsafe_sites','unsafe_code','test_unsafe_code','copy_sites','test_copy_sites','mut_sites','test_mut_sites')}])
print(json.dumps(out))"#).arg(script).output().unwrap();
        assert!(
            output.status.success(),
            "{}",
            String::from_utf8_lossy(&output.stderr)
        );
        let cases: serde_json::Value = serde_json::from_slice(&output.stdout).unwrap();
        for case in cases.as_array().unwrap() {
            let name = case[0].as_str().unwrap();
            let source = case[1].as_str().unwrap();
            let expected = &case[2];
            let actual = scan(source, Path::new("probe.rs"), true);
            for (field, got) in [
                ("blank", actual.blank),
                ("comment", actual.comment),
                ("code", actual.code),
                ("test_blank", actual.test_blank),
                ("test_comment", actual.test_comment),
                ("test_code", actual.test_code),
                ("unsafe_sites", actual.unsafe_sites),
                ("test_unsafe_sites", actual.test_unsafe_sites),
                ("unsafe_code", actual.unsafe_code),
                ("test_unsafe_code", actual.test_unsafe_code),
                ("copy_sites", actual.copy_sites),
                ("test_copy_sites", actual.test_copy_sites),
                ("mut_sites", actual.mut_sites),
                ("test_mut_sites", actual.test_mut_sites),
            ] {
                assert_eq!(
                    got as u64,
                    expected[field].as_u64().unwrap(),
                    "{name}: {field}"
                );
            }
        }
    }
}

pub fn language(path: &Path, all: bool) -> Option<&'static str> {
    let ext = path.extension()?.to_str()?;
    match ext {
        "rs" => Some("Rust"),
        "c" if all => Some("C"),
        "h" if all => Some("C/C++ Header"),
        "s" | "S" if all => Some("Assembly"),
        "ld" if all => Some("Linker Script"),
        "toml" if all => Some("TOML"),
        "py" if all => Some("Python"),
        "sh" if all => Some("Shell"),
        "md" if all => Some("Markdown"),
        "json" if all => Some("JSON"),
        _ => None,
    }
}
pub fn scan_other(text: &str, path: &Path) -> Metrics {
    scan_other_world(text, path, true).0
}
pub fn scan_other_world(
    text: &str,
    path: &Path,
    filename_tests: bool,
) -> (Metrics, BTreeSet<usize>) {
    scan_other_spec(text, path, filename_tests, false)
}
pub fn scan_linux(text: &str, path: &Path) -> (Metrics, BTreeSet<usize>) {
    scan_other_spec(text, path, false, true)
}
fn scan_other_spec(
    text: &str,
    path: &Path,
    filename_tests: bool,
    cpp_asm: bool,
) -> (Metrics, BTreeSet<usize>) {
    let lang = language(path, true).unwrap();
    let b = text.as_bytes();
    let n = b.len();
    let lines =
        b.iter().filter(|c| **c == b'\n').count() + usize::from(!b.is_empty() && b[n - 1] != b'\n');
    let mut code = vec![false; lines + 2];
    let mut comment = code.clone();
    let (mut i, mut line) = (0, 1);
    let c_style = matches!(lang, "C" | "C/C++ Header" | "Assembly" | "Linker Script");
    let slash = matches!(lang, "C" | "C/C++ Header" | "Assembly");
    let hash = matches!(lang, "TOML" | "Python" | "Shell") || (lang == "Assembly" && !cpp_asm);
    let semi = lang == "Assembly" && !cpp_asm;
    let chars = matches!(lang, "C" | "C/C++ Header");
    while i < n {
        if b[i] == b'\n' {
            line += 1;
            i += 1;
            continue;
        }
        if b[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b[i] >= 128 {
            if let Some(ch) = text
                .get(i..)
                .and_then(|s| s.chars().next())
                .filter(|ch| ch.is_whitespace())
            {
                i += ch.len_utf8();
                continue;
            }
        }
        if (slash && b[i..].starts_with(b"//")) || (hash && b[i] == b'#') || (semi && b[i] == b';')
        {
            comment[line] = true;
            while i < n && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if c_style && b[i..].starts_with(b"/*") {
            comment[line] = true;
            i += 2;
            while i < n {
                if b[i] == b'\n' {
                    line += 1;
                    comment[line] = true;
                    i += 1;
                } else if b[i..].starts_with(b"*/") {
                    i += 2;
                    break;
                } else {
                    i += 1;
                }
            }
            continue;
        }
        code[line] = true;
        if b[i] == b'"' {
            i += 1;
            while i < n && b[i] != b'"' {
                if b[i] == b'\\' {
                    i += 1;
                }
                if i < n && b[i] == b'\n' {
                    line += 1;
                    code[line] = true;
                }
                i += 1;
            }
            i = (i + 1).min(n);
            continue;
        }
        if chars && b[i] == b'\'' {
            let mut j = i + 1;
            while j < n && b[j] != b'\'' && b[j] != b'\n' {
                j += if b[j] == b'\\' { 2 } else { 1 };
            }
            i = if j < n && b[j] == b'\'' {
                j + 1
            } else {
                j.min(n)
            };
            continue;
        }
        i += 1;
    }
    let whole = filename_tests && test_path(path);
    let mut live = BTreeSet::new();
    let mut out = Metrics {
        whole_file_test: whole,
        ..Metrics::default()
    };
    for line in 1..=lines {
        if code[line] && !whole {
            live.insert(line);
        }
        match (code[line], comment[line], whole) {
            (true, _, false) => out.code += 1,
            (true, _, true) => out.test_code += 1,
            (false, true, false) => out.comment += 1,
            (false, true, true) => out.test_comment += 1,
            (false, false, false) => out.blank += 1,
            (false, false, true) => out.test_blank += 1,
        }
    }
    (out, live)
}
pub fn scan_any(text: &str, path: &Path, kernel_gate: bool) -> Metrics {
    if language(path, true) == Some("Rust") {
        scan(text, path, kernel_gate)
    } else {
        scan_other(text, path)
    }
}
