#!/bin/sh
# Build the amd64 target's ext2 disk image.
#
# Replaces the raw two-sector probe disk `mkdisk.py` made. That disk existed to
# prove the DMA path end to end before there was a filesystem; now the
# filesystem proves it better, and the low-level check reads the **ext2
# superblock** instead — a structure the next layer up is about to parse, rather
# than a pattern invented for the test.
#
# # No Docker, no mount, no root
#
# `mkfs.ext2` creates the image and `debugfs -w -R write` puts files in it. Both
# ship with e2fsprogs and neither needs to mount anything, which is what makes
# this work unprivileged on macOS. `scripts/populate_disk.sh` uses Docker for the
# aarch64 image because that one holds a whole distro; this holds a handful of
# files and does not need the machinery.
#
#   amd64/mkdisk.sh [image] [size-mib]
set -e

HERE=$(dirname "$0")
cd "$HERE/.."

IMG="${1:-target/x86_64-unknown-none/release/amd64-root.img}"
# 8 MiB was enough before a real static libc existed on this image; musl's
# `libc.a` alone (staged 2026-09-04 so tcc can link a real `printf` — see the
# musl staging block below) is ~9.4 MiB by itself, over the old default before
# adding a single byte of anything else. 32 MiB covered that, `/usr/include`'s
# ~200 files, and everything already here — but not a real `apk add`: a single
# `curl` install (14 packages: ca-certificates, musl, brotli-libs, c-ares,
# libcrypto3, libunistring, libidn2, nghttp2-libs, libpsl, libssl3, zlib,
# zstd-libs, libcurl, curl) ran the disk to `ENOSPC` partway through,
# discovered 2026-09-04 via `[close] persist failed for "...": no space` on
# the serial console — the real error, three layers back from what `apk`
# itself reported (`failed to commit …: No such file or directory`, its
# rename() finding no tmp file because the write that should have created it
# had already failed silently at `close(2)`; see that function's own comment
# in `crates/akuma-kernel-amd64/src/fd.rs`). 128 MiB left headroom for a handful of dependency
# chains — but not for real use: `apk add tar tcc` plus the staged musl-dev
# filled it on the HP box and the next write truncated a binary
# (`[spawn] load failed: image is shorter than elf64 header`). **512 MiB
# 2026-09-06.** This is a RAM disk GRUB loads whole into memory, so it costs
# half a gigabyte of the ~3 GiB the kernel can address (`PHYSMAP_LIMIT`), which
# is the price until there is an AHCI driver and a real disk
# (`docs/archive/AKUMA_SELF_HEALING_PORT.md` §"A proper disk").
SIZE_MIB="${2:-512}"

# e2fsprogs is keg-only under Homebrew, so its tools are not on PATH by default.
find_tool() {
    for p in "$1" "/opt/homebrew/opt/e2fsprogs/sbin/$1" "/usr/local/sbin/$1" "/sbin/$1"; do
        command -v "$p" >/dev/null 2>&1 && { echo "$p"; return 0; }
    done
    return 1
}
MKFS=$(find_tool mkfs.ext2) || {
    echo "mkfs.ext2 not found. On macOS: brew install e2fsprogs" >&2
    exit 1
}
DEBUGFS=$(find_tool debugfs) || {
    echo "debugfs not found (it ships with e2fsprogs)" >&2
    exit 1
}

# The guest ELF, wherever cargo put it. Built by crates/akuma-kernel-amd64/build.rs into OUT_DIR, so
# the path carries a hash and has to be searched for rather than spelled.
HELLO=$(find target/x86_64-unknown-none/release/build -name hello.elf 2>/dev/null | head -1)
FDPROBE=$(find target/x86_64-unknown-none/release/build -name fdprobe.elf 2>/dev/null | head -1)
ISOPROBE=$(find target/x86_64-unknown-none/release/build -name isoprobe.elf 2>/dev/null | head -1)
[ -n "$HELLO" ] || {
    echo "hello.elf not found — run 'cargo build -p akuma --target x86_64-unknown-none --release' first" >&2
    exit 1
}

# paws, the shell. Built here rather than by `userspace/build.sh`, which targets
# aarch64-musl: this is the same source compiled for `x86_64-unknown-none`
# against the ported `libakuma`. Best-effort — a tree where paws does not build
# still gets a bootable image with the probes on it.
PAWS=""
HTTPD=""
SSHD=""
HERD=""
HGET=""
WALL=""
BOX=""
KLOGD=""
POWERSAVED=""
# `box` — the OCI/container CLI (`register_box`/`spawn_ext` from userspace),
# added once `sc-containers` and the `spawn_ext`/box syscall arms existed on
# this target (`docs/archive/AKUMA_AMD64_BOX_SPAWN_EXT.md`). It builds for
# `x86_64-unknown-none` with no changes of its own — every one of its
# dependencies (`libakuma`, `libakuma-tls`, `akuma-tar`, `picojson`) was
# already ported by the five programs above it, `hget` in particular already
# proving the in-process TLS `box pull` needs.
for prog in paws httpd herd hget wall box wifi klogd powersaved; do
    if (cd userspace && cargo build -q -p "$prog" --target x86_64-unknown-none --release 2>/dev/null); then
        found=$(find userspace/target/x86_64-unknown-none/release -maxdepth 1 -name "$prog" -type f | head -1)
        [ "$prog" = paws ] && PAWS="$found"
        [ "$prog" = httpd ] && HTTPD="$found"
        [ "$prog" = herd ] && HERD="$found"
        [ "$prog" = hget ] && HGET="$found"
        [ "$prog" = wall ] && WALL="$found"
        [ "$prog" = box ] && BOX="$found"
        [ "$prog" = wifi ] && WIFI="$found"
        [ "$prog" = klogd ] && KLOGD="$found"
        [ "$prog" = powersaved ] && POWERSAVED="$found"
    fi
done

# copypaste — `wl-copy`, `wl-paste` and `herdr-paste`: a userland clipboard for
# the console, which has no compositor (userspace/copypaste/README.md). One
# package, three binaries, so it is not in the loop above.
COPYPASTE=
if (cd userspace && cargo build -q -p copypaste --target x86_64-unknown-none --release 2>/dev/null); then
    COPYPASTE=userspace/target/x86_64-unknown-none/release
fi

