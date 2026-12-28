# Boxes in real use: what worked and what we patched

2026-12-28, yoga7. Two development images for the gym's agents (`experiments/oofbox` there): Alpine + bash, curl, git, GCC and Rust, and the same plus RustPython compiled inside the first. Every row was run on the machine.

## Worked as it was

| feature | how it was used |
|---|---|
| `FROM` a registry image | `alpine:latest`, token, manifest list, layer |
| `RUN` | `apk add` of 52 packages (700 MB), `cargo build` |
| `COPY`, `WORKDIR`, `ENV`, `CMD` | files and whole trees; the settings reach later steps and `box run` |
| Build cache | a changed step reruns, the ones before it do not |
| `FROM` a local image, multi-stage | the second image starts from the first |
| A failing step | stops the build, names the command and its code |
| `box run --rm`, exit code, `-e` | 7 comes back as 7 |
| A fresh root each run | a file written in one run is not in the next |
| Isolation | the host's `/root`, `/etc/sshd`, GPU and disk nodes are not visible |
| Rust in a box | offline rebuild with LTO in 1.4 s |
| Users | `adduser` and `su` to uid 1000 |
| Several boxes at once | three |
| Orphans inside a box | collected by init |

## Patched

| fault | fix |
|---|---|
| Output of a container lost over ssh | [BOX_OUTPUT_LOST_OVER_SSH.md](BOX_OUTPUT_LOST_OVER_SSH.md) (the day before; needs the kernel **and** `/bin/box`) |
| Every closed container a zombie | [CLOSED_CONTAINER_ZOMBIES.md](CLOSED_CONTAINER_ZOMBIES.md) |
| A linked directory could not be listed, and `lstat`, `mkdir`, `unlink` and others failed through one | [SYMLINKED_DIRECTORY_PATHS.md](SYMLINKED_DIRECTORY_PATHS.md), not a box fault |
| Downloads at 0.22 MB/s | [TCP_RECEIVE_WINDOW_16K.md](TCP_RECEIVE_WINDOW_16K.md), not a box fault |

## Differs from Docker, still open

- `HOME` is empty unless the image sets it. Docker fills it in from the user.
- A box's `/dev` has no `random`, `urandom`, `tty`, `shm`, `fd` or `stdin`. The host has the first four.
- `box use <name> cmd` wants a full path (`/bin/echo`); a bare name says only `failed`.
- A closed container's directory stays in `/var/lib/box/containers`; five from 1 December were still there. `box build` leaves one when it is killed.
- `box rmi` drops the layers of the build cache with the image, so the next build repeats them.
- No `--network none`, no memory or CPU limits, no `--init`.
- `strace` does not work anywhere on Akuma: no `ptrace`.
- A container that writes to an image file without truncating it changes the image for all (B1 in BOX_OUTPUT_LOST_OVER_SSH.md).

## My own mistakes in the images, not Akuma's

- Linker flags for the no-libc program set for the whole box: every ordinary Rust program crashed at start.
- cargo's built-in git client took over four minutes on one repository, on one thread; the `git` program is the way.
