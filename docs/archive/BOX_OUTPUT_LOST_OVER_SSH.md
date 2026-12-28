# The output of a program in a box was lost over ssh (fixed 2026-12-28)

## Symptom

`box run`, `box open`, `box use -i` and `box grab` printed nothing from the program inside, over ssh, with a terminal
and without one. `box`'s own lines arrived and the exit codes were right. `scripts/box_amd64_suite.py` failed 8 of 15
checks; it passed when it was written (2026-10-13).

## Cause

`box` started the program with `SPAWN_EXT`, which gives a child a kernel channel for its standard streams, and then
called `reattach`, which replaces the child's channel with **the caller's** (`reattach_process_ext`,
`crates/akuma-exec/src/process/exec.rs`). That delivers the output only while the caller's own descriptor 1 is that
channel.

It stopped being so with `811456e5` (2026-11-05): sshd was built with `libakuma/linux-abi`, so a session's shell became
a `fork` + `execve` child with pipes for its streams (and since `53e06880`, 2026-11-12, a pty for `-tt`). A forked child
inherits `Process::channel` from its parent, so `box`'s channel became **sshd's**, the one herd reads. The output was
not dropped: it was in `/var/log/herd/sshd.log`.

Proved both ways on one kernel: the missing lines were in that log, and the same image with only sshd rebuilt without
`linux-abi` passed the suite 15 of 15.

## Fix

**A foreground container inherits the caller's descriptors 0, 1 and 2**, whatever they are, as after `fork` + `exec`.
`SpawnOptions::flags` bit 2 (`SPAWN_STDIO_INHERIT`) asks for it; `spawn_process_named` takes a `Stdio` (`Own`, `Attach`,
`Inherit`) and copies the three entries through `FdTable::stdio_copy`. On a pty the child also gets the caller's
controlling terminal and process group, so `^C` reaches it. `box run`, `box open`, `box use -i` and the `RUN` steps of
`box build` use it.

Detached containers and herd's services keep the channel: nobody's descriptors outlive the command that started them,
and herd's logs and `box grab` read that channel.

**`box grab` runs a helper** (`userspace/box/src/attach.rs`). A process that already runs, with children that hold their
own copies of its descriptors, cannot be given new ones; but its channel can be handed over. So `box` starts itself once
more with a channel of its own (`__grab`), the helper calls `reattach`, and `box` copies between that channel and its own
descriptors. With a terminal, `box` puts its side in raw mode and the helper's channel is the terminal. The kernel's
swapping descriptors 0-2 of the target was rejected: children would keep the old ones, and a grabber that dies would
leave the container a broken pipe to write to.

Copying in `box` for the foreground case too was rejected: the program would see a channel instead of the caller's file
or pty, and stdout and stderr would arrive merged.

### Found while testing it

- **`box run ... >> file` wrote into the container.** An `O_APPEND` write went by path, and a boxed writer resolves the
  path in its own mounts: the lines landed in a new file of that name inside the container and the caller's file got
  none. It goes by inode now when the path does not lead to the descriptor's mount (`append_open_file`,
  `Filesystem::append_by_inode`, atomic on ext2).
- **A grabbed shell loop answered one line late** (`while read x`, busybox ash). `read` of one byte moves the whole line
  into the line discipline, and `poll` only asked the channel, so the rest of the line looked unreadable until the next
  one was typed. `poll` asks the line discipline too.
- **A second grab was refused forever** (`already attached`) when the first holder was a zombie nobody reaps. A zombie
  holds nothing.
- `paws` started `sh`/`dash` the same broken way and lost their output; it uses `libakuma::spawn_inherit`.

## Checked

amd64 (`headless`, KVM, 2 cores): the suite, 8 failed before and 19 of 19 pass after, four new checks included. By hand,
over ssh: stdout and stderr to different files; `>`, `>>` and a file of the same name in the container; a shared offset
(`{ echo; box run; echo; } > f`); pipes in and out; stdin over ssh with `-i` and from a file; 8.5 MB of output compared
byte for byte; 20 short-lived runs in a row; exit by signal (137); a reader that leaves early; a closed descriptor 1;
`box build` output; a box in a box; a detached container grabbed, killed and grabbed again; a herd service in a box, its
log and a grab of it. With `ssh -tt`: `tty`, the window size, `^C` to a program and to a job of a shell in the box, line
editing, a grab taken over with `-d`, the terminal's settings afterwards, a dropped connection. On the serial console:
`box use -i` with output and typing, and `box grab`.

AArch64 (QEMU TCG, 2 cores): the suite 19 of 19, and the same checks except the serial console.

Not tested: real hardware, Firecracker, the Denver kernel's boxes, the rump devbox, a full-screen program in a grab.

## Still open (`proposals/FUTURE_WORK.md`, "Boxes")

- A container that writes to an image file without `O_TRUNC` changes the image for every container. Seen while
  testing appends; older than this work.
- A detached container that prints more than 1 MiB with nobody attached stops until it is grabbed.
- After a grab of a herd service ends, the service's output no longer reaches herd's log.
