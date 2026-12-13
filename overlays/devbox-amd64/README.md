# overlays/devbox-amd64

## Self-hosting demo from a fresh clone

On **x86-64 Linux with KVM**, prepare an Akuma boot kernel and an ext2 image
containing the matching source, the pinned musl-hosted nightly, and the locked
Cargo dependencies. The VM uses the terminal as its console and gets outbound
network access through QEMU's user-mode network. The build inside it uses the
staged dependencies offline and produces a second Akuma kernel.

On Debian or Ubuntu, install the host tools below and have `rustup` on `PATH`.
The VM uses 6 GiB of RAM and 2–4 vCPUs, based on the CPUs available to the host
process. Cargo uses the CPUs visible in the guest. Allow about 8 GiB of free
disk space for preparation and the build, plus space for the Rust toolchains.
Check that your account can read and write `/dev/kvm` before preparing the image.

```sh
sudo apt install build-essential binutils ca-certificates curl e2fsprogs git qemu-system-x86
git clone https://github.com/netoneko/akuma.git
cd akuma
bash overlays/devbox-amd64/selfhost.sh prepare
bash overlays/devbox-amd64/selfhost.sh boot
```

`prepare` stages the commit at `HEAD` and initializes the Spleen font submodule.
Run it before the talk while you have internet access. At the **Akuma shell**,
run the following command. It prints the running kernel and compiler versions,
cleans the guest build directory, compiles Akuma offline, and prints the new
kernel's SHA-256 when it succeeds.

```sh
sh /root/selfhost-build.sh
```

Wait for the shell prompt, then press **Ctrl+A**, release it, and press **X**
to quit QEMU. Back on the **Linux host**, extract the ELF, check it against the
guest's SHA-256, and boot that exact file. At the new guest shell, run `uname -a`.

```sh
bash overlays/devbox-amd64/selfhost.sh extract
bash overlays/devbox-amd64/selfhost.sh boot rebuilt
```

For a screen share, start at the first guest shell. Keep the terminal visible
through the clean build, then boot the extracted kernel. The clean build took
about 90 seconds with four vCPUs in the local KVM rehearsal. If the live slot is short,
complete the clean build during rehearsal, keep `rebuilt.elf` available, and
show the matching checksum and second boot during the talk. The files are
under `target/selfhost-amd64/`.

Once the shell starts, kernel diagnostics stay in `dmesg` so the console is
clear for the demo. Set `SELFHOST_VERBOSE=1` when running `boot` to see them
live. Early boot output and fatal errors still appear on the terminal.

The BusyBox login shell loads `/etc/profile`, so `rustc`, `cargo`, `apk`, and
installed tools are available directly. The prompt uses Tokyo Night colors.

To build the kernel directly from the Akuma shell, run:

```sh
cd /src/akuma
cargo build --locked --offline -p akuma --target x86_64-unknown-none --release --features no-tests
```

Use `sh /root/selfhost-build.sh` for the demo's clean build and checksum, which
`extract` uses to verify the guest-built ELF.

QEMU provides DHCP and a DNS proxy at `10.0.2.3`. Images created by `prepare`
use that resolver and include Alpine's package manager, repository keys, and
CA certificates. At the first Akuma shell, try installing a package:

```sh
apk add --no-scripts tree
tree --version
```

The installation persists with `boot`. `boot rebuilt` runs on a snapshot.
If you prepared an image before `apk` was added, quit QEMU, move
`target/selfhost-amd64/` aside, and run `prepare` again.

To try a local kernel edit with an existing demo image, quit QEMU and run
`bash overlays/devbox-amd64/selfhost.sh rebuild-kernel`, then run `boot` again.
This builds the kernel from your working tree on Linux. The guest still has
the source snapshot from `prepare`. To self-host a newer revision, move
`target/selfhost-amd64/` aside and run `prepare` at that commit.

## Small userspace bring-up image

For userspace bring-up, `run.sh` wraps `amd64/run.sh`, which calls
`amd64/mkdisk.sh` to assemble a smaller probe image on every boot.

## What's on the image

`amd64/mkdisk.sh` writes an 8 MiB ext2 image with:

| path | what |
|---|---|
| `/bin/hello`, `/bin/fdprobe` | the loader/syscall probes, compiled by `crates/akuma-kernel-amd64/build.rs` |
| `/bin/paws` | the shell, built from `userspace/` for `x86_64-unknown-none` |
| `/bin/httpd` | the HTTP server (`INIT=/bin/httpd`) |
| `/bin/sshd` | userspace SSH, cooperative single-process build (no `fork-sessions`) |
| `/bin/busybox` + `/bin/{sh,uname,ls,cat,echo,…}` hard-links | stock `1.35.0-x86_64-linux-musl` static busybox, fetched and cached in `target/` |
| `/etc/sshd/authorized_keys` | the test pubkey (`target/x86_64-unknown-none/release/amd64-ssh-test-key.pub`) |
| `/etc/sshd/sshd.conf` | `shell = ${SSHD_SHELL:-/bin/paws}` |
| `/public/index.html` | what `httpd` serves for `GET /` |

## Boot it

```bash
overlays/devbox-amd64/run.sh                       # sshd on host :2223, paws shell
INIT=/bin/httpd        overlays/devbox-amd64/run.sh # curl http://localhost:8080/
INIT=/bin/busybox INITARGS=uname,-a overlays/devbox-amd64/run.sh   # busybox applet
SSHD_SHELL=/bin/sh     overlays/devbox-amd64/run.sh # sshd starts busybox
STRACE=1               overlays/devbox-amd64/run.sh # trace every syscall the init program makes
SMP=4                  overlays/devbox-amd64/run.sh # four cores (crates/akuma-kernel-amd64/README.md § "SMP")
```

ssh in with the key `amd64/mkdisk.sh` generated:

```bash
ssh -i target/x86_64-unknown-none/release/amd64-ssh-test-key \
    -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null \
    -p 2223 root@localhost
```

Firecracker (real hardware): `FC_HOST=… FC_NET=1 INIT=/bin/sshd amd64/run-firecracker.sh`,
after `FC_HOST=… amd64/net-setup.sh`.

## State

- `busybox <applet>` runs (Stage S — `arch_prctl`, SSE, `uname`, `writev`).
- `busybox sh` runs its startup but needs `fstatat`/`stat` and `fork`+`wait4`
  before it can execute anything but a no-`fork` builtin — that is the next
  stage, and its rootfs assembly (a real `/etc`, `/dev`, PATH layout) is what
  this overlay is for.

Background: `docs/archive/AKUMA_FIRECRACKER_AMD64.md`, `crates/akuma-kernel-amd64/README.md`.
