# smoltcp 0.12 → 0.14 upgrade

2026-12-11. Upgrade only; no new networking interfaces. Sources: Akuma and the
locally cached smoltcp 0.12.0/0.14.0 (0BSD), including the 0.13.0, 0.13.1 and
0.14.0 changelog sections. No network access or GPL/LGPL source was used.

## Dependency and feature scope

All seven direct version specifications now say `0.14.0`: root `Cargo.toml`,
`akuma-net`, `akuma-net-nic`, `akuma-syscalls-glue`, `akuma-kernel-core`,
`akuma-kernel-tests-aarch64`, and the `akuma-svm-amd64` **dev dependency**.
The recursive manifest inventory also covered `taoxichuan`, `shanghai`, `denver`
and `userspace`; those have no additional direct smoltcp specification.
Platform kernels receive the upgrade through their existing networking crates.
The root's existing optional dependency and `smoltcp` forwarding feature stay
optional; no feature forwarding or default feature sets were widened.

Kernel features remain IPv4, Ethernet, TCP, UDP, DHCPv4, alloc and async, plus
explicit `auto-icmp-echo-reply` to preserve the old behavior. SVM host tests
retain `std`, IPv4, Ethernet, TCP and UDP, plus that same preservation feature.
IPv6/SLAAC, raw/ICMP sockets, segmentation offload, Reno/CUBIC, multicast and
SYN-ACK pausing remain off.

`Cargo.lock` now contains only smoltcp 0.14.0. `userspace/Cargo.lock` contains
no smoltcp package and needs no change. No unrelated lockfile refresh was done.

## Breaking changes and enabled-path behavior

| Upstream change | Akuma impact and handling |
| --- | --- |
| Edition 2024; MSRV 1.91 (0.13) | Repository toolchain is Rust 1.100 nightly; no toolchain change. |
| Automatic ICMP echo feature | Explicitly enable `auto-icmp-echo-reply` in every direct feature list; details below. |
| Interface egress exhaustion (0.13) | `Interface::poll` now repeats egress until no socket changes state, rather than one pass. Retain upstream behavior: queued data can leave in one call. This can lengthen a NETWORK lock hold; no new Akuma poll loop or scheduling policy was introduced. |
| `poll_at` silent-until expiry fix | Retain upstream correction; `poll_at(timestamp, sockets)` and the existing duration/deadline callers need no API edits. |
| IPv4 source selection; `any_ip` local-address check | Retain upstream fixes, including selection among Akuma's NIC and loopback addresses. Akuma does not enable `any_ip`. |
| TCP closes when its local address disappears | Retain upstream fix. Connections bound to a removed DHCP address can now close; Akuma still owns address replacement, DHCP reporting and fallback. |
| TCP receive-window validation, out-of-window ACK handling | Retain RFC fixes; out-of-window data is rejected and its ACK is no longer challenge-ACK rate limited. |
| TCP RTO/backoff, ACK timer restart, FIN in CLOSING | Retain RFC 6298 and retransmit fixes; timing differences quantified below. |
| TCP zero-window probes | Retain upstream interoperability fix, including probe backoff; no new Akuma socket option. |
| TCP MSS, fast retransmit and options handling (0.14) | Retain fixes: peer MSS has a 48-byte floor, payload subtracts TCP option length, retransmit accounting is corrected. Default MSS remains 536. |
| TCP listen RST/unspecified SYN, LAST-ACK challenge ACK, SACK overflow (0.13/0.13.1) | Retain correctness/panic fixes; existing socket lifecycle callers compile unchanged. |
| Congestion-control internal callback redesign; RFC Reno/CUBIC (0.14) | No custom controller in Akuma; both algorithms remain disabled, controller remains `None`. No new floating point path. |
| DHCP transaction ID reuse; invalid T1/T2 handling | REQUEST reuses OFFER's transaction ID; invalid server timers fall back to half/seven-eighths lease instead of risking a panic. Retain fixes. |
| DHCP `poll` explicitly returns `Event<'_>` | Existing immediate consumption compiles unchanged, including address/route updates while the socket is borrowed. |
| `phy` consume cleanup / segmentation metadata | Device/RxToken/TxToken public signatures used here remain compatible. Offload fields are feature gated and off. Both Akuma Device implementations and DMA leases are unchanged. |
| `wire` parser/checksum additions | Existing address, CIDR, endpoint, packet and representation calls compile unchanged. Public checksum support and the fixed-size TCP option summary require no Akuma adaptation. IPv4 IHL validation is retained. |
| `Instant` / `Duration` | Kernel integer constructors and arithmetic unchanged. The std-Instant conversion now uses a stable reference instead of elapsed-at-conversion; SVM tests use explicit integer time, so do not depend on it. |
| Tracer API, TunTap feature implication, assembler iteration, raw sockets, IPv6/SLAAC and fragmentation fixes | Akuma does not use these APIs/features. `Assembler::iter_data` loses its offset argument; there are no Akuma calls. No migration code or new features needed. |

