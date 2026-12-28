//! Host tests for the `/proc` wire formats.
//!
//! These pin the things that fail *silently*: a field count, a field position,
//! a truncation boundary and a trailing NUL. Every one of them is invisible to
//! the kernel that gets it wrong and visible only as `ps` printing nothing, or
//! printing a plausible wrong number.

extern crate std;

use std::string::{String, ToString};
use std::vec::Vec;
use std::format;

use super::*;

fn stat_of(pid: u32, ppid: u32, name: &str, state: ProcState, us: u64) -> ProcStat<'_> {
    ProcStat { pid, ppid, state, name, cpu_time_us: us, num_threads: 1, uid: 0, gid: 0, groups: &[], processor: 0, switch_ins: None, size_pages: 0, resident_pages: 0 }
}

fn render_stat_str(p: &ProcStat) -> String {
    let mut buf = [0u8; STAT_LINE_MAX];
    let n = render_pid_stat(p, &mut buf);
    String::from_utf8(buf[..n].to_vec()).unwrap()
}

/// `vsize` is field 23 in bytes and `rss` field 24 in pages: what `top` shows as VSZ. `status` says both in kB.
#[test]
fn memory_is_in_the_units_linux_uses() {
    let p = ProcStat { size_pages: 100, resident_pages: 7, ..stat_of(5, 1, "/bin/x", ProcState::Running, 0) };
    let line = render_stat_str(&p);
    let f: Vec<&str> = line.split_whitespace().collect();
    assert_eq!((f[22], f[23], f[24]), ("409600", "7", "0"));
    let mut buf = [0u8; STATUS_MAX];
    let n = render_status(&p, &mut buf);
    let text = String::from_utf8(buf[..n].to_vec()).unwrap();
    assert!(text.contains("VmSize:\t400 kB\nVmRSS:\t28 kB\n"), "{text}");
}

/// `processor` is field 39 (`taskset`-style tools and `top`'s `P` column read it).
#[test]
fn stat_line_reports_the_core_in_field_39() {
    let mut p = stat_of(42, 7, "/bin/busybox", ProcState::Running, 0);
    p.processor = 5;
    let line = render_stat_str(&p);
    let fields: Vec<&str> = line.trim_end().split(' ').collect();
    assert_eq!(fields.len(), 44);
    assert_eq!(fields[38], "5");
}

/// The whole reason the crate exists: `ps` finds `utime` by counting to field
/// 14, so the count and the positions are the contract.
#[test]
fn stat_line_has_the_44_fields_ps_counts_through() {
    let p = stat_of(42, 7, "/bin/busybox", ProcState::Running, 0);
    let line = render_stat_str(&p);
    let line = line.trim_end_matches('\n');
    let fields: Vec<&str> = line.split(' ').collect();
    assert_eq!(fields.len(), 44, "field count changed: {line}");
    assert_eq!(fields[0], "42", "field 1 is pid");
    assert_eq!(fields[1], "(busybox)", "field 2 is (comm)");
    assert_eq!(fields[2], "R", "field 3 is state");
    assert_eq!(fields[3], "7", "field 4 is ppid");
}

/// Field 14 is `utime`, in jiffies. This is the number `ps` prints as TIME, and
/// getting the *position* wrong is how it prints someone else's.
#[test]
fn utime_is_field_14_in_jiffies() {
    // 2.5 seconds of CPU = 250 jiffies at 100 Hz.
    let p = stat_of(1, 0, "sshd", ProcState::Running, 2_500_000);
    let line = render_stat_str(&p);
    let fields: Vec<&str> = line.trim_end().split(' ').collect();
    assert_eq!(fields[13], "250", "utime must be field 14 (0-indexed 13)");
    assert_eq!(fields[14], "0", "stime (field 15) is 0: no user/system split");
}

#[test]
fn sub_jiffy_cpu_time_reports_zero_not_a_rounded_up_tick() {
    let p = stat_of(1, 0, "sh", ProcState::Running, JIFFY_US - 1);
    assert_eq!(p.utime_jiffies(), 0);
}

/// `pgrp` and `session` are the pid: no process groups on either kernel, so
/// every process leads its own — the same answer `getpgrp`/`getsid` give.
#[test]
fn pgrp_and_session_report_the_pid_itself() {
    let p = stat_of(99, 1, "sh", ProcState::Running, 0);
    let line = render_stat_str(&p);
    let fields: Vec<&str> = line.trim_end().split(' ').collect();
    assert_eq!(fields[4], "99", "pgrp");
    assert_eq!(fields[5], "99", "session");
}

