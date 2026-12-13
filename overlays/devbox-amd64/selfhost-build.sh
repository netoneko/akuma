#!/bin/sh
# Run from the Akuma serial shell. The staged source tree has no Git metadata.
set -eu
export HOME=/root CARGO_HOME=/root/.cargo
export PATH=/usr/local/rust/bin:/usr/bin:/bin
export LD_LIBRARY_PATH=/usr/local/rust/lib
export CARGO_TERM_PROGRESS_WHEN=never
AKUMA_SHA_OVERRIDE=$(cat /root/source-revision)
export AKUMA_SHA_OVERRIDE

cd /src/akuma
uname -a
rustc --version
rm -f /root/selfhost.sha256
cargo clean
cargo build --locked --offline -p akuma --target x86_64-unknown-none --release --features no-tests -j1
checksum=$(sha256sum target/x86_64-unknown-none/release/akuma)
printf '%s\n' "${checksum%% *}" > /root/selfhost.sha256
cat /root/selfhost.sha256
sync