`Config::new`, `Interface::new`, `poll`'s `PollResult`, `poll_at`,
`update_ip_addrs`, route mutation, TCP/UDP buffers and sockets, DHCP event
handling, wakers, wire types and time types required **no production API
rewrite**. The upgrade changes manifests, lockfile and documentation; the only
new Rust logic is a regression test. Existing TCP ACK commentary names 0.14.

## ICMP echo: source wins over the changelog

The changelog describes `no-auto-icmp-echo-reply`, but the cached 0.14.0 manifest
actually defines **`auto-icmp-echo-reply`**, includes it in upstream defaults,
and has no negative feature. `src/iface/interface/ipv4.rs` gates its
`Icmpv4Repr::EchoRequest` → `EchoReply` arm on that positive feature.
Akuma's `default-features = false` therefore needs the explicit positive flag.
Simply copying the old feature lists would silently stop answering pings.

The new `incoming_ping_is_answered_without_an_icmp_socket` test in
`crates/akuma-net/src/tests.rs` injects ARP and an IPv4 echo request through a
real smoltcp Ethernet interface, verifies reversed addresses and matching echo
identifier, sequence and payload, and asserts there are no sockets. It uses
smoltcp Loopback's advertised checksum-offload capability. Its first draft
incorrectly required a software checksum from that offloading test device;
that assertion was corrected, then the full 61-test suite passed.
Incoming echo service is distinct from implementing userspace `ping`: ICMP
socket creation remains out of scope.

## Default and allocation audit

Compared both versions' `build.rs`, TCP/DHCP constructors and timers, UDP,
assembler, phy, interface, wire TCP and time source.

| Setting | 0.12.0 → 0.14.0 | Decision |
| --- | --- | --- |
| Address / neighbor / route capacity | 2 / 8 / 2, unchanged | No extra pins needed. New prefix capacity 1 belongs to disabled SLAAC. |
| Assembler segments | 4 → 4 | No feature/env override needed. |
| Fragment/reassembly bytes; reassembly slots | 1500 / 1500; 1, unchanged | Fragmentation remains off. |
| TCP ACK delay / close delay | 10 ms / 10 s, unchanged | Akuma still explicitly sets ACK delay to 10 ms. |
| TCP Nagle / timestamps / keepalive / inactivity timeout | Upstream true / none / none / none, unchanged | Akuma still explicitly disables Nagle; no new timeout setting. |
| TCP buffers | Akuma 16 KiB RX + 16 KiB TX, unchanged | Existing explicit sizing retained. |
| UDP buffers | Akuma 8 metadata slots and 12,000 payload bytes per direction, unchanged | Existing explicit sizing retained. |
| Initial / minimum / maximum TCP RTO | 700 / 10 / 10,000 ms → 1000 / 1000 / 60,000 ms | Retain RFC 6298 fix, including exponential backoff and timer restarts. Internal values have no public setter; no vendoring. |
| Peer MSS | Default 536 unchanged; new lower clamp 48 | Retain fix preventing empty-segment stalls after TCP options consume a tiny peer MSS. |
| DHCP retries | Discover 10 s, initial request 5 s, 5 requests, renew minimum 60 s and maximum `Duration::MAX`, unchanged | No pin needed. Server lease defaults remain T1=1/2, T2=7/8; invalid values now use these safely. |
| Connect / GC policy | Akuma 10 s / 30 s, unchanged | Still enforced by Akuma independently of upstream retransmit cadence. |