#[test]
fn state_chars_match_what_ps_expects() {
    for (state, want) in [
        (ProcState::Running, 'R'),
        (ProcState::Sleeping, 'S'),
        (ProcState::Zombie(0), 'Z'),
    ] {
        assert_eq!(state.stat_char(), want);
        let p = stat_of(1, 0, "x", state, 0);
        let line = render_stat_str(&p);
        assert_eq!(line.split(' ').nth(2).unwrap(), want.to_string());
    }
}

/// `comm` is the **basename**, not the path — `ps` prints this directly, and a
/// full path in the COMMAND column is how you notice.
#[test]
fn comm_is_the_basename() {
    assert_eq!(stat_of(1, 0, "/bin/busybox", ProcState::Running, 0).comm(), "busybox");
    assert_eq!(stat_of(1, 0, "busybox", ProcState::Running, 0).comm(), "busybox");
    assert_eq!(stat_of(1, 0, "/a/b/c/d", ProcState::Running, 0).comm(), "d");
}

#[test]
fn comm_truncates_to_15_bytes() {
    let p = stat_of(1, 0, "/bin/aaaaaaaaaaaaaaaaaaaaaaaaaaaa", ProcState::Running, 0);
    assert_eq!(p.comm().len(), COMM_LEN);
    assert_eq!(p.comm(), "aaaaaaaaaaaaaaa");
}

/// Truncation must land on a char boundary or the `&str` slice panics — a
/// kernel panic reachable from any program that names itself in UTF-8.
#[test]
fn comm_truncation_does_not_split_a_utf8_character() {
    // 'é' is two bytes: eight of them is 16 bytes, so the 15-byte cut lands
    // inside the eighth character.
    let name = "éééééééé";
    assert_eq!(name.len(), 16);
    let p = stat_of(1, 0, name, ProcState::Running, 0);
    let comm = p.comm();
    assert!(comm.len() <= COMM_LEN);
    assert_eq!(comm, "ééééééé", "trimmed to the boundary below 15");
}

/// A `comm` containing a space or a paren is what makes the 44-field split
/// ambiguous on real Linux; record what this renderer actually does rather than
/// pretending the case cannot arise.
#[test]
fn comm_with_a_space_is_a_known_ambiguity() {
    let p = stat_of(1, 0, "my prog", ProcState::Running, 0);
    let line = render_stat_str(&p);
    // Linux has the same property; `ps` scans for the *last* ')' rather than
    // splitting blindly. Pinned so a future change to quote it is deliberate.
    assert!(line.starts_with("1 (my prog) R "));
    assert_eq!(line.trim_end().split(' ').count(), 45, "the space adds a field");
}

#[test]
fn status_carries_the_lines_libcap_ng_reads() {
    let p = stat_of(3, 1, "/bin/sh", ProcState::Sleeping, 0);
    let mut buf = [0u8; STATUS_MAX];
    let n = render_status(&p, &mut buf);
    let text = core::str::from_utf8(&buf[..n]).unwrap();
    assert!(text.starts_with("Name:\tsh\n"));
    assert!(text.contains("State:\tS (sleeping)\n"));
    assert!(text.contains("Pid:\t3\n"));
    assert!(text.contains("PPid:\t1\n"));
    for line in ["CapInh:", "CapPrm:", "CapEff:", "CapBnd:", "CapAmb:"] {
        assert!(text.contains(line), "missing {line} — libcap-ng reads these");
    }
    assert!(text.contains(CAP_FULL_MASK));
    assert!(!text.contains("ExitCode:"), "only a zombie reports one");
}

#[test]
fn a_zombie_reports_its_exit_code_in_status() {
    let p = stat_of(3, 1, "sh", ProcState::Zombie(7), 0);
    let mut buf = [0u8; STATUS_MAX];
    let n = render_status(&p, &mut buf);
    let text = core::str::from_utf8(&buf[..n]).unwrap();
    assert!(text.contains("State:\tZ (zombie)\n"));
    assert!(text.ends_with("ExitCode:\t7\n"));
}

#[test]
fn status_reports_switch_ins_only_when_known() {
    let mut p = stat_of(5, 1, "herd", ProcState::Sleeping, 0);
    let mut buf = [0u8; STATUS_MAX];
    let n = render_status(&p, &mut buf);
    assert!(!core::str::from_utf8(&buf[..n]).unwrap().contains("switch_ins"));
    p.switch_ins = Some(1234);
    let n = render_status(&p, &mut buf);
    assert!(core::str::from_utf8(&buf[..n]).unwrap().contains("\nswitch_ins:\t1234\n"));
}

