use crate::metrics::{self, Metrics};
use serde_json::{json, Value};
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;

#[derive(Default)]
struct Agg {
    files: usize,
    test_files: usize,
    m: Metrics,
}
impl Agg {
    fn add(&mut self, m: &Metrics) {
        self.files += 1;
        self.test_files += usize::from(m.whole_file_test);
        self.add_metrics(m);
    }
    fn merge(&mut self, other: &Agg) {
        self.files += other.files;
        self.test_files += other.test_files;
        self.add_metrics(&other.m);
    }
    fn add_metrics(&mut self, m: &Metrics) {
        macro_rules! add { ($($f:ident),*) => { $(self.m.$f += m.$f;)* }; }
        add!(
            blank,
            comment,
            code,
            test_blank,
            test_comment,
            test_code,
            unsafe_sites,
            test_unsafe_sites,
            unsafe_code,
            test_unsafe_code,
            copy_sites,
            test_copy_sites,
            mut_sites,
            test_mut_sites
        );
        self.m.forbids_unsafe |= m.forbids_unsafe;
        self.m.forbid_production_only |= m.forbid_production_only;
    }
    fn json(&self) -> Value {
        let m = &self.m;
        json!({"files":self.files,"test_files":self.test_files,"blank":m.blank+m.test_blank,"comment":m.comment+m.test_comment,"code":m.code+m.test_code,"prod_code":m.code,"test_code":m.test_code,"prod_comment":m.comment,"test_comment":m.test_comment,"unsafe_sites":m.unsafe_sites,"unsafe_code":m.unsafe_code,"test_unsafe_code":m.test_unsafe_code,"safe_code":m.code.saturating_sub(m.unsafe_code),"test_unsafe_sites":m.test_unsafe_sites,"forbids_unsafe":m.forbids_unsafe,"copy_sites":m.copy_sites,"test_copy_sites":m.test_copy_sites,"mut_sites":m.mut_sites,"test_mut_sites":m.test_mut_sites})
    }
}
fn component(path: &Path) -> String {
    let root = std::env::current_dir().unwrap_or_default();
    let relative = path.strip_prefix(&root).unwrap_or(path);
    let s = relative
        .strip_prefix(".")
        .unwrap_or(relative)
        .to_string_lossy();
    let parts: Vec<_> = s.split(std::path::MAIN_SEPARATOR).collect();
    if parts.len() > 2 {
        parts[..2].join(std::path::MAIN_SEPARATOR_STR)
    } else {
        parts[0].to_string()
    }
}
fn linked(pkg: &str, manifest: &str, triple: &str) -> (BTreeSet<String>, bool) {
    let mut result = BTreeSet::new();
    let Ok(output) = Command::new("cargo")
        .args([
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
        ])
        .output()
    else {
        return (linked_fallback(manifest), false);
    };
    if !output.status.success() {
        return (linked_fallback(manifest), false);
    }
    let root = std::env::current_dir().unwrap_or_default();
    let own = root.join(manifest).parent().unwrap_or(&root).to_path_buf();
    for line in String::from_utf8_lossy(&output.stdout).lines() {
        if let Some((_, suffix)) = line.split_once(" (/") {
            if let Some(path) = suffix.split(')').next() {
                let absolute = PathBuf::from(format!("/{path}"));
                if absolute == own {
                    continue;
                }
                if let Ok(rel) = absolute.strip_prefix(&root) {
                    if !rel.as_os_str().is_empty() {
                        result.insert(rel.to_string_lossy().into_owned());
                    }
                }
            }
        }
    }
    (result, true)
}
fn linked_fallback(manifest: &str) -> BTreeSet<String> {
    let re = regex::Regex::new(r#"path\s*=\s*"([^"]+)""#).unwrap();
    let mut seen = BTreeSet::new();
    let mut todo = vec![PathBuf::from(manifest)];
    while let Some(manifest) = todo.pop() {
        let Ok(text) = std::fs::read_to_string(&manifest) else {
            continue;
        };
        let base = manifest.parent().unwrap_or(Path::new(""));
        let mut live = false;
        for line in text.lines().map(str::trim) {
            if line.starts_with('[') {
                live = line.contains("dependencies")
                    && !line.contains("dev-dependencies")
                    && !line.contains("build-dependencies");
                continue;
            }
            if live {
                if let Some(c) = re.captures(line) {
                    let joined = base.join(&c[1]);
                    let mut clean = PathBuf::new();
                    for part in joined.components() {
                        match part {
                            std::path::Component::CurDir => {}
                            std::path::Component::ParentDir => {
                                if clean.file_name().is_some_and(|name| name != "..") {
                                    clean.pop();
                                } else if !clean.has_root() {
                                    clean.push("..");
                                }
                            }
                            other => clean.push(other.as_os_str()),
                        }
                    }
                    let dir = clean.to_string_lossy().into_owned();
                    if seen.insert(dir) {
                        todo.push(clean.join("Cargo.toml"));
                    }
                }
            }
        }
    }
    seen
}

pub fn json_report(paths: &[PathBuf], rows: &[(PathBuf, Metrics)]) -> Value {
    let mut total = Agg::default();
    let mut comps: BTreeMap<String, Agg> = BTreeMap::new();
    let mut langs: BTreeMap<&str, Agg> = BTreeMap::new();
    let mut arches: BTreeMap<String, BTreeSet<String>> = BTreeMap::new();
    let mut files = Vec::new();
    for (path, m) in rows {
        total.add(m);
        langs
            .entry(metrics::language(path, true).unwrap())
            .or_default()
            .add(m);
        let comp = component(path);
        comps.entry(comp.clone()).or_default().add(m);
        arches
            .entry(comp)
            .or_default()
            .extend(m.arches.iter().cloned());
        files.push(json!({"path":path.to_string_lossy(),"language":metrics::language(path,true).unwrap(),"blank":m.blank+m.test_blank,"comment":m.comment+m.test_comment,"prod_code":m.code,"test_code":m.test_code,"test_file":m.whole_file_test,"unsafe_sites":m.unsafe_sites,"unsafe_code":m.unsafe_code,"test_unsafe_code":m.test_unsafe_code,"test_unsafe_sites":m.test_unsafe_sites,"forbids_unsafe":m.forbids_unsafe}));
    }
    // Binary components are classified by path regardless of the dependency graph.
    let needs_graph = arches.keys().any(|c| {
        c != "src" && !c.starts_with("src/") && c != "taoxichuan" && !c.starts_with("taoxichuan/")
    });
    let ((a64, arm_resolved), (x64, x86_resolved)) = if needs_graph {
        std::thread::scope(|scope| {
            let a64 = scope.spawn(|| linked("akuma", "Cargo.toml", "aarch64-unknown-none"));
            let x64 = linked("akuma", "Cargo.toml", "x86_64-unknown-none");
            (a64.join().unwrap(), x64)
        })
    } else {
        ((BTreeSet::new(), false), (BTreeSet::new(), false))
    };
    let graph = !a64.is_empty() || !x64.is_empty();
    let mut buckets: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for (c, arch) in arches {
        let bucket = if c == "src" || c.starts_with("src/") {
            "kernel bin"
        } else if c == "taoxichuan" || c.starts_with("taoxichuan/") {
            "taoxichuan bin"
        } else if graph && a64.contains(&c) && x64.contains(&c) {
            "shared crates"
        } else if graph && x64.contains(&c) {
            "amd64-only crates"
        } else if graph && a64.contains(&c) {
            "aarch64-only crates"
        } else if arch.len() == 1 && arch.contains("x86_64") {
            "amd64-only crates"
        } else if arch.len() == 1 && arch.contains("aarch64") {
            "aarch64-only crates"
        } else {
            "shared crates"
        };
        buckets.entry(bucket).or_default().push(c);
    }
    let driver_components: BTreeSet<_> = include_str!("../driver-components.txt").lines().collect();
    let mut driver_groups: BTreeMap<&str, Vec<&String>> = BTreeMap::new();
    for component in comps
        .keys()
        .filter(|c| driver_components.contains(c.as_str()))
    {
        let group = if arm_resolved && x86_resolved {
            match (a64.contains(component), x64.contains(component)) {
                (true, true) => "shared crates",
                (true, false) => "aarch64-only crates",
                (false, true) => "amd64-only crates",
                (false, false) => "outside default kernels",
            }
        } else {
            "unresolved architecture"
        };
        driver_groups.entry(group).or_default().push(component);
    }
    let drivers: BTreeMap<_, _> = driver_groups
        .into_iter()
        .map(|(group, members)| {
            let mut agg = Agg::default();
            for component in &members {
                agg.merge(&comps[*component]);
            }
            let mut row = agg.json();
            row["components"] = json!(members);
            (group, row)
        })
        .collect();
    let mut platforms = BTreeMap::new();
    for (name, members) in buckets {
        let mut agg = Agg::default();
        for component in &members {
            agg.merge(&comps[component]);
        }
        let mut val = agg.json();
        val["components"] = json!(members);
        platforms.insert(name, val);
    }
    let components: BTreeMap<_, _> = comps.iter().map(|(k, v)| (k, v.json())).collect();
    let languages: BTreeMap<_, _> = langs.iter().map(|(k, v)| (*k, v.json())).collect();
    json!({"paths":paths.iter().map(|p| p.to_string_lossy()).collect::<Vec<_>>(),"total":total.json(),"by_language":languages,"by_component":components,"by_driver_platform":drivers,"by_platform":platforms,"by_file":files})
}

pub fn print_delta(
    old: &[(PathBuf, Metrics)],
    new: &[(PathBuf, Metrics)],
    old_label: &str,
    new_label: &str,
) {
    let mut oa = Agg::default();
    let mut na = Agg::default();
    let mut oc: BTreeMap<String, Agg> = BTreeMap::new();
    let mut nc: BTreeMap<String, Agg> = BTreeMap::new();
    for (p, m) in old {
        oa.add(m);
        oc.entry(component(p)).or_default().add(m);
    }
    for (p, m) in new {
        na.add(m);
        nc.entry(component(p)).or_default().add(m);
    }
    let rule = "-".repeat(79);
    println!("{rule}\nDelta: {old_label}  ->  {new_label}\n{rule}");
    println!(
        "{:<24}{:>13}{:>13}{:>11}",
        "Bucket",
        old_label.chars().take(11).collect::<String>(),
        new_label.chars().take(11).collect::<String>(),
        "delta"
    );
    println!("{rule}");
    for (label, o, n) in [
        ("Production code", oa.m.code, na.m.code),
        ("Test code", oa.m.test_code, na.m.test_code),
        (
            "Comments",
            oa.m.comment + oa.m.test_comment,
            na.m.comment + na.m.test_comment,
        ),
        ("Files", oa.files, na.files),
    ] {
        println!("{label:<24}{o:>13}{n:>13}{:>+11}", n as i64 - o as i64);
    }
    println!(
        "{rule}\n\n{rule}\n{:<32}{:>13}{:>10}{:>12}\n{rule}",
        "Component", "prod code", "delta", "test delta"
    );
    let keys: BTreeSet<_> = oc.keys().chain(nc.keys()).cloned().collect();
    let empty = Agg::default();
    let mut changes = Vec::new();
    for k in keys {
        let o = oc.get(&k).unwrap_or(&empty);
        let n = nc.get(&k).unwrap_or(&empty);
        if o.m.code != n.m.code || o.m.test_code != n.m.test_code {
            changes.push((
                n.m.code as i64 - o.m.code as i64,
                k,
                n.m.code,
                n.m.test_code as i64 - o.m.test_code as i64,
            ));
        }
    }
    changes.sort();
    for (d, c, n, td) in changes {
        println!("{c:<32}{n:>13}{d:>+10}{td:>+12}");
    }
    println!("{rule}\nA component that grew in `prod code` while shrinking overall usually gained\nan inline #[cfg(test)] module — check `test delta` beside it before concluding\nthe refactor added production code.\n{rule}\n");
}

pub fn print_text(paths: &[PathBuf], rows: &[(PathBuf, Metrics)], by_file: bool, top: usize) {
    let report = json_report(paths, rows);
    let total = &report["total"];
    let rule = "-".repeat(79);
    let num = |v: &Value, k: &str| v[k].as_u64().unwrap_or(0);
    let pct = |a: u64, b: u64| {
        if b == 0 {
            "-".to_string()
        } else {
            format!("{:.1}%", a as f64 * 100.0 / b as f64)
        }
    };
    println!(
        "{rule}\nAkuma line count — {}\n{rule}",
        paths
            .iter()
            .map(|p| p.to_string_lossy())
            .collect::<Vec<_>>()
            .join(", ")
    );
    println!(
        "{:<24}{:>8}{:>10}{:>10}{:>10}{:>10}",
        "Language", "files", "blank", "comment", "code", "% test"
    );
    for (name, v) in report["by_language"].as_object().unwrap() {
        println!(
            "{:<24}{:>8}{:>10}{:>10}{:>10}{:>10}",
            name,
            num(v, "files"),
            num(v, "blank"),
            num(v, "comment"),
            num(v, "code"),
            pct(num(v, "test_code"), num(v, "code"))
        );
    }
    println!(
        "{rule}\n{:<24}{:>8}{:>10}{:>10}{:>10}{:>10}\n{rule}",
        "SUM",
        num(total, "files"),
        num(total, "blank"),
        num(total, "comment"),
        num(total, "code"),
        pct(num(total, "test_code"), num(total, "code"))
    );
    println!(
        "\n{rule}\n{:<24}{:>8}{:>10}{:>10}{:>10}{:>10}\n{rule}",
        "Bucket", "files", "blank", "comment", "code", "% code"
    );
    let prod_blank: usize = rows.iter().map(|(_, m)| m.blank).sum();
    let test_blank: usize = rows.iter().map(|(_, m)| m.test_blank).sum();
    println!(
        "{:<24}{:>8}{:>10}{:>10}{:>10}{:>10}",
        "Production",
        num(total, "files") - num(total, "test_files"),
        prod_blank,
        num(total, "prod_comment"),
        num(total, "prod_code"),
        pct(num(total, "prod_code"), num(total, "code"))
    );
    println!(
        "{:<24}{:>8}{:>10}{:>10}{:>10}{:>10}\n{rule}",
        "Tests",
        num(total, "test_files"),
        test_blank,
        num(total, "test_comment"),
        num(total, "test_code"),
        pct(num(total, "test_code"), num(total, "code"))
    );
    println!(
        "comment / code ......... {}",
        pct(num(total, "comment"), num(total, "code"))
    );
    println!(
        "test code / prod code .. {:.2}x",
        if num(total, "prod_code") == 0 {
            0.0
        } else {
            num(total, "test_code") as f64 / num(total, "prod_code") as f64
        }
    );
    println!(
        "physical lines ......... {}",
        num(total, "blank") + num(total, "comment") + num(total, "code")
    );
    println!(
        "\n{rule}\n{:<28}{:>7}{:>9}{:>9}{:>11}{:>11}\n{rule}",
        "Component", "files", "code", "comment", "prod code", "test code"
    );
    let mut comps: Vec<_> = report["by_component"].as_object().unwrap().iter().collect();
    comps.sort_by_key(|(k, v)| (std::cmp::Reverse(num(v, "code")), (*k).clone()));
    for (name, v) in &comps {
        println!(
            "{:<28}{:>7}{:>9}{:>9}{:>11}{:>11}",
            name,
            num(v, "files"),
            num(v, "code"),
            num(v, "comment"),
            num(v, "prod_code"),
            num(v, "test_code")
        );
    }
    println!(
        "{rule}\n\n{rule}\n{:<26}{:>11}{:>7}{:>8}{:>8}{:>10}\n{rule}",
        "Unsafe by crate", "prod code", "sites", "unsafe", "safe", "enforced"
    );
    comps.sort_by_key(|(k, v)| {
        (
            num(v, "unsafe_code"),
            std::cmp::Reverse(num(v, "prod_code")),
            (*k).clone(),
        )
    });
    for (name, v) in &comps {
        let enforced = if v["forbids_unsafe"] == true {
            "forbid"
        } else if !name.starts_with("crates/") {
            "bin"
        } else {
            ""
        };
        println!(
            "{:<26}{:>11}{:>7}{:>8}{:>8}{:>10}",
            name,
            num(v, "prod_code"),
            num(v, "unsafe_sites"),
            num(v, "unsafe_code"),
            pct(num(v, "safe_code"), num(v, "prod_code")),
            enforced
        );
    }
    let mut aggregated: BTreeMap<String, Agg> = BTreeMap::new();
    for (p, m) in rows {
        aggregated.entry(component(p)).or_default().add(m);
    }
    let crates: Vec<_> = aggregated
        .iter()
        .filter(|(name, _)| name.starts_with("crates/"))
        .map(|(_, a)| a)
        .collect();
    let safe: Vec<_> = crates.iter().filter(|a| a.m.forbids_unsafe).collect();
    let all_code: usize = crates.iter().map(|a| a.m.code + a.m.test_code).sum();
    let safe_code: usize = safe.iter().map(|a| a.m.code + a.m.test_code).sum();
    let prod: usize = crates.iter().map(|a| a.m.code).sum();
    let uns: usize = crates.iter().map(|a| a.m.unsafe_code).sum();
    let sites: usize = crates.iter().map(|a| a.m.unsafe_sites).sum();
    let test_sites: usize = crates.iter().map(|a| a.m.test_unsafe_sites).sum();
    let leaked: usize = safe
        .iter()
        .map(|a| {
            a.m.unsafe_sites
                + if a.m.forbid_production_only {
                    0
                } else {
                    a.m.test_unsafe_sites
                }
        })
        .sum();
    println!(
        "{rule}\nenforced unsafe-free ... {} of {} crates",
        safe.len(),
        crates.len()
    );
    println!(
        "code in those crates ... {safe_code} of {all_code} ({})",
        pct(safe_code as u64, all_code as u64)
    );
    println!(
        "safe production code ... {} of {prod} ({}) — lines outside any `unsafe` block",
        prod.saturating_sub(uns),
        pct(prod.saturating_sub(uns) as u64, prod as u64)
    );
    println!("unsafe sites ........... {} across crates/ ({sites} production, {test_sites} test), {leaked} inside enforced crates",sites+test_sites);
    let candidates: Vec<_> = aggregated
        .iter()
        .filter(|(name, a)| {
            name.starts_with("crates/")
                && a.m.code > 0
                && a.m.unsafe_sites == 0
                && !a.m.forbids_unsafe
        })
        .map(|(name, _)| name.as_str())
        .collect();
    if !candidates.is_empty() {
        println!(
            "Production forbid candidates in scanned files: {}",
            candidates.join(", ")
        );
    }
    if leaked > 0 {
        println!("  !! non-zero inside a `forbid(unsafe_code)` crate — check the counter");
    }
    println!(
        "{rule}\n{:<26}{:>11}{:>12}{:>8}\n{rule}",
        "unsafe sites by scope", "total", "production", "test"
    );
    let mut scopes: BTreeMap<String, (usize, usize)> = BTreeMap::new();
    for (name, agg) in &aggregated {
        let parts: Vec<_> = name.split('/').collect();
        let root = if parts[0] == "crates" {
            "crates/".to_owned()
        } else if (parts[0] == "amd64" || parts[0] == "taoxichuan") && parts.len() > 1 {
            format!("{}/{}/", parts[0], parts[1])
        } else {
            format!("{}/", parts[0])
        };
        let a = scopes.entry(root).or_default();
        a.0 += agg.m.unsafe_sites;
        a.1 += agg.m.test_unsafe_sites;
    }
    for (scope, (prod, test)) in &scopes {
        println!("{scope:<26}{:>11}{:>12}{:>8}", prod + test, prod, test);
    }
    let prod: usize = scopes.values().map(|v| v.0).sum();
    let test: usize = scopes.values().map(|v| v.1).sum();
    println!(
        "{rule}\n{:<26}{:>11}{:>12}{:>8}",
        "all roots (sum)",
        prod + test,
        prod,
        test
    );
    println!(
        "{rule}\n\n{rule}\nBy platform\n{rule}\n{:<24}{:>8}{:>11}{:>11}{:>8}",
        "Bucket", "files", "prod code", "test code", "unsafe"
    );
    for (name, v) in report["by_platform"].as_object().unwrap() {
        println!(
            "{:<24}{:>8}{:>11}{:>11}{:>8}",
            name,
            num(v, "files"),
            num(v, "prod_code"),
            num(v, "test_code"),
            num(v, "unsafe_sites")
        );
    }
    println!("{rule}");
    for (label, arch) in [
        ("aarch64 kernel links", "aarch64-only crates"),
        ("amd64 kernel links", "amd64-only crates"),
    ] {
        let mut sum = [0u64; 4];
        let mut present = false;
        for name in ["kernel bin", arch, "shared crates"] {
            if let Some(v) = report["by_platform"].get(name) {
                present = true;
                for (i, k) in ["files", "prod_code", "test_code", "unsafe_sites"]
                    .iter()
                    .enumerate()
                {
                    sum[i] += num(v, k);
                }
            }
        }
        if present {
            println!(
                "{label:<24}{:>8}{:>11}{:>11}{:>8}",
                sum[0], sum[1], sum[2], sum[3]
            );
        }
    }
    if report["by_platform"].get("taoxichuan bin").is_some() {
        let (linked, _) = linked("taoxichuan", "taoxichuan/Cargo.toml", "x86_64-unknown-none");
        let mut sum = Agg::default();
        let mut found = BTreeSet::new();
        for (path, m) in rows {
            let comp = component(path);
            if comp == "taoxichuan" || comp.starts_with("taoxichuan/") || linked.contains(&comp) {
                sum.add(m);
                if linked.contains(&comp) {
                    found.insert(comp);
                }
            }
        }
        println!(
            "{:<24}{:>8}{:>11}{:>11}{:>8}",
            "taoxichuan kernel links", sum.files, sum.m.code, sum.m.test_code, sum.m.unsafe_sites
        );
        println!(
            "  ({} of {} linked crates counted, plus taoxichuan/src itself)",
            found.len(),
            linked.len()
        );
    }
    for name in ["aarch64-only crates", "amd64-only crates"] {
        if let Some(bucket) = report["by_platform"].get(name) {
            let crates = bucket["components"]
                .as_array()
                .unwrap()
                .iter()
                .filter_map(|v| v.as_str())
                .filter_map(|s| s.split('/').nth(1))
                .collect::<Vec<_>>();
            println!("{name}: {}", crates.join(", "));
        }
    }
    println!("Shared crates are counted in both footprints.");
    if let Some(drivers) = report["by_driver_platform"]
        .as_object()
        .filter(|d| !d.is_empty())
    {
        println!("\nDriver crates by platform (subset)\n{rule}");
        println!(
            "{:<22}{:>8}{:>12}{:>12}{:>12}{:>12}",
            "Bucket", "files", "prod code", "test code", "prod sites", "test sites"
        );
        for (name, row) in drivers {
            println!(
                "{:<22}{:>8}{:>12}{:>12}{:>12}{:>12}",
                name,
                num(row, "files"),
                num(row, "prod_code"),
                num(row, "test_code"),
                num(row, "unsafe_sites"),
                num(row, "test_unsafe_sites")
            );
        }
    }
    if top > 0 {
        let mut files: Vec<_> = rows.iter().collect();
        files.sort_by_key(|(p, m)| (std::cmp::Reverse(m.code + m.test_code), p.clone()));
        println!("\n{rule}\nTop {top} files by code lines\n{rule}");
        for (p, m) in files.into_iter().take(top) {
            println!(
                "{:<48}{:>9}{:>10}{:>10}",
                p.display(),
                m.code + m.test_code,
                m.comment + m.test_comment,
                m.test_code
            );
        }
        println!("{rule}");
    }
    if by_file {
        println!(
            "\n{rule}\n{:<44}{:>8}{:>9}{:>8}{:>11}\n{rule}",
            "File", "blank", "comment", "code", "test code"
        );
        for (p, m) in rows {
            println!(
                "{:<44}{:>8}{:>9}{:>8}{:>11}",
                p.display(),
                m.blank + m.test_blank,
                m.comment + m.test_comment,
                m.code,
                m.test_code
            );
        }
        println!("{rule}");
    }
}
