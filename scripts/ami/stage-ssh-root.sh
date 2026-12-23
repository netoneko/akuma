#!/bin/sh
# Stage the SSH-capable EC2 root tree (NVME_ROOT_TREE for scripts/ami/build-amd64.sh).
#
# The packer (build-amd64.sh) turns NVME_ROOT_TREE into GPT partition 2 and
# boots it with `root=/dev/nvme0n1p2 init=/bin/ami-init`. This script stages
# the tree that makes that boot an SSH host, following the overlays/aws
# design: herd is the init, herd runs sshd and the instance-key oneshot, and
# the operator's public key is baked into /etc/sshd/authorized_keys (IMDS is
# disabled in the lab, so the baked key is the credential; the instance-key
# service stays for the day IMDS is switched on).
#
#   scripts/ami/stage-ssh-root.sh DEST
#
# DEST must not exist. Resulting layout:
#
#   /bin/ami-init          kernel cmdline entry point; execs /bin/herd
#   /bin/herd              init: runs /etc/herd/enabled/*.conf
#   /bin/sshd              SSH-2 server (built with builtin-paws, fork-sessions)
#   /bin/paws              Akuma's small shell (sshd's emergency fallback)
#   /bin/ssh + /bin/ssh-keygen   the client (optional; also sshd's ssh-keygen)
#   /bin/busybox + /bin/sh + applets   shell and the tools /sbin/instance-key needs
#   /bin/apk             apk-tools-static, Alpine signing keys, CA bundle and musl
#   /sbin/instance-key     IMDSv2/v1 launch-key installer (from overlays/aws)
#   /etc/herd/enabled/sshd.conf, instance-key.conf   (from overlays/aws)
#   /etc/sshd/sshd.conf    shell = /bin/sh
#   /etc/sshd/authorized_keys   THE BAKED KEY — inject yours here (see below)
#
# Injecting the public key (OpenSSH format, ssh-ed25519 only — the only type
# sshd and instance-key accept):
#
#   SSH_PUBLIC_KEY='ssh-ed25519 AAAA... comment' scripts/ami/stage-ssh-root.sh DEST
#   SSH_PUBLIC_KEY_FILE=~/.ssh/id_ed25519.pub scripts/ami/stage-ssh-root.sh DEST
#
# Without a key the script fails unless ALLOW_NO_KEY=1, which stages a
# placeholder file (sshd boots but refuses every login).
#
# Other environment:
#   BUSYBOX        static x86_64 busybox (candidates probed if unset)
#   USERSPACE_BIN  directory with prebuilt herd/sshd/paws/ssh
#                  (default: built from userspace/ for x86_64-unknown-none)
#   SKIP_BUILD=1   never invoke cargo; require prebuilt binaries
#   APK            host apk executable (default: apk)
#   APK_KEYS_DIR   trusted Alpine keys (default: /etc/apk/keys)
#   USER_DATA_SHA256  enable verified EC2 user data with this pinned SHA-256
#
# Options:
#   --download-busybox  fetch the pinned busybox 1.35.0 musl binary (mkdisk's
#                       cache path) when no local candidate exists
#   --build-disk KERNEL HELLO_ELF OUTPUT_RAW
#                       after staging, run scripts/ami/build-amd64.sh with
#                       NVME_ROOT_TREE pointed at DEST (needs grub-mkstandalone,
#                       mtools, sfdisk, mke2fs — absent on this host by default)
set -eu

user_data_digest=${USER_DATA_SHA256:-}
if [ -n "$user_data_digest" ]; then
    case "$user_data_digest" in
        *[!0-9a-f]*) echo "USER_DATA_SHA256 must be a lowercase SHA-256 digest" >&2; exit 2 ;;
    esac
    [ "${#user_data_digest}" = 64 ] || {
        echo "USER_DATA_SHA256 must be a lowercase SHA-256 digest" >&2
        exit 2
    }
fi