#[test]
fn status_fits_in_its_declared_maximum() {
    let mut p = stat_of(u32::MAX, u32::MAX, "aaaaaaaaaaaaaaaaaaaaaaaa", ProcState::Zombie(-1), 0);
    p.switch_ins = Some(u64::MAX);
    let mut buf = [0u8; STATUS_MAX];
    let n = render_status(&p, &mut buf);
    assert!(n < STATUS_MAX, "STATUS_MAX must not be a truncation point");
}

#[test]
fn stat_line_fits_in_its_declared_maximum() {
    let p = stat_of(u32::MAX, u32::MAX, "aaaaaaaaaaaaaaaaaaaaaa", ProcState::Running, u64::MAX);
    let mut buf = [0u8; STAT_LINE_MAX];
    let n = render_pid_stat(&p, &mut buf);
    assert!(n < STAT_LINE_MAX, "STAT_LINE_MAX must not be a truncation point");
}

/// Every element is NUL-terminated **including the last** — `ps` splits on NUL,
/// so a missing final one merges the last argument into the reader's buffer.
#[test]
fn cmdline_nul_terminates_every_element() {
    let p = stat_of(1, 0, "/bin/sh", ProcState::Running, 0);
    let args: [&[u8]; 3] = [b"sh", b"-c", b"echo hi"];
    let mut buf = [0u8; 64];
    let n = render_cmdline(&p, args, &mut buf);
    assert_eq!(&buf[..n], b"sh\0-c\0echo hi\0");
}

/// An empty argv falls back to the name rather than emitting nothing: a truly
/// empty `cmdline` is how Linux marks a kernel thread, and `ps` then brackets
/// the name.
#[test]
fn cmdline_falls_back_to_the_name_when_argv_is_empty() {
    let p = stat_of(1, 0, "/bin/sshd", ProcState::Running, 0);
    let args: [&[u8]; 0] = [];
    let mut buf = [0u8; 64];
    let n = render_cmdline(&p, args, &mut buf);
    assert_eq!(&buf[..n], b"/bin/sshd\0");
}

#[test]
fn cmdline_truncates_rather_than_overflowing() {
    let p = stat_of(1, 0, "x", ProcState::Running, 0);
    let args: [&[u8]; 2] = [b"aaaaaaaa", b"bbbbbbbb"];
    let mut buf = [0u8; 4];
    let n = render_cmdline(&p, args, &mut buf);
    assert_eq!(n, 4);
    assert_eq!(&buf[..n], b"aaaa");
}

#[test]
fn a_zero_length_buffer_writes_nothing_rather_than_panicking() {
    let p = stat_of(1, 0, "x", ProcState::Running, 0);
    let args: [&[u8]; 1] = [b"x"];
    assert_eq!(render_cmdline(&p, args, &mut []), 0);
    assert_eq!(render_pid_stat(&p, &mut []), 0);
    assert_eq!(render_status(&p, &mut []), 0);
}

// ---------------------------------------------------------------------------
// `statm` and `maps` (2026-09-07, added for the amd64 port).
// ---------------------------------------------------------------------------

/// Seven fields, in Linux's order, with `lib` and `dt` hardcoded to 0 as Linux
/// itself does. The field *count* is the part `ps`/`top` depend on.
#[test]
fn statm_has_seven_fields_in_linux_order() {
    let mut buf = [0u8; STATM_MAX];
    let n = render_statm(100, 42, 7, 9, 30, &mut buf);
    let line = core::str::from_utf8(&buf[..n]).unwrap();
    assert_eq!(line, "100 42 7 9 0 30 0\n");
    assert_eq!(line.trim_end().split(' ').count(), 7);
}

#[test]
fn statm_fits_its_advertised_maximum() {
    let mut buf = [0u8; STATM_MAX];
    let n = render_statm(u64::MAX, u64::MAX, u64::MAX, u64::MAX, u64::MAX, &mut buf);
    assert!(n <= STATM_MAX, "{n} > {STATM_MAX}");
    // Not truncated: the last byte written is the newline.
    assert_eq!(buf[n - 1], b'\n');
}

