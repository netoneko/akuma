use crate::metrics::{self, Metrics};
use std::io::{BufRead, BufReader, BufWriter, Read, Write};
use std::path::PathBuf;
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
    let input = child.stdin.take().unwrap();
    let mut output = BufReader::new(child.stdout.take().unwrap());
    let workers = std::thread::available_parallelism()
        .map_or(1, |n| n.get())
        .min(entries.len());
    let (sender, receiver) = std::sync::mpsc::sync_channel::<(usize, Vec<u8>)>(workers * 2);
    let receiver = std::sync::Mutex::new(receiver);
    let processed = std::thread::scope(|scope| {
        // Write requests concurrently with reading: either pipe can fill on a large revision.
        let writer = scope.spawn(|| -> std::io::Result<()> {
            let mut input = BufWriter::new(input);
            for (_, oid) in &entries {
                writeln!(input, "{oid}")?;
            }
            input.flush()
        });
        let mut handles = Vec::new();
        for _ in 0..workers {
            let entries = &entries;
            let receiver = &receiver;
            handles.push(scope.spawn(move || {
                let mut rows = Vec::new();
                loop {
                    let job = receiver.lock().unwrap().recv();
                    let Ok((index, bytes)) = job else { break };
                    let m = metrics::scan_any(
                        &String::from_utf8_lossy(&bytes),
                        &entries[index].0,
                        kernel_gate,
                    );
                    rows.push((index, m));
                }
                rows
            }));
        }
        let read_result = (|| -> Result<(), String> {
            for index in 0..entries.len() {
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
                sender.send((index, bytes)).map_err(|e| e.to_string())?;
            }
            Ok(())
        })();
        drop(sender);
        if read_result.is_err() {
            let _ = child.kill();
        }
        let write_result = writer.join().unwrap();
        let rows = handles
            .into_iter()
            .flat_map(|handle| handle.join().unwrap())
            .collect::<Vec<_>>();
        read_result?;
        write_result.map_err(|e| e.to_string())?;
        Ok::<_, String>(rows)
    });
    let status = child.wait().map_err(|e| e.to_string())?;
    let mut processed = processed?;
    if !status.success() {
        return Err("git cat-file failed".into());
    }
    processed.sort_by_key(|(index, _)| *index);
    let rows = entries
        .into_iter()
        .zip(processed)
        .map(|((path, _), (_, metrics))| (path, metrics))
        .collect();
    Ok(rows)
}
