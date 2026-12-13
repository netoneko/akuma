# Akuma OS

*Bohemian operating system*, now with an official soundtrack, [*Omegashima*](https://tokyorider.bandcamp.com/album/omegashima) by *Tokyo Rider*.

**This project is built with various AI tools as an experiment** to understand if models at the time could be used to produce some working software and dive into a domain I had some familiarity with but never got to explore. Reading Andrew Tannenbaum 20 years ago certainly helped but looking at the code and putting stuff togeter and getting to the point of running real software on custom bare bones kernel is an exciting hobby even if it only runs in QEMU. Fortunately, now it runs on my laptop and can be used to develop itself which I find highly amusing.

## Try Akuma

**In your browser:** <https://live.akuma.sh> — Akuma compiled to WebAssembly, running unmodified aarch64 Alpine
(busybox, apk, curl) on kwemu, the AArch64 emulator from [unkernel](https://unkernel.dev). Needs Chrome/Edge 133+ or
Firefox 134+; there is no network in the browser.

**In your terminal**, with real networking (Node 24+):

```sh
curl -fsSL https://live.akuma.sh/run.sh | sh
```

Then `uname -a`, `dmesg`, `apk add <pkg>`. The site and its build: [live.akuma.sh](https://github.com/netoneko/live.akuma.sh).

## Overview

Akuma is a **bare-metal aarch64/amd64 kernel in Rust**, somewhat Linux ABI compatible, that runs real software for myself on a few of my personal machines. I use it to experiment with open weights AI models, distributed systems and durable runtime building. You can find out more about Akuma on [akuma.sh](https://akuma.sh/).

**Beans in Denver: A platform kernel for JVM** presentation [here](https://akuma.sh/denver/) which demonstrates a new Denver kernel assembled from Akuma's crates that runs Scala, Clojure, and Groovy.

**Self Hosting Rust Kernel** presentation for [rust.org.il](https://rust.org.il/events/2026-11-03-in-person), slides on [akuma.sh](https://akuma.sh/self-hosting-rust-kernel) with [source notes](./docs/archive/RUST_ORG_IL_TALK.md), [experiment methodology](./docs/archive/MINIMAL_SELF_HOSTING_EXPERIMENT.md) and [experiment log](./docs/archive/MINIMAL_SELF_HOSTING_EXPERIMENT_AGENT_LOG.md).

To build Akuma inside Akuma and boot the result from a fresh clone on x86-64 Linux, follow the [QEMU self-hosting demo](./overlays/devbox-amd64/README.md#self-hosting-demo-from-a-fresh-clone).

**Booting Akuma, Linux and NetBSD as KVM guests with Akuma as host kernel achieved** (2026-10-22) - an AMD SVM hypervisor inside the amd64 kernel, verified on bare metal Ryzen 7 8845HS; see [here](./docs/archive/AKUMA_KVM.md) (design and reference: [`kvm.md`](./docs/reference/subsystems/kvm.md)). Works both via KVM backend and [Firecracker via KVM](./docs/archive/AKUMA_FIRECKRACKER_KVM.md).

**Now runs on Graviton 2** via Firecracker (2026-08-21) - verified on `m6g.metal` machine in `ap-northeast-1` Tokyo AWS region, see [here](./docs/archive/AKUMA_FIRECRACKER_TERRAFORM.md).



```
                                             %#%:                +
                                            #####%            %%=
                                            #*###*%        -%%#=
                                            #*####%#**+**%@%**#
                                            *%@%%#%%@#%#*##+%#*
                                            *@@@%@%@%#@%%*%+#%#
                                            %@@%%%%#*%%@@@*+%%#+
                                            *%@@@@%%%@@#@@#++%##
                                            %@@@@@@@@@@@%%%#+%%#
                                            @@@@@@@@@@@@@@%#*-++
                                   **+**####@@@@@@@@@@@%@@@%#+=
                  ########**######%%%%%%@@%%@@@@@@@%%%%@@%#%#+*=
             ###%%%%@@%%%%@@@@%@@@@@@@@@@@#@%@@@@%@@@@@@@%#+#@@#+
         #######%%%@@@@%%%@@@@@@@@@@@@@@@@%%@@@@@@@@@@@@@*#@@@@%%+
       ##%%%%%@%@@%%%%@%@@%%%@@@@@@@@@@@@%%%@@@@@@#@@@@@%@@@@@@@+%
    *#%%%%@%%%%@%%%@%%@%%@%@@@@@@@@@@@@@@@%@%@@@@@@@@@@@@@@@@@@@%**
  *%%%%%%%@@@@%@@%%@@@@@%@@@@@@@@@@@@@@@@%%@@@@@@@@@@@@@@*@@@@@@%*
 %@%@@@%%%@@#%@%%@@@@@%@@@@@@@@@@%@@@@@@@@@@@%@@@@@@@@@@@@@@@@@@%%=
%@@@@@%%%%%%@@%@@@@@@@%%@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@%#@
%@@%@@@%@@@@@@@@@%@@@%@@@@%@@%%%%%%%%@@@@@@#@@@@@@@@@@@@%@@@@@@%@@@@
*%%%@@@%@%@@@@@@@@@@@@@@@@@@%@@@@@%%#%%@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@%
 %#@@@@@@@@@%@@@@@@@@@@@@@@@@@@@@@@%##@@@@@%%%@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@%%
       ++#@@@@@@%@@@@@@@@@@@@@@@@@@@%@@@@@@@%%%@@@@@@@@%#         #@@*@@@@@@@@%
                *@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@@%@@@@%%              %@@@@%*
                        #@@@@@@@@@@@@@@@@@@@@@@@%@@@@@@@@@#
                                 @@@@@@@@%@@@@@@@%@@@@@%@%#+
                                                 %@@@@@%@%*+
                                                   %@%@@@%*
```

*悪魔 (Akuma) - "Demon" in Japanese*

---

## Capabilities

**Kernel** — preemptive SMP multitasking, MMU-isolated address spaces with demand
paging and CoW fork, Linux syscall ABI (~140 AArch64, growing x86_64 coverage),
static/static-PIE/dynamic ELF loading, pipes/eventfd/futex IPC, signals,
native containers ("boxes") with per-box root filesystems and OCI compatibility,
so real Linux container images run on this kernel.

**Networking** — TCP/IP (smoltcp) with virtio-net, Realtek and 802.11 drivers,
DHCP, DNS, userspace SSH-2 server, HTTP client/server, TLS in userspace only.

**Filesystems** — VFS with mount table and symlink resolution, read/write ext2,
procfs, page cache.

**Toolchains on-target** — Rust (nightly musl), Go, Python 3, Bun, GCC, Clang.
Self-hosting: the kernel compiles itself in-VM on metal on both architectures.

**Userspace** — two options:

- **Akuma** — busybox, herd supervisor, box container manager, sshd, meow;
  Alpine `apk` for packages
- **Gentoo** — stage3 root running on the Akuma kernel (OpenRC, portage,
  openssh) — see [`docs/archive/AKUMA_GENTOO.md`](docs/archive/AKUMA_GENTOO.md)

## Build & Run

```bash
rustup target add aarch64-unknown-none
# macOS: brew install qemu  |  Ubuntu: sudo apt-get install qemu-system-arm

git clone https://github.com/netoneko/akuma.git
cd akuma
cargo run --release
```

To build and populate the userspace disk image:

```bash
scripts/create_disk.sh
userspace/build.sh
scripts/populate_disk.sh
```

Tests (host target required since kernel target is `aarch64-unknown-none`):

```bash
cargo test --target $(rustc -vV | grep '^host:' | cut -d' ' -f2)
```

Connect via SSH:

```bash
ssh -o StrictHostKeyChecking=no -o UserKnownHostsFile=/dev/null user@localhost -p 2222
```

## Documentation

- [`docs/README.md`](docs/README.md) — front door: symptom matrix, task list, subsystem index
- [`docs/runbooks/`](docs/runbooks/) — action-first procedures (debugging, building)
- [`docs/reference/`](docs/reference/) — current-state architecture and invariants, graded A/B/C
- [`docs/archive/`](docs/archive/) — 200+ historical investigation docs

## Project Layout

```
src/              Kernel source (no_std Rust)
crates/           Extracted kernel crates
userspace/
  libakuma/         Rust syscall wrapper library
  herd/             Process supervisor
  sshd/             SSH-2 server (the only one)
  paws/             minimal shell; sshd's fallback when the shell cannot start
  probes/           programs that test and measure the kernel
  devtools/         developer tools: line counter, scratch (git), meow (AI assistant)
docs/             Architecture notes and design docs
scripts/          Build and debug scripts
config/           Configuration files
linker.ld         Kernel linker script
```

## License

BSD 2-Clause. Userspace components under different licenses (GPL2, LGPL2) follow their respective licenses.

`userspace/rumpkernel` is under BSD License same as NetBSD rumpkernel project.
