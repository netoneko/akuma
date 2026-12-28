//! A box process on the caller's terminal.
//!
//! Two different jobs, because the two kinds of target have different
//! descriptors:
//!
//! * [`foreground`] waits for a container that `box` has just started with
//!   `SPAWN_STDIO_INHERIT`. It reads and writes `box`'s own descriptors 0-2, so
//!   there is nothing to copy.
//! * [`grab`] takes over a process that was started without a terminal (`-d`, a
//!   herd service). That one writes a kernel channel, and `sys_reattach` can only
//!   point it at another *channel*. `box`'s stdout is a pipe or a pty, so a helper
//!   that owns a channel does the reattach and `box` copies between the two.
//!   `docs/archive/BOX_OUTPUT_LOST_OVER_SSH.md`.

use alloc::format;
use alloc::string::String;
use akuma_tty::termios::{cc, flags, ioctl as req, sig};
use akuma_tty::Termios;
use libakuma::{
    close, exit, kill_signal, open, open_flags, poll, print, println, read_fd, syscall, waitpid_status, write_fd,
    PollFd, POLLIN,
};

/// The kernel's negated errno for "already attached" (`sys_reattach`).
const EBUSY: i32 = -16;
const EAGAIN: isize = -11;
const SIGPIPE: u32 = 13;

/// The hidden subcommand [`grab`] starts itself as.
pub const HELPER: &str = "__grab";

fn set_signal_ignored(signo: u32) {
    // The kernel's `struct sigaction`, whose first word is the handler: `SIG_IGN` and no flags.
    let ign = [1u64, 0, 0, 0];
    syscall(syscall::RT_SIGACTION, u64::from(signo), ign.as_ptr() as u64, 0, 8, 0, 0);
}

/// Run the freshly spawned foreground container `pid` to its end and return the
/// shell's exit code for it. `None`: the kernel refused the attach.
pub fn foreground(pid: u32) -> Option<i32> {
    // As `system(3)` does: `^C` is for the container, which shares the
    // terminal's process group, and `box` still has its exit code to report and
    // `--rm` to honour.
    set_signal_ignored(sig::SIGINT);
    set_signal_ignored(sig::SIGQUIT);
    // The descriptors are already the container's. This records who holds it
    // (a second `box grab` is told), hands it the window size, and is what
    // connects it at all on a kernel that predates `SPAWN_STDIO_INHERIT`.
    if libakuma::reattach(pid, false) != 0 {
        return None;
    }
    loop {
        // `waitpid_status`, not `waitpid`: a container killed by a signal
        // reported exit 0, so `box run img cmd && next` carried on after a crash.
        if let Some(st) = waitpid_status(pid) {
            return Some(st.shell_code());
        }
        libakuma::sleep_ms(50);
    }
}

// ── the terminal `box` runs on ──

fn ioctl(fd: i32, req: u32, arg: u64) -> i64 {
    syscall(syscall::IOCTL, fd as u64, u64::from(req), arg, 0, 0, 0) as i64
}

/// `fd`'s settings, or `None` when it is not a terminal.
fn tty_settings(fd: i32) -> Option<[u8; Termios::WIRE_LEN]> {
    let mut wire = [0u8; Termios::WIRE_LEN];
    (ioctl(fd, req::TCGETS, wire.as_mut_ptr() as u64) >= 0).then_some(wire)
}

/// Raw mode on descriptor 0 for the time of a grab, undone by [`RawTty::restore`].
/// Every key goes to the grabbed process, whose own line discipline edits,
/// echoes and turns `^C` into a signal; doing it here as well would do it twice.
struct RawTty {
    saved: [u8; Termios::WIRE_LEN],
}

/// The signals that end a grab. They are held back and looked for once a lap, so
/// the terminal can be restored and the helper reaped first (nobody else can: a
/// killed `box` would leave it a zombie).
const ENDING: u64 = 1 << (sig::SIGHUP - 1) | 1 << (sig::SIGINT - 1) | 1 << (libakuma::SIGTERM - 1);

