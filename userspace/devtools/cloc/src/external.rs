use crate::{collect, metrics};
use regex::Regex;
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Clone, Debug)]
struct Package {
    name: String,
    version: String,
    path: Option<PathBuf>,
}
fn tree(pkg: &str, triple: &str, features: &str, default: bool) -> Option<Vec<Package>> {
    let mut cmd = Command::new("cargo");
    cmd.args([
        "tree",
        "-p",
        pkg,
        "--target",
        triple,
        "-e",
        "normal,no-proc-macro",
        "--prefix",
        "none",
        "--offline",
    ]);
    if !default {
        cmd.arg("--no-default-features");
    }
    if !features.is_empty() {
        cmd.args(["--features", features]);
    }
    let out = cmd.output().ok()?;
    if !out.status.success() {
        return None;
    }
    let re = Regex::new(r"^(\S+) v(\S+)(?: \(([^)]*)\))?").unwrap();
    let mut packages = BTreeMap::new();
    for line in String::from_utf8_lossy(&out.stdout).lines() {
        if let Some(c) = re.captures(line.trim()) {
            let name = c[1].to_string();
            let version = c[2].to_string();
            let path = c
                .get(3)
                .map(|m| m.as_str())
                .filter(|s| s.starts_with('/'))
                .map(PathBuf::from);
            packages.insert(
                (name.clone(), version.clone(), path.clone()),
                Package {
                    name,
                    version,
                    path,
                },
            );
        }
    }
    Some(packages.into_values().collect())
}
fn counts(src: &Path, kernel_gate: bool, all: bool) -> (usize, usize, usize, usize) {
    let mut files = Vec::new();
    if collect(src, &mut files, &mut HashSet::new(), all).is_err() {
        return (0, 0, 0, 0);
    }
    let (mut code, mut test, mut uns) = (0, 0, 0);
    for f in &files {
        if let Ok(bytes) = fs::read(f) {
            let m = metrics::scan_any(&String::from_utf8_lossy(&bytes), f, kernel_gate);
            code += m.code;
            test += m.test_code;
            uns += m.unsafe_sites;
        }
    }
    (files.len(), code, test, uns)
}
pub fn print_external(kernel_gate: bool, all: bool) {
    let rule = "-".repeat(78);
    println!("\n{rule}\nExternal libraries linked (normal deps, proc-macros excluded; crate src/ counted whole)\n{rule}");
    for (kernel, manifest, pkg, triple) in [
        ("aarch64", "Cargo.toml", "akuma", "aarch64-unknown-none"),
        ("amd64", "Cargo.toml", "akuma", "x86_64-unknown-none"),
        (
            "taoxichuan",
            "taoxichuan/Cargo.toml",
            "taoxichuan",
            "x86_64-unknown-none",
        ),
        ("wasm", "Cargo.toml", "akuma-kernel-wasm", "wasm64-unknown-unknown"),
    ] {
        if !Path::new(manifest).exists() {
            continue;
        }
        let Some(deps) = tree(pkg, triple, "", true) else {
            println!("{kernel}: cargo metadata unavailable (offline registry missing?)");
            continue;
        };
        let meta = Command::new("cargo")
            .args([
                "metadata",
                "--format-version",
                "1",
                "--offline",
                "--filter-platform",
                triple,
            ])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok());
        let Some(meta) = meta else {
            println!("{kernel}: cargo metadata unavailable (offline registry missing?)");
            continue;
        };
        let mut places = BTreeMap::new();
        for p in meta["packages"].as_array().into_iter().flatten() {
            if !p["source"].is_null() {
                if let (Some(n), Some(v), Some(m)) = (
                    p["name"].as_str(),
                    p["version"].as_str(),
                    p["manifest_path"].as_str(),
                ) {
                    if let Some(parent) = Path::new(m).parent() {
                        places.insert((n.to_string(), v.to_string()), parent.join("src"));
                    }
                }
            }
        }
        let mut rows = Vec::new();
        let mut sum = (0, 0, 0, 0);
        for p in deps.into_iter().filter(|p| p.path.is_none()) {
            if let Some(src) = places
                .get(&(p.name.clone(), p.version.clone()))
                .filter(|p| p.is_dir())
            {
                let c = counts(src, kernel_gate, all);
                sum.0 += c.0;
                sum.1 += c.1;
                sum.2 += c.2;
                sum.3 += c.3;
                rows.push((format!("{} {}", p.name, p.version), c));
            }
        }
        rows.sort_by_key(|(_, c)| std::cmp::Reverse(c.1));
        println!(
            "{kernel} ({triple}): {} crates\n  {:<30}{:>8}{:>11}{:>11}{:>8}",
            rows.len(),
            "crate",
            "files",
            "prod code",
            "test code",
            "unsafe"
        );
        for (name, c) in rows {
            println!("  {name:<30}{:>8}{:>11}{:>11}{:>8}", c.0, c.1, c.2, c.3);
        }
        println!(
            "  {:<30}{:>8}{:>11}{:>11}{:>8}\n{rule}",
            "TOTAL", sum.0, sum.1, sum.2, sum.3
        );
    }
}
fn registry_source(name: &str, version: &str) -> Option<PathBuf> {
    let root = PathBuf::from(std::env::var_os("CARGO_HOME").or_else(|| {
        std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".cargo").into_os_string())
    })?)
    .join("registry/src");
    for e in fs::read_dir(root).ok()?.flatten() {
        let p = e.path().join(format!("{name}-{version}/src"));
        if p.is_dir() {
            return Some(p);
        }
    }
    None
}
pub fn print_elf(
    elf: &str,
    pkg: &str,
    triple: &str,
    features: &str,
    default: bool,
    kernel_gate: bool,
    all: bool,
) {
    let result = Command::new("rust-nm")
        .args(["-S", "--demangle", "--defined-only", elf])
        .output();
    let tree = tree(pkg, triple, features, default);
    let (Ok(nm), Some(tree)) = (result, tree) else {
        println!("--elf: need `rust-nm` and `cargo tree` ({elf})");
        return;
    };
    if !nm.status.success() {
        println!("--elf: need `rust-nm` and `cargo tree` ({elf})");
        return;
    }
    let ident = Regex::new(r"^([A-Za-z_][A-Za-z0-9_]*)::").unwrap();
    let nm_line = Regex::new(r"^\s*\S+\s+([0-9a-fA-F]+)\s+\S+\s+(.+)$").unwrap();
    let mut sizes = BTreeMap::<String, u64>::new();
    for line in String::from_utf8_lossy(&nm.stdout).lines() {
        let Some(captures) = nm_line.captures(line) else {
            continue;
        };
        let Ok(bytes) = u64::from_str_radix(&captures[1], 16) else {
            continue;
        };
        let name = captures.get(2).unwrap().as_str();
        let name = name.trim_start_matches(|c: char| "<&*[]()".contains(c) || c.is_whitespace());
        let name = ["mut ", "dyn ", "const "]
            .iter()
            .find_map(|x| name.strip_prefix(x))
            .unwrap_or(name);
        let key = ident
            .captures(name)
            .map_or("(unattributed)", |c| c.get(1).unwrap().as_str())
            .to_string();
        *sizes.entry(key).or_default() += bytes;
    }
    let root = std::env::current_dir().unwrap_or_default();
    let mut rows = Vec::new();
    let mut totals: BTreeMap<&str, (usize, u64, usize, usize)> = BTreeMap::new();
    for p in tree {
        if p.path
            .as_ref()
            .is_some_and(|x| *x == root || *x == root.join(pkg))
        {
            continue;
        }
        let kind = if p.path.is_some() { "ws" } else { "ext" };
        let src = p
            .path
            .as_ref()
            .map(|p| p.join("src"))
            .or_else(|| registry_source(&p.name, &p.version));
        let lines = src
            .filter(|p| p.is_dir())
            .map_or(0, |s| counts(&s, kernel_gate, all).1);
        let bytes = *sizes.get(&p.name.replace('-', "_")).unwrap_or(&0);
        let t = totals.entry(kind).or_default();
        t.0 += lines;
        t.1 += bytes;
        t.2 += 1;
        t.3 += usize::from(bytes > 0);
        rows.push((p.name, kind, lines, bytes));
    }
    rows.sort_by_key(|r| (std::cmp::Reverse(r.3), std::cmp::Reverse(r.2)));
    let rule = "-".repeat(78);
    println!("\n{rule}\nImage check: {elf}\n  graph = cargo tree -p {pkg} --target {triple}{}{}\n{rule}\n{:<30}{:>6}{:>12}{:>13}",if default {""}else{" --no-default-features"},if features.is_empty(){String::new()}else{format!(" --features {features}")},"crate","kind","prod lines","image bytes");
    for (name, kind, lines, bytes) in rows {
        println!(
            "{name:<30}{kind:>6}{lines:>12}{bytes:>13}{}",
            if bytes == 0 { "   <- 0 B in image" } else { "" }
        );
    }
    println!("{rule}");
    for (label, key) in [("workspace crates", "ws"), ("external crates", "ext")] {
        let (l, b, n, nb) = totals.get(key).copied().unwrap_or_default();
        println!("{label:<22}{n:>4} in graph, {nb:>3} with bytes in image; {l:>7} lines counted, {b:>8} B in image");
    }
    println!(
        "{:<22}core+alloc {} B, unattributed {} B\n{rule}",
        "rest of image",
        sizes.get("core").unwrap_or(&0) + sizes.get("alloc").unwrap_or(&0),
        sizes.get("(unattributed)").unwrap_or(&0)
    );
}
