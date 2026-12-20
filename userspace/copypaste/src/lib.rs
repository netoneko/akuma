//! `copypaste`'s pure half: what the command lines mean, where the text lives,
//! and how a paste is typed.
//!
//! herdr and hx call `wl-copy`/`wl-paste` when `WAYLAND_DISPLAY` is set (herdr
//! for a mouse selection and its own paste fields, hx for its `+` register).
//! The Akuma console has no compositor, so these two keep the clipboard in a
//! file instead: `$XDG_RUNTIME_DIR/akuma-clipboard` (`/tmp` without one), and
//! `-primary` beside it for the primary selection. herdr has no paste action
//! of its own (a desktop terminal pastes for it), so `herdr-paste`, bound to
//! `super+v` in herdr's config, types the clipboard into the focused pane.
//!
//! The options are the subset of the real tools' that callers pass; anything
//! else is refused rather than ignored, so a caller expecting a feature this
//! does not have finds out.

#![cfg_attr(not(test), no_std)]

#[cfg(feature = "akuma")]
extern crate alloc;

#[cfg(feature = "akuma")]
pub mod sys;

/// The most text the clipboard holds. herdr reads at most 1 MiB back.
pub const MAX_BYTES: usize = 1024 * 1024;

/// What `wl-paste --list-types` prints when there is text.
pub const TYPES: &str = "text/plain;charset=utf-8\ntext/plain\n";

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum Selection {
    Clipboard,
    Primary,
}

impl Selection {
    #[must_use]
    pub const fn file_name(self) -> &'static str {
        match self {
            Self::Clipboard => "akuma-clipboard",
            Self::Primary => "akuma-clipboard-primary",
        }
    }
}

/// The directory the clipboard files live in.
#[must_use]
pub fn store_dir(xdg_runtime_dir: Option<&str>) -> &str {
    xdg_runtime_dir.filter(|d| !d.is_empty()).unwrap_or("/tmp")
}

/// A MIME type (or X11 target) that means text.
#[must_use]
pub fn is_text_type(t: &str) -> bool {
    t.starts_with("text/") || matches!(t, "TEXT" | "STRING" | "UTF8_STRING")
}

#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub enum ArgError<'a> {
    Unsupported(&'a str),
    MissingValue(&'a str),
    NotText(&'a str),
}

/// `wl-copy`'s command line.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct Copy {
    pub selection: Selection,
    pub trim_newline: bool,
    pub clear: bool,
    /// Index of the first text argument; `None`: the text is stdin.
    pub text_from: Option<usize>,
}

/// Parse `wl-copy`'s arguments (without argv[0]).
pub fn parse_copy<'a>(args: &[&'a str]) -> Result<Copy, ArgError<'a>> {
    let mut c = Copy { selection: Selection::Clipboard, trim_newline: false, clear: false, text_from: None };
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        match a {
            "-p" | "--primary" => c.selection = Selection::Primary,
            "-n" | "--trim-newline" => c.trim_newline = true,
            "-c" | "--clear" => c.clear = true,
            // Ours outlives the call anyway: there is no owner process to keep.
            "-o" | "--paste-once" | "-f" | "--foreground" => {}
            "-t" | "--type" => {
                let t = args.get(i + 1).ok_or(ArgError::MissingValue(a))?;
                if !is_text_type(t) {
                    return Err(ArgError::NotText(t));
                }
                i += 1;
            }
            "-s" | "--seat" => {
                args.get(i + 1).ok_or(ArgError::MissingValue(a))?;
                i += 1;
            }
            "--" => {
                if i + 1 < args.len() {
                    c.text_from = Some(i + 1);
                }
                break;
            }
            _ if a.starts_with("--type=") => {
                let t = &a["--type=".len()..];
                if !is_text_type(t) {
                    return Err(ArgError::NotText(t));
                }
            }
            _ if a.starts_with("--seat=") => {}
            _ if a.starts_with('-') && a.len() > 1 => return Err(ArgError::Unsupported(a)),
            _ => {
                c.text_from = Some(i);
                break;
            }
        }
        i += 1;
    }
    Ok(c)
}

/// `wl-paste`'s command line.
#[derive(Copy, Clone, PartialEq, Eq, Debug)]
pub struct Paste {
    pub selection: Selection,
    pub no_newline: bool,
    pub list_types: bool,
    /// A non-text type was asked for: there is never one here.
    pub wants_other_type: bool,
}

