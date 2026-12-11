# apk-tools crate: removed 2026-12-11

`userspace/apk-tools` was a Cargo package with no binary. Its `build.rs` downloaded Alpine's
`apk-tools-static`, `alpine-keys` and a CA bundle on the host, and wrote them into `bootstrap/`:
`/bin/apk`, `/etc/apk/{repositories,arch,world,keys}`, `/etc/ssl` and an empty package
database, plus `bootstrap/archives/apk-tools.tar`. `scripts/populate_disk.sh` copied
`bootstrap/` onto the aarch64 disk, so that was how the image got apk. The download URLs
were pinned (`apk-tools-static-3.0.6-r0`), the kind that 404 once Alpine bumps a package, and
apk's database never recorded the files.

**Now** `populate_disk.sh` installs apk with apk: inside its Alpine container it copies the
aarch64 signing keys, writes `/etc/apk/repositories`, and runs
`apk --root /mnt/disk --initdb --arch aarch64 --no-scripts add alpine-keys apk-tools-static
ca-certificates-bundle`, then links `/bin/apk` to `/sbin/apk.static`. `--bin-only` restores the
link, and `--etc-only` keeps `/etc/apk` and `/etc/ssl`. The same commands were checked on the
host with `apk.static --usermode` into a scratch root (2026-12-11): the three packages install,
`/etc/apk/world` lists them, and `/etc/ssl/cert.pem` links to the bundle. A Docker run of
`populate_disk.sh` itself is still to do.

Two image builds had been getting `/bin/apk` from `bootstrap/bin` too, and now install it the
same way. `overlays/devbox/bootstrap.sh` adds `alpine-keys apk-tools-static` to its CA-bundle
step. `overlays/devbox-firecracker-aws/build-rootfs-image.sh` adds them to its one `apk add`
and writes `/etc/apk/repositories` when `/etc` brought none; it stops copying
`bootstrap/etc/ssl`, because `ca-certificates-bundle` was already in that list. A later
`apk add --root --initdb` keeps what an earlier one installed (checked with `apk.static
--usermode`: `world` keeps all four packages), so the devbox's later steps do not drop apk.

The amd64 image (`amd64/mkdisk.sh`) never used the crate; it stages apk itself.

The crate's two docs moved here: [`APK_TOOLS_CRATE_BUILD_NOTES.md`](APK_TOOLS_CRATE_BUILD_NOTES.md)
and [`APK_STATIC_PIE_LOADER.md`](APK_STATIC_PIE_LOADER.md). Sources: last at `5196e102`.

See also: [`../runbooks/add-apk-package.md`](../runbooks/add-apk-package.md).
