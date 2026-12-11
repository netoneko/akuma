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

/// The pane `herdr-paste` types into: herdr's focused pane when a keybinding ran
/// it (`HERDR_ACTIVE_PANE_ID`), else the pane it was typed in (`HERDR_PANE_ID`,
/// set in every herdr pane's environment), so it also works by hand.
pub fn paste_pane<'a>(active: Option<&'a str>, own: Option<&'a str>) -> Option<&'a str> {
    active.filter(|p| !p.is_empty()).or_else(|| own.filter(|p| !p.is_empty()))
}

/// herdr's CLI: `HERDR_BIN_PATH` from a keybinding, else `/bin/herdr`.
pub fn herdr_bin(bin_path: Option<&str>) -> &str {
    bin_path.filter(|p| !p.is_empty()).unwrap_or("/bin/herdr")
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
        assert_eq!(herdr_bin(Some("/usr/bin/herdr")), "/usr/bin/herdr");
        assert_eq!(herdr_bin(None), "/bin/herdr");
        assert_eq!(herdr_bin(Some("")), "/bin/herdr");
    }
}