/// Parse `wl-paste`'s arguments (without argv[0]).
pub fn parse_paste<'a>(args: &[&'a str]) -> Result<Paste, ArgError<'a>> {
    let mut p = Paste { selection: Selection::Clipboard, no_newline: false, list_types: false, wants_other_type: false };
    let mut i = 0;
    while i < args.len() {
        let a = args[i];
        match a {
            "-p" | "--primary" => p.selection = Selection::Primary,
            "-n" | "--no-newline" => p.no_newline = true,
            "-l" | "--list-types" => p.list_types = true,
            "-t" | "--type" => {
                let t = args.get(i + 1).ok_or(ArgError::MissingValue(a))?;
                p.wants_other_type |= !is_text_type(t);
                i += 1;
            }
            "-s" | "--seat" => {
                args.get(i + 1).ok_or(ArgError::MissingValue(a))?;
                i += 1;
            }
            _ if a.starts_with("--type=") => p.wants_other_type |= !is_text_type(&a["--type=".len()..]),
            _ if a.starts_with("--seat=") => {}
            _ => return Err(ArgError::Unsupported(a)),
        }
        i += 1;
    }
    Ok(p)
}

/// `wl-copy -n`: the text without one trailing newline.
#[must_use]
pub fn trim_newline(text: &[u8]) -> &[u8] {
    text.strip_suffix(b"\n").unwrap_or(text)
}

/// Does `wl-paste` (without `-n`) append a newline to `text`?
#[must_use]
pub fn paste_appends_newline(text: &[u8]) -> bool {
    !text.ends_with(b"\n")
}

/// The clipboard as a terminal types a paste: a line break (`\n` or `\r\n`)
/// is one CR, as the Enter key sends.
pub fn typed(text: &[u8]) -> impl Iterator<Item = u8> + '_ {
    text.iter().enumerate().filter_map(|(i, &b)| match b {
        b'\n' if i > 0 && text[i - 1] == b'\r' => None,
        b'\n' => Some(b'\r'),
        _ => Some(b),
    })
}

/// The pane `herdr-paste` pastes into.
///
/// herdr's focused pane when a keybinding ran it (`HERDR_ACTIVE_PANE_ID`), else
/// the pane it was typed in (`HERDR_PANE_ID`, set in every herdr pane's
/// environment), so it also works by hand.
#[must_use]
pub fn paste_pane<'a>(active: Option<&'a str>, own: Option<&'a str>) -> Option<&'a str> {
    active.filter(|p| !p.is_empty()).or_else(|| own.filter(|p| !p.is_empty()))
}

/// `herdr-paste`'s command line: `--stdout` (`-o`) prints the clipboard
/// instead of typing it.
pub fn parse_herdr_paste<'a>(args: &[&'a str]) -> Result<bool, ArgError<'a>> {
    let mut stdout = false;
    for &a in args {
        match a {
            "-o" | "--stdout" => stdout = true,
            _ => return Err(ArgError::Unsupported(a)),
        }
    }
    Ok(stdout)
}

/// herdr's API socket: `HERDR_SOCKET_PATH` (set in every pane and keybinding
/// command), else `<home>/.config/herdr/herdr.sock`; `None` means the default.
#[must_use]
pub fn herdr_socket(socket_path: Option<&str>) -> Option<&str> {
    socket_path.filter(|p| !p.is_empty())
}

/// How `herdr-paste` hands herdr the text.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Method {
    /// `pane.paste`, which only a herdr carrying Akuma's patch has
    /// (`userspace/copypaste/herdr-pane-paste.patch`): herdr pastes as a terminal
    /// does, bracketed (`ESC [200~ .. ESC [201~`) when the pane's program turned
    /// bracketed paste on. hx then inserts the text in any mode instead of
    /// running it as keys.
    Paste,
    /// `pane.send_text`, every herdr: the bytes as typed keys.
    SendText,
}

impl Method {
    const fn name(self) -> &'static str {
        match self {
            Self::Paste => "pane.paste",
            Self::SendText => "pane.send_text",
        }
    }
}