impl RawTty {
    fn enter(saved: [u8; Termios::WIRE_LEN]) -> Self {
        let mut t = Termios::from_wire(&saved);
        t.iflag &= !(flags::ICRNL | flags::INLCR | flags::IGNCR | flags::ISTRIP | flags::IXON);
        t.oflag &= !flags::OPOST;
        t.lflag &= !(flags::ICANON | flags::ECHO | flags::ISIG | flags::IEXTEN);
        t.cc[cc::VMIN] = 1;
        t.cc[cc::VTIME] = 0;
        let wire = t.to_wire();
        ioctl(0, req::TCSETSW, wire.as_ptr() as u64);
        Self { saved }
    }

    fn restore(&self) {
        ioctl(0, req::TCSETSW, self.saved.as_ptr() as u64);
    }
}

// ── grab ──

fn hold_ending_signals() {
    let mask = ENDING;
    syscall(syscall::RT_SIGPROCMASK, 0 /* SIG_BLOCK */, &raw const mask as u64, 0, 8, 0, 0);
    set_signal_ignored(SIGPIPE); // a write to a closed descriptor 1 reports it instead
}

/// The held signal waiting to end this grab, if one is.
fn ending_signal() -> Option<u32> {
    let mut pending = 0u64;
    syscall(syscall::RT_SIGPENDING, &raw mut pending as u64, 8, 0, 0, 0, 0);
    let p = pending & ENDING;
    (p != 0).then(|| p.trailing_zeros() + 1)
}

/// The names `/proc/<pid>/fd/N` gives a descriptor served by the process's channel.
fn is_channel_fd(link: &str) -> bool {
    matches!(link, "/dev/stdin" | "/dev/stdout" | "/dev/stderr" | "/dev/tty")
}

/// Attach the caller's terminal, or pipe, to `target` until it exits.
pub fn grab(target: u32, force: bool) -> ! {
    // A process started in the foreground has its starter's descriptors, and a
    // channel swap would change nothing it reads or writes.
    let fd_name = |n: u32| libakuma::readlink(&format!("/proc/{target}/fd/{n}"));
    if let (Some(i), Some(o)) = (fd_name(0), fd_name(1)) {
        if !is_channel_fd(&i) && !is_channel_fd(&o) {
            println(&format!("box grab: PID {target} was started with its own terminal or files (stdin {i}, stdout {o}); there is nothing to take over"));
            exit(1);
        }
    }

    let tty = tty_settings(1).and(tty_settings(0));
    let mut winsz = [0u16; 4]; // rows, cols, two pixel sizes
    if tty.is_some() {
        ioctl(0, req::TIOCGWINSZ, winsz.as_mut_ptr() as u64);
    }
    println(&format!("box: grabbing PID {target}"));

    let numbers = [target, u32::from(force), libakuma::getpid() as u32, u32::from(winsz[0]), u32::from(winsz[1])];
    let words: alloc::vec::Vec<String> = numbers.iter().map(|n| format!("{n}")).collect();
    let mut argv = alloc::vec![HELPER];
    argv.extend(words.iter().map(String::as_str));
    let exe = libakuma::readlink("/proc/self/exe").unwrap_or_else(|| String::from("/bin/box"));
    let flags = if tty.is_some() { libakuma::SPAWN_FLAG_PTY } else { 0 };
    let spawned = libakuma::spawn_channel(&exe, Some(&argv), None, &[], flags);
    let Some(helper) = spawned else {
        println(&format!("box grab: cannot start {exe}"));
        exit(1);
    };

    hold_ending_signals();
    let raw = tty.map(RawTty::enter);
    let ended_by = copy(helper.pid, helper.stdout_fd as i32);
    if let Some(r) = &raw {
        r.restore();
    }
    if !matches!(ended_by, End::Channel) {
        kill_signal(helper.pid, libakuma::SIGTERM);
    }
    let code = loop {
        if let Some(st) = waitpid_status(helper.pid) {
            break st.shell_code();
        }
        libakuma::sleep_ms(10);
    };
    exit(match ended_by {
        End::Channel => code,
        End::NoReader => 1,
        End::Signal(signo) => 128 + signo as i32,
    })
}

