#!/bin/bash
# Populate disk.img with bootstrap files using Docker
# This avoids needing fuse-ext2 or debugfs on macOS
#
# Usage: ./scripts/populate_disk.sh [--bin-only] [--with-apk] [--with-musl-dev] [--with-rust-toolchain]
#                                   [--overlay DIR] [--full-busybox]
#   --bin-only             Only update /bin directory (faster for development)
#   --etc-only             Only update /etc directory (faster for development)
#   --with-apk             Pre-install Alpine busybox package (sets up symlinks via apk)
#   --with-musl-dev        Pre-install musl-dev (C headers + static libs) and Alpine's tcc
#                          (tcc, tcc-libs-static) — disk boots ready for tcc -static
#   --with-rust-toolchain  Pre-install a full nightly Rust toolchain (aarch64 musl host)
#                          into the disk for self-hosting akuma. Downloads rustc, cargo,
#                          host rust-std, the aarch64-unknown-none target std, and rust-src
#                          from static.rust-lang.org and installs them under /usr/local;
#                          also apk-installs the C toolchain (clang, lld, gcc, make,
#                          musl-dev). No network needed inside the VM to start a build.
#   --overlay DIR          Overlay-only mode: copy DIR/. over the mounted image WITHOUT the
#                          base bootstrap copy/wipe. Use to layer profile-specific files
#                          (e.g. overlays/devbox) or a staged source tree on top of an
#                          already-populated image. Repeatable across separate invocations.
#   --full-busybox         Generate the complete busybox applet symlink set in /bin (awk,
#                          sed, find, tar, ps, …), never clobbering a real shipped binary
#                          (e.g. /bin/git -> scratch). Composable with any mode.
#
# DISK env var overrides the image path (default: disk.img), so you can prepare a
# separate image without touching the primary one, e.g.:
#   DISK=disk_selfhost.img scripts/populate_disk.sh --with-apk --with-musl-dev --with-rust-toolchain

set -e

DISK_IMG="${DISK:-disk.img}"
BOOTSTRAP_DIR="bootstrap/"
BIN_ONLY=false
WITH_APK=false
WITH_MUSL_DEV=false
WITH_RUST_TOOLCHAIN=false
OVERLAY_DIR=""
FULL_BUSYBOX=false

# Parse arguments
while [[ $# -gt 0 ]]; do
    case $1 in
        --bin-only)
            BIN_ONLY=true
            shift
            ;;
        --etc-only)
            ETC_ONLY=true
            shift
            ;;
        --with-apk)
            WITH_APK=true
            shift
            ;;
        --with-musl-dev)
            WITH_MUSL_DEV=true
            shift
            ;;
        --with-rust-toolchain)
            WITH_RUST_TOOLCHAIN=true
            shift
            ;;
        --overlay)
            OVERLAY_DIR="$2"
            shift 2
            ;;
        --full-busybox)
            FULL_BUSYBOX=true
            shift
            ;;
        *)
            echo "Unknown option: $1"
            echo "Usage: $0 [--bin-only] [--with-apk] [--with-musl-dev] [--with-rust-toolchain] [--overlay DIR] [--full-busybox]"
            exit 1
            ;;
    esac
done

