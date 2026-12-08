use crate::{cfg::World, metrics};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

type LineMap = BTreeMap<PathBuf, (String, BTreeSet<usize>, BTreeSet<usize>)>;
struct ResultSet {
    manifest: &'static str,
    pkg: &'static str,
    triple: &'static str,
    features: &'static str,
    rows: Vec<Value>,
    lines: LineMap,
}
fn cfg_atom(s: &str) -> (String, Option<String>) {
    if let Some((k, v)) = s.split_once('=') {
        (k.trim().into(), Some(v.trim().trim_matches('"').into()))
    } else {
        (s.trim().into(), None)
    }
}
fn target_cfg(triple: Option<&str>) -> Result<World, String> {
    let mut cmd = Command::new("rustc");
    cmd.args(["--print", "cfg", "-C", "debug-assertions=off"]);
    if let Some(t) = triple {
        cmd.args(["--target", t]);
        if let Ok(text) = fs::read_to_string(".cargo/config.toml") {
            if let Ok(config) = text.parse::<toml::Value>() {
                if let Some(flags) = config
                    .get("target")
                    .and_then(|v| v.get(t))
                    .and_then(|v| v.get("rustflags"))
                    .and_then(|v| v.as_array())
                {
                    for flag in flags.iter().filter_map(|v| v.as_str()) {
                        cmd.arg(flag);
                    }
                }
            }
        }
        cmd.args(["-C", "panic=abort"]);
    }
    let out = cmd.output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(String::from_utf8_lossy(&out.stderr).into_owned());
    }
    Ok(String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter(|s| !s.trim().is_empty())
        .map(cfg_atom)
        .collect())
}
fn dependencies(path: &Path) -> Vec<PathBuf> {
    let Ok(text) = fs::read_to_string(path) else {
        return Vec::new();
    };
    let first = text.replace("\\\n", " ");
    let line = first.lines().next().unwrap_or("");
    let deps = line.split_once(": ").map_or("", |(_, d)| d);
    deps.replace("\\ ", "\0")
        .split_whitespace()
        .map(|s| PathBuf::from(s.replace('\0', " ")))
        .collect()
}
/// The wasm64 kernel is two crates: the kernel itself (`-core`, target-neutral) and its machine (`akuma-kernel-wasm`,
/// kwemu and the JavaScript host). Both count as "kernel".
const WASM_KERNEL_DIRS: &[&str] = &["crates/akuma-kernel-wasm", "crates/akuma-kernel-wasm-core"];

