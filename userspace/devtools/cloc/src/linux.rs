use crate::metrics;
use regex::Regex;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

fn files(root: &Path, filter: impl Fn(&str) -> bool) -> Vec<PathBuf> {
    fn visit(dir: &Path, f: &impl Fn(&str) -> bool, out: &mut Vec<PathBuf>) {
        if let Ok(read) = fs::read_dir(dir) {
            for e in read.flatten() {
                let p = e.path();
                let name = e.file_name();
                let s = name.to_string_lossy();
                if s == ".git" {
                    continue;
                }
                if e.file_type().is_ok_and(|t| t.is_dir()) {
                    visit(&p, f, out)
                } else if f(&s) {
                    out.push(p)
                }
            }
        }
    }
    let mut out = Vec::new();
    visit(root, &filter, &mut out);
    out.sort();
    out
}
type Lines = BTreeMap<PathBuf, BTreeSet<usize>>;
fn audit(
    src: &Path,
    obj: &Path,
) -> Result<(BTreeMap<(String, String), [usize; 3]>, Lines), String> {
    let source = Regex::new(r"(?m)^(?:source|deps)_\S+\s*:=\s*((?:.*\\\n)*.*)$").unwrap();
    let kconfig = Regex::new(r"(?m)^\s*(?:menu)?config\s+([A-Za-z0-9_]+)").unwrap();
    let enabled =
        Regex::new(r"\b(?:IS_ENABLED|IS_BUILTIN|IS_REACHABLE)\s*\(\s*(CONFIG_[A-Za-z0-9_]+)\s*\)")
            .unwrap();
    let directive = Regex::new(r"^\s*#\s*(?:if|ifdef|ifndef|elif)\b").unwrap();
    let symbol = Regex::new(r"\bCONFIG_[A-Za-z0-9_]+").unwrap();
    let simple = Regex::new(r"(?m)^\s*#\s*(?:if|elif)\s+[01]\b").unwrap();
    let mut image = BTreeSet::new();
    let mut host = BTreeSet::new();
    for cmd in files(obj, |s| s.starts_with('.') && s.ends_with(".cmd")) {
        let Ok(txt) = fs::read_to_string(&cmd) else {
            continue;
        };
        if !txt.contains("source_") {
            continue;
        }
        let rel = cmd.strip_prefix(obj).unwrap_or(&cmd).to_string_lossy();
        let rel = rel.replace("/.", "/");
        let bucket = if [
            "scripts/",
            "tools/",
            "arch/x86/tools/",
            "arch/arm64/tools/",
            "usr/",
        ]
        .iter()
        .any(|p| rel.starts_with(p) || rel.starts_with(&format!(".{p}")))
        {
            &mut host
        } else {
            &mut image
        };
        for cap in source.captures_iter(&txt) {
            let part = cap[1].replace("\\\n", " ");
            for item in part.split_whitespace() {
                if item.starts_with("$(") || item.ends_with(')') {
                    continue;
                }
                let p = Path::new(item);
                let first = if p.is_absolute() {
                    p.to_owned()
                } else {
                    obj.join(p)
                };
                let path = if !p.is_absolute() && !first.exists() {
                    src.join(p)
                } else {
                    first
                };
                if path.is_file()
                    && path
                        .extension()
                        .is_some_and(|e| e == "c" || e == "h" || e == "S")
                {
                    if let Ok(full) = fs::canonicalize(path) {
                        if full.starts_with(src) || full.starts_with(obj) {
                            bucket.insert(full);
                        }
                    }
                }
            }
        }
    }
    for path in &image {
        host.remove(path);
    }
    let autoconf =
        fs::read_to_string(obj.join("include/generated/autoconf.h")).map_err(|e| e.to_string())?;
    let mut defined = BTreeMap::new();
    for line in autoconf.lines() {
        let mut t = line.split_whitespace();
        if t.next() == Some("#define") {
            if let Some(k) = t.next().filter(|k| k.starts_with("CONFIG_")) {
                let value = t.collect::<Vec<_>>().join(" ");
                if !value.is_empty() {
                    defined.insert(k.to_string(), value);
                }
            }
        }
    }
    let mut all = BTreeSet::new();
    for p in files(src, |s| s.starts_with("Kconfig")) {
        if let Ok(text) = fs::read_to_string(p) {
            for c in kconfig.captures_iter(&text) {
                all.insert(format!("CONFIG_{}", &c[1]));
            }
        }
    }
    let mut undefined = BTreeSet::new();
    for s in all {
        if !defined.contains_key(&s) {
            undefined.insert(s.clone());
            undefined.insert(format!("{s}_MODULE"));
        }
    }
    let jobs: Vec<_> = [("image", image), ("build-time", host)]
        .into_iter()
        .flat_map(|(bucket, paths)| paths.into_iter().map(move |path| (bucket, path)))
        .collect();
    let next = std::sync::atomic::AtomicUsize::new(0);
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(jobs.len());
    let mut completed = std::thread::scope(|scope| {
        let mut handles = Vec::new();
        for _ in 0..workers {
            let jobs = &jobs;
            let next = &next;
            let defined = &defined;
            let undefined = &undefined;
            let enabled = &enabled;
            let directive = &directive;
            let symbol = &symbol;
            let simple = &simple;
            handles.push(scope.spawn(move || {
                let mut completed = Vec::new();
                loop {
                    let index = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                    let Some((bucket, path)) = jobs.get(index) else {
                        break;
                    };
                    let bucket = *bucket;
                    let value = (|| -> Result<_, String> {
                        let text =
                            String::from_utf8_lossy(&fs::read(&path).map_err(|e| e.to_string())?)
                                .into_owned();
                        let (whole, whole_lines) = metrics::scan_linux(&text, &path);
                        let mut lines = None;
                        let mut live = whole.code;
                        if bucket == "image" {
                            // Most files have no IS_* predicate to rewrite.
                            let pre = if ["IS_ENABLED", "IS_BUILTIN", "IS_REACHABLE"]
                                .iter()
                                .any(|name| text.contains(name))
                            {
                                std::borrow::Cow::Owned(
                                    text.split('\n')
                                        .map(|l| {
                                            if l.trim_start().starts_with('#') {
                                                enabled.replace_all(l, "defined($1)").into_owned()
                                            } else {
                                                l.into()
                                            }
                                        })
                                        .collect::<Vec<_>>()
                                        .join("\n"),
                                )
                            } else {
                                std::borrow::Cow::Borrowed(text.as_str())
                            };
                            let mut syms = BTreeSet::new();
                            for line in pre.lines().filter(|s| directive.is_match(s)) {
                                for m in symbol.find_iter(line) {
                                    syms.insert(m.as_str().to_string());
                                }
                            }
                            let mut args = Vec::new();
                            for s in &syms {
                                if let Some(v) = defined.get(s) {
                                    args.push(format!("-D{s}={v}"));
                                }
                            }
                            for s in &syms {
                                if undefined.contains(s) {
                                    args.push(format!("-U{s}"));
                                }
                            }
                            let mut live_text = None;
                            if !args.is_empty() || simple.is_match(&pre) {
                                let mut child = Command::new("unifdef")
                                    .args(["-b", "-k"])
                                    .args(args)
                                    .stdin(Stdio::piped())
                                    .stdout(Stdio::piped())
                                    .stderr(Stdio::piped())
                                    .spawn()
                                    .map_err(|e| format!("unifdef: {e}"))?;
                                let mut input = child.stdin.take().unwrap();
                                let pre = pre.into_owned();
                                let writer =
                                    std::thread::spawn(move || input.write_all(pre.as_bytes()));
                                let output = child.wait_with_output().map_err(|e| e.to_string())?;
                                let _ = writer.join();
                                if matches!(output.status.code(), Some(0 | 1)) {
                                    live_text =
                                        Some(String::from_utf8_lossy(&output.stdout).into_owned());
                                }
                            }
                            lines = Some(if let Some(live_text) = live_text {
                                let (m, set) = metrics::scan_linux(&live_text, &path);
                                live = m.code;
                                set
                            } else {
                                whole_lines
                            });
                        }
                        let area = if bucket == "build-time" {
                            "build-time".into()
                        } else if path.starts_with(obj) && !path.starts_with(src) {
                            "(generated)".into()
                        } else {
                            let rel = path.strip_prefix(src).unwrap_or(path);
                            let parts: Vec<_> = rel.components().collect();
                            if parts.len() > 2
                                && ["arch", "drivers", "include", "fs", "net"]
                                    .iter()
                                    .any(|x| parts[0].as_os_str() == *x)
                            {
                                parts[..2]
                                    .iter()
                                    .collect::<PathBuf>()
                                    .to_string_lossy()
                                    .into_owned()
                            } else {
                                parts
                                    .first()
                                    .map(|p| p.as_os_str().to_string_lossy().into_owned())
                                    .unwrap_or_default()
                            }
                        };
                        Ok((bucket.to_owned(), area, whole.code, live, lines))
                    })();
                    completed.push((index, value));
                }
                completed
            }));
        }
        handles
            .into_iter()
            .flat_map(|h| h.join().unwrap())
            .collect::<Vec<_>>()
    });
    completed.sort_by_key(|(index, _)| *index);
    let mut rows: BTreeMap<(String, String), [usize; 3]> = BTreeMap::new();
    let mut result = Lines::new();
    for (index, value) in completed {
        let (bucket, area, whole, live, lines) = value?;
        if let Some(lines) = lines {
            result.insert(jobs[index].1.clone(), lines);
        }
        let row = rows.entry((bucket, area)).or_default();
        row[0] += 1;
        row[1] += whole;
        row[2] += live;
    }
    Ok((rows, result))
}
pub fn run(paths: &[String], json_output: bool, top: usize) -> Result<(), String> {
    if paths.len() < 2 {
        return Err("--linux needs SRCTREE and at least one OBJTREE".into());
    }
    let src = fs::canonicalize(&paths[0]).map_err(|e| e.to_string())?;
    let mut maps = Vec::new();
    for obj_name in &paths[1..] {
        let obj = fs::canonicalize(obj_name).map_err(|e| e.to_string())?;
        let (rows, lines) = audit(&src, &obj)?;
        if json_output {
            let data:Vec<_>=rows.iter().map(|((b,a),v)|json!({"bucket":b,"area":a,"files":v[0],"whole_code":v[1],"code":v[2]})).collect();
            println!("{}", serde_json::to_string_pretty(&data).unwrap());
        } else {
            println!(
                "Linux audit surface: {obj_name}\n  {:<34}{:>8}{:>12}{:>12}",
                "", "files", "whole", "audit"
            );
            let mut entries: Vec<_> = rows.iter().filter(|((b, _), _)| b == "image").collect();
            entries.sort_by_key(|(_, v)| std::cmp::Reverse(v[2]));
            for ((_, a), v) in entries.iter().take(if top == 0 { usize::MAX } else { top }) {
                println!("  {a:<34}{:>8}{:>12}{:>12}", v[0], v[1], v[2]);
            }
            let mut sum = [0; 3];
            for (_, v) in &entries {
                for i in 0..3 {
                    sum[i] += v[i];
                }
            }
            println!(
                "  {:<34}{:>8}{:>12}{:>12}",
                "RUNTIME IMAGE (vmlinux)", sum[0], sum[1], sum[2]
            );
            if let Some(v) = rows.get(&("build-time".into(), "build-time".into())) {
                println!(
                    "  {:<34}{:>8}{:>12}{:>12}",
                    "build-time (host programs)", v[0], v[1], v[2]
                );
            }
        }
        maps.push((obj_name, lines));
    }
    if !json_output && maps.len() > 1 {
        for i in 0..maps.len() {
            for j in i + 1..maps.len() {
                let a = &maps[i].1;
                let b = &maps[j].1;
                let paths: BTreeSet<_> = a.keys().chain(b.keys()).collect();
                let (mut union, mut shared) = (0, 0);
                for p in paths {
                    let empty = BTreeSet::new();
                    let x = a.get(p).unwrap_or(&empty);
                    let y = b.get(p).unwrap_or(&empty);
                    union += x.union(y).count();
                    shared += x.intersection(y).count();
                }
                println!(
                    "{} + {}: union {union}, shared {shared}",
                    maps[i].0, maps[j].0
                );
            }
        }
    }
    Ok(())
}
