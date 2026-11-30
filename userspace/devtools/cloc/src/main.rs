mod audit;
mod cfg;
mod external;
mod linux;
mod metrics;
mod report;
mod revision;
use std::collections::HashSet;
use std::env;
use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

#[cfg(test)]
#[derive(Default, Clone, Copy, Debug, PartialEq, Eq)]
struct Count {
    files: usize,
    blank: usize,
    comment: usize,
    code: usize,
}
// The original physical scanner is retained for independent regression tests.
#[cfg(test)]
// The scanner classifies physical lines, giving code precedence over comments.
// It recognises Rust's nested comments, raw strings, character literals and
// lifetimes. It deliberately does not infer production/test or unsafe spans.
fn scan(s: &str) -> Count {
    let b = s.as_bytes();
    let (mut i, mut block, mut string, mut raw) = (0, 0usize, false, None::<usize>);
    let (mut code, mut comment) = (false, false);
    let mut out = Count {
        files: 1,
        ..Count::default()
    };
    while i < b.len() {
        if b[i] == b'\n' {
            if code {
                out.code += 1
            } else if comment {
                out.comment += 1
            } else {
                out.blank += 1
            }
            code = string || raw.is_some();
            comment = block > 0;
            i += 1;
            continue;
        }
        if block > 0 {
            comment = true;
            if b[i..].starts_with(b"/*") {
                block += 1;
                i += 2;
            } else if b[i..].starts_with(b"*/") {
                block -= 1;
                i += 2;
            } else {
                i += 1;
            }
            continue;
        }
        if let Some(hashes) = raw {
            code = true;
            if b[i] == b'"'
                && i + 1 + hashes <= b.len()
                && b[i + 1..i + 1 + hashes].iter().all(|x| *x == b'#')
            {
                i += 1 + hashes;
                raw = None;
            } else {
                i += 1;
            }
            continue;
        }
        if string {
            code = true;
            if b[i] == b'\\' && i + 1 < b.len() && b[i + 1] != b'\n' {
                i += 2;
            } else if b[i] == b'"' {
                string = false;
                i += 1;
            } else {
                i += 1;
            }
            continue;
        }
        if b[i].is_ascii_whitespace() {
            i += 1;
            continue;
        }
        if b[i..].starts_with(b"//") {
            comment = true;
            while i < b.len() && b[i] != b'\n' {
                i += 1;
            }
            continue;
        }
        if b[i..].starts_with(b"/*") {
            comment = true;
            block = 1;
            i += 2;
            continue;
        }
        code = true;
        // Only a token boundary can begin a raw string.
        let boundary = i == 0 || !(b[i - 1].is_ascii_alphanumeric() || b[i - 1] == b'_');
        let start = if boundary && b[i..].starts_with(b"br") {
            Some(i + 2)
        } else if boundary && b[i] == b'r' {
            Some(i + 1)
        } else {
            None
        };
        if let Some(mut j) = start {
            while j < b.len() && b[j] == b'#' {
                j += 1;
            }
            if j < b.len() && b[j] == b'"' {
                raw = Some(j - start.unwrap());
                i = j + 1;
                continue;
            }
        }
        if b[i] == b'"' {
            string = true;
            i += 1;
            continue;
        }
        if b[i] == b'\'' {
            // A lifetime has no closing apostrophe; a char literal does.
            let mut j = i + 1;
            if j < b.len() && b[j] == b'\\' {
                j += 1;
                while j < b.len() && b[j] != b'\'' && b[j] != b'\n' {
                    j += 1;
                }
            } else if j < b.len() {
                // Advance over one UTF-8 scalar, including a non-ASCII char.
                j += 1;
                while j < b.len() && (b[j] & 0xc0) == 0x80 {
                    j += 1;
                }
            }
            if j < b.len() && b[j] == b'\'' {
                i = j + 1;
                continue;
            }
        }
        i += 1;
    }
    if !b.is_empty() && b.last() != Some(&b'\n') {
        if code {
            out.code += 1
        } else if comment {
            out.comment += 1
        } else {
            out.blank += 1
        }
    }
    out
}

