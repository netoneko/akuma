//! The effects the three binaries share: the store file, stdin/stdout, argv.

use alloc::format;
use alloc::string::String;
use alloc::vec::Vec;

use libakuma::{chmod, close, open, open_flags, read_fd, rename, unlink, write_fd};

use crate::{MAX_BYTES, Selection, store_dir};

/// The arguments after argv[0].
#[must_use]
pub fn args() -> Vec<&'static str> {
    (1..libakuma::argc()).filter_map(libakuma::arg).collect()
}

/// The store file for `sel`.
#[must_use]
pub fn store_path(sel: Selection) -> String {
    format!("{}/{}", store_dir(libakuma::env("XDG_RUNTIME_DIR")), sel.file_name())
}

/// Everything readable from `fd`, refusing more than [`MAX_BYTES`].
pub fn read_all(fd: i32) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut buf = [0u8; 4096];
    loop {
        let n = read_fd(fd, &mut buf);
        if n < 0 {
            return Err(format!("read: {n}"));
        }
        if n == 0 {
            return Ok(out);
        }
        if out.len() + n as usize > MAX_BYTES {
            return Err(format!("more than {MAX_BYTES} bytes"));
        }
        out.extend_from_slice(&buf[..n as usize]);
    }
}

/// Write all of `bytes` to `fd`.
pub fn write_all(fd: i32, mut bytes: &[u8]) -> Result<(), String> {
    while !bytes.is_empty() {
        let n = write_fd(fd, bytes);
        if n <= 0 {
            return Err(format!("write: {n}"));
        }
        bytes = &bytes[n as usize..];
    }
    Ok(())
}

/// The clipboard's text, empty when nothing is copied.
pub fn load(sel: Selection) -> Result<Vec<u8>, String> {
    let fd = open(&store_path(sel), open_flags::O_RDONLY);
    if fd < 0 {
        return Ok(Vec::new());
    }
    let r = read_all(fd);
    close(fd);
    r
}

/// Replace the clipboard's text: written beside it, made private, renamed over
/// it, so a reader never sees half a copy.
pub fn store(sel: Selection, text: &[u8]) -> Result<(), String> {
    let path = store_path(sel);
    let tmp = format!("{path}.{}", libakuma::getpid());
    let fd = open(&tmp, open_flags::O_WRONLY | open_flags::O_CREAT | open_flags::O_TRUNC);
    if fd < 0 {
        return Err(format!("{tmp}: {fd}"));
    }
    let _ = chmod(&tmp, 0o600);
    let r = write_all(fd, text);
    close(fd);
    if let Err(e) = r {
        unlink(&tmp);
        return Err(format!("{tmp}: {e}"));
    }
    let rc = rename(&tmp, &path);
    if rc < 0 {
        unlink(&tmp);
        return Err(format!("rename to {path}: {rc}"));
    }
    Ok(())
}

/// Empty the clipboard.
pub fn clear(sel: Selection) {
    unlink(&store_path(sel));
}

/// A message on stderr and the exit status.
pub fn fail(tool: &str, msg: &str, code: i32) -> ! {
    libakuma::eprintln(&format!("{tool}: {msg}"));
    libakuma::exit(code);
}