here=$(CDPATH='' cd -- "$(dirname -- "$0")" && pwd)
repo=$(CDPATH='' cd -- "$here/../.." && pwd)
release=$repo/userspace/target/x86_64-unknown-none/release
download_busybox=false
build_disk=""

usage() { sed -n '2,51p' "$0" | sed 's/^# \{0,1\}//'; exit 2; }

while [ "$#" -gt 0 ]; do
    case "$1" in
        --download-busybox) download_busybox=true ;;
        --build-disk)
            [ "$#" -ge 4 ] || usage
            build_disk="$2 $3 $4"
            shift 3
            ;;
        -h|--help) usage ;;
        *) break ;;
    esac
    shift
done
[ "$#" -eq 1 ] || usage
dest=$1

# ---------------------------------------------------------------- binaries

build_userspace() {
    echo "== building amd64 userspace (as amd64/mkdisk.sh does) =="
    (cd "$repo/userspace" && cargo build -q -p herd --target x86_64-unknown-none --release)
    (cd "$repo/userspace" && cargo build -q -p paws --target x86_64-unknown-none --release)
    # builtin-paws: the in-process paws fallback a session gets when /bin/sh
    # cannot spawn; fork-sessions (default) puts each session in a process.
    (cd "$repo/userspace" && cargo build -q -p sshd --features builtin-paws \
        --target x86_64-unknown-none --release)
}

require_bin() {
    name=$1
    if [ -n "${USERSPACE_BIN:-}" ]; then
        if [ -f "$USERSPACE_BIN/$name" ]; then
            echo "$USERSPACE_BIN/$name"
            return 0
        fi
        echo "error: $USERSPACE_BIN/$name is missing" >&2
        return 1
    fi
    if [ -f "$release/$name" ]; then
        echo "$release/$name"
        return 0
    fi
    if [ "${SKIP_BUILD:-0}" = 1 ]; then
        echo "error: $name not found in $release and SKIP_BUILD=1" >&2
        echo "  build it with, from the repo root (ssh ships in the sshd package):" >&2
        echo "  (cd userspace && cargo build -p sshd --target x86_64-unknown-none --release)" >&2
        return 1
    fi
    build_userspace
    if [ -f "$release/$name" ]; then
        echo "$release/$name"
        return 0
    fi
    echo "error: $name did not build into $release" >&2
    return 1
}

# ---------------------------------------------------------------- busybox

busybox=${BUSYBOX:-}
if [ -z "$busybox" ]; then
    for candidate in \
        "$release/busybox-x86_64" \
        "$repo/target/akuma-ami/tools/bin/busybox.static"; do
        if [ -f "$candidate" ]; then
            busybox=$candidate
            break
        fi
    done
fi
if [ -z "$busybox" ] && [ "$download_busybox" = true ]; then
    # The exact binary amd64/mkdisk.sh pins: static musl x86_64, ET_EXEC.
    mkdir -p "$release"
    busybox=$release/busybox-x86_64
    curl -fsSL -o "$busybox" \
        "https://www.busybox.net/downloads/binaries/1.35.0-x86_64-linux-musl/busybox"
fi
[ -n "$busybox" ] && [ -f "$busybox" ] || {
    echo "error: no static x86_64 busybox found (looked at \$BUSYBOX, $release/busybox-x86_64, $repo/target/akuma-ami/tools/bin/busybox.static)" >&2
    echo "  rerun with --download-busybox or set BUSYBOX=/path/to/busybox" >&2
    exit 1
}
busybox=$(realpath "$busybox")

# ---------------------------------------------------------------- the tree

[ ! -e "$dest" ] || { echo "error: destination already exists: $dest" >&2; exit 1; }
mkdir -p "$dest/bin" "$dest/sbin" "$dest/etc/herd/enabled" "$dest/etc/sshd" "$dest/tmp" "$dest/root"
chmod 1777 "$dest/tmp"
dest=$(realpath "$dest")

HERD=$(require_bin herd)
SSHD=$(require_bin sshd)
PAWS=$(require_bin paws)
SSH=$(require_bin ssh) || SSH=""