fn collect(
    path: &Path,
    files: &mut Vec<PathBuf>,
    seen: &mut HashSet<PathBuf>,
    all: bool,
) -> io::Result<()> {
    let meta = fs::symlink_metadata(path)?;
    if meta.is_symlink() {
        if path.is_file() {
            return collect_file(path, files, seen, all);
        }
        return Ok(());
    }
    if meta.is_file() {
        return collect_file(path, files, seen, all);
    }
    if meta.is_dir() {
        let canonical = fs::canonicalize(path)?;
        collect_dir(path, &canonical, files, seen, all)?;
    }
    Ok(())
}

// Descendant directories are never symlinks, so their canonical path can be
// built from the canonical root. Only symlinked files need another lookup.
fn collect_dir(
    path: &Path,
    canonical: &Path,
    files: &mut Vec<PathBuf>,
    seen: &mut HashSet<PathBuf>,
    all: bool,
) -> io::Result<()> {
    for entry in fs::read_dir(path)? {
        let entry = entry?;
        let name = entry.file_name();
        let display_name = name.to_string_lossy();
        if display_name.starts_with('.')
            || matches!(
                display_name.as_ref(),
                "target" | "__pycache__" | "node_modules"
            )
        {
            continue;
        }
        let kind = entry.file_type()?;
        let child = entry.path();
        if kind.is_symlink() {
            if child.is_file() {
                collect_file(&child, files, seen, all)?;
            }
        } else if kind.is_dir() {
            collect_dir(&child, &canonical.join(&name), files, seen, all)?;
        } else if kind.is_file()
            && metrics::language(&child, all).is_some()
            && seen.insert(canonical.join(&name))
        {
            files.push(child);
        }
    }
    Ok(())
}
fn collect_file(
    path: &Path,
    files: &mut Vec<PathBuf>,
    seen: &mut HashSet<PathBuf>,
    all: bool,
) -> io::Result<()> {
    if metrics::language(path, all).is_some() && seen.insert(fs::canonicalize(path)?) {
        files.push(path.to_owned());
    }
    Ok(())
}