/// The exact shape `sscanf("%lx-%lx", …)` reads — lower-case hex, no `0x`, a
/// hyphen between. Redis's `smaps_get_shared_dirty` is one such parser and it
/// silently reads zero from anything else.
#[test]
fn maps_line_is_scannable_hex() {
    let mut buf = [0u8; MAPS_LINE_MAX];
    let n = render_maps_line(0x1_0000_0000, 0x1_0000_2000, true, true, false, true, "", &mut buf);
    let line = core::str::from_utf8(&buf[..n]).unwrap();
    assert_eq!(&line[..19], "100000000-100002000");
    assert!(!line.contains("0x"), "addresses must not be 0x-prefixed: {line}");
    assert!(line.contains(" rw-p "), "{line}");
    assert!(line.ends_with('\n'));
}

/// All sixteen permission combinations render as four characters, and the
/// fourth is the private/shared flag rather than a permission.
#[test]
fn maps_permission_field_covers_every_combination() {
    for bits in 0u8..16 {
        let read = bits & 1 != 0;
        let write = bits & 2 != 0;
        let exec = bits & 4 != 0;
        let private = bits & 8 != 0;
        let mut buf = [0u8; MAPS_LINE_MAX];
        let n = render_maps_line(0x1000, 0x2000, read, write, exec, private, "", &mut buf);
        let line = core::str::from_utf8(&buf[..n]).unwrap();
        let perms = line.split(' ').nth(1).unwrap();
        assert_eq!(perms.len(), 4, "{line}");
        assert_eq!(&perms[0..1], if read { "r" } else { "-" });
        assert_eq!(&perms[1..2], if write { "w" } else { "-" });
        assert_eq!(&perms[2..3], if exec { "x" } else { "-" });
        assert_eq!(&perms[3..4], if private { "p" } else { "s" }, "{line}");
    }
}

/// A short buffer truncates rather than panicking — the property every
/// renderer here shares, and the reason they all take `&mut [u8]`.
#[test]
fn maps_and_statm_truncate_rather_than_panicking() {
    assert_eq!(render_statm(1, 2, 3, 4, 5, &mut []), 0);
    assert_eq!(render_maps_line(1, 2, true, true, true, true, "x", &mut []), 0);
    let mut small = [0u8; 4];
    assert_eq!(render_maps_line(0x1000, 0x2000, true, false, false, true, "", &mut small), 4);
}

/// A path that would overrun the advertised maximum is truncated, not written
/// past the buffer. `MAPS_LINE_MAX` is a promise about a *bounded* path.
#[test]
fn maps_line_fits_its_maximum_for_a_bounded_path() {
    let path = "/a/reasonably/long/path/to/some/mapped/file/on/disk/with/more";
    assert!(path.len() <= 128);
    let mut buf = [0u8; MAPS_LINE_MAX];
    let n = render_maps_line(usize::MAX, usize::MAX, true, true, true, false, path, &mut buf);
    assert!(n <= MAPS_LINE_MAX);
    assert_eq!(buf[n - 1], b'\n', "line was truncated: {:?}", core::str::from_utf8(&buf[..n]));
}

#[test]
fn status_reports_a_dropped_process_with_no_capabilities() {
    let mut p = stat_of(9, 1, "redis-server", ProcState::Sleeping, 0);
    p.uid = 999;
    p.gid = 1000;
    p.groups = &[1000, 50];
    let mut buf = [0u8; STATUS_MAX];
    let n = render_status(&p, &mut buf);
    let text = core::str::from_utf8(&buf[..n]).unwrap();
    assert!(text.contains("Uid:\t999\t999\t999\t999\n"));
    assert!(text.contains("Gid:\t1000\t1000\t1000\t1000\n"));
    assert!(text.contains("Groups:\t1000 50 \n"), "Linux's trailing-space format");
    assert!(text.contains(&format!("CapEff:\t{CAP_EMPTY_MASK}\n")));
    assert!(text.contains(&format!("CapPrm:\t{CAP_EMPTY_MASK}\n")));
    assert!(text.contains(&format!("CapBnd:\t{CAP_FULL_MASK}\n")), "bounding set is not lost");
}

#[test]
fn status_fits_with_the_maximum_group_list() {
    let groups = [u32::MAX; 32];
    let mut p = stat_of(u32::MAX, u32::MAX, "a-very-long-name", ProcState::Zombie(i32::MIN), u64::MAX);
    p.uid = u32::MAX;
    p.gid = u32::MAX;
    p.groups = &groups;
    let mut buf = [0u8; STATUS_MAX];
    let n = render_status(&p, &mut buf);
    let text = core::str::from_utf8(&buf[..n]).unwrap();
    assert!(text.ends_with('\n') && text.contains("ExitCode:"), "nothing truncated: {n} bytes");
}

