# AMD GPU compute driver: development process and log

The working record of the yoga7 Radeon 840M compute driver: how a change goes from the workstation to the GPU,
the safety rules for each step, and a dated log of what was tried and what the hardware said. The plan and the
reasoning behind it are `proposals/AMDGPU_COMPUTE.md`. This page records what happened.

Branch: `amdgpu-user` (pushed to `litter`). Hardware: yoga7, `192.168.1.183`. Port 2222 answers when Akuma is
running; port 22 answers when Pop is running.

## The process

### Shape of the driver (option K2)

- **Kernel.** It does as little as possible. `/dev/gpu0` hands the GPU's BARs to one host-root process and refuses
  the ranges the kernel itself uses (the fbcon framebuffer, the SMU pages).
  - The decisions are in `crates/akuma-gpudev`, which is host-tested and forbids `unsafe`.
  - The wiring is in `crates/akuma-kernel-amd64/src/gpudev.rs`.
  - The amdgpu boot driver offers the device in `crates/akuma-drivers-amd64/src/amdgpu.rs`.
- **Userspace.** Everything else lives here: the PSP, firmware loading, GFX bring-up, queues and dispatch. A
  mistake there costs a process restart, not a kernel build plus a reboot. It moves into the kernel once it works.

### Sources

The licence rules are in `proposals/AMDGPU_COMPUTE.md` § Where the knowledge may come from:
- allowed: tinygrad (MIT), Mesa (MIT), LLVM, and the MIT-headed files in OpenBSD `sys/dev/pci/drm/amd`, checking the
  header of each file;
- allowed: running Linux on Pop and observing it (sysfs, debugfs, register reads);
- **never** Linux's `drivers/gpu/drm` source.

Credit what you take in `THIRD_PARTY_NOTICES.md`.

### Loops

**A kernel change** (anything under `crates/`):
1. Build the yoga image (`--features no-tests,yoga7`).
2. Check it: `nm | grep -ci mt7925` should be about 150, and the size about 30 MB.
3. Stage it from Pop: `python3 overlays/yoga7/cycle.py <entry> --stage --kernel <img>`.
4. Arm and reboot: `sh /root/akuma-yoga7/overlay/arm.sh <entry>`, then `systemctl reboot`.
5. Wait for port 2222.

**A userspace driver or probe change** (no new kernel): build with `musl-gcc` (C) or the userspace toolchain
(Rust), copy the binary to `/bin` over ssh on 2222 (it is small, so wifi is fine), and run it. No reboot.

**After any reboot**, restart the production llama server:
`nohup sh /src/github.com/netoneko/gym-lfm3/experiments/llama-serve/serve-q.sh Q4_K_M > /root/llama-server.log 2>&1 &`,
then check `curl http://192.168.1.183:8080/health`.

**Observing Linux** (phase 0 style): run a read-only script as root on Pop. The results stay in `/root/gpu-*`
on the yoga.

### Safety rules

- **Nothing is ever written to flash**: not the VBIOS, the SPI ROM or the PSP's storage. Firmware is
  linux-firmware's files, loaded into RAM each boot, and the PSP checks AMD's signature on them.
- **A read-only step** (mapping, register reads, VRAM reads) may run on any entry.
- **A step that writes GPU state** (the PSP ring, firmware load, GC/GMC programming, a queue) is announced to the
  user first, and runs on an autoreboot entry unless the user says they are at the laptop. The worst expected
  outcome is a hung GPU or machine; recover with a long press of the power button, and Pop is unaffected.
- **Before any reboot**, check Pop for the user's session (`loginctl list-sessions`) and name the reboot in the reply.

## Log

### 2026-12-26

- **12:15**: proposal `proposals/AMDGPU_COMPUTE.md` merged to main with the `lfm3-yoga` branch (8f38a3e2,
  e3597750). The gate was green after a budget update, a denver JVM kernel rebuild and a re-run of an ext2 flake.
- The user chose **K2**: a userspace driver first, a kernel driver later.
- **Phase 1 written.** `crates/akuma-gpudev` (11 host tests), `/dev/gpu0` (host root only, one owner, the
  INFO ioctl, BAR mmap), and `userspace/probes/amd64/gpuprobe`.