fn kernel(name: &str) -> Result<ResultSet, String> {
    // (manifest, package, triple, features, extra cargo flags, directories whose crates are the kernel; empty: the
    // manifest's own)
    let (manifest, pkg, triple, features, extra, kernel_dirs): (_, _, _, _, &[&str], &[&str]) = match name {
        "taoxichuan-amd64" => ("taoxichuan/Cargo.toml", "taoxichuan", "x86_64-unknown-none", "no-tests", &[], &[]),
        "taoxichuan-aarch64" => ("taoxichuan/Cargo.toml", "taoxichuan", "aarch64-unknown-none", "no-tests", &[], &[]),
        "akuma-amd64" => ("Cargo.toml", "akuma", "x86_64-unknown-none", "no-tests", &[], &[]),
        "akuma-aarch64" => ("Cargo.toml", "akuma", "aarch64-unknown-none", "no-tests", &[], &[]),
        // Denver: the KVM/SVM JVM gate kernel; amd64-only, default features.
        "denver-amd64" => ("denver/Cargo.toml", "denver", "x86_64-unknown-none", "", &[], &[]),
        // As unkernel's poc/akuma/build.sh builds it; its tests are host-only (`tests/`), so there is no gate feature.
        "akuma-wasm" => (
            "Cargo.toml",
            "akuma-kernel-wasm",
            "wasm64-unknown-unknown",
            "",
            &["-Zbuild-std=core,alloc"],
            WASM_KERNEL_DIRS,
        ),
        _ => return Err(format!("unknown kernel {name}")),
    };
    let mut args = vec![
        "check",
        "--release",
        "--manifest-path",
        manifest,
        "-p",
        pkg,
        "--target",
        triple,
        "--message-format=json",
    ];
    if !features.is_empty() {
        args.extend(["--features", features]);
    }
    args.extend(extra);
    let out = Command::new("cargo")
        .args(&args)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let tail = stderr
            .lines()
            .rev()
            .take(12)
            .collect::<Vec<_>>()
            .into_iter()
            .rev()
            .collect::<Vec<_>>()
            .join("\n");
        return Err(format!("`cargo {}` failed:\n{tail}", args.join(" ")));
    }
    let msgs: Vec<Value> = String::from_utf8_lossy(&out.stdout)
        .lines()
        .filter_map(|s| serde_json::from_str(s).ok())
        .collect();
    let mut buildcfg: BTreeMap<String, World> = BTreeMap::new();
    for msg in &msgs {
        if msg["reason"] == "build-script-executed" {
            let id = msg["package_id"].as_str().unwrap_or_default();
            let vals = msg["cfgs"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(|v| v.as_str())
                .map(cfg_atom)
                .collect();
            buildcfg.insert(id.into(), vals);
        }
    }
    let hostcfg = target_cfg(None)?;
    let targetcfg = target_cfg(Some(triple))?;
    let root = std::env::current_dir().map_err(|e| e.to_string())?;
    let kernel_dirs: Vec<PathBuf> = if kernel_dirs.is_empty() {
        vec![fs::canonicalize(Path::new(manifest).parent().unwrap_or(Path::new("."))).unwrap_or(root.clone())]
    } else {
        kernel_dirs.iter().filter_map(|d| fs::canonicalize(d).ok()).collect()
    };
    let mut rows = Vec::new();
    let mut lines = LineMap::new();
    let mut seen = HashSet::new();
    for msg in msgs.iter().filter(|v| v["reason"] == "compiler-artifact") {
        let Some(first) = msg["filenames"]
            .as_array()
            .and_then(|a| a.first())
            .and_then(|v| v.as_str())
        else {
            continue;
        };
        let kinds = msg["target"]["kind"]
            .as_array()
            .cloned()
            .unwrap_or_default();
        let host = !first.contains(&format!("/{triple}/"))
            || kinds
                .iter()
                .any(|k| k == "proc-macro" || k == "custom-build");
        let mut world = if host {
            hostcfg.clone()
        } else {
            targetcfg.clone()
        };
        if msg["profile"]["debug_assertions"] == true {
            world.insert(("debug_assertions".into(), None));
        }
        for feature in msg["features"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|v| v.as_str())
        {
            world.insert(("feature".into(), Some(feature.into())));
        }
        let pid = msg["package_id"].as_str().unwrap_or_default();
        if let Some(cfg) = buildcfg.get(pid) {
            world.extend(cfg.iter().cloned());
        }
        let target = msg["target"]["name"].as_str().unwrap_or_default();
        let manifest_path = Path::new(msg["manifest_path"].as_str().unwrap_or(""));
        // `-Zbuild-std` compiles core/alloc/compiler_builtins from the toolchain's rust-src; the other kernels link
        // the same crates precompiled and do not count them, so neither does this.
        if manifest_path.to_string_lossy().contains("/lib/rustlib/src/") {
            continue;
        }
        let parent = manifest_path
            .parent()
            .and_then(|p| fs::canonicalize(p).ok());
        let origin = if host {
            "build-time"
        } else if parent.as_ref().is_some_and(|p| kernel_dirs.contains(p)) {
            "kernel"
        } else if pid.starts_with("path+") {
            "workspace"
        } else {
            "third-party"
        };
        let mut files: Vec<PathBuf> =
            fs::read_dir(Path::new(first).parent().unwrap_or(Path::new(".")))
                .ok()
                .into_iter()
                .flatten()
                .filter_map(Result::ok)
                .map(|e| e.path())
                .filter(|p| p.extension().is_some_and(|e| e == "d"))
                .collect();
        files.sort();
        let mut deps = Vec::new();
        for file in files {
            deps.extend(dependencies(&file));
        }
        let (
            mut count,
            mut whole,
            mut live_count,
            mut unsafe_code,
            mut unsafe_sites,
            mut asm_code,
            mut data,
        ) = (0, 0, 0, 0, 0, 0, 0);
        for file in deps {
            if !seen.insert(file.clone()) || !file.is_file() {
                continue;
            }
            let ext = file.extension().and_then(|x| x.to_str()).unwrap_or("");
            if !matches!(ext, "rs" | "s" | "S" | "c" | "h") {
                data += 1;
                continue;
            }
            let Ok(bytes) = fs::read(&file) else { continue };
            let text = String::from_utf8_lossy(&bytes);
            let (m, live, uns) = if ext == "rs" {
                metrics::scan_world(&text, &file, true, Some(&world), false)
            } else {
                let (m, live) = metrics::scan_other_world(&text, &file, false);
                (m, live, BTreeSet::new())
            };
            count += 1;
            whole += m.code + m.test_code;
            live_count += m.code;
            unsafe_code += m.unsafe_code;
            unsafe_sites += m.unsafe_sites;
            if ext != "rs" {
                asm_code += m.code;
            }
            if origin != "build-time" {
                lines.insert(file, (origin.into(), live, uns));
            }
        }
        if count > 0 || data > 0 {
            rows.push(json!({"crate":target,"origin":origin,"files":count,"whole_code":whole,"code":live_count,"unsafe_code":unsafe_code,"unsafe_sites":unsafe_sites,"asm_code":asm_code,"data_files":data}));
        }
    }
    Ok(ResultSet {
        manifest,
        pkg,
        triple,
        features,
        rows,
        lines,
    })
}
fn split(a: &LineMap, b: &LineMap) -> BTreeMap<String, [usize; 4]> {
    let paths: BTreeSet<_> = a.keys().chain(b.keys()).collect();
    let mut out = BTreeMap::<String, [usize; 4]>::new();
    for path in paths {
        let x = a.get(path);
        let y = b.get(path);
        let origin = &x.or(y).unwrap().0;
        let empty = BTreeSet::new();
        let left = x.map_or(&empty, |v| &v.1);
        let right = y.map_or(&empty, |v| &v.1);
        let vals = [
            left.difference(right).count(),
            right.difference(left).count(),
            left.intersection(right).count(),
            left.union(right).count(),
        ];
        for key in [origin.as_str(), "total"] {
            let acc = out.entry(key.into()).or_default();
            for i in 0..4 {
                acc[i] += vals[i];
            }
        }
    }
    out
}
pub fn run(names: &[String], json_output: bool, top: usize) -> Result<(), String> {
    let requested = if names.is_empty() {
        vec!["taoxichuan".into(), "akuma-amd64".into(), "akuma-wasm".into()]
    } else {
        names.to_vec()
    };
    let mut expanded = Vec::new();
    for n in requested {
        let names: &[&str] = match n.as_str() {
            "taoxichuan" => &["taoxichuan-amd64", "taoxichuan-aarch64"],
            "akuma" => &["akuma-amd64", "akuma-aarch64"],
            "taoxichuan-amd64" => &["taoxichuan-amd64"],
            "taoxichuan-aarch64" => &["taoxichuan-aarch64"],
            "akuma-amd64" => &["akuma-amd64"],
            "akuma-aarch64" => &["akuma-aarch64"],
            "akuma-wasm" | "wasm" => &["akuma-wasm"],
            "denver" => &["denver-amd64"],
            "denver-amd64" => &["denver-amd64"],
            _ => return Err(format!("unknown audit target {n}")),
        };
        for name in names {
            if !expanded.contains(name) {
                expanded.push(*name);
            }
        }
    }
    let mut results = BTreeMap::new();
    let mut output = serde_json::Map::new();
    for &name in &expanded {
        match kernel(name) {
            Ok(result) => {
                output.insert(name.into(),json!({"manifest":result.manifest,"package":result.pkg,"triple":result.triple,"features":result.features,"default_features":true,"crates":result.rows}));
                results.insert(name, result);
            }
            Err(e) => {
                output.insert(name.into(), json!({"error":e}));
            }
        }
    }
    for (track, a, b) in [
        ("taoxichuan", "taoxichuan-amd64", "taoxichuan-aarch64"),
        ("akuma", "akuma-amd64", "akuma-aarch64"),
    ] {
        if let (Some(x), Some(y)) = (results.get(a), results.get(b)) {
            let mut sections = serde_json::Map::new();
            for (origin, v) in split(&x.lines, &y.lines) {
                sections.insert(origin,json!({format!("{a}_only"):v[0],format!("{b}_only"):v[1],"shared":v[2],"union":v[3]}));
            }
            output.insert(track.into(), json!({"tracks":[a,b],"lines":sections}));
        }
    }
    if json_output {
        println!("{}", serde_json::to_string_pretty(&output).unwrap());
    } else {
        print_text(&expanded, &results, &output, top);
    }
    Ok(())
}