# ruststd — the Rust `std` probe (2026-09-06).
#
# The odd one out in every way that matters, and each way is the point:
#
#   * `x86_64-unknown-linux-musl`, not `x86_64-unknown-none`. It links a **real
#     musl** and a real `std`, so the code that runs before `main` —
#     `__libc_start_main`, the static-PIE self-relocation, `__init_tp`,
#     `std::rt::init` — is the actual thing rustc's own binaries run, not a
#     hand-rolled approximation. That prologue is where the self-hosting
#     blockers live; see `docs/archive/AKUMA_AMD64_RUST_STD.md`.
#   * `rustc` directly, not cargo, for the same reason `crates/akuma-kernel-amd64/build.rs` does it:
#     one file, no dependencies, and a nested cargo would want its own target
#     directory to avoid the parent's lock.
#   * staged onto the disk rather than `include_bytes!`d into the kernel. It is
#     600 KiB and it is a guest program, not a self-test fixture.
#
# The linker is the whole reason this is best-effort: the host is Apple Silicon,
# so `cc` is Apple clang and cannot emit ELF. `x86_64-linux-musl-gcc` (Homebrew
# `musl-cross`) can, and is the same class of tool `userspace/build.sh` uses for
# aarch64. A tree without it still gets a bootable image, minus this probe.
#
# `-C strip=debuginfo`, not `strip=symbols`: std ships with DWARF that takes the
# binary from 600 KiB to 4.7 MiB, and dropping it costs nothing here — but the
# symbol table is what a panic backtrace needs, and diagnosing this program is
# the reason it exists.
RUSTSTD=""
RUSTSTD_OUT=target/x86_64-unknown-linux-musl/release/ruststd
if command -v x86_64-linux-musl-gcc >/dev/null 2>&1; then
    mkdir -p "$(dirname "$RUSTSTD_OUT")"
    if rustc --edition 2024 --target x86_64-unknown-linux-musl \
            -C opt-level=2 -C debuginfo=0 -C strip=debuginfo \
            -C linker=x86_64-linux-musl-gcc \
            -o "$RUSTSTD_OUT" userspace/amd64/ruststd/ruststd.rs 2>/dev/null; then
        RUSTSTD="$RUSTSTD_OUT"
    else
        echo "note: ruststd probe did not build (rustup target add x86_64-unknown-linux-musl?)" >&2
    fi
else
    echo "note: ruststd probe skipped — no x86_64-linux-musl-gcc (brew install musl-cross)" >&2
fi

# tcc, ported to this target 2026-09-04. `userspace/tcc` is not a workspace
# member (its own `Cargo.toml` declares `[workspace]` with no members, so it
# is its own root — see `userspace/Cargo.toml`'s comment on the
# submodule-backed crates), hence `--manifest-path` rather than `-p tcc`.
# `TCC_LIBTCC1` is the runtime archive + tcc's own internal headers
# (`libtcc1-amd64.tar` — named apart from aarch64's `libtcc1.tar` so one
# arch's build can never clobber the other's, see `userspace/tcc/build.rs`).
TCC=""
TCC_LIBTCC1=""
if (cd userspace && cargo build -q --manifest-path tcc/Cargo.toml --target x86_64-unknown-none --release 2>/dev/null); then
    TCC=$(find userspace/tcc/target/x86_64-unknown-none/release -maxdepth 1 -name tcc -type f | head -1)
    [ -f userspace/tcc/dist/libtcc1-amd64.tar ] && TCC_LIBTCC1="userspace/tcc/dist/libtcc1-amd64.tar"
fi

# sshd with its default features, `fork-sessions` included: every target has `fork`, so a session is
# a process (isolation, a second core). `builtin-paws` is the one extra; the defaults carry `akuma` and
# `emergency-paws` (a `/bin/sh` link dropped by a full `/bin` directory — see the `expand_dir` comment
# below — is what leaves a session with "failed to spawn '/bin/sh'" and nothing else to try).
if (cd userspace && cargo build -q -p sshd --features builtin-paws \
        --target x86_64-unknown-none --release 2>/dev/null); then
    SSHD=$(find userspace/target/x86_64-unknown-none/release -maxdepth 1 -name sshd -type f | head -1)
    # The **client**, from the same package's second `[[bin]]`. `cargo build -p
    # sshd` has been producing it all along; it was simply never staged, so the
    # box could be sshed *into* and could not ssh *out*. On a machine whose only
    # console is ssh, that asymmetry is the difference between a node you can
    # inspect and one you can work from.
    SSH_CLI=$(find userspace/target/x86_64-unknown-none/release -maxdepth 1 -name ssh -type f | head -1)
fi

# A test keypair for `sshd`'s pubkey auth. Generated once into `target/` (which
# is git-ignored) and reused, so `ssh -i` has a stable key. sshd generates its
# own *host* key on first run and tolerates not being able to persist it, so
# only the client key needs to survive across boots.
SSH_TEST_KEY="target/x86_64-unknown-none/release/amd64-ssh-test-key"
if [ -n "$SSHD" ] && [ ! -f "$SSH_TEST_KEY" ]; then
    ssh-keygen -q -t ed25519 -N '' -C 'akuma-amd64-test' -f "$SSH_TEST_KEY" </dev/null || true
fi

mkdir -p "$(dirname "$IMG")"
rm -f "$IMG"

# 4 KiB blocks — the same setup as the devbox image (`scripts/create_disk.sh`),
# not the 1 KiB this script used until 2026-09-04. The small-block choice was a
# deliberate indirect-block exercise, and `akuma-ext2`'s host tests cover those
# paths regardless; on real hardware/VMs the added divergence from the image
# the aarch64 kernel actually runs cost more than the coverage taught.
"$MKFS" -q -F -b 4096 -L AKUMA-AMD64 "$IMG" "${SIZE_MIB}m"

# A known text file, so a read can be checked against content rather than
# against "no error". The bytes are position-dependent for the same reason the
# old raw pattern was: a short read shows up as a mismatch at the first byte
# that was not transferred.
TMP=$(mktemp -d)
trap 'rm -rf "$TMP"' EXIT
printf 'AKUMA/amd64 ext2 probe\n' > "$TMP/probe.txt"
i=0
while [ $i -lt 200 ]; do
    printf 'line %03d padding padding padding\n' "$i" >> "$TMP/probe.txt"
    i=$((i + 1))
done

"$DEBUGFS" -w -R "mkdir /bin" "$IMG" >/dev/null 2>&1
"$DEBUGFS" -w -R "write $HELLO bin/hello" "$IMG" >/dev/null 2>&1
[ -n "$FDPROBE" ] && "$DEBUGFS" -w -R "write $FDPROBE bin/fdprobe" "$IMG" >/dev/null 2>&1
# The behavioural isolation probe (`userspace/amd64/isoprobe`): run as init, it execs itself by this path.
[ -n "$ISOPROBE" ] && "$DEBUGFS" -w -R "write $ISOPROBE bin/isoprobe" "$IMG" >/dev/null 2>&1
# The C ext2 probes (`userspace/ext2probe/c/build.sh`). Static musl, no
# `libakuma` — which is why they exist: the Rust `ext2probe` beside them does not
# build for x86_64, so its measurements could not be run on this kernel at all.
# `pin_reclaim` is the `unlink`-of-a-mapped-file space-leak gate.
for P in pin_reclaim read_syscall_cost fs_ops_cost; do
    SRC="userspace/ext2probe/c/x86_64/$P"
    [ -f "$SRC" ] && "$DEBUGFS" -w -R "write $SRC bin/$P" "$IMG" >/dev/null 2>&1
