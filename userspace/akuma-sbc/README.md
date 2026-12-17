# akuma-sbc

The SBC audio codec of A2DP, written from the Bluetooth SIG's **A2DP 1.4** specification: Appendix B
(the SBC specification: syntax, bit allocation, filterbanks, tables) and Section 4.3 (the SBC
codec capability and Table 4.7's recommended settings). No other source was used.

`bt` streams to headphones with the encoder. It reaches the encoder through `bt-classic-a2dp`,
which names `bt-classic-sbc`: the userspace workspace's `[patch.crates-io]` gives that name to
the shim `userspace/bt/shims/bt-classic-sbc`, which re-exports this crate. The public surface
matches `bt-classic-sbc` to the extent `bt-classic-a2dp` uses it, and nothing more: no mSBC.

Fixed point (subband samples Q15 in `i64`, prototype Q31, cosines Q29), no allocation, no `unsafe`.
The decoder accumulates synthesis in `i128` because it reads a peer's frames.

## Tests

```sh
cd userspace && HOST=$(rustc -vV | grep '^host:' | cut -d' ' -f2)
cargo test -p akuma-sbc --release --target $HOST
```

Round trips of every channel mode, block count, subband count and allocation at three bitpools,
Table 4.7's frame lengths and rates, capability negotiation, damaged frames.

The SIG's conformance material ("SBC Bitstreams" and "SBC Test Files", on the A2DP 1.4 page of
bluetooth.com) is not redistributable and is not in the tree. Unzip both into one directory and
point the tests at it:

```sh
SBC_CONFORMANCE_DIR=/path/to/unzipped cargo test -p akuma-sbc --release --target $HOST sig_ -- --nocapture
```

`sig_bitstreams_decode` decodes every frame of the 28 reference bitstreams. `sig_encoder_agreement`
encodes the reference WAVs with each bitstream's configuration and compares frames. On 2026-12-17,
19,840 of 19,860 frames were byte-identical to the SIG reference encoder's, with equal SNR in every
stream. Of the 28 streams, 18 were compared; the other 10 use bitpools above 53 or change
configuration mid-stream.