- **Commit blocked**: the workstation's disk was full and the pre-commit hook's `ld` died with SIGBUS. With the
  user's OK, the merged `wt-lfm3` worktree and the gate's build output were deleted (22 GB freed).
- **13:45**: committed as 57dc98ee; the hook passed.
- **The yoga was off the LAN** for over an hour ("no route to host"). Pop had been up 4 h 44 m, so the network had
  dropped, not the machine. It came back on Pop.
- **14:31: phase 0 on Pop** (Linux 7.3.9, read-only, results in `/root/gpu-phase0`):
  - The BARs:
    - BAR0, VRAM: `0x4800000000`, 512 MiB;
    - BAR2, doorbells: `0xb0000000`, 2 MiB;
    - BAR5, registers: `0xb0400000`, 512 KiB.
  - **The IP discovery table** is at the top of VRAM: signature `0x28211407`, with `IPDS` at offset 0x3c.
  - **Firmware:** MEC 0x24, RLC 0x1154050a, IMU 0x0b342600, SDMA 0x0b, MES 0x96, SMU 101.61.0, TOC 0x0b.
    **SOS 0**: no PSP boot stage to load.
  - **Linux runs MES**; this driver will not.
- **14:33: reboot Pop → Akuma**, entry 0, with the user watching. Kernel 443c11d5; Akuma answered ssh after 25 s.
- **Phase 1 on hardware**: `gpuprobe` passed every check:
  - **The BARs** match Linux's `resource`.
  - **SMU `C2PMSG_90`** reads 1 through BAR5.
  - **The top of VRAM** is byte-identical to Linux's `amdgpu_discovery`.
  - **Refusals:** the framebuffer gets EPERM, `MAP_PRIVATE` EINVAL, `PROT_EXEC` EACCES, a second owner EBUSY.
  - Results commit: 67e7c41f.
- **Found: devices that open but do not list.**
  - **The cause:** `ls /dev` and `stat` read the table in `crates/akuma-vfs/src/dev.rs`, while `open()` goes
    through `crates/akuma-kernel-amd64/src/chardev.rs`. Nothing ties the two together.
  - **Missing from the table:**
    - `gpu0`;
    - `power`;
    - `input/kbd0` and `input/mouse0` (the table also has no subdirectories);
    - `net/tun`;
    - `net/tap0`, left out on purpose for rump boxes.
  - **Handled by name in `openat`:** `stdin`, `stdout`, `stderr`.
  - `kvm0` and `kvm` are in the table, gated on the hypervisor being armed.