cp "$HERD" "$dest/bin/herd"
cp "$SSHD" "$dest/bin/sshd"
cp "$PAWS" "$dest/bin/paws"
[ -n "$SSH" ] && cp "$SSH" "$dest/bin/ssh"
chmod 755 "$dest/bin/herd" "$dest/bin/sshd" "$dest/bin/paws"
[ -n "$SSH" ] && chmod 755 "$dest/bin/ssh"

# busybox is the shell: /bin/sh and the applet names are hard links to it,
# exactly as amd64/mkdisk.sh links them (multicall dispatch on argv[0]).
cp "$busybox" "$dest/bin/busybox"
chmod 755 "$dest/bin/busybox"
if applets=$("$busybox" --list 2>/dev/null); then
    for applet in $applets; do
        [ -e "$dest/bin/$applet" ] && continue   # keep our real binaries
        ln "$dest/bin/busybox" "$dest/bin/$applet"
    done
else
    # Fall back to the applets /sbin/instance-key and a login session need.
    for applet in sh cat cut tr head tail wc grep awk dirname mkdir chmod mv rm sleep \
        sync ls cp uname wget mktemp sha256sum; do
        ln "$dest/bin/busybox" "$dest/bin/$applet"
    done
fi
if [ -n "$SSH" ]; then
    # The client is also ssh-keygen (multicall on argv[0]) — mkdisk's pattern.
    ln -s ssh "$dest/bin/ssh-keygen"
fi

# ami-init: what the packer's grub cmdline actually runs. It hands off to
# herd, the service supervisor (overlays/aws design: herd is the init).
cat > "$dest/bin/ami-init" <<'EOF'
#!/bin/busybox sh
# Staged by scripts/ami/stage-ssh-root.sh. build-amd64.sh passes
# root=/dev/nvme0n1p2 init=/bin/ami-init; hand off to herd, which runs
# sshd and the instance-key oneshot from /etc/herd/enabled/.
echo AKUMA_AMI_INIT_HANDOFF
exec /bin/herd
EOF
chmod 755 "$dest/bin/ami-init"

# herd services, verbatim from the AWS overlay.
cp "$here/../../overlays/aws/rootfs/etc/herd/enabled/sshd.conf" "$dest/etc/herd/enabled/sshd.conf"
cp "$here/../../overlays/aws/rootfs/etc/herd/enabled/instance-key.conf" "$dest/etc/herd/enabled/instance-key.conf"
cp "$here/../../overlays/aws/rootfs/sbin/instance-key" "$dest/sbin/instance-key"
chmod 755 "$dest/sbin/instance-key"
if [ -n "$user_data_digest" ]; then
    aws_opt_in="$repo/overlays/aws/opt-in"
    mkdir -p "$dest/etc/akuma"
    printf '%s\n' "$user_data_digest" > "$dest/etc/akuma/user-data.sha256"
    cp "$aws_opt_in/user-data.conf" "$dest/etc/herd/enabled/user-data.conf"
    cp "$aws_opt_in/verified-user-data" "$dest/sbin/verified-user-data"
    chmod 755 "$dest/sbin/verified-user-data"
fi

printf 'shell = /bin/sh\nport = 22\n' > "$dest/etc/sshd/sshd.conf"

