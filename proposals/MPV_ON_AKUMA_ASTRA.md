# mpv on Akuma / Yoga 7 — slow seeks and Bluetooth audio

**The old audio is plausible. The 1.5 s clock error is still unexplained.** A full FIFO and encoder input now account for about 232 ms at nominal speed. mpv documents a 200 ms minimum audio buffer. Its status display cannot measure when the Sony plays a sample. Treat time to first new picture, time to first new sound and time for mpv's clocks to agree as three separate measurements.

## Five actions in order of expected benefit per effort

1. **Isolate the freeze first.** Repeat identical backward seeks with timed null audio, no audio and Bluetooth. Log fractional timestamps and enable `KIOSK_STATS=1`. This cheaply distinguishes an audio-dependent stall from slow video recovery.
2. **Use keyframes for scrubbing.** Compare explicit keyframe and exact seeks to the same target. Coalesce key repeats. Expect a win for long precise seeks, little for ordinary arrow keys.
3. **Keep the picture at 1:1.** Compare whole-panel playback with pane mode and try the bundle's software-fast profile. Check copy versus blend counts before changing the renderer.
4. **Add a measured local flush.** Reuse the daemon control socket, clear stale PCM and instrument blocked writes. Expect less old sound. Test whether the picture improves independently.
5. **Give mpv a timed, resettable output.** Probe native OSS support first. If feasible, bridge a virtual DSP to `bt`, include measured sink delay once and implement synchronous reset. This has the highest engineering cost.