- **PSP state under Akuma, before any write** (`gpupeek psp`, new read-only tool):

  | Mailbox | Value | Meaning |
  |---|---|---|
  | C2PMSG_81 | `0x0024c904` | the sOS (the PSP's secure OS) is running: the platform firmware started it |
  | C2PMSG_64 | `0x80c00000` | bit 31 is set: the sOS is ready for a ring |
  | C2PMSG_67, 69, 70, 71 | 0 | no KM ring has been created; nobody has talked to the PSP since boot |
  | C2PMSG_35, 36 | `0xffffffff` | the bootloader mailbox is locked (expected once the sOS runs) |

  So phase 2 starts at "create the ring". There is no SOS to load and no ring to destroy first.
- **Reference source chosen: OpenBSD.** The user approved FreeBSD's `drm-kmod` as a source too, and asked which tree is
  more recent. Both carry AMD's amdgpu code; every file compared has AMD's MIT notice.

  | | FreeBSD `drm-kmod` master | OpenBSD `sys/dev/pci/drm` |
  |---|---|---|
  | Linux base | 6.14 (tag `drm_v6.14_2`) | 6.18.16, plus 6.18 stable fixes to 6.18.68 (2026-12-17) |
  | `IP_VERSION(11, 5, 3)` (GC) in `amdgpu_discovery.c` | 0 | 6 |
  | `IP_VERSION(14, 0, 5)` (PSP/SMU) in `amdgpu_discovery.c` | 0 | 2 |
  | `gfx_v11_0.c` knows 11.5.3 | no | yes (8 sites) |
  | `psp_v14_0.c` / `amdgpu_psp.c` know 14.0.5 | no | yes |

  FreeBSD's tree predates this chip and would not even recognise it, so the primary reference is OpenBSD's
  `sys/dev/pci/drm/amd`, with tinygrad for the compute-only minimum. Files read so far:
  `amdgpu/{amdgpu_discovery,amdgpu_psp,psp_v14_0,gfx_v11_0}.c`, each with AMD's MIT notice (2018-2024 header).
- **Next: phase 2**, the PSP ring and firmware load, from a userspace driver. It is the first step that writes
  GPU state.

## Background

- `proposals/AMDGPU_COMPUTE.md`: the plan, options and phases.
- `docs/archive/LLAMA_DECODE_GAP_KVM_AND_AFFINITY.md`: the CPU decode work that set the 50.5 tok/s baseline.

### 2026-12-26 — phase 2 code: discovery, firmware, PSP ring (465e9e08)

- `akuma-amdgpu` gained `discovery`, `ucode`, `psp`, `gc11`; 28 host tests including a fake PSP that
  checks ring create, every command frame, the fence and write-pointer wrap, and ring adoption by a
  later run.
- `userspace/gpu`: `health` and `discovery` run on the yoga7 under Akuma. Discovery prints the same
  IP list as phase 0. Health before any write: PSP `ring_cmd=0x80c00000` (ready), no ring,
  GRBM/CP/RLC bootload/VM fault all 0, gfxclk 0, socket 3962 mW, SoC 36 °C.
- C2PMSG_81 is not a version: it read 0x0024c904 then 0x00291698 an hour later. It counts — the
  sOS heartbeat. `gpu` labels it `sos_alive`; nonzero is all the driver checks.
- With PSP loading, AMD's GC 11 path touches no IMU register: it only waits for
  `RLC_RLCS_BOOTLOAD_STATUS` bit 31 with `CP_STAT == 0` (`gfx_v11_0.c`). Phase 2 ends at that read.
- Firmware for the run is in the yoga's `/lib/firmware/amdgpu/`, copied from Pop's (same versions
  Linux loaded); no apk on the box owns those files. `gc_11_5_3_imu.bin` is a symlink to
  `gc_11_5_2_imu.bin` upstream.
- **2026-12-28 update.** The first PSP run below covers `gpu psp ring` and `gpu psp load`.

### 2026-12-26 — first PSP run on the yoga7 (user at the machine)

Each step was run separately with `gpu health` before and after it.

| step | result |
|---|---|
| `gpu psp ring` | C2PMSG_64 `0x80c00000` -> `0x80c20000` (flag, status 0); ring at MC 0x8010000000, 64 KiB |
| `gpu psp load toc` | `LOAD_TOC` ok, **TMR size 0x1100000**: the size Linux reserved on this machine |
| `gpu psp load tmr` | `SETUP_TMR` ok at MC 0x801c000000, status 0 |
| `gpu psp load fw` | all 13 `LOAD_IP_FW` ok; the PSP reports each piece inside the TMR (0x801c610000-0x801c6c4000); IMU_I/IMU_D report address 0 |
| `gpu psp load` | `AUTOLOAD_RLC` ok, then **RLC bootload status 0 after 2 s**; CP_STAT, GRBM_STATUS and the VM fault status all 0 |

The PSP side works end to end: every command frame, fence and response field is as `psp.rs`
encodes it. The machine stayed responsive throughout; the PSP still reads ready, there are no
throttle flags, and the SoC stayed at 36 °C.

Every GC register read exactly 0, before and after autoload, and `gfxclk`/`gfx_mw` were 0
even with gfxoff forbidden. The possibilities at the time were a gated block or incorrect GC
offsets. Raw output is in the session's `psp-*-run1.txt` files.

**2026-12-28 update.** The zero reads came from power gating. The `EnableGfxImu` run below
brought up GFX and confirmed the offsets.

`/proc/power`'s `smu_metrics` line is a snapshot: the kernel renders the table copied at the last
`smu_metrics=1` written to `/dev/power` (`crates/akuma-kernel-amd64/src/power.rs`), so the
health readings above are older than the steps. `gpu health` now asks for a fresh table first.
Three readings a second apart then changed every time (socket 2735/2717/2741 mW) and still showed
**`gfxclk:0 gfx_mw:0`**, with gfxoff forbidden and after autoload. That is live evidence that GFX is not
powered, which favours the power-gate explanation over wrong offsets.

### 2026-12-26 — GFX up: RLC autoload complete after `EnableGfxImu`

The missing step was the SMU's, not the PSP's. On APUs with PSP loading, AMD's `smu_hw_init`
sends `PPSMC_MSG_EnableGfxImu` (0x16, argument 1, `smu_v14_0_set_gfx_power_up_by_imu`); the device
init order is COMMON/IH, then the PSP (through `AUTOLOAD_RLC`), then the SMU, then GFX, which waits
for the RLC. powersaved was ruled out first: it never writes `gfxoff`, and `/proc/power` read
`gfxoff=0` (our forbid) throughout.

Sent by hand with the user at the machine: `echo smu=p:16:1 > /dev/power`, answer
`resp=0x1 ret=0x1`. Within a second:

- `RLC_RLCS_BOOTLOAD_STATUS = 0xc000001d`: complete, GPM IRAM loaded and done, GFX init done;
  `CP_STAT = 0`. This is AMD's autoload-complete condition.
- `GRBM_STATUS = 0x0000302c`: alive and idle (every GC register had read 0 while GFX was
  unpowered, which also confirms the GC offsets).
- gfxclk 0 -> 383 -> 596 MHz, gfx 0 -> 352 mW, socket 2.7 -> 3.3 W, GFX 35.4 -> 36.4 °C, no
  throttle, no VM fault, PSP still ready.

`gpu psp load` now sends `EnableGfxImu` after `AUTOLOAD_RLC` (`smu14::MSG_ENABLE_GFX_IMU`).
Phase 2 is done.

**2026-12-28 update.** The first-packets run below covers the phase 3 VMID 0 setup and MEC queue.

### 2026-12-26 — first packets: a compute queue runs PM4 under Akuma (0d935145)

The user watched at the machine.

`gpu queue` set up the following, following AMD's sequences in `akuma_amdgpu::compute`:

- the GFX hub's VMID 0: system aperture (the firmware had already set the FB window and the
  aperture), L1 TLB system-access mode 3, L2 cache, context 0 over an empty one-page table,
  AGP off;
