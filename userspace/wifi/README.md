# wifi

Akuma's wifi manager. It keeps the known networks in `/etc/wifi/<network>`,
picks one, and hands the kernel the key over `/dev/wifi0`. There is no
supplicant: the kernel does the WPA2 handshake. How the pieces fit:
[`docs/reference/subsystems/wifi.md`](../../docs/reference/subsystems/wifi.md).

## Commands

| command | does |
|---|---|
| `wifi debug [--out PATH] [--seconds N]` | collect a read-only drop report; default `/var/log/wifi-debug-<uptime-seconds>.txt`, 3 seconds (0–60), print path; never overwrite an existing file |
| `wifi status` | show the link state, actual BSSID and channel, join error and driver retry, IPv4 address when associated on real radios, and whether automatic joins are paused |
| `wifi scan` | list results strongest first with `*` beside joinable saved networks. MT7925 labels fresh, cached and unverified results and reports a failed scan |
| `wifi list` | known networks: name, priority, autoconnect, `open`/`psk`, SSID. **Never the key** |
| `wifi add <name> [ssid] < passfile` | one line on stdin (8–63 printable ASCII) → PSK → `/etc/wifi/<name>`, `0600`. The SSID defaults to the name |
| `wifi add -i` | interactive: asks for the network name (the SSID, any bytes: spaces, symbols, UTF-8) and the password (echo off; empty = open network), then writes the same file. The file name is derived from the SSID and printed (see below) |
| `wifi add-open <name> [ssid]` | an open network |
| `wifi connect [name]` | join a named profile, or scan and select one. Waits for association or a join failure. A failure prints the driver error and exits 1. Association or driver-owned retry clears the automatic-join pause |
| `wifi disconnect` | pause automatic joins and wait for the driver to confirm it dropped the link and canceled retries. The pause survives service restarts and reboot on a persistent root |
| `wifi resume` | clear the pause so the running `wifi auto` service can join again |
| `wifi forget <name>` | delete the file and disconnect if it matches the active link or pending retry |
| `wifi auto` | the herd service. Waits for driver retries and scans only when an eligible profile exists. A terminal authentication or security failure cools down the submitted profile for 60 s so another profile can win. Editing its settings makes it eligible again |

"Best" means `autoconnect = true`, in range, joinable (an open network with no
key, or WPA2 with one), then highest `priority`, then 5 GHz (for a network with
`prefer_5ghz` on), then strongest signal. The scan candidate in the
manager log ranks the profile. MT7925 chooses a WPA2 BSSID itself, preferring
5 GHz, then signal, and tries alternate BSSIDs after timeouts. A configured
`bssid` stays authoritative.

**`prefer_5ghz = true|false`** in `/etc/wifi/<name>` (default **true**; the file
carries the line only when false) is the band switch. On, the kernel joins the
SSID's 5 GHz access point over a stronger 2.4 GHz one, and when its scan saw the
SSID only on 2.4 GHz it scans up to twice more before settling (a 5 GHz DFS
channel is scanned passively, and one sweep can miss its beacon). Off
(`connect ... band=any`), signal alone decides. rtw89 ignores it. Check `wifi status` for the actual channel and
IPv4 address. A local ping or a new SSH connection checks reachability
separately.

Manual commands and the herd service share a control lock. A manual command
may wait for a scan or join already in progress. A direct write to
`/dev/wifi0` on a real radio returns `EBUSY` while a command is queued or
running.

Network names are file names: 1–64 of `[A-Za-z0-9._-]`, not starting with a
dot. An SSID can be anything (`ssid_hex =` in the file covers bytes that are
not plain text).

## After a drop

Run `wifi debug` before reconnecting manually. Use `wifi debug --seconds 10`
to watch recovery, or `wifi debug --out /tmp/drop.txt --seconds 0` for a
single immediate sample. Parent directories for an explicit path must exist.
The command creates one 0600 regular file and prints its path. An existing
file is refused, including a default report created in the same uptime second.

It does not scan, connect, disconnect, restart DHCP, or restart services.
It works with the link down or `/dev/wifi0` absent and labels each missing
source. It captures raw status/BSS lines, DHCP and link counters when exposed,
IPv4 samples, non-secret profile settings, last choice/offline marker, bounded
herd and kernel log tails (including unfiltered tails), and available IP proc
files. It never includes profile PSKs/passphrases or derives keys. SSIDs,
BSSIDs, IP addresses and log messages remain in the report. See
[WIFI_DROPS_TRACE](../../docs/archive/WIFI_DROPS_TRACE.md) for interpreting it.

