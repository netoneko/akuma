# bt

Akuma's Bluetooth headphones manager. It pairs headphones, keeps them connected, and streams
audio to them over A2DP (SBC). It supports headphones and nothing else: no speakers-as-a-goal,
no phones, no HFP, no keyboards.

The kernel is only a transport. It offers `socket(AF_BLUETOOTH, SOCK_RAW, BTPROTO_HCI)` on the
HCI user channel ([`docs/reference/subsystems/bluetooth.md`](../../docs/reference/subsystems/bluetooth.md)).
The host stack is [bt-classic-rs](https://github.com/MatMaul/bt-classic-rs) (MIT OR Apache-2.0),
which this program drives sans-IO. It is being replaced by our own crates, one layer at a time,
behind its interface. The SBC codec already is: `../akuma-sbc`, swapped in through
`shims/bt-classic-sbc` and the workspace's `[patch.crates-io]`.

## Commands

| command | does |
|---|---|
| `bt status` | whether the controller is up, the connected headphones, and the stream format |
| `bt scan [secs]` | inquiry for 10–60 s (default 10), one line per device: address, kind (`headphones`, `speaker`, `other`), RSSI, name |
| `bt pair <AA:BB:CC:DD:EE:FF> [name]` | connects, pairs (Secure Simple Pairing, Just Works), saves `/etc/bt/<name>` and makes it the last-used device. Put the headphones in pairing mode first. The name defaults to `bt-<address>` |
| `bt list` | paired headphones, with `*` beside the last used. **Never the key** |
| `bt connect [name]` | connects to paired headphones (default: the last used, or the only ones) and waits for the stream |
| `bt disconnect` | drops the link and stops reconnecting until the next `connect` |
| `bt forget <name>` | deletes the pairing. If those headphones are connected, they are dropped |
| `bt play <file.wav>` | plays a 16-bit PCM WAV, mono or stereo, any rate (converted to the stream's format) |
| `bt play -` | plays s16le 44.1 kHz stereo from stdin |
| `bt tone [secs]` | plays a 440 Hz tone (default 3 s), to check the audio path |
| `bt auto` | the herd service. It owns the controller, reconnects to the last-used headphones, accepts headphones that page us, and sends silence when nothing plays so the headphones stay connected |

Every command except `list` and `auto` talks to `bt auto` over the abstract Unix socket
`akuma.bt`. Without the service they say so. `play` and `tone` wait up to 15 s for the stream
when headphones are connected but A2DP is still coming up.

## Any program as a source: `/run/bt.pcm`

`bt auto` makes the FIFO `/run/bt.pcm` and reads it whenever no `bt play` is running: raw
s16le, 44.1 kHz, stereo. When its writer closes, the next one can open it. mpv:

```sh
mpv --ao=pcm --ao-pcm-file=/run/bt.pcm --ao-pcm-waveheader=no \
    --audio-samplerate=44100 --audio-channels=stereo --audio-format=s16 video.mp4
MPV_AO=bt kiosk-mpv video.mp4          # on yoga7, the same through the kiosk
```

The writer is paced by the stream: `bt` reads only as fast as the SBC encoder takes PCM.
`bt status` says `playing from /run/bt.pcm` while it does.

## Files

`/etc/bt/<name>` is a paired device, mode `0600` (`src/bond.rs`):

```
addr = 00:1B:66:AA:BB:CC
key = 0123456789abcdef0123456789abcdef
type = 4
autoconnect = true
```

`/etc/bt/.last` names the headphones `bt auto` goes back to.

## As a service

`amd64/mkdisk.sh` stages `/etc/herd/available/bt.conf` (`/bin/bt auto`, restart after 30 s).
It is available but not enabled. Enable it with `herd enable bt` on a kernel booted with `bt`
on its command line.

## Building and testing

```sh
cd userspace && cargo build -p bt --target x86_64-unknown-none --release
HOST=$(rustc -vV | grep '^host:' | cut -d' ' -f2)
cargo test -p bt --lib --no-default-features --target $HOST
```

The library half is host-tested, including a scripted controller (`src/sim.rs`) that runs
pairing, a stored bond, a refused key, paging back-off, inbound filtering and a scan through
the same H4 bytes the socket carries.

The pairing and streaming policy in `src/headset.rs` is adapted from bt-classic-rs's ESP32
A2DP-source example (MIT OR Apache-2.0).
