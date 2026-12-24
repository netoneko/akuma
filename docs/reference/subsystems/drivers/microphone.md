# Microphone (`/dev/dsp` capture)

Source:
- Wire format: `crates/akuma-virtqueue/src/snd.rs` (virtio-snd, shared by driver and device).
- Device model: `crates/akuma-virtio-mic` (pure, `forbid(unsafe_code)`, builds for `wasm64-unknown-unknown`).
- virtio-snd driver: `crates/akuma-virtio/src/sound.rs` (both kernels).
- HDA: `crates/akuma-hda/src/codec.rs` (pure: input route and verbs) and `crates/akuma-drivers-amd64/src/hda.rs` (input stream 0).
- Ownership and conversion: `crates/akuma-virtio-sound/src/capture.rs` (who owns capture, the backend registry) and `crates/akuma-oss/src/capture.rs` (OSS capture ABI, format and channel conversion).
- Test program: `userspace/wavrec`.

> **Stability: B.** Added 2026-12-24. Verified under QEMU with KVM on both backends with a host tone fed into the
> emulated microphone: virtio-snd on `-M microvm` and Intel HDA (`hda-micro`) on `-M q35`. **Not yet heard on
> metal.** On yoga7 the internal microphone is not behind the HDA codec at all (see § yoga7).

## Shape

```
program ── open(O_RDONLY) / read / poll(POLLIN) / ioctl ──► syscall glue
                                                              │
                              akuma_virtio_sound::capture (one owner, akuma_oss::capture::Stream)
                                                              │ backend::Ops {negotiate,start,read,avail,stop}
                          ┌───────────────────────────────────┴──────────────────────────┐
           akuma_virtio::sound (virtio-snd rx queue)                  HDA input stream 0 (amd64)
           8 × 2 KiB periods, polled                                  64 KiB ring, LPIB-tracked
```

A backend delivers native S16_LE interleaved frames and never waits. `Stream` converts them to the format and channel
count the program asked for: U8, S16_LE or S32_LE, mono or stereo. Mono is the average of the two channels.

## Rules

- **One recording at a time.** On the virtio path an open that may read (`O_RDONLY` or `O_RDWR`) claims capture at
  `open`; while it is held, every other such open fails with `EBUSY`. On the HDA path (`DevVmix`) an `O_RDONLY` open
  claims at `open`, and a duplex open claims on its first `read` or `SETTRIGGER(PCM_ENABLE_INPUT)`.
- **Release is the fd's release.** `FileDescriptor::DevDsp { capture }` records whether the open claimed the
  microphone, and `dsp_close(capture)` gives it up. That covers `close` and a process dying with the fd open. A
  playback open's close stops playback, not capture. `sys_close` has its own `DevDsp` arm in `fs.rs`, and it must call
  `akuma_virtio_sound::close(capture)` like the fd-table hook does.
- **The stream starts lazily**, on the first `read`, a `poll` for input, `GETISPACE` or the input trigger. It stops
  when the owner is released, or on `RESET`/`HALT`.
- **`read` waits in the syscall, not in the backend**, and an `O_NONBLOCK` read returns `EAGAIN`. Readiness is
  `FdState::DevDsp { can_read }` in `akuma-syscalls-poll`.
- **Rates.** virtio-snd negotiates the nearest rate the device offers (`snd::choose`). HDA runs the converter at
  48 kHz S16 stereo, like playback, so `SPEED` reads back 48000. There is no resampler on the capture side.
- **The virtio rx queue must hold every posted buffer.** A capture buffer is three descriptors (header, PCM, status).
  `RX_Q >= 3 * RX_BUFS` is a compile-time assertion; when it did not hold, the fifth post failed.
- **The driver's completion loop is bounded** (one pass over `RX_BUFS`). A device that returns empty periods gets
  them reposted, and the caller returns rather than spinning with locks held.

## The device model (for live.akuma.sh)

`akuma_virtio_mic::MmioMic` is a virtio-mmio v2 device with device id 25 and one capture stream. It knows nothing
about the thing that embeds it:

1. Give it the guest's memory through `GuestMem` (`read`/`write` at a guest-physical address).
2. Route every access to its 512-byte window to `MmioMic::read` / `MmioMic::write`. A write that returns
   `Write::Notify(q)` is a doorbell: call `notify(mem, q)`.
3. Call `feed(mem, pcm)` or `feed_f32(mem, samples, channels)` whenever the host has audio. In a browser that is an
   `AudioWorklet` fed by `getUserMedia`, with `Caps::browser(ctx.sampleRate)`.
4. Raise the guest's interrupt while `irq_level()` is true. The driver polls, so an embedder that has no interrupt
   path still works.

Samples that arrive while no stream runs are dropped. A full FIFO counts an overrun in `stats()`.

The guest finds the device the same way it finds any virtio-mmio slot (`virtio_mmio.device=512@<addr>:<irq>` on the
amd64 PVH command line). The kernel prints `[SND] virtio-snd at slot N: output=-1 input=0` for a capture-only device.

## yoga7

The ALC287 codec on the HDA function at `c1:00.6` has **no connected input pin**. The boot dump shows `0x12
cfg=40000000`, `0x19`/`0x1a cfg=411111f0`. So `pick_input` finds nothing, and the kernel prints `[HDA] no microphone
or line-in an ADC reaches; no capture`. The internal microphone is a digital (PDM) microphone on the AMD audio
coprocessor (ACP 7.x, `c1:00.5`, `1022:15e2`). That needs its own driver: the open item in
[`../../../archive/AKUMA_MICROPHONE.md`](../../../archive/AKUMA_MICROPHONE.md) § Open.

## Verify

```sh
H=$(rustc -vV | grep '^host:' | cut -d' ' -f2)
cargo test -p akuma-virtio-mic -p akuma-virtqueue -p akuma-oss -p akuma-hda --target $H
cargo check -Zbuild-std=core,alloc --target wasm64-unknown-unknown -p akuma-virtio-mic

# a host tone to record: a PipeWire/Pulse null sink, and a 1 kHz sine played into it
pactl load-module module-null-sink sink_name=akuma_mic
ffmpeg -re -f lavfi -i sine=frequency=1000:sample_rate=48000 -ac 2 -f pulse -device akuma_mic tone &

# virtio-snd (microvm): add to the usual KVM command line
#   -audiodev pa,id=snd0,in.name=akuma_mic.monitor,out.name=akuma_mic
#   -device virtio-sound-device,audiodev=snd0,bus=virtio-mmio-bus.2
#   and virtio_mmio.device=512@0xfeb00400:7 on -append
# in the guest:
wavrec -d 2 /tmp/a.wav            # -> "96000 frames, peak 2896, freq ~1000 Hz"
wavrec -r 16000 -c 1 -d 2 /tmp/m.wav
wavrec -p -d 2 /tmp/p.wav         # ppoll before every read

# HDA (q35; no virtio-mmio there, so run the test as init from a USB root)
qemu-system-x86_64 -M q35 -accel kvm -cpu host -m 1024 -kernel target/x86_64-unknown-none/release/akuma \
  -device qemu-xhci,id=xhci -drive id=u0,file=usb.img,format=raw,if=none -device usb-storage,bus=xhci.0,drive=u0 \
  -audiodev pa,id=snd0,in.name=akuma_mic.monitor -device intel-hda -device hda-micro,audiodev=snd0 \
  -append "pci usbroot init=/bin/wavrec initargs=-d,2,/tmp/a.wav" -serial file:hda.log -display none
# hda.log: "[HDA] capture mic: 04 05", then "freq ~997 Hz"
```

A second `wavrec` while one runs must print `cannot open /dev/dsp for reading`. A `wavrec` after the first one exits
must succeed.

## Background

* [`../../../archive/AKUMA_MICROPHONE.md`](../../../archive/AKUMA_MICROPHONE.md): the build, the two bugs found on
  the way, and the yoga7 plan.
* [`hda.md`](hda.md): playback, the OSS layer, the codec graph.