Evidence as of 2026-12-17. These are proposed tests, with no new hardware runs. The scratch files `mpv-version.txt`, `kiosk-mpv.sh`, `kiosk-mpv-last-run.log` and `bt.log` identify mpv v0.42.0, Ryzen AI 7 445 w/ Radeon 840M, 12 reported CPUs (physical topology unverified), musl, and WH-CH720N streaming SBC stereo at 44.1 kHz, bitpool 35. The latest player run failed to open `/dev/dsp`, continued silently and exited normally. Its unavailable A/V readings say nothing about BT. The separate BT log has disconnects and no logged PCM underruns or common timestamps tying either to seeks. The spike is from the supplied earlier observation and [Akuma's seek note](../docs/archive/AKUMA_BLUETOOTH.md). Persistence after shrinking was reported qualitatively. Remeasure its size.

External player references throughout are the [published mpv manual](https://mpv.io/manual/stable/), including its [options](https://mpv.io/manual/stable/#options), [outputs](https://mpv.io/manual/stable/#audio-output-drivers) and [properties](https://mpv.io/manual/stable/#properties). The online stable edition can change. Record the bundle's `--no-config --list-options`, `--ao=help`, `--vo=help`, `--profile=help` and `--list-properties` separately through the launcher's musl loader. A documented driver need not be compiled in.

## 1. What happens on a PCM seek?

The launcher selects `--ao=pcm --ao-pcm-file=/run/bt.pcm --ao-pcm-waveheader=no --audio-samplerate=44100 --audio-channels=stereo --audio-format=s16`. The documented AO is a file writer. Filename, header and `--ao-pcm-append` control file behavior. None supplies a playback cursor, latency report or downstream reset. A full FIFO can block the writer. A successful write means bytes were accepted somewhere upstream of the listener. The archive's stronger claim about precisely when mpv credits those bytes is an implementation hypothesis.

At 44,100 × 2 × 2 = 176,400 bytes/s and 128 sample frames per SBC frame:

| Nominal queue residence when full | Earlier | Current |
|---|---:|---:|
| FIFO | 65,536 B / 371.5 ms | 16,384 B / 92.9 ms |
| PCM before encoding | 96 × 128 / 44,100 = 278.6 ms | 48 × 128 / 44,100 = 139.3 ms |
| Sum | 650.1 ms | 232.2 ms |

The predicted reduction is 418 ms **if both queues were full and draining normally**. Check the granted pipe size on every reopen. [bt main](../userspace/bt/src/main.rs) requests it but tolerates failure. Its `feed` also reads up to 4,096 bytes at once (~23 ms), retains unused input in `Player.held`, and fills with silence when starved. [Headset](../userspace/bt/src/headset.rs) targets 48 frames and requests eight per packet (~23.2 ms). Count actual fill, including silence. Partial writes, blocked writers, packet staging, controller credits, radio and the sink are outside the table. A target is neither observed occupancy nor a wall-time bound under stalls.

The manual describes `avsync` as the last A/V difference, `audio-pts` as accounting for driver delay and default `--video-sync=audio` as timing video against audio. A positive A−V suggests audio ahead on mpv's timeline, even while **old** audio may still be audible. A hidden sink queue alone cannot directly feed that number back through a one-way pipe. A transient mismatch of post-seek timestamps, audio progress inferred during bursty or blocked writes, or delayed video restart are hypotheses. A one-second-per-second recovery suggests one clock advancing relative to the other. It does not identify which queue drained. The launcher's whole-second time display, status refresh count, 30 filter fps and zero VO drops cannot establish a frozen presentation clock.

| Change one variable per run | Interpretation |
|---|---|
| `--audio-buffer=0.05`, `0.2`, `0.5` | Default 0.2 s is a **minimum**. Devices may buffer more and software can supplement less. No documented 1.5 s PCM default or guaranteed PCM response. Even naïvely adding 200 ms gives only 432 ms today, and the queues need not be additive or survive reset. Look for peak and recovery scaling with this knob and check underruns. |
| Keep `--audio-wait-open=0` | An open-time wait intended for devices needing initial silence. Check for AO reopen in logs before attributing any seek delay to it. |
| Keep `--initial-audio-sync=yes`, try `no` once | Normally mpv trims samples or inserts silence to align starting timestamps after a seek. Disabling can move correction into playback. Compare first audio and video PTS. |
| Compare `--video-sync=audio` with `--video-sync=desync` | The latter lets video follow system time independently. A continuing picture with wrong sound implicates timing coupling. Diagnostic only. `display-resample` needs credible refresh and blocking presentation, absent as a guarantee here. |
| Keep `--autosync=0`, optionally test `--autosync=30` | Smoothing may help noisy measured delays. The manual's 1–2 s settling example is for 30, **not** the launcher default. It cannot discover the headphones' clock. |

**Discriminating experiment.** On the same local file, start each trial at the same position and issue the same absolute seek. Compare `--audio=no`, `MPV_AO=null` (timed, optionally vary `--ao-null-buffer=0.2` vs `0.5`), BT, and PCM to a test reader consuming exactly 176,400 B/s by monotonic deadlines with no radio. Vary just FIFO capacity on that reader. A spike with the reader implicates the file/pipe path or its interaction with scheduling. A spike with timed null too points upstream. A shorter audible tail with unchanged A/V peak separates the two problems. Correlate first write stalls with §6. Neither the precise PCM timing algorithm nor a numeric cause for 1.5 s follows from published behavior.

## 2. A better external audio output

Rank by what this build can actually open. The [AO manual](https://mpv.io/manual/stable/#audio-output-drivers) explicitly describes Pulse timing. It does not promise which OSS ioctls or ALSA callbacks this binary uses.

* **Native OSS, medium effort if present.** Try `--ao=oss` against an Akuma virtual `/dev/dsp` on a test boot. Trace open, format negotiation, space, delay, reset, poll and close at the ABI boundary. A userspace FIFO alone cannot answer ioctls. Add a kernel endpoint backed by a bounded shared ring and daemon progress reports, independent of HDA. Support stereo s16le/44100, short/nonblocking writes, writable thresholds and wakeups. Per [dsp(7I)](https://man.freebsd.org/cgi/man.cgi?apropos=0&manpath=OpenSolaris+2010.03&query=dsp&sektion=7I), `SNDCTL_DSP_GETODELAY` returns bytes ahead of the next write. Estimate unplayed PCM equivalents across non-overlapping stages, including sink seconds × 176,400, aligned to four bytes. Free space describes local capacity separately. Reset invalidates the old generation, wakes blocked writers and waits for local discard, while drain waits for playback. Bound waits on disconnect. Test whether mpv actually queries delay and resets on seek before investing in full emulation.
* **ALSA, medium to high.** The existing `--ao=alsa` → OSS plugin adds an unverified translation of delay and reset. Probe it with the same traces. An original permissively licensed PCM backend could expose position, delay in sample frames, poll readiness, drop, prepare and drain to `--ao=alsa --audio-device=alsa/<name>` (use the listed device). This needs a compatible plugin ABI and deployment in the bundle. No suitable ready-made permissive bridge was verified.
* **Pulse, high.** If present, `--ao=pulse --pulse-buffer=80 --pulse-latency-hacks=no` tests server-updated timing, versus default client corrections. A compatible local server needs authentication, negotiation, flow control, timed read/write indices, flush, cork, drain and recovery. The 80 ms request cannot cap headphone delay. Prefer this investment only for wider desktop compatibility.

**Acceptance test.** Add a known 100 ms to a paced test sink and report it, then hide it. Compare `audio-pts`, picture timing and recorded flash/click alignment. Require the reported case to preserve alignment, old samples to stop on reset and pause/resume to avoid drift. If OSS is absent or timing ignored, prioritize the available timed AO.

## 3. Minimal seek signal

Use [JSON IPC](https://mpv.io/manual/stable/#json-ipc), [events](https://mpv.io/manual/stable/#list-of-events) and [Lua](https://mpv.io/manual/stable/#lua-scripting). The version capture ends in `lua`, consistent with support. Confirm with a tiny `--script=/run/probe.lua` printing a startup message. IPC avoids launching a process per seek.

Add `--input-ipc-server=/run/mpv-bt.sock` in a private runtime location (powerful unauthenticated interface). A persistent helper connects to that Unix stream, sends the following line with a newline and reads newline-delimited JSON, distinguishing replies by request ID from asynchronous events.

```json
{"command":["observe_property",1,"pause"],"request_id":1}
```

Proposed helper logic, with one active BT player:

```text
seek                 increment generation, timestamp, enqueue flush <session> <generation>
playback-restart     log elapsed time if a seek is pending, never flush here
audio-reconfig       refresh audio-params and AO identity, log any format change
property-change      record pause state, including initial observation
end-file/shutdown    retire session and cancel pending requests
```

Internal seeks count too. Restart can occur on initial load. Pause is an observed boolean, not a reliable seek event. Lua equivalents are `mp.register_event("seek", fn)`, likewise for restart and reconfiguration, and `mp.observe_property("pause", "bool", fn)`. For a prototype use asynchronous `subprocess` to a proposed `bt flush` CLI. Serialize or coalesce requests to avoid late helpers clearing newer audio.

Extend [ctl.rs](../userspace/bt/src/ctl.rs) and `on_request` with that new line on abstract Unix stream `akuma.bt`, one connection per request, returning counts and final `ok` or error. Bind session ownership at connect, reject stale generations and leave unrelated `bt play` alone. Process control before the next headset step/feed. Clear held bytes, converter history, ring and any safely discardable unsent media, adding a headset/source reset API where needed. Drain a bounded snapshot of FIFO bytes nonblocking, preserving PCM alignment. Keep the reader open, maintain transport pacing with silence if necessary, and log the acknowledgement. Already submitted packets cannot be recalled this way.

**Race and test.** IPC events are asynchronous. New samples can precede the flush and blocked old writes can finish afterward. Draining until empty can eat fresh audio indefinitely. Waiting for restart before reading can deadlock a full pipe. A strict boundary requires ordered producer-side reset and tagged writes in the §2 bridge. Test alternating identifiable tones across cuts, repeated seeks and paused seeks. Record old-tone duration, lost new audio, acknowledgements, silence and underruns.

## 4. What can the headphones be asked to do?

**No portable, acknowledged purge of already buffered sound was found.** See [A2DP 1.4.1 §5.1.1.2 and SBC packet format](https://www.bluetooth.com/wp-content/uploads/Files/Specification/HTML/a2dp_v1-4-1_1752513648/A2DP_v1.4.1/out/en/index-en.html), [AVDTP 1.3](https://www.bluetooth.com/specifications/specs/a-v-distribution-transport-protocol-1-3/) ([specification §§6–9, especially §8.19](https://www.bluetooth.org/DocMan/handlers/DownloadDoc.ashx?doc_id=260860)) and [GAVDP 1.3](https://www.bluetooth.com/specifications/specs/generic-a-v-distribution-profile-1-3/) ([specification §3.1.4 and suspend/resume example](https://www.bluetooth.org/docman/handlers/downloaddoc.ashx?doc_id=260865)).

* **SUSPEND → START** moves STREAMING to OPEN and back with configuration retained. Stop sending, await acceptance and restart in order. The response establishes protocol state. Whether the Sony drains, discards or retains queued samples is an experiment.
* **ABORT** is recovery. It releases transport channels and returns the endpoints to IDLE. Reconfigure, open and start again. Expect gaps and possible reconnection costs. Reserve for broken sessions.
* **RTP** sequences track packets and timestamps track media sampling time. A gap can look like loss. No specified seek/purge semantics were found. Keep the transport timeline coherent across content cuts, incrementing sequence per packet and advancing by actual samples (1,024 per full eight-frame packet here). Do not copy a backward file PTS into a continuing stream.
* **Delay Reporting** is sink → source. A2DP 1.4.1 requires the sink role and makes source support optional. Check peer version and endpoint capabilities with GET_ALL_CAPABILITIES, negotiate Delay Reporting in SET_CONFIGURATION where supported, handle and acknowledge DELAYREPORT, and timestamp initial and changed reports per endpoint. AVDTP specifies an initial report after configuration. The two-byte value counts tenths of a millisecond, so divide by 10,000 for seconds. This covers sink buffering, decoding and rendering. It gives neither an exact sample cursor nor local backlog, a flush operation or guaranteed frequent updates. The log establishes no negotiation.

**Calibration experiment.** Record the display and headphone output together with a common timebase using a flash/click clip. Compare no flush, local flush and local flush plus suspend/start over 20 cuts each. Measure last old tone, first correct tone, first correct picture and steady offset. Reject suspend if restart gaps outweigh saved tail. For PCM, if the click is consistently 180 ms late relative to the flash, try `--audio-delay=-0.180` or IPC `{"command":["set_property","audio-delay",-0.180]}`. Negative delays video. Use residual acoustic lag after display latency and existing compensation, never the status spike by itself. Smooth and validate changes, avoid per-packet adjustments and remove the static correction when a timed AO already includes that delay.

## 5. Find the expensive pixels and avoid unnecessary decode

[Kiosk prototype history](../docs/archive/KIOSK_RS_WGPU_FRAMEBUFFER.md), [current Wayland setup](../userspace/graphics/kiosk-rs/src/run_akuma.rs), [renderer](../userspace/graphics/smithay-wgpu-renderer/src/lib.rs), [fbdev](../userspace/graphics/kiosk-rs/src/backend/fbdev.rs) and the [wlshm manual](https://mpv.io/manual/stable/#video-output-drivers) point to a CPU-only path. The log's `VO: [wlshm] 1920x1080 yuv420p` describes video at the VO boundary. Kiosk's importer accepts XRGB8888 and ARGB8888. Conversion to packed RGB therefore happens before import. Verify actual buffer format, dimensions, stride, opacity and viewport at commit.

At 30 fps the budget is **33.3 ms/frame**. An 8-bit 4:2:0 frame is ~3.11 MB, packed RGBX is 8.29 MB, and a panel-sized 32-bit frame is 9.22 MB. One full video copy moves about 498 MB/s counting reads and writes, before conversion, texture import, composition and presentation. These are traffic estimates, not measured bottlenecks.

1. **Geometry and composition first.** Run `KIOSK_HERDR=0 KIOSK_STATS=1 kiosk-mpv FILE --video-unscaled=yes --osd-level=0 --sid=no` and compare defaults, then a pane. For square pixels the panel fits native width with 60 black rows above and below. Fullscreen may already do this. Unscaled can crop a smaller pane. `wp_viewporter` permits source/destination changes, without establishing which side actually scales. Log buffer versus destination. Kiosk caches imports and uses plain copies for integral opaque 1:1 regions. Scaling or transparency can send pixels through CPU sampling/blending. Compare client-sized RGB against compositor scaling at identical destination size. Prefer XRGB or verified opaque regions. If copies dominate, prototype direct clipped rows from live shm to framebuffer for an unobscured matching surface, respecting stride, buffer release, cursor, bars, pane and screenshot fallback. If blends dominate, optimize opaque scaled blits first. Advertising YUV alone cannot work with today's importer and may not change wlshm's choice.
2. **Conversion.** The wlshm entry recommends `--profile=sw-fast`, while the software scaler text also mentions `sws-fast`. Inspect `--show-profile=sw-fast`, `--show-profile=sws-fast` and `--show-profile=fast` if listed. Do not assume `--profile=fast` exists. Compare the available software profile against `--sws-fast=yes --sws-scaler=fast-bilinear` if listed by `--sws-scaler=help`. Test `--sws-allow-zimg=no` separately if available. Effects depend on which conversion path is active. Even 1:1 can require chroma interpolation. Check edges, gradients and color. `--video-output-levels=full` selects RGB range where honored, with no expected speed benefit. Keep `--vo=wlshm --hwdec=no`. DRM and dmabuf are unavailable, software GPU rendering adds work by hypothesis, and `--vo=null` is a control.
3. **Decode.** Sweep `--vd-lavc-threads=0` (auto, documented cap 16), `2`, `4`, `6`, `8` and `12`. Check actual thread count and CPU visibility. More frame parallelism may improve throughput while delaying the first frame and competing with kiosk and BT. Pick the smallest count sustaining headroom and low seek p95. Only if decode dominates try `--vd-lavc-skiploopfilter=nonref`, then `all`, separately from `--vd-lavc-fast=yes`. Deblocking loss can cause artifacts and affect references. Fast mode permits nonconforming shortcuts. Compare identical frames before accepting either.
4. **Seek work.** Compare IPC `{"command":["seek",60,"absolute+keyframes"]}` with `absolute+exact` from 90 s, then vary targets across a GOP. Exact seeks may decode forward from a previous keyframe. `--hr-seek=no` changes defaults but explicit flags override it. Relative seeks normally already use keyframes. Measure target error too. For repeated scrubbing, preview keyframes and issue one exact seek on release.
5. **Compressed packets.** Compare local `--cache=no --demuxer-readahead-secs=1` with `--cache=yes --demuxer-seekable-cache=yes --demuxer-max-back-bytes=16MiB --demuxer-max-bytes=16MiB --cache-secs=5`. Warm the same interval first. Cache can reuse packets for backward seeks, subject to retained ranges and demuxer support. It cannot remove GOP decode or clear PCM. With cache enabled the larger seconds setting wins over readahead, subject to byte limits. Only test `--cache-pause=no` if logs show buffering pauses. Check stalls and memory pressure.

## 6. Measure the OS and player together

Use [mpv instrumentation and stats](https://mpv.io/manual/stable/#stats), the property reference above and [input commands](https://mpv.io/manual/stable/#command-interface). Example on the target, using a distinct filename per run because the launcher overwrites its log:

```sh
KIOSK_STATS=1 KIOSK_HERDR=0 MPV_AO=bt kiosk-mpv /root/video-test/bbb-1080-audio.mp4 \
  --input-ipc-server=/run/mpv-bt.sock --log-file=/tmp/mpv-bt.log \
  --msg-level=all=warn,cplayer=debug,ao=debug,vo=debug,vd=debug \
  --term-status-msg='t=${time-pos/full} a=${audio-pts/full} av=${avsync} vo=${frame-drop-count} dec=${decoder-frame-drop-count} vf=${estimated-vf-fps}'
```

* Use `i` / `I` for brief/toggled stats if bundled, then hide the overlay for timing. `--dump-stats=/tmp/mpv.samples` is documented for raw timestamped samples. Verify availability and inspect the emitted fields before relying on them. Compare with quiet runs for logging overhead. Filter fps derives from recent frame durations. VO drops exclude decoder drops and stalls with no queued frame.
* Use one monotonic timebase. Record input, IPC seek and restart, numeric `time-pos`, `audio-pts`, `avsync`, `seeking`, `paused-for-cache`, `demuxer-cache-state`, first new commit, callback, buffer release, present and acoustic transition. Sample around seeks at ~20 ms, accounting for IPC scheduling. Match the **new** picture by visible frame number. [Kiosk's pacer](../userspace/graphics/kiosk-rs/src/pacing.rs) and fbdev stats give context. The latter reports roughly every two seconds with mean/max render and present, max gap and imported/copied/blended pixels. Add per-frame timestamps for isolated stalls. Present return is not scanout.
* Compare `--audio=no --vo=null --untimed --framedrop=no --frames=900` with wlshm for the same 900 frames. Measure elapsed and CPU time. Null approximates demux plus decode. Wayland callbacks may still cap wlshm. For a separate benchmark only, test `--wayland-internal-vsync=no --video-sync=display-desync --untimed --audio=no` if supported. Restore timed playback for seek comparisons.
* Instrument Akuma with low-overhead counters and sampled traces. Measure futex wait/wake latency, contention, PI errors and runnable-to-running delay per decoder, compositor and BT thread. Compare the launcher's `KIOSK_NOPI=1` shim only if present and PI failures appear. Check monotonic clock cost and cross-core consistency, timerfd expiry counts and requested versus actual poll/sleep deadlines. Look for rounded waits, missed wakes or busy loops. Correlate FIFO write size, partial returns and blocked time with reader scheduling, the daemon's up-to-5 ms refill poll limit when hungry, packet deadlines and HCI completions.
* If present dominates, benchmark contiguous and strided copies to RAM versus fb0, verify framebuffer cache attributes/write combining and avoid framebuffer reads. If first frames dominate, count page faults, shm mappings, allocations and file-read latency on cold versus warm seeks. Check for excessive worker counts and core migrations before changing scheduler policy.

Report median and p95 over at least 20 matched seeks per condition, split forward/backward and cold/warm. Include peak A/V difference, time to stay within 80 ms of baseline for 500 ms, stale sound, first correct picture, target error, drops and underruns. A shorter internal recovery alone is insufficient evidence of better playback.
