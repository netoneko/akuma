# yoga7: `reboot -f` froze the box for ~55 s with Bluetooth up

2026-12-17. Fixed in `crates/akuma-drivers-amd64/src/xhci.rs` (`Xhci::disk`).

## Symptom

On the yoga7, after `bt` became part of the default boot, every `reboot` left the
screen on its last frame with the keyboard dead for about a minute before the
Lenovo logo. It looked like a freeze. Measured from `reboot -f` to the first line
of Pop's kernel log (`journalctl -b -o short-unix`):

| Boot | reboot -f -> Pop kernel |
|---|---|
| entry 0 (`bt`), five runs, one with the `bt` daemon stopped first | 76-82 s |
| entry 11 (all cores, no `bt`) / entry 8 (`nosmp`, no `bt`) | 21.8 / 21.7 s |
| kernel built without the `bluetooth` feature, entry 0 | 21.3 s |

Pop's own `systemd-analyze` reported 6 s of firmware every time. That counter
starts when the CPU leaves reset, so the extra ~55 s was spent *before* the CPU
reset, which first pointed at the platform and turned out to be the kernel.

## Bisection

Temporary command-line switches (not kept) narrowed it down, one reboot each:

| What the Bluetooth driver did | Reset taken | Time |
|---|---|---|
| started every xHCI controller, enumerated no port | normal path | 21.3 s |
| enumerated and configured the adapter on port 5, no vendor setup | normal path | 81.8-84.9 s |
| the same | `0xCF9` as the first thing in `perform_reset` | 22.1 s |
| the same | after the filesystem sync | 22.1 s |
| the same | after `usb_flush()` | 81.4 s |

Ruled out on the way: the `bt` daemon, SMP, the Wi-Fi card's reset path, a warm
(`0x06`) instead of a full `0xCF9` reset, and switching the Bluetooth function off,
resetting the chip and port-resetting the adapter before the reset (none changed
the time).

## Cause

`xhci::start` initialises `block_len` to 512 before any disk answers READ
CAPACITY, and `flush`, `read_bytes` and `write_bytes` took `block_len != 0` to mean
"there is a disk". On the yoga7 the root is NVMe, so the `XHCI` slot used to stay
empty and `usb_flush` returned at once. The Bluetooth driver keeps its controller
in that slot, so `perform_reset`'s `usb_flush` sent SYNCHRONIZE CACHE through slot
0, a disk that does not exist, and waited out the transfer timeouts and recovery
for ~55 s before going on to the reset.

## Fix

`Xhci::disk()`: `Err("no USB disk")` unless a disk slot is up (`slot != 0` and a
READ CAPACITY answer, `block_count != 0`); `flush`, `read_bytes` and `write_bytes`
check it first. The same change made `bluetooth` an opt-in driver feature (out of
`all` and `storage-and-input`, a root `bluetooth` feature, on in
`overlays/yoga7/build.sh`).

## Verify

Deploy a `bluetooth` kernel, boot entry 0 (`bt` on the command line), then time
`reboot -f` to Pop's kernel start: ~22 s, as without Bluetooth.