- the NBIO doorbell aperture (it read 0);
- the MEC unhalted (`CP_MEC_CNTL` 0x40000000 -> 0);
- one compute queue, ME1 pipe 0 queue 0, loaded straight into its HQD registers with no MES and
  no KIQ: a 4 KiB ring at MC 0x8011000000 and doorbell dword 6. The HQD reads active.

`gpu ping` then submitted two packets:

| packet | result |
|---|---|
| `SET_UCONFIG_REG SCRATCH_REG0 = 0xdeadbeef` (AMD's `ring_test_ring`; the CPU first wrote 0xcafedead) | read back 0xdeadbeef after **13 us**; HQD rptr = wptr = 3, rptr report 3 |
| `WRITE_DATA` 0xcafef00d to VRAM (MC 0x8011003100) | the CPU read 0xcafef00d from VRAM after **10 us** |

`gpu health` afterwards: no VM fault, GRBM idle, PSP ready, GFX 35 °C.

The whole chain works: PSP firmware, the SMU's GFX power-up, the RLC, the MEC, the HQD, the
doorbell, the CP's packet fetch, register writes, and memory writes through the GFX hub. Next:
a `RELEASE_MEM` fence, then the first shader (each thread stores its index), with code built by
the nightly rustc's LLVM for `gfx1153`.

### 2026-12-26 — the first shader: `iota` on the 840M (7bc0c142)

`userspace/gpu/kernels` is Rust built for `gfx1153` by the nightly rustc's own LLVM. `iota`
makes each thread store its global index: 11 instructions, 3 VGPRs and 3 SGPRs, wave32. The
user watched at the machine.

`gpu run iota [wgs]` loads `/lib/gpu/kernels.elf` (`akuma_amdgpu::codeobj`: PT_LOAD placement
through `akuma-elf-exec`, `iota.kd` from `.dynsym`, the kernel descriptor), runs
`shader_setup` (TCP_CNTL golden bit, GRBM_CNTL.READ_TIMEOUT, SH_MEM_CONFIG for VMID 0), fills
the output with poison, and submits `SET_SH_REG` x9 + `DISPATCH_DIRECT` + `RELEASE_MEM`.

| launch | fence | result |
|---|---|---|
| 4 x 64 threads | 20 us | all 256 values correct |
| 64 x 64 | 20 us | all 4096 correct |
| 256 x 64 | 50 us | all 16384 correct |

Descriptor as loaded: rsrc1 0xe0af0000, rsrc2 0x00000084 (2 user SGPRs, TGID_X). Health
afterwards: no VM fault, GRBM idle, 37 °C. **Phase 3 is done.**

**2026-12-28 update.** The GART run below covers the phase 4 system-RAM mapping.

### 2026-12-26 — HIP code objects, guardrails, and the GART (b22c2cca .. e44aa2be)

**Route.** R2 is now a HIP runtime shim under llama.cpp's own `ggml-hip` (proposal § R2 as a HIP
runtime shim). The gfx1153 ROCm SDK tarball (TheRock 10.2.0, AMD clang 24) builds HIP for this
chip; AMD-Ecosystem's prebuilt gfx1153 `libggml-hip.so` imports 51 HIP and 11 hipBLAS functions.