done
[ -n "$PAWS" ] && "$DEBUGFS" -w -R "write $PAWS bin/paws" "$IMG" >/dev/null 2>&1
[ -n "$HTTPD" ] && "$DEBUGFS" -w -R "write $HTTPD bin/httpd" "$IMG" >/dev/null 2>&1
[ -n "$HERD" ] && "$DEBUGFS" -w -R "write $HERD bin/herd" "$IMG" >/dev/null 2>&1
# `hget`: HTTPS in-process via `libakuma-tls`. See userspace/hget for why this
# exists instead of a staged `curl` — busybox `wget https://` needs a
# `socketpair` and an `ssl_client` binary, neither of which this target has.
[ -n "$HGET" ] && "$DEBUGFS" -w -R "write $HGET bin/hget" "$IMG" >/dev/null 2>&1
[ -n "$BOX" ] && "$DEBUGFS" -w -R "write $BOX bin/box" "$IMG" >/dev/null 2>&1
# `wall`: a line straight to the framebuffer/serial console via the Akuma-private
# `console_notify` syscall (served by this target's kernel only). The HP box has a screen and no keyboard, so this is how an ssh
# session leaves a note on the display in front of it.
[ -n "$WALL" ] && "$DEBUGFS" -w -R "write $WALL bin/wall" "$IMG" >/dev/null 2>&1
# `wifi`: the wifi manager — /etc/wifi/<network> + the kernel's /dev/wifi0
# (proposals/AKUMA_WIFI_CONTROL.md). Its herd service is staged `available`,
# not enabled: a box with no wifi backend has no /dev/wifi0 to manage.
[ -n "$WIFI" ] && "$DEBUGFS" -w -R "write $WIFI bin/wifi" "$IMG" >/dev/null 2>&1
# `klogd` + `powersaved`: the resident daemons as binaries, not shell loops
# (the layout doc's "Binaries, not scripts"). Neither is enabled here: they
# belong to the ryzen image's service set, which overlays/ryzen stages.
[ -n "$KLOGD" ] && "$DEBUGFS" -w -R "write $KLOGD bin/klogd" "$IMG" >/dev/null 2>&1
[ -n "$POWERSAVED" ] && "$DEBUGFS" -w -R "write $POWERSAVED bin/powersaved" "$IMG" >/dev/null 2>&1
# `copypaste`: herdr and hx find them through WAYLAND_DISPLAY, which the console
# service below sets.
if [ -n "$COPYPASTE" ]; then
    for b in wl-copy wl-paste herdr-paste; do
        "$DEBUGFS" -w -R "write $COPYPASTE/$b bin/$b" "$IMG" >/dev/null 2>&1
    done
fi
# `ruststd`: the Rust std probe. Run it with `INIT=/bin/ruststd`.
[ -n "$RUSTSTD" ] && "$DEBUGFS" -w -R "write $RUSTSTD bin/ruststd" "$IMG" >/dev/null 2>&1

# tcc + its runtime archive.
if [ -n "$TCC" ]; then
    "$DEBUGFS" -w -R "write $TCC bin/tcc" "$IMG" >/dev/null 2>&1
    if [ -n "$TCC_LIBTCC1" ]; then
        LIBTCC1_STAGE=$(mktemp -d)
        tar xf "$TCC_LIBTCC1" -C "$LIBTCC1_STAGE"
        "$DEBUGFS" -w -R "mkdir /usr" "$IMG" >/dev/null 2>&1
        "$DEBUGFS" -w -R "mkdir /usr/lib" "$IMG" >/dev/null 2>&1
        "$DEBUGFS" -w -R "mkdir /usr/lib/tcc" "$IMG" >/dev/null 2>&1
        "$DEBUGFS" -w -R "mkdir /usr/lib/tcc/include" "$IMG" >/dev/null 2>&1
        "$DEBUGFS" -w -R "write $LIBTCC1_STAGE/usr/lib/tcc/libtcc1.a usr/lib/tcc/libtcc1.a" "$IMG" >/dev/null 2>&1
        for hdr in "$LIBTCC1_STAGE"/usr/lib/tcc/include/*; do
            [ -f "$hdr" ] && "$DEBUGFS" -w -R "write $hdr usr/lib/tcc/include/$(basename "$hdr")" "$IMG" >/dev/null 2>&1
        done
        rm -rf "$LIBTCC1_STAGE"
    fi
    "$DEBUGFS" -w -R "mkdir /tmp" "$IMG" >/dev/null 2>&1

    # A real musl static libc (2026-09-04), so tcc can link a real `printf`
    # instead of only the libc-free `-nostdlib` shape below. `userspace/tcc/
    # build.rs` already downloads+caches an Alpine musl-dev apk for x86_64 to
    # get *headers* to build tcc itself against; that same apk also carries
    # the static archive and crt objects (`usr/lib/libc.a`, `crt1.o`,
    # `crti.o`, `crtn.o`, …) and the full musl public header tree
    # (`usr/include/stdio.h` and friends) — apk-tools' `musl-dev` package is
    # the same package `populate_disk.sh --with-musl-dev` installs on the
    # AArch64 image via `apk add`, just reached here by unpacking the same
    # apk instead of running a package manager this target does not have.
    # `libc.a` alone is ~9.4 MiB, which is why `SIZE_MIB`'s default grew.
    MUSL_APK="userspace/tcc/vendor/musl-dev-x86_64.apk"
    if [ -f "$MUSL_APK" ]; then
        MUSL_STAGE=$(mktemp -d)
        tar xzf "$MUSL_APK" -C "$MUSL_STAGE" usr/lib usr/include
        "$DEBUGFS" -w -R "mkdir /usr/include" "$IMG" >/dev/null 2>&1
        # Static archives + crt objects only — `-static` never touches
        # `libc.so`, and nothing on this target links dynamically at all yet.
        for f in "$MUSL_STAGE"/usr/lib/*.a "$MUSL_STAGE"/usr/lib/*.o; do
            [ -f "$f" ] && "$DEBUGFS" -w -R "write $f usr/lib/$(basename "$f")" "$IMG" >/dev/null 2>&1
        done
        # `debugfs` has no recursive "write a directory tree" — one `mkdir`
        # per subdirectory (musl's public headers are one level deep: bits/,
        # sys/, netinet/, …), then every file, mirroring by hand what
        # `copy_dir_recursive` in `userspace/tcc/build.rs` does for tcc's own
        # (much smaller) internal header set.
        for d in $(find "$MUSL_STAGE/usr/include" -mindepth 1 -type d); do
            rel=${d#"$MUSL_STAGE/usr/include/"}
            "$DEBUGFS" -w -R "mkdir /usr/include/$rel" "$IMG" >/dev/null 2>&1
        done
        for f in $(find "$MUSL_STAGE/usr/include" -type f); do
            rel=${f#"$MUSL_STAGE/usr/include/"}
            "$DEBUGFS" -w -R "write $f usr/include/$rel" "$IMG" >/dev/null 2>&1
        done
        rm -rf "$MUSL_STAGE"
    fi

    # Two proof programs. `probe_tcc.c` is deliberately libc-free
    # (`-nostdlib`, its own `_start`, a raw-`syscall` `_exit`) — a fast,
    # independent check that tcc itself still compiles+links+writes even if
    # something above went wrong with the musl staging. `hello.c` is the
    # AArch64 acceptance tests' own file, byte-for-byte
    # (`bootstrap/tmp/hello.c`) — the real `#include <stdio.h>` + `printf`
    # test the musl staging above exists for.
    cat > "$TMP/probe_tcc.c" <<'EOF'
/* Deliberately libc-free — see mkdisk.sh's comment on why. */
static void _exit_now(int code) {
    __asm__ volatile (
        "syscall"
        :
        : "a"(231), "D"(code)
        : "rcx", "r11", "memory"
    );
}