/// The request, one line of JSON, emitted in pieces to `out`.
///
/// The text goes to herdr over its socket rather than as an argument to
/// `herdr pane send-text`: an argument is readable by anyone in `ps` and
/// `/proc/<pid>/cmdline` while the CLI runs, and the clipboard is often a
/// password.
pub fn paste_request(method: Method, pane: &str, text: &[u8], out: &mut dyn FnMut(&[u8])) {
    out(br#"{"id":"herdr-paste","method":""#);
    out(method.name().as_bytes());
    out(br#"","params":{"pane_id":""#);
    json_escape(pane.as_bytes(), out);
    out(br#"","text":""#);
    json_escape(text, out);
    out(b"\"}}\n");
}

/// A JSON string body: `"` and `\` escaped, control bytes as `\u00XX`. Bytes
/// from 0x80 pass through; the caller has checked the text is UTF-8.
fn json_escape(s: &[u8], out: &mut dyn FnMut(&[u8])) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut start = 0;
    let mut u = *b"\\u0000";
    for (i, &b) in s.iter().enumerate() {
        let esc: &[u8] = match b {
            b'"' => b"\\\"",
            b'\\' => b"\\\\",
            0..0x20 => {
                u[4] = HEX[usize::from(b >> 4)];
                u[5] = HEX[usize::from(b & 15)];
                &u
            }
            _ => continue,
        };
        out(&s[start..i]);
        out(esc);
        start = i + 1;
    }
    out(&s[start..]);
}

/// herdr's one-line answer to a request.
#[derive(Debug, PartialEq, Eq)]
pub enum Reply<'a> {
    Ok,
    /// This herdr has no such method (a stock herdr asked for `pane.paste`).
    UnknownMethod,
    /// The error's `message`, or the whole line when it has none.
    Err(&'a str),
}

/// Read herdr's answer. A herdr without the method answers
/// `invalid_request: unknown variant `pane.paste`, expected one of ...`.
#[must_use]
pub fn paste_reply(line: &str) -> Reply<'_> {
    if line.contains(r#""result""#) {
        return Reply::Ok;
    }
    if line.contains("unknown variant") {
        return Reply::UnknownMethod;
    }
    let msg = line
        .split_once(r#""message":""#)
        .and_then(|(_, m)| m.split_once('"'))
        .map_or_else(|| line.trim_end(), |(m, _)| m);
    Reply::Err(msg)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn copy_args_as_herdr_and_hx_pass_them() {
        // herdr: `wl-copy --type text/plain;charset=utf-8`, text on stdin.
        let c = parse_copy(&["--type", "text/plain;charset=utf-8"]).unwrap();
        assert_eq!(c, Copy { selection: Selection::Clipboard, trim_newline: false, clear: false, text_from: None });
        // hx: `wl-copy --type text/plain`, and `-p` for the primary selection.
        assert_eq!(parse_copy(&["-p", "--type", "text/plain"]).unwrap().selection, Selection::Primary);
        assert!(parse_copy(&["--clear"]).unwrap().clear);
    }

    #[test]
    fn copy_text_from_arguments() {
        assert_eq!(parse_copy(&["-n", "hello", "world"]).unwrap().text_from, Some(1));
        assert_eq!(parse_copy(&["--", "-p"]).unwrap().text_from, Some(1), "after -- an option is text");
        assert_eq!(parse_copy(&["-"]).unwrap().text_from, Some(0), "a bare - is text");
    }

    #[test]
    fn copy_refuses_what_it_cannot_do() {
        assert_eq!(parse_copy(&["--type", "image/png"]), Err(ArgError::NotText("image/png")));
        assert_eq!(parse_copy(&["--type=image/png"]), Err(ArgError::NotText("image/png")));
        assert_eq!(parse_copy(&["-x"]), Err(ArgError::Unsupported("-x")));
        assert_eq!(parse_copy(&["-t"]), Err(ArgError::MissingValue("-t")));
    }

    #[test]
    fn paste_args() {
        let p = parse_paste(&["--type", "text/plain;charset=utf-8"]).unwrap();
        assert!(!p.wants_other_type && !p.no_newline);
        assert!(parse_paste(&["--no-newline"]).unwrap().no_newline);
        assert!(parse_paste(&["-l"]).unwrap().list_types);
        assert!(parse_paste(&["-t", "image/png"]).unwrap().wants_other_type, "image paste finds nothing");
        assert_eq!(parse_paste(&["--watch", "cat"]), Err(ArgError::Unsupported("--watch")));
    }

    #[test]
    fn newline_rules() {
        assert_eq!(trim_newline(b"a\n"), b"a");
        assert_eq!(trim_newline(b"a\n\n"), b"a\n", "only one");
        assert_eq!(trim_newline(b"a"), b"a");
        assert!(paste_appends_newline(b"a"));
        assert!(!paste_appends_newline(b"a\n"));
    }

    #[test]
    fn store_paths() {
        assert_eq!(store_dir(Some("/run/user/0")), "/run/user/0");
        assert_eq!(store_dir(Some("")), "/tmp");
        assert_eq!(store_dir(None), "/tmp");
        assert_eq!(Selection::Primary.file_name(), "akuma-clipboard-primary");
    }

    #[test]
    fn a_paste_types_line_breaks_as_cr() {
        let t: std::vec::Vec<u8> = typed(b"a\nb\r\nc\rd\t\n").collect();
        assert_eq!(t, b"a\rb\rc\rd\t\r");
    }

    #[test]
    fn paste_pane_prefers_the_focused_pane_then_our_own() {
        assert_eq!(paste_pane(Some("w1-2"), Some("w1-1")), Some("w1-2"));
        assert_eq!(paste_pane(None, Some("w1-1")), Some("w1-1"));
        assert_eq!(paste_pane(Some(""), Some("w1-1")), Some("w1-1"));
        assert_eq!(paste_pane(None, None), None);
        assert_eq!(herdr_socket(Some("/run/h.sock")), Some("/run/h.sock"));
        assert_eq!(herdr_socket(Some("")), None);
    }

    fn request(pane: &str, text: &[u8]) -> String {
        let mut v = Vec::new();
        paste_request(Method::SendText, pane, text, &mut |b| v.extend_from_slice(b));
        String::from_utf8(v).unwrap()
    }

    #[test]
    fn send_text_request_is_the_cli_s_request_and_escapes() {
        // What `herdr pane send-text w1-1 'hello secret\nline2'` sends (herdr 0.9.5),
        // with our id.
        assert_eq!(
            request("w1-1", b"hello secret\rline2"),
            "{\"id\":\"herdr-paste\",\"method\":\"pane.send_text\",\"params\":{\"pane_id\":\"w1-1\",\"text\":\"hello secret\\u000dline2\"}}\n"
        );
        let r = request("p", "a\"b\\c\u{1b}[A é\t".as_bytes());
        assert!(r.contains(r#""text":"a\"b\\c\u001b[A é\u0009"}"#), "{r}");
        let line = r.trim_end();
        assert_eq!(line.matches('\n').count(), 0, "one line");
    }

    #[test]
    fn herdr_paste_args() {
        assert_eq!(parse_herdr_paste(&[]), Ok(false));
        assert_eq!(parse_herdr_paste(&["--stdout"]), Ok(true));
        assert_eq!(parse_herdr_paste(&["-o"]), Ok(true));
        assert_eq!(parse_herdr_paste(&["-x"]), Err(ArgError::Unsupported("-x")));
    }

    #[test]
    fn paste_request_names_the_method() {
        let mut v = Vec::new();
        paste_request(Method::Paste, "w1:pD", b"a\rb", &mut |b| v.extend_from_slice(b));
        assert_eq!(
            String::from_utf8(v).unwrap(),
            "{\"id\":\"herdr-paste\",\"method\":\"pane.paste\",\"params\":{\"pane_id\":\"w1:pD\",\"text\":\"a\\u000db\"}}\n"
        );
    }

    #[test]
    fn paste_reply_reads_result_error_and_a_herdr_without_the_method() {
        assert_eq!(paste_reply("{\"id\":\"herdr-paste\",\"result\":{\"type\":\"ok\"}}\n"), Reply::Ok);
        assert_eq!(
            paste_reply(r#"{"id":"t","error":{"code":"pane_not_found","message":"pane w9 not found"}}"#),
            Reply::Err("pane w9 not found")
        );
        assert_eq!(paste_reply(""), Reply::Err(""));
        // What herdr 0.9.5 answers to `pane.paste` (2026-12-16, yoga7).
        assert_eq!(
            paste_reply(
                "{\"id\":\"x\",\"error\":{\"code\":\"invalid_request\",\"message\":\"invalid request: unknown variant `pane.paste`, expected one of `ping`\"}}"
            ),
            Reply::UnknownMethod
        );
    }
}