**Code objects (5a).** `akuma_amdgpu::hsameta` finds the gfx1153 entry of a HIP object's
`__CLANG_OFFLOAD_BUNDLE__`, reads the `amdhsa.kernels` MessagePack note without allocating
(`msgpack`), and fills the hidden kernel arguments (block counts, group sizes, grid dims) that
HIP reads `blockDim`/`gridDim` from; it refuses printf/hostcall/heap/queue kinds. The HIP `vadd`
descriptor is the same shape as the Rust `iota`'s (kernarg pointer, wave32, no scratch).

**gpumem and the GART (5b).** The kernel takes `gpumem=<MiB>` of contiguous, 2 MiB-aligned RAM at
boot and offers it as `/dev/gpu0`'s `SYSMEM` (write-back). `gpu gart` writes a flat table of
524288 PTEs (system, snooped, `MTYPE_UC`, fragment 9) at VRAM 0x1200_0000 and points context 0
at it: GPU 0x100_0000_0000.. maps the 2 GiB at RAM 0x1_4000_0000. Read back from the hub first:
FB and system aperture both 0x80_0000_0000..0x80_2000_0000, `GCVM_L2_CNTL3` 0x8010000c.

**First vadd: nothing stored, in every placement (VRAM included).** Not the GART: `vadd` and
`iota` load at the same `Q_CODE` address and no dispatch invalidated a cache, so the
instruction cache ran `iota`'s old bytes at `vadd`'s entry. Every dispatch now begins with
`ACQUIRE_MEM` invalidating GLI/GLK/GLV/GL1/GLM/GL2, the acquire an HSA packet carries. After it:

| `gpu run vadd` | fence | result |
|---|---|---|
| 4096, all VRAM | 27 us | correct |
| 4096, inputs RAM, output VRAM | 23 us | correct |
| 4096, all RAM (GART) | 30 us | correct; cached view = memory after `clflush` |
| 4,194,304, all RAM (48 MiB moved) | 2813 us | correct (~17 GB/s at gfxclk ~600 MHz, uncached) |

No VM fault; `iota` correct after. GPU writes to snooped RAM invalidate the CPU's lines, so
the shim can share buffers with the CPU without flushing.

**Guardrails (d8ae829a).** The project never needs the VBIOS or SPI flash; now the code says so:
`psp::Psp::submit` sends only `SETUP_TMR`, `LOAD_IP_FW`, `LOAD_TOC`, `AUTOLOAD_RLC` (all
load into memory a reset erases) and refuses any other id before writing; the driver's register
access refuses every write to MP0's C2PMSG block but the ring's five registers (the bootloader
mailbox 35/36 included); `/dev/power`'s raw `smu=` sends only messages in the PMFW's documented
sets. Refusals are logged: the kernel's to klog, the driver's to stderr and
`/var/log/gpu-refusals.log`. The driver's `unsafe` all lives in `userspace/gpu-map` (owned,
bounds-checked `/dev/gpu0` mappings); `userspace/gpu` has none.

**2026-12-28 update.** The phase 5c HIP shim landed in `926bbb6d`; the LFM3 runs are
recorded in [LFM3_GPU_DECODE_840M.md](LFM3_GPU_DECODE_840M.md).