fn print_text(
    names: &[&str],
    results: &BTreeMap<&str, ResultSet>,
    output: &serde_json::Map<String, Value>,
    top: usize,
) {
    let rule = "-".repeat(86);
    let num = |r: &Value, k: &str| r[k].as_u64().unwrap_or(0);
    let fields = [
        "files",
        "whole_code",
        "code",
        "unsafe_code",
        "unsafe_sites",
        "asm_code",
    ];
    let mut summary = Vec::new();
    for name in names {
        let Some(result) = results.get(name) else {
            println!(
                "{rule}\n{name}: does not build\n{}",
                output[*name]["error"].as_str().unwrap_or("unknown error")
            );
            continue;
        };
        println!("{rule}\n{name}: {} for {}, features [{}]\n{rule}\n  {:<26}{:>7}{:>7}{:>9}{:>9}{:>8}{:>7}{:>7}",result.pkg,result.triple,result.features,"","crates","files","whole","audit","unsafe","sites","asm");
        let show = |label: &str, subset: Vec<&Value>| {
            let mut sums = [0u64; 6];
            for row in &subset {
                for (i, f) in fields.iter().enumerate() {
                    sums[i] += num(row, f);
                }
            }
            println!(
                "  {label:<26}{:>7}{:>7}{:>9}{:>9}{:>8}{:>7}{:>7}",
                subset.len(),
                sums[0],
                sums[1],
                sums[2],
                sums[3],
                sums[4],
                sums[5]
            );
            sums
        };
        let image: Vec<_> = result
            .rows
            .iter()
            .filter(|r| r["origin"] != "build-time")
            .collect();
        for origin in ["kernel", "workspace", "third-party"] {
            show(
                origin,
                image
                    .iter()
                    .copied()
                    .filter(|r| r["origin"] == origin)
                    .collect(),
            );
        }
        println!("  {}", "-".repeat(84));
        let sums = show("RUNTIME IMAGE", image.clone());
        show(
            "build-time (host)",
            result
                .rows
                .iter()
                .filter(|r| r["origin"] == "build-time")
                .collect(),
        );
        summary.push((*name, sums));
        if top > 0 {
            let mut sorted = image;
            sorted.sort_by_key(|r| std::cmp::Reverse(num(r, "code")));
            println!("\n  largest {top} crates in the image by audit lines:");
            for row in sorted.into_iter().take(top) {
                println!(
                    "    {:<34}{:<13}{:>8}{:>8}",
                    row["crate"].as_str().unwrap_or(""),
                    row["origin"].as_str().unwrap_or(""),
                    num(row, "code"),
                    num(row, "unsafe_code")
                );
            }
        }
        println!();
    }
    for (track, a, b) in [
        ("taoxichuan", "taoxichuan-amd64", "taoxichuan-aarch64"),
        ("akuma", "akuma-amd64", "akuma-aarch64"),
    ] {
        if let (Some(x), Some(y)) = (results.get(a), results.get(b)) {
            let data = split(&x.lines, &y.lines);
            println!("{rule}\n{track}: arch tracks (audit lines; shared = live in both images, read once)\n{rule}\n  {:<26}{:>18}{:>20}{:>9}{:>9}","",format!("{a} only"),format!("{b} only"),"shared","union");
            for k in ["kernel", "workspace", "third-party", "total"] {
                let v = data.get(k).copied().unwrap_or_default();
                println!("  {k:<26}{:>18}{:>20}{:>9}{:>9}", v[0], v[1], v[2], v[3]);
            }
            println!();
        }
    }
    if summary.len() > 1 {
        println!(
            "{rule}\n  {:<26}{:>12}{:>14}{:>13}\n{rule}",
            "kernel", "audit lines", "unsafe lines", "whole files"
        );
        for (name, v) in &summary {
            println!("  {name:<26}{:>12}{:>14}{:>13}", v[2], v[3], v[1]);
        }
        println!("{rule}\n\n  pairs: lines live in either (union) / in both (shared)      unsafe\n  {:<36}{:>10}{:>10}{:>10}{:>9}","","union","shared","union","shared");
        for i in 0..summary.len() {
            for j in i + 1..summary.len() {
                let a = &results[summary[i].0].lines;
                let b = &results[summary[j].0].lines;
                let keys: BTreeSet<_> = a.keys().chain(b.keys()).collect();
                let mut totals = BTreeMap::<String, [usize; 4]>::new();
                for path in keys {
                    let x = a.get(path);
                    let y = b.get(path);
                    let origin = &x.or(y).unwrap().0;
                    let empty = BTreeSet::new();
                    let l = x.map_or(&empty, |v| &v.1);
                    let r = y.map_or(&empty, |v| &v.1);
                    let u = x.map_or(&empty, |v| &v.2);
                    let v = y.map_or(&empty, |v| &v.2);
                    let n = [
                        l.union(r).count(),
                        l.intersection(r).count(),
                        u.union(v).count(),
                        u.intersection(v).count(),
                    ];
                    for key in [origin.as_str(), "total"] {
                        let z = totals.entry(key.into()).or_default();
                        for nidx in 0..4 {
                            z[nidx] += n[nidx];
                        }
                    }
                }
                let label = format!("{} + {}", summary[i].0, summary[j].0);
                let v = totals.get("total").copied().unwrap_or_default();
                println!(
                    "  {label:<36}{:>10}{:>10}{:>10}{:>9}",
                    v[0], v[1], v[2], v[3]
                );
                for origin in ["kernel", "workspace", "third-party"] {
                    let v = totals.get(origin).copied().unwrap_or_default();
                    println!(
                        "    {origin:<34}{:>10}{:>10}{:>10}{:>9}",
                        v[0], v[1], v[2], v[3]
                    );
                }
            }
        }
        println!("{rule}");
    }
    if !summary.is_empty() {
        println!("whole  = code lines of every file rustc read (comparable to a C file-level count)\naudit  = whole minus #[cfg]-false items for this build and test-only items\nunsafe = audit lines inside `unsafe` blocks; sites = `unsafe` keywords\nasm    = audit lines that are assembly (global_asm! include_str! files)\nComments and blanks are never counted. Method: docs/archive/AUDIT_SURFACE_METHODOLOGY.md");
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tracks_union_lines_once() {
        let mut a = LineMap::new();
        let mut b = LineMap::new();
        a.insert(
            PathBuf::from("shared.rs"),
            (
                "workspace".into(),
                [1, 2].into_iter().collect(),
                [2].into_iter().collect(),
            ),
        );
        b.insert(
            PathBuf::from("shared.rs"),
            (
                "workspace".into(),
                [2, 3].into_iter().collect(),
                [2].into_iter().collect(),
            ),
        );
        a.insert(
            PathBuf::from("a.rs"),
            ("kernel".into(), [1].into_iter().collect(), BTreeSet::new()),
        );
        let result = split(&a, &b);
        assert_eq!(result["workspace"], [1, 1, 1, 3]);
        assert_eq!(result["total"], [2, 1, 1, 4]);
    }
    #[test]
    fn dep_info_decodes_escaped_spaces_and_continuations() {
        let dir = std::env::temp_dir().join(format!("akuma-depinfo-{}", std::process::id()));
        fs::write(
            &dir,
            "target: a.rs path\\ with\\ space.rs \\\n other.rs\nother: ignored\n",
        )
        .unwrap();
        assert_eq!(
            dependencies(&dir),
            vec![
                PathBuf::from("a.rs"),
                PathBuf::from("path with space.rs"),
                PathBuf::from("other.rs")
            ]
        );
        fs::remove_file(dir).unwrap();
    }
}