# Resolve --overlay DIR to an absolute path for the Docker bind mount.
OVERLAY_MOUNT=""
if [ -n "$OVERLAY_DIR" ]; then
    case "$OVERLAY_DIR" in
        /*) OVERLAY_ABS="$OVERLAY_DIR" ;;
        *)  OVERLAY_ABS="$(pwd)/$OVERLAY_DIR" ;;
    esac
    if [ ! -d "$OVERLAY_ABS" ]; then
        echo "Error: overlay dir $OVERLAY_ABS not found."
        exit 1
    fi
    OVERLAY_MOUNT="-v $OVERLAY_ABS:/overlay:ro"
fi

if [ ! -f "$DISK_IMG" ]; then
    echo "Error: $DISK_IMG not found. Run ./scripts/create_disk.sh first."
    exit 1
fi

if [ ! -d "$BOOTSTRAP_DIR" ]; then
    echo "Error: $BOOTSTRAP_DIR directory not found."
    exit 1
fi

if [ -n "$OVERLAY_DIR" ]; then
    echo "Overlaying $OVERLAY_ABS onto $DISK_IMG (no base copy)..."
    COPY_CMD='
        # Overlay-only: layer files on top of an already-populated image. No wipe.
        echo "Copying overlay files..."
        cp -a /overlay/. /mnt/disk/
        echo ""
        echo "Overlay applied."
    '
elif [ "$BIN_ONLY" = true ]; then
    echo "Updating /bin in $DISK_IMG..."
    COPY_CMD='
        # Only copy bin directory
        echo "Copying bin/..."
        rm -rf /mnt/disk/bin/*
        cp -rv /bootstrap/bin/* /mnt/disk/bin/
        # /bin/apk is a link to the apk-tools-static package (see the full populate).
        [ -x /mnt/disk/sbin/apk.static ] && ln -sf /sbin/apk.static /mnt/disk/bin/apk

        # List bin contents
        echo ""
        echo "/bin contents:"
        ls -la /mnt/disk/bin/
    '
 elif [ "$ETC_ONLY" = true ]; then
    echo "Updating /etc in $DISK_IMG..."
    COPY_CMD='
        # Only copy etc directory
        echo "Copying etc/..."
        # Keep /etc/apk and /etc/ssl: apk installed them (see the full populate)
        # and bootstrap/ has no copy to restore them from.
        find /mnt/disk/etc -mindepth 1 -maxdepth 1 ! -name apk ! -name ssl -exec rm -rf {} +
        cp -rv /bootstrap/etc/* /mnt/disk/etc/

        # List bin contents
        echo ""
        echo "/bin contents:"
        ls -la /mnt/disk/etc/
    '
 else
    echo "Populating $DISK_IMG with contents of $BOOTSTRAP_DIR..."
    COPY_CMD='
        # Wipe /tmp so VM-generated artifacts from prior runs do not persist.
        # bootstrap/tmp/ is re-staged by the cp below.
        rm -rf /mnt/disk/tmp

        # Copy all bootstrap files
        echo "Copying files..."
        cp -rv /bootstrap/* /mnt/disk/

        # apk itself, installed by apk so its database records it: Alpine signing
        # keys, apk-tools-static (linked as /bin/apk) and the CA bundle apk needs
        # for the HTTPS-only CDN. The container is Alpine on the host arch; its
        # alpine-keys package carries every arch'"'"'s keys under /usr/share/apk/keys.
        echo "Installing apk (alpine-keys apk-tools-static ca-certificates-bundle)..."
        mkdir -p /mnt/disk/etc/apk/keys /mnt/disk/bin
        cp /usr/share/apk/keys/aarch64/*.pub /mnt/disk/etc/apk/keys/
        printf "https://dl-cdn.alpinelinux.org/alpine/latest-stable/main\nhttps://dl-cdn.alpinelinux.org/alpine/latest-stable/community\n" \
            > /mnt/disk/etc/apk/repositories
        apk --root /mnt/disk --initdb --arch aarch64 --no-scripts --no-cache \
            add alpine-keys apk-tools-static ca-certificates-bundle
        ln -sf /sbin/apk.static /mnt/disk/bin/apk

        # List contents
        echo ""
        echo "Disk contents:"
        ls -la /mnt/disk/
    '
fi

# Build the apk pre-install command (runs inside the Docker container after copy)
APK_CMD=''
if [ "$WITH_APK" = true ] || [ "$WITH_MUSL_DEV" = true ]; then
    APK_PKGS="busybox-static"
    if [ "$WITH_MUSL_DEV" = true ]; then
        APK_PKGS="$APK_PKGS musl-dev tcc tcc-libs-static"
    fi
    # apk --root reads /mnt/disk/etc/apk/arch (aarch64) and installs the right packages.
    # --no-scripts skips post-install triggers that would try to run aarch64 binaries.
    APK_CMD="
        echo 'Installing Alpine packages: $APK_PKGS ...'
        apk --root /mnt/disk --no-scripts add $APK_PKGS
    "
fi

# Build the nightly Rust toolchain install command (runs inside the container after copy).
# Akuma runs musl userspace, so we install the aarch64-unknown-linux-musl HOST toolchain
# (a glibc rustc binary would not run on Akuma). A release kernel build does not need
# build-std (profile.release = panic="abort" uses the precompiled aarch64-unknown-none
# std). rust-src is still shipped for any future build-std profile.
RUST_CMD=''
if [ "$WITH_RUST_TOOLCHAIN" = true ]; then
    RUST_CMD='
        echo "=== Installing nightly Rust toolchain into the disk ==="
        RUST_HOST=aarch64-unknown-linux-musl
        DIST=https://static.rust-lang.org/dist
        PREFIX=/mnt/disk/usr/local

        # Host-side tools needed to fetch/unpack/install (these live in the container,
        # not the disk). bash is required by the rust components install.sh.
        apk add --no-cache curl xz bash >/dev/null

        # C toolchain INTO the disk (clang/lld for linking, gcc/binutils/make for cc-rs build
        # scripts, musl-dev for headers + static libs).
        echo "Installing C toolchain (clang lld gcc binutils make musl-dev) into disk..."
        apk --root /mnt/disk --no-scripts add clang lld gcc binutils make musl-dev

        mkdir -p /tmp/rust
        for comp in \
            rustc-nightly-$RUST_HOST \
            cargo-nightly-$RUST_HOST \
            rust-std-nightly-$RUST_HOST \
            rust-std-nightly-aarch64-unknown-none \
            rust-src-nightly ; do
            echo "Downloading $comp ..."
            curl -fsSL "$DIST/$comp.tar.xz" -o /tmp/rust/$comp.tar.xz
            echo "Extracting $comp ..."
            # Decompress with the real xz binary (busybox tar -J chokes on these
            # large/modern .xz streams: "corrupted data / short read").
            xz -dc /tmp/rust/$comp.tar.xz | tar x -C /tmp/rust
            echo "Installing $comp -> $PREFIX ..."
            (cd /tmp/rust/$comp && ./install.sh --prefix="$PREFIX" --disable-ldconfig)
            rm -rf /tmp/rust/$comp /tmp/rust/$comp.tar.xz
        done

        # PATH for the in-VM shell (best-effort; the playbook also sets it explicitly).
        mkdir -p /mnt/disk/etc/profile.d
        printf "export PATH=/usr/local/bin:\$PATH\n" > /mnt/disk/etc/profile.d/rust.sh

        echo "Rust toolchain installed:"
        ls /mnt/disk/usr/local/bin
    '
fi

# Essential symlinks (git -> scratch + a handful of busybox commands). Run for the base
# populate/bin/etc modes but NOT for an overlay-only pass (which must not touch /bin).
SYMLINK_CMD=''
if [ -z "$OVERLAY_DIR" ]; then
    SYMLINK_CMD='
        # Create git -> scratch symlink so "git clone" works without specifying scratch
        ln -sf scratch /mnt/disk/bin/git
        echo "Created /bin/git -> scratch"

        # Create essential busybox symlinks (apk --no-scripts skips post-install triggers).
        # Prefer busybox.static (installed via --with-apk/--with-musl-dev); fall back to
        # plain busybox when it is absent (e.g. a bare/--bin-only populate on an image that
        # never apk-installed busybox-static) so these do not become dangling symlinks that
        # shadow perfectly good regular-file copies the base copy just staged (this bit a
        # devbox --bin-only re-populate: resolve_symlinks("/bin/sh") -> "busybox.static",
        # which did not exist, so spawning the shell failed with "Failed to stat
        # /bin/busybox.static").
        BB=busybox.static
        [ -e /mnt/disk/bin/$BB ] || BB=busybox
        if [ -e /mnt/disk/bin/$BB ]; then
            for cmd in sh chmod ls mkdir rm cat echo grep; do
                ln -sf $BB /mnt/disk/bin/$cmd 2>/dev/null || true
            done
            echo "Created busybox symlinks -> $BB"

            # Full applet set by default (not just --full-busybox): every prior
            # session that used this disk without --full-busybox hit missing
            # `sleep`/`ps`/`wc`/`md5sum`/etc — real time lost to `busybox <applet>`
            # workarounds discovered one command at a time over SSH.
            #
            # Do NOT use `busybox --install -s` here. It points every link at the
            # path busybox was INVOKED as — /mnt/disk/bin/busybox, the mount point
            # inside this container. That path does not exist in the guest, where
            # the image is mounted at /, so all ~295 applet links dangle while the
            # handful written by the loop above (bare relative target) keep working.
            # That is what left `head`/`wc`/`sed`/`ps` "not found" over SSH on a
            # disk that visibly had busybox and 300+ symlinks in /bin.
            #
            # Use the binary'"'"'s own applet list, but link RELATIVELY, exactly like
            # the FULL_BUSYBOX_CMD block below.
            APPLETS="$(/mnt/disk/bin/$BB --list 2>/dev/null || true)"
            if [ -n "$APPLETS" ]; then
                for app in $APPLETS; do
                    # Never clobber a real (non-symlink) binary we ship
                    # (git->scratch, tcc, meow, curl, scratch, ...).
                    if [ -e /mnt/disk/bin/$app ] && [ ! -L /mnt/disk/bin/$app ]; then
                        continue
                    fi
                    ln -sf $BB /mnt/disk/bin/$app 2>/dev/null || true
                done
                echo "Installed full busybox applet set -> $BB (relative links)"
            else
                echo "WARN: busybox --list produced nothing; only the essential symlinks above exist (pass --full-busybox for the curated fallback list)"
            fi
        else
            echo "WARN: no busybox binary on disk; skipping essential busybox symlinks"
        fi
    '
fi

# Full busybox applet symlink set (--full-busybox). Composable with any mode.
FULL_BUSYBOX_CMD=''
if [ "$FULL_BUSYBOX" = true ]; then
    FULL_BUSYBOX_CMD='
        echo "Generating full busybox applet symlinks..."
        BB=busybox.static
        [ -e /mnt/disk/bin/$BB ] || BB=busybox
        if [ -e /mnt/disk/bin/$BB ]; then
            # Prefer the binary'"'"'s own applet list; fall back to a curated set if it cannot
            # be exec'"'"'d in this container (e.g. arch mismatch).
            APPLETS="$(/mnt/disk/bin/$BB --list 2>/dev/null || true)"
            if [ -z "$APPLETS" ]; then
                APPLETS="awk sed grep egrep fgrep find xargs tar gzip gunzip zcat bzip2 xz unxz cpio \
                    less more head tail sort uniq wc cut tr nl fold comm paste \
                    cat tac printf dir cp mv rm mkdir rmdir ln touch stat readlink realpath \
                    basename dirname pwd env printenv date sleep usleep sync truncate \
                    chmod chown chgrp du df mount umount losetup mknod mkfifo \
                    ps top kill killall pgrep pkill nice renice free uptime watch \
                    id whoami who groups hostname uname clear reset tty stty \
                    test true false yes seq expr dd shuf \
                    sha1sum sha256sum sha512sum md5sum cksum base64 \
                    tee od hexdump xxd cmp diff patch strings split \
                    which whereis mktemp getopt \
                    wget nc telnet ping traceroute nslookup ifconfig route netstat \
                    ash hush"
            fi
            for app in $APPLETS; do
                # Never clobber a real (non-symlink) binary we ship (git->scratch,
                # tcc, meow, curl, scratch, ...).
                if [ -e /mnt/disk/bin/$app ] && [ ! -L /mnt/disk/bin/$app ]; then
                    continue
                fi
                ln -sf $BB /mnt/disk/bin/$app 2>/dev/null || true
            done
            echo "Linked busybox applets ($BB)"
        else
            echo "WARN: no busybox binary on disk; skipping applet symlinks"
        fi
    '
fi

# Use Docker to mount and copy files
# - Mount disk.img as a loop device inside the container
# - Copy bootstrap files (or an --overlay dir) to the mounted filesystem
docker run --rm --privileged \
    -v "$(pwd)/$DISK_IMG:/disk.img" \
    -v "$(pwd)/$BOOTSTRAP_DIR:/bootstrap:ro" \
    $OVERLAY_MOUNT \
    alpine:latest \
    sh -c "
        set -e

        # Install e2fsprogs for ext2 support (alpine uses busybox mount which supports ext2)
        echo 'Setting up mount...'

        # Create mount point
        mkdir -p /mnt/disk

        # Mount the disk image (loop device)
        mount -o loop /disk.img /mnt/disk

        $COPY_CMD

        $APK_CMD

        $RUST_CMD

        $SYMLINK_CMD

        $FULL_BUSYBOX_CMD

        # Sync and unmount
        sync
        umount /mnt/disk

        echo ''
        echo 'Done!'
    "

echo ""
if [ -n "$OVERLAY_DIR" ]; then
    echo "Successfully overlaid $OVERLAY_ABS onto $DISK_IMG"
elif [ "$BIN_ONLY" = true ]; then
    echo "Successfully updated /bin in $DISK_IMG"
elif [ "$WITH_RUST_TOOLCHAIN" = true ]; then
    echo "Successfully populated $DISK_IMG with the nightly Rust toolchain + packages"
elif [ "$WITH_APK" = true ] || [ "$WITH_MUSL_DEV" = true ]; then
    echo "Successfully populated $DISK_IMG with pre-installed packages"
else
    echo "Successfully populated $DISK_IMG"
fi