The only changed non-fix default requiring a pin is automatic echo reply,
handled by the feature. No buffer capacity default moved on enabled paths.
TCP options now use a single-pass fixed-size summary; the previous parser also
used fixed storage, so this is not a transition from a heap-allocating parser.
No new `Vec`/`Box`/collect allocation appeared on the enabled smoltcp production
packet paths in the source diff. New heap-looking diff hits were tests or
`heapless::Vec`; SLAAC storage is also fixed capacity and disabled here.
Existing Akuma socket buffer allocations at socket creation and existing device
buffers are unchanged. Upstream RTT/probe/fast-retransmit state can change
per-socket metadata layout; the fixed `SocketStorage` array remains bounded by
Akuma's existing socket ceiling, with no new buffer allocation. No byte-size
equivalence of upstream socket structs is claimed. No allocation, copy,
`mut`, `unsafe` or console printing was added to Akuma production hot paths.
Every Akuma `forbid(unsafe_code)` remains.

`heapless` is upgraded **0.8.0 → 0.9.4**, not newly introduced. Its manifest
license is MIT OR Apache-2.0; no heapless implementation source was needed.
`hash32` 0.3.1 and `stable_deref_trait` 1.2.1 remain unchanged. The lock removes
`defmt` 0.3.100's compatibility shim, leaving 1.0.1; defmt is not enabled in
Akuma's networking build. Other smoltcp dependency versions remain unchanged.

The wasm kernel depends on `akuma-net` with default features disabled, using
the host network path. Its target-specific dependency tree contains no smoltcp
or heapless; a reverse smoltcp query correctly finds no package. Unfiltered
workspace metadata also includes SVM's dev-only oracle and must not be used to
claim that the wasm kernel links smoltcp. The real `akuma-kernel-wasm-core`
check with `-Zbuild-std=core,alloc` passes. An additional probe of `akuma-net`
with its default **native** smoltcp feature on wasm fails because
`akuma-net-nic` is intentionally absent on wasm; this is an unsupported feature
combination, not the wasm kernel's configuration. Its smoltcp/heapless
compilation itself completed before those Akuma import errors. A separate
`no_std` probe workspace in `/tmp/akuma-smol-wasm-probe`, using exactly the
kernel's smoltcp features, passes a wasm64 check including heapless 0.9.4.
The initial attempt to specify dependency-package features with `cargo -p
smoltcp` was rejected by Cargo (features may only be selected on workspace
members); the separate probe avoids that CLI restriction.

## Verification and open work

Host networking tests and clippy pass (`akuma-net`: 61 tests, including the
automatic-echo regression). Both safety ratchets pass: 334 production unsafe
sites, 303 copying calls and 7490 `mut` keywords, all within existing budgets.
The first ratchet invocation could not install `akuma-cloc` outside the sandbox;
retrying with `AKUMA_CLOC_ROOT=/tmp/akuma-smol-cloc` succeeded. No budget files
were changed. The full `scripts/premerge_build.sh` ran all **17** release builds: **16 passed,
1 failed** (Ryzen, missing Spleen font submodule). Every other matrix profile
passed: Akuma AArch64 default/devbox/rump-devbox; amd64 headless, VM guest,
headless without tests and server; Taoxichuan on both architectures; Shanghai
on both architectures and its amd64 middleware set; Denver default and JVM
sets on both architectures. The script completed in 3114 seconds without a
short timeout or a reduced feature matrix.

The additional explicit build
`cargo build -p akuma --target x86_64-unknown-none --release --no-default-features --features headless,mt7925`
passed. All six `cargo check -p <platform> --target <bare-metal triple>` commands
(Taoxichuan, Shanghai and Denver, each on amd64 and AArch64) passed. The real
wasm kernel-core check and the separate no_std smoltcp/heapless wasm64 probe
also passed, as described above.

Exact commands, exit codes, timings and logs are in the companion `smol-out`
report. All cargo commands use `CARGO_NET_OFFLINE=true`. No commit, push or
`.git` mutation was requested or performed; hooks were not installed because
this task explicitly leaves an uncommitted working tree with read-only `.git`.

