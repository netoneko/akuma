# Host developer tools

This is a separate Cargo workspace for tools run on the development host, not
programs shipped in Akuma. Cargo still discovers `userspace/.cargo/config.toml`
when invoked here, so host builds must explicitly select the host target:

```sh
host=$(rustc -vV | sed -n 's/^host: //p')
cargo build --release --manifest-path userspace/devtools/Cargo.toml --target "$host"
userspace/devtools/target/"$host"/release/akuma-cloc src crates
```

The Rust counter supports JSON, Rust and other source languages, test and
unsafe metrics, revision comparisons, kernel and Linux audits, and external
and ELF reports. It walks files in parallel and deduplicates overlapping paths.
The Python script (`scripts/cloc_akuma.py`) remains the reference while the
newer audit and report modes are being validated; do not switch safety-budget
gates to this tool yet. The default report already agrees: on 2026-12-01
`akuma-cloc --json src crates taoxichuan/src` matched the Python `--json` field
for field (3.5 s against 3 min 5 s), and the text report differs only in layout.
A change to the counting rules goes into both implementations.

Tests: `cargo test --release --manifest-path userspace/devtools/Cargo.toml --target "$host"`,
plus `akuma-cloc --self-test` (the lexer cases in `cloc/src/self_test_cases.json`).

See [LEXER.md](LEXER.md) for candidates to replace the hand-written lexer and
the compatibility checks that would be needed.
