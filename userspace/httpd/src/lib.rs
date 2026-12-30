//! Library half of the userspace httpd, holding the parts that are pure enough
//! to unit-test on the host: request parsing, the incremental request-head
//! buffer, the per-connection state machine (`conn`), CGI header scanning, and
//! the response bytes (`resp`).
//!
//! The binary (`main.rs`) is `no_std` + `no_main` for `aarch64-unknown-none`
//! and links `libakuma`, whose `#[panic_handler]` / `#[global_allocator]` make
//! it unlinkable against a std target — so the binary itself can never be
//! host-tested. Everything that is just logic over bytes lives here instead,
//! behind a feature gate that leaves `libakuma` out:
//!
//! ```text
//! cargo test -p httpd --lib --no-default-features --target $(rustc -vV | grep '^host:' | cut -d' ' -f2)
//! ```
//!
//! `no_std` is dropped under `cfg(test)` so the test harness can link std.
//! Nothing in this library allocates: every buffer is a fixed array in the
//! connection slot (`conn::Conn`) or on the caller's stack (`resp::FixedBuf`).

#![cfg_attr(not(test), no_std)]

pub mod cgi;
pub mod conn;
pub mod head;
pub mod parse;
pub mod resp;
pub mod table;

#[cfg(test)]
mod tests;