fn run() -> Result<(), String> {
    let mut by_file = false;
    let mut json = false;
    let mut kernel_gate = true;
    let mut all = false;
    let mut top = 15usize;
    let mut self_test = false;
    let mut external = false;
    let mut elf: Option<String> = None;
    let mut elf_package = "akuma".to_string();
    let mut elf_triple = "aarch64-unknown-none".to_string();
    let mut elf_features = String::new();
    let mut elf_default = true;
    let mut audit: Option<Vec<String>> = None;
    let mut linux: Option<Vec<String>> = None;
    let mut rev = None;
    let mut vs = None;
    let mut paths = Vec::new();
    let mut args = env::args()
        .skip(1)
        .flat_map(|arg| {
            if let Some((key, value)) = arg.split_once('=') {
                if matches!(
                    key,
                    "--top"
                        | "--rev"
                        | "--vs"
                        | "--audit"
                        | "--linux"
                        | "--elf"
                        | "--elf-package"
                        | "--elf-triple"
                        | "--elf-features"
                ) {
                    return vec![key.to_owned(), value.to_owned()];
                }
            }
            vec![arg]
        })
        .peekable();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--" => {
                paths.extend(args.map(PathBuf::from));
                break;
            }
            "--help" | "-h" => {
                println!("akuma-cloc [OPTIONS] [PATH ...]\n\nCount source lines and classify production, test and unsafe code.\n\n  --json                     Machine-readable report\n  --by-file                  Include per-file rows\n  --top N                    Show N largest files (default 15; 0 disables)\n  --all-languages            Include C, assembly, shell and other files\n  --no-kernel-test-gate      Count no-tests-gated items as production\n  --rev REV                  Count a git revision\n  --vs REV                   Compare REV with the working tree or --rev\n  --self-test                Run the native scanner self-tests\n  --audit [KERNEL ...]       Audit compiled kernel surfaces\n  --linux SRCTREE OBJTREE... Audit built Linux trees (requires unifdef)\n  --external                 Report linked third-party source\n  --elf PATH                 Compare source with an unstripped ELF\n  --elf-package PACKAGE      Cargo package (default akuma)\n  --elf-triple TRIPLE        Target (default aarch64-unknown-none)\n  --elf-features FEATURES    Features used for the ELF\n  --elf-no-default-features  Disable default features for the ELF\n  -h, --help                 Show this help");
                return Ok(());
            }
            "--by-file" => by_file = true,
            "--self-test" => self_test = true,
            "--external" => external = true,
            "--elf" => elf = Some(args.next().ok_or("--elf needs a path")?),
            "--elf-package" => elf_package = args.next().ok_or("--elf-package needs a value")?,
            "--elf-triple" => elf_triple = args.next().ok_or("--elf-triple needs a value")?,
            "--elf-features" => elf_features = args.next().ok_or("--elf-features needs a value")?,
            "--elf-no-default-features" => elf_default = false,
            "--json" => json = true,
            "--linux" => {
                let mut names = Vec::new();
                while args.peek().is_some_and(|a| !a.starts_with('-')) {
                    names.push(args.next().unwrap());
                }
                linux = Some(names);
            }
            "--audit" => {
                let mut names = Vec::new();
                while args.peek().is_some_and(|a| !a.starts_with('-')) {
                    names.push(args.next().unwrap());
                }
                audit = Some(names);
            }
            "--all-languages" => all = true,
            "--top" => {
                top = args
                    .next()
                    .ok_or("--top needs a number")?
                    .parse()
                    .map_err(|_| "invalid --top value")?
            }
            "--rev" => rev = Some(args.next().ok_or("--rev needs a revision")?),
            "--vs" => vs = Some(args.next().ok_or("--vs needs a revision")?),
            "--no-kernel-test-gate" => kernel_gate = false,
            a if a.starts_with('-') => {
                return Err(format!(
                    "unsupported option {a}; use scripts/cloc_akuma.py for the full report"
                ))
            }
            _ => paths.push(PathBuf::from(arg)),
        }
    }
    if self_test {
        return run_self_test();
    }
    if let Some(names) = linux {
        return linux::run(&names, json, top);
    }
    if let Some(names) = audit {
        return audit::run(&names, json, top);
    }
    if paths.is_empty() {
        paths = ["src", "crates", "taoxichuan/src"]
            .into_iter()
            .map(PathBuf::from)
            .collect();
    }
    let metric_rows = if let Some(rev) = &rev {
        revision::read(rev, &paths, kernel_gate, all)?
    } else {
        let mut files = Vec::new();
        let mut seen = HashSet::new();
        for path in &paths {
            collect(path, &mut files, &mut seen, all)
                .map_err(|e| format!("{}: {e}", path.display()))?;
        }
        files.sort_by(|a, b| a.as_os_str().cmp(b.as_os_str()));
        let next = AtomicUsize::new(0);
        let results = Mutex::new(Vec::with_capacity(files.len()));
        let workers = std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .min(files.len());
        std::thread::scope(|scope| {
            for _ in 0..workers {
                scope.spawn(|| loop {
                    let n = next.fetch_add(1, Ordering::Relaxed);
                    if n >= files.len() {
                        break;
                    }
                    let result = fs::read(&files[n]).map(|bytes| {
                        metrics::scan_any(&String::from_utf8_lossy(&bytes), &files[n], kernel_gate)
                    });
                    results.lock().unwrap().push((n, result));
                });
            }
        });
        let mut results = results.into_inner().unwrap();
        results.sort_by_key(|r| r.0);
        let mut rows = Vec::new();
        for (i, result) in results {
            rows.push((
                files[i].clone(),
                result.map_err(|e| format!("{}: {e}", files[i].display()))?,
            ));
        }
        rows
    };
    if metric_rows.is_empty() {
        return Err("no recognised source files found".into());
    }
    if let Some(oldrev) = vs {
        let old = revision::read(&oldrev, &paths, kernel_gate, all)?;
        if old.is_empty() {
            return Err(format!("no recognised source files at {oldrev}"));
        }
        report::print_delta(
            &old,
            &metric_rows,
            &oldrev,
            rev.as_deref().unwrap_or("working tree"),
        );
    }
    if json {
        let report = report::json_report(&paths, &metric_rows);
        println!(
            "{}",
            serde_json::to_string_pretty(&report).map_err(|e| e.to_string())?
        );
    } else {
        report::print_text(&paths, &metric_rows, by_file, top);
        if external {
            external::print_external(kernel_gate, all);
        }
        if let Some(elf) = elf {
            external::print_elf(
                &elf,
                &elf_package,
                &elf_triple,
                &elf_features,
                elf_default,
                kernel_gate,
                all,
            );
        }
    }

    Ok(())
}
fn run_self_test() -> Result<(), String> {
    let fixtures: serde_json::Value =
        serde_json::from_str(include_str!("self_test_cases.json")).map_err(|e| e.to_string())?;
    let mut failures = 0;
    for kind in ["unsafe", "copy_mut"] {
        for case in fixtures[kind].as_array().unwrap() {
            let name = case[0].as_str().unwrap();
            let source = case[1].as_str().unwrap();
            let m = metrics::scan(source, Path::new("probe.rs"), true);
            let got = if kind == "unsafe" {
                (m.unsafe_sites, m.unsafe_code)
            } else {
                (m.copy_sites, m.mut_sites)
            };
            let expected = (
                case[2].as_u64().unwrap() as usize,
                case[3].as_u64().unwrap() as usize,
            );
            let ok = got == expected;
            println!("  {} {name}", if ok { "ok  " } else { "FAIL" });
            if !ok {
                eprintln!("       expected {expected:?}, got {got:?}");
                failures += 1;
            }
        }
    }
    let arch_cases = [
        (
            "#[cfg(target_arch = \"x86_64\")]\nfn f() {}\n",
            vec!["x86_64"],
        ),
        (
            "#[cfg(all(target_arch = \"aarch64\", feature = \"x\"))]\nfn f() {}\n",
            vec!["aarch64"],
        ),
        (
            "#[cfg(any(target_arch = \"x86_64\",target_arch = \"aarch64\"))]\nfn f() {}\n",
            vec!["aarch64", "x86_64"],
        ),
        ("//! target_arch = \"x86_64\"\nfn f() {}\n", vec![]),
        ("fn f() { p(\"target_arch = \\\"x86_64\\\"\"); }\n", vec![]),
    ];
    for (source, want) in arch_cases {
        let m = metrics::scan(source, Path::new("probe.rs"), true);
        let expected = want.into_iter().map(str::to_owned).collect();
        let ok = m.arches == expected;
        println!("  {} arch extraction", if ok { "ok  " } else { "FAIL" });
        if !ok {
            failures += 1;
        }
    }
    let prose = metrics::scan_other("# unsafe\n\nthe `unsafe` keyword\n", Path::new("r.md"));
    if prose.unsafe_sites != 0 {
        failures += 1;
        println!("  FAIL prose unsafe counted as a site");
    } else {
        println!("  ok   prose unsafe is not a site");
    }
    let mut paths = Vec::new();
    let mut seen = HashSet::new();
    for root in ["src", "crates"] {
        if Path::new(root).is_dir() {
            collect(Path::new(root), &mut paths, &mut seen, false).map_err(|e| e.to_string())?;
        }
    }
    let mut bad_lines = Vec::new();
    let mut bad_whole = Vec::new();
    let mut bad_upper = Vec::new();
    let mut components = std::collections::BTreeMap::<String, (bool, bool, usize, usize)>::new();
    for path in paths {
        let bytes = fs::read(&path).map_err(|e| e.to_string())?;
        let text = String::from_utf8_lossy(&bytes);
        let m = metrics::scan(&text, &path, true);
        if m.unsafe_code > m.code || m.test_unsafe_code > m.test_code {
            bad_lines.push(path.clone());
        }
        if m.whole_file_test && (m.code > 0 || m.unsafe_sites > 0) {
            bad_whole.push(path.clone());
        }
        if m.unsafe_sites + m.test_unsafe_sites > text.matches("unsafe").count() {
            bad_upper.push(path.clone());
        }
        if path.starts_with("crates") {
            let comp = path
                .components()
                .take(2)
                .collect::<PathBuf>()
                .to_string_lossy()
                .into_owned();
            let c = components.entry(comp).or_default();
            c.0 |= m.forbids_unsafe;
            c.1 |= m.forbid_production_only;
            c.2 += m.unsafe_sites;
            c.3 += m.test_unsafe_sites;
        }
    }
    for (label, bad) in [
        ("unsafe lines <= code lines", bad_lines),
        ("whole-file tests charge nothing to production", bad_whole),
        ("sites stay under substring upper bound", bad_upper),
    ] {
        let ok = bad.is_empty();
        println!("  {} {label}", if ok { "ok  " } else { "FAIL" });
        if !ok {
            eprintln!("       {bad:?}");
            failures += 1;
        }
    }
    if Path::new("src/syscall").is_dir() {
        let mut a = Vec::new();
        let mut seen = HashSet::new();
        collect(Path::new("src"), &mut a, &mut seen, false).map_err(|e| e.to_string())?;
        let count = a.len();
        collect(Path::new("src/syscall"), &mut a, &mut seen, false).map_err(|e| e.to_string())?;
        collect(Path::new("src"), &mut a, &mut seen, false).map_err(|e| e.to_string())?;
        if a.len() != count {
            failures += 1;
            println!("  FAIL overlapping roots double-count");
        } else {
            println!("  ok   overlapping roots deduplicate ({count} files)");
        }
    }
    if Path::new("crates").is_dir() {
        let mut missing = Vec::new();
        for entry in fs::read_dir("crates").map_err(|e| e.to_string())?.flatten() {
            if entry.path().join("Cargo.toml").is_file() {
                let key = format!("crates/{}", entry.file_name().to_string_lossy());
                if !components.contains_key(&key) {
                    missing.push(key);
                }
            }
        }
        if missing.is_empty() {
            println!("  ok   every crate under crates/ is reported");
        } else {
            failures += 1;
            eprintln!("  FAIL crates absent from report: {missing:?}");
        }
    }
    let contradictions: Vec<_> = components
        .iter()
        .filter(|(_, c)| c.0 && (c.2 > 0 || (c.3 > 0 && !c.1)))
        .map(|(k, _)| k)
        .collect();
    if contradictions.is_empty() {
        println!("  ok   every forbidding crate reports zero unsafe sites");
    } else {
        eprintln!("  FAIL forbidding crates report unsafe sites: {contradictions:?}");
        failures += 1;
    }
    println!(
        "\nself-test: {}",
        if failures == 0 {
            "PASS".to_owned()
        } else {
            format!("{failures} FAILURE(S)")
        }
    );
    if failures == 0 {
        Ok(())
    } else {
        Err(format!("{failures} self-tests failed"))
    }
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("akuma-cloc: {e}");
            ExitCode::FAILURE
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn physical_lines() {
        assert_eq!(
            scan("// comment\n\nlet x = 1; // both\n/* a\n /* nested */\n end */\n"),
            Count {
                files: 1,
                code: 1,
                comment: 4,
                blank: 1
            }
        );
    }
    #[test]
    fn strings_and_lifetimes() {
        let s = "let s = r##\"// not a comment\n/* still a string */\"##;\nlet c = '\"'; // comment\nfn f<'a>(x: &'a str) {}\n";
        assert_eq!(
            scan(s),
            Count {
                files: 1,
                code: 4,
                comment: 0,
                blank: 0
            }
        );
    }
    #[test]
    fn endings() {
        assert_eq!(
            scan(""),
            Count {
                files: 1,
                ..Count::default()
            }
        );
        assert_eq!(
            scan("// x"),
            Count {
                files: 1,
                comment: 1,
                ..Count::default()
            }
        );
        assert_eq!(
            scan("\n"),
            Count {
                files: 1,
                blank: 1,
                ..Count::default()
            }
        );
    }
    #[test]
    fn multiline_contents_and_line_endings() {
        assert_eq!(
            scan("/* comment\n\n*/\r\nlet x = 1;\r\n"),
            Count {
                files: 1,
                comment: 3,
                code: 1,
                blank: 0
            }
        );
        assert_eq!(
            scan("let x = r#\"a\n\n// text\"#;\n"),
            Count {
                files: 1,
                comment: 0,
                code: 3,
                blank: 0
            }
        );
    }
    #[test]
    fn escaped_quotes_and_unicode_characters() {
        assert_eq!(
            scan("let a = '\"'; let b = 'λ'; // x\nlet s = \"a\\\"//b\";\n"),
            Count {
                files: 1,
                code: 2,
                comment: 0,
                blank: 0
            }
        );
    }
}