## As a service

`mkdisk.sh` stages `/etc/herd/available/wifi.conf` (`command = /bin/wifi`,
`args = auto`, restart after 5 s). It is **available, not enabled**: a machine
without a wifi backend has no `/dev/wifi0`. Use `herd enable wifi`, or name it
with `--service`.

## Building and testing

```sh
cd userspace && cargo build -p wifi --target x86_64-unknown-none --release
HOST=$(rustc -vV | grep '^host:' | cut -d' ' -f2)
cargo test -p wifi --lib --no-default-features --target $HOST      # the library half
```

The binary links `libakuma`, so like `sshd` and `box` only `src/lib.rs` is
host-tested: config parsing and writing (and a fuzz of the parser), PBKDF2
(checked against IEEE 802.11i Annex H.4 and against the kernel simulator's
key), network choice, and the `auto` policy (`auto_step`, `auto_backoff`) —
run for 20 seeds × 2000 looks against the kernel's lossy simulated radio
(`akuma_wifi::sim::SimRadio::new_lossy`) with the device calls replaced by the
simulator. End to end, against the kernel's `wifisim` radio: ryzen overlay
menu entry 7; against `wifisim=lossy`, entry 15 (`overlays/ryzen/README.md`).

## File names for odd SSIDs

An SSID is up to 32 arbitrary bytes, so `wifi add -i` does not use it as a path.
`name_for_ssid` keeps it when it is already a safe name (`home`, `Cafe-5G`);
otherwise the name is the ASCII letters/digits/`_` of the SSID (runs of anything
else become `-`) plus an FNV-1a hash of the exact SSID bytes: `My Home WiFi!` →
`My-Home-WiFi-<8 hex>`, `家のWiFi` → `WiFi-<8 hex>`, an SSID with no ASCII at all →
`net-<8 hex>`. It is a pure function of the SSID, so adding the same network again
updates its file instead of creating a second one. The file's *contents* never
had the problem: `ssid = ` carries UTF-8 as is and `ssid_hex = ` carries anything
else. `wifi list`, `scan` and `status` print UTF-8 SSIDs as written and escape only
control characters, backslashes and non-UTF-8 bytes as `\xNN`.

## Limits

- `wifi add` and `wifi add -i` turn terminal echo off while they read the
  passphrase, and only when stdin is a terminal. Piped input is read as is.
  `wifi add -i` asks for the password once, with no confirmation.
- A hand-edited `passphrase = ...` line is trimmed, so leading and trailing
  spaces in a passphrase are lost. Use `psk = <64 hex>` for one that has them.
  (`wifi add` always writes the derived `psk`.)
- Status is polled (100 ms steps); `/dev/wifi0` has no `poll(2)` readiness yet.
- The real radios are Yoga 7’s MT7925 (`mt7925wifi`) and Ryzen’s RTL8852CE
  (`rtw89wifi`). QEMU can use `wifisim` or `wifisim=lossy`.

MT7925 connected-link recovery watches AP data, A-MSDUs and observed AP beacons.
Thirty seconds of receive silence with ongoing TX attempts (at most five
seconds between attempts) records `rx_stalls` and disconnect source 5, logs it,
and rejoins autonomously. Idle links do not expire. `wifi debug --seconds 10`
shows live ring cursors, raw DMA progress, beacon/A-MSDU and TID replay summaries;
`stall_*` fields retain the last timeout's ring snapshot after rejoin. The
protocol table in [wifi reference](../../docs/reference/subsystems/wifi.md)
defines each key. See [receive-stall investigation](../../docs/archive/WIFI_RX_STALL.md)
for interpretation and metal checks.

Passive scans request 120 ms per channel, including DFS channels, and preserve
the 5 GHz rescan preference. Kernel-ring and log sections strip CSI/OSC terminal
sequences and control bytes before display and filtering, within the 128 KiB
source-tail bound. Filters include MT7925, SmolNet, Wi-Fi, DHCP and DNS messages;
filtered mixed console/kernel lines start at the first matching tag. The IPv4
heading uses the active NIC's route name (`wlan0` for the amd64 Wi-Fi stack).
The IPv4 ioctl retains its legacy eth0 name. Missing routes are reported as an
unavailable interface name.