/// Why [`copy`] stopped.
enum End {
    /// The helper exited and everything it relayed has been copied.
    Channel,
    /// Descriptor 1 takes no more: the terminal or the pipe's reader is gone.
    NoReader,
    /// One of [`ENDING`] arrived.
    Signal(u32),
}

/// Copy the helper's channel to descriptor 1 and descriptor 0 to the helper's
/// stdin, until the channel ends. End of input only stops the second half: the
/// grabbed process keeps running, and its output keeps coming.
fn copy(helper: u32, from: i32) -> End {
    let mut buf = [0u8; 16 * 1024];
    let mut keys = [0u8; 1024];
    let (mut at, mut len) = (0usize, 0usize);
    let to = open(&format!("/proc/{helper}/fd/0"), open_flags::O_WRONLY);
    let mut input = to >= 0;
    let end = loop {
        let mut fds = [PollFd { fd: from, events: POLLIN, revents: 0 }, PollFd { fd: 0, events: POLLIN, revents: 0 }];
        let watch = if input && at == len { 2 } else { 1 };
        // Input the target has no room for is retried shortly; the long wait is
        // for a signal, which `poll` does not report while it is blocked.
        poll(&mut fds[..watch], if at < len { 10 } else { 100 });
        if fds[0].revents != 0 {
            match read_fd(from, &mut buf) {
                n if n > 0 => {
                    if !write_all(1, &buf[..n as usize]) {
                        break End::NoReader;
                    }
                }
                EAGAIN => {}
                _ => break End::Channel,
            }
        }
        if fds[1].revents != 0 {
            (at, len) = (0, read_fd(0, &mut keys).max(0) as usize);
            input = len > 0;
        }
        if at < len {
            match write_fd(to, &keys[at..len]) {
                n if n > 0 => at += n as usize,
                0 | EAGAIN => {}
                _ => (at, len, input) = (0, 0, false),
            }
        }
        if let Some(signo) = ending_signal() {
            break End::Signal(signo);
        }
    };
    close(to);
    end
}

fn write_all(fd: i32, mut data: &[u8]) -> bool {
    while !data.is_empty() {
        match write_fd(fd, data) {
            n if n > 0 => data = &data[n as usize..],
            EAGAIN => libakuma::sleep_ms(5),
            _ => return false,
        }
    }
    true
}

/// [`grab`]'s other half: lends its channel to the target and stays for as long
/// as both the target and `box` do. Its exit is what tells the kernel to discard
/// what the target writes from then on.
pub fn helper(args: libakuma::Args) -> ! {
    let mut n = [0u32; 5];
    for (slot, a) in n.iter_mut().zip(args) {
        *slot = a.parse().unwrap_or(0);
    }
    let [target, force, parent, rows, cols] = n;
    if rows != 0 && cols != 0 {
        // `reattach` passes this on to the target.
        libakuma::set_terminal_size(1, cols as u16, rows as u16);
    }
    match libakuma::reattach(target, force != 0) {
        0 => {}
        EBUSY => {
            println(&format!("box grab: PID {target} is already attached. Use -d to detach it and take over."));
            exit(1);
        }
        _ => {
            print("box grab: failed to reattach\n");
            exit(1);
        }
    }
    while is_running(target) {
        if !is_running(parent) {
            exit(0); // `box` was killed outright and could not end this process
        }
        libakuma::sleep_ms(100);
    }
    println("box grab: process exited");
    exit(0);
}

/// Whether `pid`, which need not be a child of this process, still runs. A
/// zombie does not: a detached container's is never reaped, so asking only
/// whether the pid exists would keep a grab open forever.
fn is_running(pid: u32) -> bool {
    if kill_signal(pid, 0) != 0 {
        return false;
    }
    let fd = open(&format!("/proc/{pid}/stat"), open_flags::O_RDONLY);
    if fd < 0 {
        return true; // no /proc in this box
    }
    let mut buf = [0u8; 128];
    let n = read_fd(fd, &mut buf).max(0) as usize;
    close(fd);
    // `pid (name) S ...`, where the name may itself contain a parenthesis.
    let state = buf[..n].iter().rposition(|&c| c == b')').and_then(|p| buf.get(p + 2));
    state != Some(&b'Z')
}