The host sweep completed for all 29 direct/transitive workspace consumers
found by metadata, plus `akuma-net-yarn` and `akuma-dns`: **26/31 test commands**
and **25/31 clippy commands** passed. All directly coupled networking library
commands passed; root tests have no binary tests. The failures are unchanged
host/feature assumptions, not smoltcp API errors:

| Host package | Test / clippy result and reason |
| --- | --- |
| `akuma` | Tests skip the bin; clippy's build script expects bare-metal linker metadata. |
| `akuma-kernel-amd64` | Both fail on symbols gated to `target_os = "none"`, including `set_shootdown_hooks`, `set_spin_assist`, `unwind` and user copies. |
| `akuma-kernel-glue` | Both default-feature commands fail importing `ntp_boot` without the smoltcp feature and on an unused architecture import. Root's configured kernel builds enable the required features. |
| `taoxichuan`, `shanghai`, `denver` | Both commands fail in build scripts expecting linker metadata from kernel crates that are not selected on Linux. |

Root-package host clippy fails in unchanged `build.rs:26`: it expects
`DEP_AKUMA_KERNEL_AMD64_LINKER_SCRIPT` on the Linux host, where that bare-metal
dependency is absent. Root host tests have no binary tests and pass. This
pre-existing host-build assumption is outside the upgrade; direct networking
crate clippy checks pass.

The Ryzen release profile cannot complete in this offline clone: the
`akuma-fbcon` build script reports missing
`vendor/spleen/spleen-8x16.bdf` (the Spleen submodule). It was not fetched or
replaced, and the driver feature set was not trimmed to hide the failure.

The complete QEMU gate cannot run in this sandbox: QEMU is installed but
`/dev/kvm` does not exist. The `--with-jvm` variant required for glue changes
is blocked by the same prerequisite. No existing VM was touched. A successful boot gate,
real Ethernet ping and DHCP renewal/rejoin under real traffic remain necessary
before calling this a fully validated merge. In particular, measure the new
egress drain's NETWORK lock hold under load; no performance claim is made.

## On the metal (2026-12-11, yoga7, after review)

The ryzen/yoga7 release profile (`--features no-tests,vfat,ext4,sound`), the one the clone could not
build without the font, builds in the main checkout: 27.1 MB, `mt7925` present. Booted on yoga7
(MT7925, home access point on channel 56, −50/−51 dBm in both boots):

- the MT7925 join and the DHCP lease (192.168.1.183) work; `/dev/wifi0` shows `dhcp_leases=1`,
  `tx_failed=0`, `rxq_dropped=0`, `txq_dropped=0` after the tests below;
- `ping` from the workstation: 5/5 answered, 5.0–14.1 ms (the automatic echo reply);
- DNS and outbound HTTP from yoga: `nslookup dl-cdn.alpinelinux.org`, then `wget` of the edge
  APKINDEX (538,258 bytes);
- bulk TCP over ssh, 16 MB of random data each way, md5 identical, two runs per kernel, same boot
  entry, the previous kernel (smoltcp 0.12.0, `1456b688`) booted between them for an A/B:

| kernel | upload to yoga | download from yoga |
|---|---|---|
| smoltcp 0.12.0 | 0.56, 0.53 MB/s | 0.31, 0.30 MB/s |
| smoltcp 0.14.0 | 0.54, 0.54 MB/s | 0.78, 0.81 MB/s |

Yoga sending is about 2.6× faster on 0.14; receiving is unchanged. Yoga is the TCP sender in the
faster direction, which fits the retransmission/RTO and MSS fixes listed above; which of them is
responsible was not isolated. DHCP renewal across a lease expiry and a rejoin after a drop were not
exercised in this run.

## Y8 follow-up contract

Y8 can use one 0.14.0 API throughout native networking. Automatic echo replies
are explicitly preserved and covered independently of ICMP sockets. Route
getters (`get_default_ipv4_route`, `is_ipv4_gateway`) and the public Internet
checksum module are available upstream; using them is future work. ICMP raw
and datagram syscall support, `/proc/net/route`, `/proc/net/arp` and DHCP state
reporting are all still unimplemented by this upgrade. Their ownership remains
with the existing network and syscall crates; this change adds no parallel
state model and exposes no new procfs entry.
