# Direct EC2 bootstrap

This overlay configures direct-boot EC2 images. The boot path hands off to
`/bin/herd`, which runs `sshd` and the `instance-key` service. The service fetches the
Ed25519 launch key from instance metadata and installs it for sshd. sshd reads
the key file on login, so the services need no ordering.

Run `python3 -m unittest discover -s overlays/aws/tests -v` for local IMDSv2
tests. For a different test server, set `METADATA_URL` to `http://HOST:PORT`,
`AUTHORIZED_KEYS` to a disposable path, and optionally `INSTANCE_KEY_TRIES`.

For a VM test, build the amd64 kernel and provide an existing Akuma amd64 ext2
disk containing herd, sshd and busybox (for example one made with
`amd64/mkdisk.sh`):

```sh
cargo build -p akuma --target x86_64-unknown-none --release --no-default-features --features headless,no-tests
python3 overlays/aws/tests/e2e_vm.py --disk /path/to/akuma-amd64.img
```

The test copies the disk, installs this overlay, injects a metadata URL into
the herd service, starts a host metadata server and boots QEMU. It checks SSH
login with the metadata key and rejection of an unrelated key. The test server
uses IMDSv1 by default; `--imds-v2` requires a token and checks apk and curl
in the guest. It exercises virtio-net, not ENA or EC2 firmware. It requires
QEMU, debugfs, ssh and ssh-keygen.

## Stage apk and curl

`stage-rootfs.sh BASE_ROOT NEW_DEST x86_64|aarch64` creates a new directory
containing the AWS overlay, Alpine apk, curl, their dependencies, package keys
and CA certificates. It requires Docker and network access. The base must
already contain Akuma's herd, sshd and shell. The destination must not exist.
The script clears baked SSH keys. It stages a filesystem tree, not an
EC2-bootable disk or AMI.

```sh
overlays/aws/stage-rootfs.sh /path/to/base-root /path/to/new-root x86_64
truncate -s 1G /tmp/akuma-aws.img
mkfs.ext2 -F -b 4096 -d /path/to/new-root /tmp/akuma-aws.img
python3 overlays/aws/tests/e2e_vm.py --disk /tmp/akuma-aws.img --imds-v2
```

Choose a disk size large enough for the staged tree. On 2026-11-17 this path
passed on an x86_64 QEMU guest using an existing amd64 base disk as the source
tree: herd started, the guest obtained a launch key with an IMDSv2 token,
accepted that key over SSH, rejected another key, and ran the two version
commands. This does not establish that apk can install packages in the guest,
or that the AArch64 staging or direct EC2 boot has been tested.

Build an ext2 disk from the staged tree and add `--imds-v2` to the VM test to
require a metadata token and execute `apk --version` and `curl --version`
inside the guest after login.

The tree includes Akuma and AWS ENA license notices in `/usr/share/licenses`,
and `alpine-installed-packages` records the Alpine package versions, upstream
URLs and license identifiers. **That inventory is not a complete third-party
notice or source distribution.** Before distributing an AMI, collect the
copyright/license notices and corresponding source or other required materials
for every installed package and the supplied base image. In particular, Alpine's
apk-tools is GPL-2.0-only; the package database alone does not satisfy its terms.

For a bootable amd64 image, use the [AMI packer](../../scripts/ami/build-amd64.sh)
with a staged SSH root and a kernel with the `ami` feature.

## Verify and run EC2 shell user data

The AMI staging script can enable a herd oneshot with a digest pinned inside
the image. Stage with `ALLOW_NO_KEY=1` for a launch-key-only test. Supply the
SHA-256 of the exact user-data file when staging.

```sh
digest=$(sha256sum user-data.sh | cut -d ' ' -f1)
ALLOW_NO_KEY=1 USER_DATA_SHA256="$digest" scripts/ami/stage-ssh-root.sh /path/to/staged-root
```

Build the disk with that staged root and launch with an EC2 Ed25519 key pair,
`--metadata-options HttpEndpoint=enabled,HttpTokens=required,HttpPutResponseHopLimit=1`,
and `--user-data file://user-data.sh`. The oneshot fetches the payload with an
IMDSv2 token, checks the digest from `/etc/akuma/user-data.sha256`, and runs a
matching payload as root once per boot. A changed payload is refused. Read
`herd log user-data` and `herd log instance-key` for their results. The staging
option is off by default.
[EC2 instance metadata and user data](https://docs.aws.amazon.com/AWSEC2/latest/UserGuide/instancedata-data-retrieval.html).