void _start(void) {
    _exit_now(42);
}
EOF
    "$DEBUGFS" -w -R "write $TMP/probe_tcc.c tmp/probe_tcc.c" "$IMG" >/dev/null 2>&1
    cat > "$TMP/hello.c" <<'EOF'
#include <stdio.h>

int main() {
  printf("Hello, Akuma!\n");
  return 0;
}
EOF
    "$DEBUGFS" -w -R "write $TMP/hello.c tmp/hello.c" "$IMG" >/dev/null 2>&1
fi

# apk (2026-09-04): Alpine's real `apk-tools-static` binary, the same
# pre-built artifact `userspace/apk-tools` stages for the AArch64 image —
# fetched here directly rather than through that crate, because its own
# `build.rs` is pinned to the aarch64 download URLs and bootstrap paths.
# `apk.static` is `-static-pie` (`ET_DYN`, no `PT_INTERP`) — loadable only
# since `crates/akuma-kernel-amd64/src/loader.rs` grew static-PIE support the same day; see that
# file's module header for why the kernel does *not* process its `DT_RELR`
# relocations itself (musl's own startup code does, once it can find its
# program headers via `AT_PHDR`).
APK_VENDOR="target/x86_64-unknown-none/release/apk-vendor"
mkdir -p "$APK_VENDOR"
APK_STATIC_APK="$APK_VENDOR/apk-tools-static.apk"
ALPINE_KEYS_APK="$APK_VENDOR/alpine-keys.apk"
CACERT="$APK_VENDOR/cacert.pem"
[ -f "$APK_STATIC_APK" ] || curl -sSLf -o "$APK_STATIC_APK" \
    "https://dl-cdn.alpinelinux.org/alpine/latest-stable/main/x86_64/apk-tools-static-3.0.8-r0.apk" \
    || rm -f "$APK_STATIC_APK"
[ -f "$ALPINE_KEYS_APK" ] || curl -sSLf -o "$ALPINE_KEYS_APK" \
    "https://dl-cdn.alpinelinux.org/alpine/latest-stable/main/x86_64/alpine-keys-2.6-r0.apk" \
    || rm -f "$ALPINE_KEYS_APK"
# Mozilla's CA bundle — Alpine's CDN has been HTTPS-only since early 2026
# (plain HTTP returns 403), so `apk update`/`apk add` cannot work without one.
[ -f "$CACERT" ] || curl -sSLf -o "$CACERT" "https://curl.se/ca/cacert.pem" || rm -f "$CACERT"