# Bootstrap a package database with the official Alpine signing keys.
apk_tool=${APK:-apk}
apk_keys=${APK_KEYS_DIR:-/etc/apk/keys}
mkdir -p "$dest/etc/apk/keys"
cp "$apk_keys"/*.rsa.pub "$dest/etc/apk/keys/"
printf '%s\n' \
    https://dl-cdn.alpinelinux.org/alpine/v3.22/main \
    https://dl-cdn.alpinelinux.org/alpine/v3.22/community > "$dest/etc/apk/repositories"
# AmazonProvidedDNS's VPC-independent IPv4 address.
printf 'nameserver 169.254.169.253\n' > "$dest/etc/resolv.conf"
apk_usermode=
if [ "$(id -u)" -ne 0 ]; then
    apk_usermode=--usermode
fi
"$apk_tool" --root "$dest" --arch x86_64 --initdb --no-cache --no-scripts $apk_usermode \
    add alpine-keys apk-tools-static ca-certificates-bundle musl curl
ln -s /sbin/apk.static "$dest/bin/apk"

# ---------------------------------------------------------------- the key

collect_key() {
    if [ -n "${SSH_PUBLIC_KEY_FILE:-}" ]; then
        if [ ! -f "$SSH_PUBLIC_KEY_FILE" ]; then
            echo "error: SSH_PUBLIC_KEY_FILE is not a readable file: $SSH_PUBLIC_KEY_FILE" >&2
            exit 1
        fi
        cat "$SSH_PUBLIC_KEY_FILE"
    elif [ -n "${SSH_PUBLIC_KEY:-}" ]; then
        printf '%s\n' "$SSH_PUBLIC_KEY"
    fi
}

keys=$(collect_key | tr -d '\r' || true)

# Accept only exactly `ssh-ed25519 <base64> [comment]` lines — the same rule
# /sbin/instance-key applies. Pure sh (no awk): busybox awk cannot carry `/`
# inside a bracket expression.
usable=
while IFS= read -r line; do
    case $line in
        ''|\#*) continue ;;
    esac
    type=${line%% *}
    rest=${line#* }
    blob=${rest%% *}
    case $type in
        ssh-ed25519) ;;
        *) continue ;;
    esac
    case $blob in
        '' | *[!A-Za-z0-9+/=]*) continue ;;
    esac
    usable="$usable$line
"
done <<EOF
$keys
EOF

if [ -n "$usable" ]; then
    # Comment lines are safe: sshd skips lines it cannot parse (keys.rs
    # load_authorized_keys), and instance-key's awk only matches real keys.
    {
        echo "# Baked at staging time by scripts/ami/stage-ssh-root.sh."
        echo "# /sbin/instance-key may append this instance's EC2 launch key on boot."
        printf '%s\n' "$usable"
    } > "$dest/etc/sshd/authorized_keys"
else
    if [ "${ALLOW_NO_KEY:-0}" != 1 ]; then
        echo "error: no usable ssh-ed25519 public key provided." >&2
        echo "  set SSH_PUBLIC_KEY or SSH_PUBLIC_KEY_FILE (or ALLOW_NO_KEY=1 for a" >&2
        echo "  serial-only tree sshd will boot but log nobody in)" >&2
        exit 1
    fi
    {
        echo "# Placeholder: no key was baked (ALLOW_NO_KEY=1)."
        echo "# sshd will refuse every login until a key line is added here."
    } > "$dest/etc/sshd/authorized_keys"
fi
chmod 600 "$dest/etc/sshd/authorized_keys"

# ---------------------------------------------------------------- report

echo
echo "Staged SSH root tree at $dest:"
(cd "$dest" && find . -maxdepth 3 | sort | head -40)
echo
echo "key binaries:"
for bin in ami-init herd sshd paws busybox; do
    printf '  %-10s %8s bytes  %s\n' "/bin/$bin" \
        "$(wc -c < "$dest/bin/$bin" | tr -d ' ')" \
        "$(sha256sum "$dest/bin/$bin" | cut -d' ' -f1 | cut -c1-16)..."
done
[ -n "$SSH" ] && printf '  %-10s %8s bytes\n' /bin/ssh "$(wc -c < "$dest/bin/ssh" | tr -d ' ')"
echo "authorized_keys usable key(s): $(printf '%s\n' "$usable" | grep -c . )"
echo
echo "next:"
echo "  NVME_ROOT_TREE=$dest $here/build-amd64.sh KERNEL HELLO_ELF OUTPUT_RAW"

# ---------------------------------------------------------------- build-disk

if [ -n "$build_disk" ]; then
    # shellcheck disable=SC2086
    NVME_ROOT_TREE="$dest" "$here/build-amd64.sh" $build_disk
fi
