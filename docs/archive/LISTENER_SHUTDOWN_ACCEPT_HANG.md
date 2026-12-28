# A thread in accept() never came back from shutdown() (2026-12-27)

**Symptom.** `llama-server` on the yoga7 did not exit on SIGTERM: "cleaning up before exit...", then the main thread in
`futex` for good and one thread at 100 % of a core in `accept4`.

**Cause.** A threaded server stops by `shutdown(listener)` + `close(listener)` from another thread (cpp-httplib's
`Server::stop`), and expects the blocked `accept` to fail. `socket_shutdown` returned success for a listener and did nothing;
`socket_accept` waited only for a pending connection, which a listener that is shut down or closed cannot have.

**Fix.** `akuma_net::socket::listener_is_shut` (shut for reading, or the slot no longer a listener) ends the wait, blocking or
not, with `EINVAL`, and `shutdown` on a listener wakes its waiters. `SHUT_WR` alone leaves it listening, as before.

**Verified.** `userspace/probes/forktest/c_stress/acceptshut.c` passes on Linux; under KVM the old kernel hangs on its first
case and the new one passes all eleven. After shutdown + close musl reports `EBADF`: it retries `accept4` as `accept` on
`EINVAL`, on a descriptor that is closed by then, on Linux too. `crates/akuma-net/tests/listener_shutdown.rs` covers the
non-blocking half.

**Still open.** Linux refuses new connections from the shutdown on; here the backlog keeps answering until the close. A slot
reused by another listener between the close and the waiter's next look would have the old thread accept from the new one.
AF_UNIX listeners (`akuma-syscalls-glue::unixsock`) were not checked.