if [ -f "$APK_STATIC_APK" ]; then
    APK_STAGE=$(mktemp -d)
    tar xzf "$APK_STATIC_APK" -C "$APK_STAGE" sbin/apk.static
    "$DEBUGFS" -w -R "write $APK_STAGE/sbin/apk.static bin/apk" "$IMG" >/dev/null 2>&1

    # `/etc` itself isn't created until the SSHD/DNS blocks further down —
    # this block runs first, so it has to make its own parent directory
    # rather than assume one of theirs already ran. Idempotent like every
    # other `mkdir` in this script (`/etc` itself is mkdir'd twice more,
    # later, on purpose — see those blocks). `/etc/apk` is needed
    # unconditionally below (repositories/arch/world), not only when the
    # signing keys downloaded, so it is made here rather than nested inside
    # that `if`.
    "$DEBUGFS" -w -R "mkdir /etc" "$IMG" >/dev/null 2>&1
    "$DEBUGFS" -w -R "mkdir /etc/apk" "$IMG" >/dev/null 2>&1

    if [ -f "$ALPINE_KEYS_APK" ]; then
        tar xzf "$ALPINE_KEYS_APK" -C "$APK_STAGE" etc/apk/keys
        "$DEBUGFS" -w -R "mkdir /etc/apk/keys" "$IMG" >/dev/null 2>&1
        for key in "$APK_STAGE"/etc/apk/keys/*; do
            [ -f "$key" ] && "$DEBUGFS" -w -R "write $key etc/apk/keys/$(basename "$key")" "$IMG" >/dev/null 2>&1
        done
    fi

    # The two keys `overlays/devbox/rootfs/etc/apk/keys/` carries — same
    # files, byte for byte. `alpine-keys-2.6` (above) predates them, and
    # `616ae350` is the 4096-bit RSA key that signs *current* `latest-stable`
    # APKINDEX; without it apk 3.0.8 reports every fetched index as
    # `UNTRUSTED signature` even though the fetch itself was fine
    # (`docs/archive/APK_MISSING_SYSCALLS.md` "The key files", 2026-09-04).
    for key in overlays/devbox/rootfs/etc/apk/keys/*.pub; do
        [ -f "$key" ] && "$DEBUGFS" -w -R "write $key etc/apk/keys/$(basename "$key")" "$IMG" >/dev/null 2>&1
    done
    rm -rf "$APK_STAGE"

    printf 'https://dl-cdn.alpinelinux.org/alpine/latest-stable/main\nhttps://dl-cdn.alpinelinux.org/alpine/latest-stable/community\n' \
        > "$TMP/apk-repositories"
    "$DEBUGFS" -w -R "write $TMP/apk-repositories etc/apk/repositories" "$IMG" >/dev/null 2>&1
    printf 'x86_64\n' > "$TMP/apk-arch"
    "$DEBUGFS" -w -R "write $TMP/apk-arch etc/apk/arch" "$IMG" >/dev/null 2>&1
    printf '' > "$TMP/apk-world"
    "$DEBUGFS" -w -R "write $TMP/apk-world etc/apk/world" "$IMG" >/dev/null 2>&1

    if [ -f "$CACERT" ]; then
        "$DEBUGFS" -w -R "mkdir /etc/ssl" "$IMG" >/dev/null 2>&1
        "$DEBUGFS" -w -R "mkdir /etc/ssl/certs" "$IMG" >/dev/null 2>&1
        "$DEBUGFS" -w -R "write $CACERT etc/ssl/certs/ca-certificates.crt" "$IMG" >/dev/null 2>&1
        "$DEBUGFS" -w -R "write $CACERT etc/ssl/cert.pem" "$IMG" >/dev/null 2>&1
    fi

    # Seed the package database so `apk add` works without `--initdb`, and the
    # empty cache dir `apk` expects to find (both match
    # `userspace/apk-tools/build.rs`'s bootstrap layout for the AArch64 image).
    "$DEBUGFS" -w -R "mkdir /lib" "$IMG" >/dev/null 2>&1
    "$DEBUGFS" -w -R "mkdir /lib/apk" "$IMG" >/dev/null 2>&1
    "$DEBUGFS" -w -R "mkdir /lib/apk/db" "$IMG" >/dev/null 2>&1
    printf '' > "$TMP/apk-empty"
    "$DEBUGFS" -w -R "write $TMP/apk-empty lib/apk/db/installed" "$IMG" >/dev/null 2>&1
    "$DEBUGFS" -w -R "write $TMP/apk-empty lib/apk/db/triggers" "$IMG" >/dev/null 2>&1
    # The dynamic linker, and a dynamically-linked binary to prove it runs.
    #
    # Every other binary on this image is static or static-PIE, because until
    # 2026-09-06 the loader refused `PT_INTERP` outright. Alpine's stock
    # `busybox` package is the opposite shape — `ET_DYN` with
    # `PT_INTERP=/lib/ld-musl-x86_64.so.1` — so it exercises the whole path the
    # kernel is now responsible for: place the program, place the linker at
    # `INTERP_BASE`, enter at the *linker's* entry, and report `AT_BASE`.
    # Everything after that happens in ring 3.
    #
    # Installed as `/bin/busybox.dyn`, NOT over `/bin/busybox`: the static one
    # is what `init=` and every `sh` on this image runs, and swapping it would
    # make a dynamic-linking regression look like the machine failing to boot.
    MUSL_RT_APK="$APK_VENDOR/musl.apk"
    BB_DYN_APK="$APK_VENDOR/busybox-dyn.apk"
    [ -f "$MUSL_RT_APK" ] || curl -sSLf -o "$MUSL_RT_APK" \
        "https://dl-cdn.alpinelinux.org/alpine/latest-stable/main/x86_64/musl-1.2.6-r2.apk" \
        || rm -f "$MUSL_RT_APK"
    [ -f "$BB_DYN_APK" ] || curl -sSLf -o "$BB_DYN_APK" \
        "https://dl-cdn.alpinelinux.org/alpine/latest-stable/main/x86_64/busybox-1.37.0-r31.apk" \
        || rm -f "$BB_DYN_APK"
    if [ -f "$MUSL_RT_APK" ] && [ -f "$BB_DYN_APK" ]; then
        DYN="$TMP/dyn"
        mkdir -p "$DYN"
        # apk files are gzipped tars with a signature member first; `tar` on a
        # concatenated stream reads the first archive only, so name the members
        # explicitly and ignore the exit status of the signature pass.
        #
        # Absolute paths, not `$OLDPWD`: the first `cd` moves it, so a second
        # `$OLDPWD`-relative path in the same subshell resolves somewhere else.
        # That is how the interpreter landed and `busybox.dyn` silently did not.
        MUSL_RT_ABS=$(cd "$(dirname "$MUSL_RT_APK")" && pwd)/$(basename "$MUSL_RT_APK")
        BB_DYN_ABS=$(cd "$(dirname "$BB_DYN_APK")" && pwd)/$(basename "$BB_DYN_APK")
        ( cd "$DYN" && tar xzf "$MUSL_RT_ABS" lib/ld-musl-x86_64.so.1 2>/dev/null
          tar xzf "$BB_DYN_ABS" bin/busybox 2>/dev/null ) || true
        if [ -f "$DYN/lib/ld-musl-x86_64.so.1" ]; then
            "$DEBUGFS" -w -R "write $DYN/lib/ld-musl-x86_64.so.1 lib/ld-musl-x86_64.so.1" \
                "$IMG" >/dev/null 2>&1
            echo "  + /lib/ld-musl-x86_64.so.1"
        fi
        if [ -f "$DYN/bin/busybox" ]; then
            "$DEBUGFS" -w -R "write $DYN/bin/busybox bin/busybox.dyn" "$IMG" >/dev/null 2>&1
            echo "  + /bin/busybox.dyn (dynamically linked)"
        fi
    fi
    "$DEBUGFS" -w -R "mkdir /var" "$IMG" >/dev/null 2>&1
    "$DEBUGFS" -w -R "mkdir /var/cache" "$IMG" >/dev/null 2>&1
    "$DEBUGFS" -w -R "mkdir /var/cache/apk" "$IMG" >/dev/null 2>&1
fi

# busybox: a real static musl x86_64 binary (ET_EXEC, non-PIE), fetched once and
# cached. It is the test that the ELF loader and the Linux syscall surface hold
# up under a program the tree did not compile. `/bin/sh` and a handful of applet
# names are hard-linked to it so a multicall dispatch on `argv[0]` works.
BB_VER=1.35.0
BB="target/x86_64-unknown-none/release/busybox-x86_64"
if [ ! -f "$BB" ]; then
    mkdir -p "$(dirname "$BB")"
    curl -sSL -o "$BB" "https://www.busybox.net/downloads/binaries/${BB_VER}-x86_64-linux-musl/busybox" || rm -f "$BB"
fi
if [ -f "$BB" ]; then
    "$DEBUGFS" -w -R "write $BB bin/busybox" "$IMG" >/dev/null 2>&1
    # The applet set. Wider since 2026-09-05 for one reason: on the HP box ssh
    # is the console (no HID stack for its USB keyboard), so whatever is not
    # linked here is simply not available on that machine — there is no second
    # way in to add it. Each name costs one directory entry and no space.
    #
    # 2026-09-19: linked EVERY applet this exact binary defines (`busybox
    # --list` on the box, 400 names) rather than a hand-picked ~80 — the
    # curated list was cutting off things nobody had noticed missing yet
    # (`patch`, `xxd`, `sha1sum`, `less`'s friends, the whole `ip`/`ipaddr`
    # family, `su`, `passwd`, …) for no saving worth the surprise. Most of the
    # extra names will simply error at runtime (no `/etc/passwd`, no module
    # loader, no `/dev` nodes for the storage/mtd tools) — that is a
    # capability gap, not a reason to withhold the *name*, and costs nothing
    # to leave linked.
    #
    # Two names are deliberately EXCLUDED even though this binary defines
    # them: `httpd` and `wall` both collide with a dedicated Akuma-native
    # `/bin/{httpd,wall}` staged later in this script (its own server, its own
    # `console_notify` syscall) — the later `write` clobbers a same-name
    # hardlink either way, so this is belt-and-suspenders against a future
    # reordering silently swapping the real binary for busybox's much thinner
    # stand-in. `sh` stays: nothing else provides it.
    #
    # `reboot`/`halt`/`poweroff` are still worth calling out: `reboot(2)` is
    # wired (`crates/akuma-kernel-amd64/src/reboot.rs`), so they are how that box gets shut down
    # cleanly from a session instead of by holding its power button.
    #
    # A gap no applet list fixes: anything needing a pipeline or a redirect.
    # busybox `sh` runs plain commands on this target but `cmd | cmd` fails —
    # fds 0/1/2 are not entries in `fd.rs`'s table (`FIRST_FILE_FD = 3`), so
    # `dup2` onto them cannot work. Regenerate this list with
    # `busybox --list | sort -u` against a fresh `$BB` if the pinned
    # `BB_VER` above ever changes.
    # Grow /bin FIRST. `debugfs ln` does not expand a full directory (only
    # `write` does, through its own retry), and the old loop discarded its
    # errors, so once /bin's first 4 KiB block filled — about 270 entries,
    # crossed when this list went to all 400 applets on 2026-09-19 — every
    # later name silently failed: everything from `pwd` on, **including
    # `sh`**. sshd then answered every exec with "failed to spawn '/bin/sh'"
    # (the ryzen guest's missing /bin/sh in LITTER_TRASHCAN_RYZEN_JOIN.md, and
    # again 2026-09-22: docs/archive/MIOT_MESH_ON_AKUMA.md). Two blocks is
    # room for the whole list plus everything staged into /bin after it.
    # Since 2026-09-23, sshd's `emergency-paws` feature (on above) retries
    # against `/bin/paws` when the configured shell can't be spawned at all —
    # a safety net for exactly this failure mode recurring in some *new* way,
    # not a reason to be less careful about `/bin` staging.
    # See proposals/AMD64_SPAWN_PIPE_LEAK.md "Follow-up".
    "$DEBUGFS" -w -R "expand_dir /bin" "$IMG" >/dev/null 2>&1
    "$DEBUGFS" -w -R "expand_dir /bin" "$IMG" >/dev/null 2>&1
    for applet in \
        [ [[ acpid add-shell addgroup adduser adjtimex ar arch arp arping \
        ascii ash awk base32 base64 basename bc blkdiscard blkid blockdev \
        bootchartd brctl bunzip2 bzcat bzip2 cal cat chat chattr chgrp chmod \
        chown chpasswd chpst chroot chrt chvt cksum clear cmp comm conspy cp \
        cpio crc32 crond crontab cryptpw cttyhack cut date dc dd deallocvt \
        delgroup deluser depmod devmem df dhcprelay diff dirname dmesg dnsd \
        dnsdomainname dos2unix dpkg dpkg-deb du dumpkmap dumpleases echo ed \
        egrep eject env envdir envuidgid expand expr factor fakeidentd \
        fallocate false fatattr fbset fbsplash fdflush fdformat fdisk \
        fgconsole fgrep find findfs flash_eraseall flash_lock flash_unlock \
        flashcp flock fold free freeramdisk fsck fsck.minix fsfreeze fstrim \
        fsync ftpd ftpget ftpput fuser getopt getty grep groups gunzip gzip \
        halt hd hdparm head hexdump hexedit hostid hostname hush hwclock \
        i2cdump i2cget i2cset i2ctransfer id ifconfig ifenslave ifplugd inetd \
        init inotifyd insmod install ionice iostat ip ipaddr ipcalc ipcrm \
        ipcs iplink ipneigh iproute iprule iptunnel kbd_mode kill killall \
        killall5 klogd last less link linux32 linux64 linuxrc ln loadfont \
        loadkmap logger login logname losetup lpd lpq lpr ls lsattr lsmod \
        lsof lspci lsscsi lsusb lzcat lzma lzop lzopcat makedevs makemime man \
        md5sum mdev mesg microcom mim mkdir mkdosfs mke2fs mkfifo mkfs.ext2 \
        mkfs.minix mkfs.reiser mkfs.vfat mknod mkpasswd mkswap mktemp modinfo \
        modprobe more mount mountpoint mpstat mt mv nameif nbd-client nc \
        netstat nice nl nmeter nohup nologin nproc nsenter nslookup ntpd nuke \
        od openvt partprobe passwd paste patch pgrep pidof ping ping6 \
        pipe_progress pivot_root pkill pmap popmaildir poweroff powertop \
        printenv printf ps pscan pstree pwd pwdx raidautorun rdate rdev \
        readlink readprofile realpath reboot reformime remove-shell renice \
        reset resize resume rev rm rmdir rmmod route rpm rpm2cpio rtcwake \
        run-init run-parts runlevel runsv runsvdir rx script scriptreplay sed \
        sendmail seq setarch setconsole setfattr setfont setkeycodes \
        setlogcons setpriv setserial setsid setuidgid sh sha1sum sha256sum \
        sha3sum sha512sum showkey shred shuf slattach sleep smemcap softlimit \
        sort split ssl_client start-stop-daemon stat strings stty su sulogin \
        sum sv svc svlogd svok swapoff swapon switch_root sync sysctl syslogd \
        tac tail tar taskset tc tcpsvd tee telnet telnetd test tftp tftpd \
        time timeout top touch tr traceroute traceroute6 true truncate ts tty \
        ttysize tunctl tune2fs ubiattach ubidetach ubimkvol ubirename \
        ubirmvol ubirsvol ubiupdatevol udhcpc udhcpc6 udhcpd udpsvd uevent \
        umount uname uncompress unexpand uniq unix2dos unlink unlzma unlzop \
        unshare unxz unzip uptime users usleep uudecode uuencode vconfig vi \
        vlock volname w watch watchdog wc wget which who whoami whois xargs \
        xxd xz xzcat yes zcat zcip; do
        # Keep dedicated binaries already staged above (for example klogd).
        if "$DEBUGFS" -R "stat /bin/$applet" "$IMG" 2>/dev/null | grep -q '^Inode:'; then
            continue
        fi
        # debugfs ln does not increment i_links_count. Leaving it at 1 lets
        # apk's first replacement free BusyBox beneath every other applet.
        sh scripts/debugfs-link.sh "$DEBUGFS" "$IMG" /bin/busybox "/bin/$applet"
    done
    # The one link nothing works without: sshd's exec shell and every script.
    # Checked independently of the link creation and count updates above.
    if ! "$DEBUGFS" -R "stat /bin/sh" "$IMG" 2>/dev/null | grep -q "Inode:"; then
        echo "mkdisk: /bin/sh was not linked into $IMG — /bin is probably full (debugfs ln cannot expand it)" >&2
        exit 1
    fi
fi
# akuma-cli (`akuma`), the katakana screensaver. NOT built here and NOT a
# workspace member: it is a **std** binary (clap, crossterm, rand) from the
# sibling `netoneko/akuma-cli` repo, so it cannot target `x86_64-unknown-none`
# like everything above — it is linked static against musl for
# `x86_64-unknown-linux-musl` and runs on this kernel the same way the busybox
# binary below does, as a program the tree did not compile.
#
# Which is also why it is staged from a cached artifact rather than built:
# cross-linking musl from macOS needs a toolchain this script cannot assume.
# Build it on a Linux box and drop the result here (the HP box has the source
# at `/root/akuma-cli`):
#
#   rustup target add x86_64-unknown-linux-musl
#   cargo build --release --target x86_64-unknown-linux-musl
#   scp .../release/akuma <this tree>/target/x86_64-unknown-none/release/akuma-cli-x86_64
#
# `AKUMA_CLI=<path>` points at one somewhere else. Absent, the image is built
# without it — a missing screensaver must never fail a disk that carries sshd.
AKUMA_CLI="${AKUMA_CLI:-target/x86_64-unknown-none/release/akuma-cli-x86_64}"
if [ -f "$AKUMA_CLI" ]; then
    "$DEBUGFS" -w -R "write $AKUMA_CLI bin/akuma" "$IMG" >/dev/null 2>&1
fi

if [ -n "$SSH_CLI" ]; then
    "$DEBUGFS" -w -R "write $SSH_CLI bin/ssh" "$IMG" >/dev/null 2>&1
    # The client is also `ssh-keygen` (multicall, dispatched on argv[0]); a symlink gives it the usual name.
    "$DEBUGFS" -w -R "symlink /bin/ssh-keygen ssh" "$IMG" >/dev/null 2>&1
fi

if [ -n "$SSHD" ]; then
    "$DEBUGFS" -w -R "write $SSHD bin/sshd" "$IMG" >/dev/null 2>&1
    "$DEBUGFS" -w -R "mkdir /etc" "$IMG" >/dev/null 2>&1
    "$DEBUGFS" -w -R "mkdir /etc/sshd" "$IMG" >/dev/null 2>&1
    if [ -f "$SSH_TEST_KEY.pub" ]; then
        "$DEBUGFS" -w -R "write $SSH_TEST_KEY.pub etc/sshd/authorized_keys" "$IMG" >/dev/null 2>&1
    fi
    # The shell sshd starts in a session. **busybox `sh`**, not `paws`, since
    # 2026-09-05: the caveat that used to make paws the default — "an
    # interactive busybox needs `fork`" — stopped being true when this target
    # grew a real `fork`/`execve` (the boot suite's own `fork:` and `execve:`
    # checks run `sh -c` through both). busybox is the shell anyone logging in
    # over ssh expects, and on the HP box ssh IS the console.
    # `SSHD_SHELL=/bin/paws` puts the small built-in shell back.
    printf 'shell = %s\n' "${SSHD_SHELL:-/bin/sh}" > "$TMP/sshd.conf"
    "$DEBUGFS" -w -R "write $TMP/sshd.conf etc/sshd/sshd.conf" "$IMG" >/dev/null 2>&1
fi

# herd, the supervisor — `init=/bin/herd` instead of `init=/bin/sshd`.
#
# Why bother, when `init=/bin/sshd` already works: `sshd` exiting (a bug, a
# panic, a client that wedges the accept loop) ends the only way into a machine
# whose keyboard does not work yet — the USB HID stack is unwritten, so on the
# HP box the framebuffer is output-only and ssh is the console. herd restarts
# it, and adds a second service (`httpd`) without a second boot.
#
# The directory layout is herd's own (`userspace/herd/README.md`): a service is
# a `<name>.conf` in `enabled/`, and `available/` holds ones that exist but are
# not started. herd `mkdir`s these itself at startup, but pre-creating them here
# means a boot whose `mkdirat` fails still finds its config — and it is where
# the .conf files have to be written to anyway.
if [ -n "$HERD" ]; then
    "$DEBUGFS" -w -R "mkdir /etc" "$IMG" >/dev/null 2>&1
    "$DEBUGFS" -w -R "mkdir /etc/herd" "$IMG" >/dev/null 2>&1
    "$DEBUGFS" -w -R "mkdir /etc/herd/available" "$IMG" >/dev/null 2>&1
    "$DEBUGFS" -w -R "mkdir /etc/herd/enabled" "$IMG" >/dev/null 2>&1
    "$DEBUGFS" -w -R "mkdir /var" "$IMG" >/dev/null 2>&1
    "$DEBUGFS" -w -R "mkdir /var/log" "$IMG" >/dev/null 2>&1
    "$DEBUGFS" -w -R "mkdir /var/log/herd" "$IMG" >/dev/null 2>&1

    # sshd: enabled. `restart_delay` is 2 s rather than herd's 1 s default
    # because a failed bind (the previous sshd's socket not yet reclaimed)
    # is the likely reason it died, and that wants a moment.
    if [ -n "$SSHD" ]; then
        printf 'command = /bin/sshd\nrestart = true\nrestart_delay = 2000\n' > "$TMP/herd-sshd.conf"
        "$DEBUGFS" -w -R "write $TMP/herd-sshd.conf etc/herd/enabled/sshd.conf" "$IMG" >/dev/null 2>&1
        "$DEBUGFS" -w -R "write $TMP/herd-sshd.conf etc/herd/available/sshd.conf" "$IMG" >/dev/null 2>&1
    fi

    # console: enabled. **The shell on the screen** — `console = true` makes herd
    # spawn it with `SPAWN_FLAG_CONSOLE`, so it reads the machine's keyboard and
    # draws on its framebuffer through the console's own line discipline. Without
    # it `init=/bin/herd` leaves the TV showing the boot log and nothing that
    # reads the keyboard, because herd's other services get pipes, not the
    # console (`docs/runbooks/amd64-console-shell.md`). It restarts on exit, so
    # `exit` gives a fresh prompt rather than a dead screen.
    #
    # `TERM=xterm-256color`: the framebuffer console implements the xterm subset a
    # TUI uses (cursor addressing, erase/insert/delete, scroll regions, SGR with
    # 256 colours and truecolor mapped to the palette, the alternate screen, cursor
    # reports) — see `crates/akuma-fbcon`. Needs busybox, which is what `/bin/sh`
    # is; a tree without it stages no console service rather than one that
    # fails and restarts forever.
    if [ -f "$BB" ]; then
        printf 'command = /bin/sh\nconsole = true\nrestart = true\nrestart_delay = 1000\nenv = TERM=xterm-256color\nenv = HOME=/root\nenv = ENV=/etc/console.rc\nenv = WAYLAND_DISPLAY=akuma-console\n' > "$TMP/herd-console.conf"
        # Sourced by the console shell (ash reads $ENV when interactive). The place
        # to choose the printing area on the TV: `stty cols N rows M` narrows it to
        # the top-left N x M cells and programs lay out for that.
        printf '# Sourced by the console shell on the TV (ENV=/etc/console.rc).\n#\n# The text grid is what `stty size` prints. The screen setup for a machine (margin,\n# how much of the screen is used) belongs in /etc/console.conf, read at boot; this\n# file is for anything else the TV shell should do on start, e.g.:\n#\n#   stty cols 73 rows 41\n#\nAKUMA_CONSOLE_RC=loaded\nexport AKUMA_CONSOLE_RC\n\n# Rust/cargo environment, same as ssh login shells.\n[ -f /etc/akuma-dev.env ] && . /etc/akuma-dev.env\n' > "$TMP/console.rc"
        "$DEBUGFS" -w -R "write $TMP/console.rc etc/console.rc" "$IMG" >/dev/null 2>&1
        "$DEBUGFS" -w -R "write $TMP/herd-console.conf etc/herd/enabled/console.conf" "$IMG" >/dev/null 2>&1
        "$DEBUGFS" -w -R "write $TMP/herd-console.conf etc/herd/available/console.conf" "$IMG" >/dev/null 2>&1
    fi

    # httpd: available, not enabled. Something to `herd enable httpd` over the
    # ssh session the service above is there to provide.
    if [ -n "$HTTPD" ]; then
        printf 'command = /bin/httpd\nrestart = true\n' > "$TMP/herd-httpd.conf"
        "$DEBUGFS" -w -R "write $TMP/herd-httpd.conf etc/herd/available/httpd.conf" "$IMG" >/dev/null 2>&1
    fi

    # wifi: available, not enabled — `herd enable wifi`, or name it with
    # `--service` (ryzen's unattended entries). A box with no wifi backend has
    # no /dev/wifi0, so enabling it everywhere would only log "no radio".
    if [ -n "$WIFI" ]; then
        printf 'command = /bin/wifi\nargs = auto\nrestart = true\nrestart_delay = 5000\n' > "$TMP/herd-wifi.conf"
        "$DEBUGFS" -w -R "write $TMP/herd-wifi.conf etc/herd/available/wifi.conf" "$IMG" >/dev/null 2>&1
    fi
fi
# DNS. QEMU's usermode `-netdev user` and Firecracker's `net-setup.sh` tap both
# answer DNS themselves at `10.0.2.3` (usermode net's fixed proxy address; see
# `net-setup.sh`'s dnsmasq for the Firecracker side, same address by
# convention) — but nothing points a guest resolver at it without this file.
# musl's resolver reads `/etc/resolv.conf` and, finding none, falls back to
# `127.0.0.1`, so `wget http://a-hostname/` failed with "bad address" even
# though outbound TCP itself worked (`crates/akuma-kernel-amd64/README.md`'s curl/wget check).
#
# Three servers, and the two public ones are NOT a fallback that costs a
# timeout on a VMM: **musl queries every nameserver at once** (`__res_msend`
# sends to all of them in parallel and takes the first answer) rather than
# walking the list the way glibc does. So one image serves both worlds — the
# hypervisor's proxy answers first under a VMM, and on the HP box, where
# `10.0.2.3` is nothing at all, Cloudflare and Google do. That machine's own
# router is deliberately not in the list, for the reason
# `BARE_METAL_STATIC_V4` gives in `crates/akuma-kernel-amd64/src/net.rs`: a household gateway may
# not be a resolver, and this is a box with no keyboard to fix it from.
# `RESOLV_NS="1.1.1.1 8.8.8.8"` replaces the list.
"$DEBUGFS" -w -R "mkdir /etc" "$IMG" >/dev/null 2>&1
: > "$TMP/resolv.conf"
for ns in ${RESOLV_NS:-10.0.2.3 1.1.1.1 8.8.8.8}; do
    printf 'nameserver %s\n' "$ns" >> "$TMP/resolv.conf"
done
"$DEBUGFS" -w -R "write $TMP/resolv.conf etc/resolv.conf" "$IMG" >/dev/null 2>&1

# Something for httpd to serve. httpd's document root is `/public`, and `GET /`
# maps to `/public/index.html` — put it where httpd looks, not at the root.
printf '<html><body><h1>Akuma/amd64</h1><p>httpd, over virtio-net.</p></body></html>\n' > "$TMP/index.html"
"$DEBUGFS" -w -R "mkdir /public" "$IMG" >/dev/null 2>&1
"$DEBUGFS" -w -R "write $TMP/index.html public/index.html" "$IMG" >/dev/null 2>&1
"$DEBUGFS" -w -R "write $TMP/probe.txt probe.txt" "$IMG" >/dev/null 2>&1

# `/proc`, as an empty directory.
#
# This target synthesizes exactly one file under it (`/proc/net/dev`, in
# `crates/akuma-kernel-amd64/src/fd.rs`) and has no process filesystem at all, so this buys nothing
# for anything that wants to *read* `/proc`. What it buys is the tools that
# merely check whether it is there: busybox `reboot` opens `/proc` to find init
# before it will reboot, and without the directory refuses with `can't open
# '/proc': No such file or directory` — on a machine whose only other way to
# reboot is the power button. `reboot -f` skips the check; this makes the plain
# form work too.
#
# Still broken and NOT fixed by this: `ps`, `top`, `free` and anything else that
# reads per-process state. Those need a real procfs, which is a separate piece
# of work.
"$DEBUGFS" -w -R "mkdir /proc" "$IMG" >/dev/null 2>&1

# `/tmp`: real writes landed 2026-09-04 (`fd::sys_write_file`/`fs::write_file`),
# and `akuma-ext2`'s `write_file` requires the parent directory to already
# exist — it does not create one, matching `open(2)`. tcc's own acceptance
# tests on the AArch64 side (`acceptance/archive/05_meow_tcc_extreme_4mb.md`) write
# their output to `/tmp`, so this target's tcc port follows the same path
# rather than inventing a different convention.
"$DEBUGFS" -w -R "mkdir /tmp" "$IMG" >/dev/null 2>&1
"$DEBUGFS" -w -R "sif /tmp mode 041777" "$IMG" >/dev/null 2>&1

# The mount points a sandbox needs: `/dev` `/sys` `/run` (and `/proc`, `/tmp` above). `bwrap --ro-bind / / --dev /dev
# --proc /proc` creates each as a mount point inside a read-only bind of `/`, where it cannot create anything, so
# they have to be real directories on the root filesystem already (`docs/archive/BWRAP_ON_BOXES.md`). Akuma serves
# `/dev` nodes and `/proc` itself, but still needs the empty directory underneath. A root already formatted with an
# older image gets them from `overlays/ryzen/install-bwrap.sh`.
for d in dev sys run; do
    "$DEBUGFS" -w -R "mkdir /$d" "$IMG" >/dev/null 2>&1
done

echo "$IMG: ${SIZE_MIB} MiB ext2, /bin/hello, /probe.txt$([ -n "$PAWS" ] && echo ", /bin/paws ($(wc -c < "$PAWS" | tr -d ' ') bytes)")$([ -n "$SSHD" ] && echo ", /bin/sshd")$([ -n "$SSH_CLI" ] && echo ", /bin/ssh")$([ -n "$HERD" ] && echo ", /bin/herd (sshd enabled)")$([ -n "$HGET" ] && echo ", /bin/hget")$([ -n "$WALL" ] && echo ", /bin/wall")$([ -n "$BOX" ] && echo ", /bin/box")$([ -n "$WIFI" ] && echo ", /bin/wifi")$([ -n "$KLOGD" ] && echo ", /bin/klogd")$([ -n "$POWERSAVED" ] && echo ", /bin/powersaved")$([ -f "$AKUMA_CLI" ] && echo ", /bin/akuma")"