// ---------------- /proc/<pid>/auxv (PHASE-2-PROCFS) ----------------
// The pair stream fails silently in a way byte offsets notice: a missing
// terminator reads as one more entry whose key is the previous value, a
// partial pair reads a value as a key, and a big-endian pair stream on a
// little-endian reader turns every key into garbage. All three are invisible
// to the kernel that commits them and visible only as HotSpot or a debugger
// parsing nonsense.

#[test]
fn auxv_renders_pairs_native_terminated() {
    let entries = [(6u64, 4096u64), (33, 0xffff_ffff_ffff_f000)];
    let mut buf = [0u8; AUXV_MAX];
    let n = render_auxv(&entries, &mut buf);
    assert_eq!(n, 3 * 16, "two pairs + the AT_NULL terminator");
    let words = |i: usize| u64::from_ne_bytes(buf[i * 8..i * 8 + 8].try_into().unwrap());
    assert_eq!((words(0), words(1)), (6, 4096));
    assert_eq!((words(2), words(3)), (33, 0xffff_ffff_ffff_f000));
    assert_eq!((words(4), words(5)), (0, 0), "AT_NULL pair rendered");
}

#[test]
fn auxv_truncates_by_whole_pairs() {
    let entries = [(6u64, 4096u64), (17, 100), (9, 0x1000)];
    let mut buf = [0u8; 16 + 16 + 15]; // room for two pairs, not three
    let n = render_auxv(&entries, &mut buf);
    assert_eq!(n, 32, "the third pair is dropped whole, never split");
    let mut min = [0u8; 8];
    let n0 = render_auxv(&entries, &mut min);
    assert_eq!(n0, 0, "a buffer that cannot hold the terminator renders nothing");
}

#[test]
fn auxv_of_an_empty_table_is_just_the_terminator() {
    let mut buf = [0u8; AUXV_MAX];
    let n = render_auxv(&[], &mut buf);
    assert_eq!(n, 16);
    assert!(buf[..16].iter().all(|&b| b == 0));
}

fn render_syscall_str(entry: Option<(u64, [u64; 6])>) -> String {
    let mut buf = [0u8; SYSCALL_MAX];
    let n = render_syscall(entry, &mut buf);
    String::from_utf8(buf[..n].to_vec()).unwrap()
}

/// `proc(5)`: number, six arguments, sp, pc; `running` outside a call.
#[test]
fn syscall_file_has_nine_fields_or_says_running() {
    assert_eq!(render_syscall_str(None), "running\n");
    let line = render_syscall_str(Some((202, [0x7f00_dead_beef, 0x80, 2, 0, 0, 0])));
    assert_eq!(line, "202 0x7f00deadbeef 0x80 0x2 0x0 0x0 0x0 0x0 0x0\n");
    assert_eq!(line.trim_end().split(' ').count(), 9);
}

/// The longest line fits the advertised buffer.
#[test]
fn syscall_file_fits_its_buffer() {
    let line = render_syscall_str(Some((u64::MAX - 1, [u64::MAX; 6])));
    assert!(line.ends_with('\n'), "{line:?}");
    assert!(line.len() <= SYSCALL_MAX);
}

#[test]
fn stat_and_status_report_the_thread_count() {
    let mut p = stat_of(9, 1, "spin3", ProcState::Running, 3_000_000);
    p.num_threads = 4;
    let mut b = [0u8; STAT_LINE_MAX];
    let n = render_pid_stat(&p, &mut b);
    let line = core::str::from_utf8(&b[..n]).unwrap();
    let f: Vec<&str> = line.split(' ').collect();
    assert_eq!(f[13], "300", "utime in jiffies: {line}");
    assert_eq!(f[19], "4", "num_threads is field 20: {line}");
    let mut s = [0u8; STATUS_MAX];
    let n = render_status(&p, &mut s);
    assert!(core::str::from_utf8(&s[..n]).unwrap().contains("Threads:\t4\n"));
    p.num_threads = 0;
    let n = render_pid_stat(&p, &mut b);
    assert_eq!(core::str::from_utf8(&b[..n]).unwrap().split(' ').nth(19), Some("1"), "never fewer than 1");
}
