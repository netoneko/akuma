# Existing lexer candidates

The scanner must preserve comments and whitespace, offsets for physical line
classification, malformed or partial input, and the existing special treatment
of assembly inside raw strings. It also needs separate logic for cfg evaluation,
test-gated spans and unsafe/copy/mut attribution; tokenization alone does not
provide those measurements.

[`rustc_lexer`](https://doc.rust-lang.org/nightly/nightly-rustc/rustc_lexer/index.html)
is the strongest candidate to evaluate: it takes source text directly and emits
low-level token kinds and lengths, retaining lexing errors on tokens. The
compiler-internal crate has a toolchain stability/distribution cost; a future
experiment should evaluate the published
[`ra-ap-rustc_lexer`](https://docs.rs/ra-ap-rustc_lexer/latest/ra_ap_rustc_lexer/)
mirror used by [rust-analyzer](https://github.com/rust-lang/rust-analyzer/blob/master/Cargo.toml)
and pin its version. Rust-analyzer describes its mirrored compiler crates as a
way to [build on stable](https://github.com/rust-lang/rust/blob/main/src/tools/rust-analyzer/docs/book/src/contributing/architecture.md). Verify its license, minimum Rust version and release policy.
[`syn`](https://docs.rs/syn/latest/syn/) is primarily a parser over Rust tokens;
its AST and spans may help with structural analysis, but a parse-only approach
is not a drop-in replacement for a counter that must classify comments, macro
contents and incomplete input.

Before adopting either, run the checked-in self-test corpus and a file-by-file
comparison over the repository, inspect differences (especially cfg-gated
fields, macros, nested comments and inline assembly), and benchmark on the same
checkout. Differences must be deliberate and documented, not silently absorbed
into the existing safety budgets.
