# Deploy Denver and Taoxichuan to EC2

Put the two Tokio platform kernels on EC2 as private UEFI AMIs, boot them on every vCPU of a
`t3a.micro`, and check that each serves SSH, fetches packages, and (Denver) runs Java and builds
a Cargo project. Stability grade: **B** (worked end to end on 2026-12-23; verify behaviour).

## Before you start

- AWS CLI credentials for the lab account. Pass `--region us-east-1` on every call: the CLI's
  default region on the operator's machines is `il-central-1`.
- The lab key: `target/akuma-ami/ssh/lab-key` (+ `.pub`) on the yoga. Its public half is baked
  into the images as root's only login key.
- The lab's OpenTofu stack: `akuma-terraform/akuma-ami-lab` (on the yoga at
  `/src/github.com/netoneko/akuma-terraform`). Its subnet has an internet gateway, and its
  `akuma-ami-lab-ssh` security group admits TCP/22 from the operator's address only.
- A host with the pinned nightly for the kernels (ryzen). A host with `grub-mkstandalone`,
  `mtools`, `sfdisk`, `mke2fs` and `apk` for the disks. The yoga's Akuma has these in
  `target/akuma-ami/tools`, loaded from an env file, but has no `x86_64-unknown-none` rustc.

## 1. Build the kernels (ryzen)

```sh
cargo build -p denver --target x86_64-unknown-none --release \
    --features ami,wx-relaxed,vsyscall,procfs-diag,lazy-release-sweep,sysinfo,getcpu,fault-signal
cargo build -p taoxichuan --target x86_64-unknown-none --release --features ami
(cd userspace && cargo build -p herd -p paws --target x86_64-unknown-none --release &&
                 cargo build -p sshd --features builtin-paws --target x86_64-unknown-none --release)
```

Denver's set is the JVM gate's (`overlays/denver/build-kernel.sh`) without `trace-err`, which
would print every failing syscall to the EC2 serial port. Copy `denver` and `taoxichuan` to
`KERNELS/denver.elf` and `KERNELS/taoxichuan.elf`, and `herd paws sshd ssh` to `USERSPACE/`.

## 2. Stage and pack the disks

```sh
KERNELS_DIR=KERNELS USERSPACE_BIN=USERSPACE SSH_PUBLIC_KEY_FILE=target/akuma-ami/ssh/lab-key.pub \
AMI_TOOLS_ENV=/root/tmp/ami-env.sh \
    scripts/ami/build-tokio-amis.sh target/akuma-ami/tokio-smp
```

Leave out `KERNELS_DIR` on a host that can build the kernels itself. `AMI_TOOLS_ENV` is
sourced only around each pack, never before cargo. The tools tree carries its own `cargo` and
`rustc`, and with those first on `PATH` the kernel build fails with
`can't find crate for core`. Expect `denver.raw` and `taoxichuan.raw` at 4 GiB each
(`AKUMA_AMI_DISK_MIB`, default 4096), both booting `smp=2 root=/dev/nvme0n1p2 init=/bin/sshd`.
Their SHA-256s are written to `SHA256SUMS`.

## 3. Upload each disk as a snapshot

```sh
AMI_SSH="ssh -y" scripts/ami/upload-snapshot.sh target/akuma-ami/tokio-smp/denver.raw \
    target/akuma-ami/ssh/lab-key SUBNET SG akuma-denver-smp
```

`SUBNET` and `SG` are the lab's subnet and SSH group (`aws ec2 describe-subnets` /
`describe-security-groups` filtered on `10.74.0.0/24` / `akuma-ami-lab-ssh`). `AMI_SSH="ssh -y"`
is for Akuma's minimal client. Leave it out under OpenSSH. The script prints
`volume sha256 matches`, and its last stdout line is the snapshot id. Run both uploads at once
if you like: each has its own helper.

## 4. Point the lab at the snapshots and apply

Put the two ids in `akuma-ami-lab/tokio.auto.tfvars.json`:

```json
{"tokio_lab_snapshots":{"denver":"snap-…","taoxi":"snap-…"}}
```

Then `tofu plan` and `tofu apply`. The Tokio labs default to `tokio_instance_type = "t3a.micro"`
(2 vCPUs, 1 GiB, the cheapest x86 type with 1 GiB) and `tokio_cpu_credits = "unlimited"`. A T3
in standard mode starts with zero credits and is held to its baseline, which a toolchain build
exceeds immediately. The DNS names are `denver.lab.akuma.sh` and `taoxi.lab.akuma.sh`. A
replacement guest has a new host key, so drop the stale `known_hosts` entry.

## 5. Install the toolchains on Denver

The images ship apk, the Alpine keys and both repositories. On Denver:

```sh
apk update && apk add openjdk21-jdk cargo rust
export PATH=/usr/lib/jvm/java-21-openjdk/bin:$PATH
```

## Verify

From any host with the lab key:

```sh
ssh -i lab-key root@denver.lab.akuma.sh 'grep -c ^processor /proc/cpuinfo; apk update | tail -1'
```

Expect `2` and `OK: … distinct packages available`. The same on `taoxi.lab.akuma.sh`. Then, on
Denver:

```sh
cd /root && printf 'public class Hello { public static void main(String[] a) {
  System.out.println("HELLO_FROM_JAVA cpus=" + Runtime.getRuntime().availableProcessors()); } }\n' > Hello.java
javac Hello.java && java Hello                     # HELLO_FROM_JAVA cpus=2
cargo new hello && cd hello && cargo build --release && ./target/release/hello   # Hello, world!
```

## Background

- [`archive/AKUMA_KERNEL_AMIS.md`](../archive/AKUMA_KERNEL_AMIS.md): the AMI experiment log,
  including the two-vCPU stall on `t3.nano` and the 2026-12-23 multi-core run on `t3a.micro`.
- [`archive/AWS_ENA_EC2_ISSUES.md`](../archive/AWS_ENA_EC2_ISSUES.md): the ENA bring-up and
  the helper-upload pitfalls that `upload-snapshot.sh` now encodes.
- [`overlays/aws/README.md`](../../overlays/aws/README.md): the EC2 overlay (launch key,
  verified user data).
