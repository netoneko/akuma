use crate::metrics::{self, Metrics};
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

pub fn read(
    rev: &str,
    paths: &[PathBuf],
    kernel_gate: bool,
    all: bool,
) -> Result<Vec<(PathBuf, Metrics)>, String> {
    let output = Command::new("git")
        .args(["ls-tree", "-r", "-z", "--full-tree", rev])
        .output()
        .map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "cannot read revision {rev:?}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    let mut entries = Vec::new();
    for entry in output.stdout.split(|c| *c == 0).filter(|e| !e.is_empty()) {
        let Some(tab) = entry.iter().position(|c| *c == b'\t') else {
            continue;
        };
        let header = String::from_utf8_lossy(&entry[..tab]);
        let mut fields = header.split_whitespace();
        let (_mode, kind, oid) = (fields.next(), fields.next(), fields.next());
        if kind != Some("blob") {
            continue;
        }
        let name = String::from_utf8_lossy(&entry[tab + 1..]).into_owned();
        if !paths
            .iter()
            .any(|p| name.starts_with(p.to_string_lossy().trim_end_matches('/')))
        {
            continue;
        }
        let path = PathBuf::from(name);
        if metrics::language(&path, all).is_none()
            || path.parent().is_some_and(|p| {
                p.components().any(|c| {
                    let s = c.as_os_str().to_string_lossy();
                    s.starts_with('.')
                        || matches!(s.as_ref(), "target" | "__pycache__" | "node_modules")
                })
            })
        {
            continue;
        }
        entries.push((path, oid.unwrap_or_default().to_owned()));
    }
    let mut child = Command::new("git")
        .args(["cat-file", "--batch"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    let mut input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let mut rows = Vec::new();
    for (path, oid) in entries {
        writeln!(input, "{oid}")
            .and_then(|_| input.flush())
            .map_err(|e| e.to_string())?;
        let mut header = String::new();
        output.read_line(&mut header).map_err(|e| e.to_string())?;
        let size = header
            .split_whitespace()
            .nth(2)
            .and_then(|s| s.parse::<usize>().ok())
            .ok_or_else(|| format!("git cat-file returned {header:?}"))?;
        let mut bytes = vec![0; size];
        output.read_exact(&mut bytes).map_err(|e| e.to_string())?;
        let mut newline = [0];
        output.read_exact(&mut newline).map_err(|e| e.to_string())?;
        rows.push((
            path.clone(),
            metrics::scan_any(
                &String::from_utf8_lossy(&bytes),
                Path::new(&path),
                kernel_gate,
            ),
        ));
    }
    drop(input);
    let status = child.wait().map_err(|e| e.to_string())?;
    if !status.success() {
        return Err("git cat-file failed".into());
    }
    Ok(rows)
}
