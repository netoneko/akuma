# A minimal amdgpu compute driver for inference on the yoga7

**Status:** 2026-12-26: option K2 chosen (userspace driver first). Phases 0-4 done on the yoga7: the PSP loads the
firmware, a compute queue runs PM4, and a Rust-built `gfx1153` kernel (`gpu run iota`) runs and checks out. Phase 5a
and 5b done: a HIP-built `vadd` (AMD's compiler, offload bundle, hidden arguments) runs over arrays in `gpumem=` RAM
through our GART. Development process and running log: `docs/archive/AMDGPU_DRIVER_LOG.md`.

**2026-12-28 update.** Phase 5c shipped the musl HIP shim. The [LFM3 GPU record](../docs/archive/LFM3_GPU_DECODE_840M.md)
covers model runs on the shim and the later runtime measurements.

## Why

LFM3-1.7B on the yoga7, same machine, measured 2026-12-26. All numbers are `llama-bench` pp512 / tg128 in tok/s.

| | Q4_K_M | Q4_0 | source |
|---|---:|---:|---|
| Akuma, llama.cpp on the CPU (prefill 11 threads, decode 6 pinned, fabric clock at max) | 317 / 50.4 | 286 / 54.7 | gym `evidence/lfm3/yoga/cpu-akuma-2026-12-26` |
| Linux, llama.cpp b13710 Vulkan (RADV) on the Radeon 840M | 695 / 65.9 | 902 / 69.5 | gym `evidence/lfm3/gpu/hrx-2026-12-26` (A/B/A) |
| Linux, llama.cpp HRX on the 840M (fork `akuma` 877d0cb3c, gfx1153 patch) | 134 / 31.3 | 485 / 9.5 | the same |

- **The CPU has little left to give.** Its decode matches Linux's.
- **What the GPU adds:** on the same memory, Vulkan gives 2.2x the prefill and 1.3x the decode on Q4_K_M, and 3.2x
  the prefill on Q4_0. At 66 tok/s it streams the 1.02 GiB of weights at ~70 GB/s, against ~50 GB/s for the CPU.
- **Decode depends on the memory fabric clock.** On the CPU it is 50-55 tok/s with the fabric at max, 32-34 under
  powersaved's trial governor and 11 with nothing set.
- **Power** was not measured on either path.

**HRX is not a shortcut on this chip.** Three things limit it:

- **Missing kernels.** Its ggml backend has matmuls only for Q4_0 weights and no `SSM_CONV` kernel. On Q4_K_M,
  every one of the 176 matmuls in a token runs on the CPU, across 247 graph splits.
- **Slow decode even with its kernels.** On Q4_0, with its matmuls on the GPU, decode falls to 9.5 tok/s. Its
  tuning targets gfx1151, a 40-CU part, and the 840M has 4 CUs.
- **Blocking waits.** It blocks in `AMDKFD_IOC_WAIT_EVENTS` (6633 calls in 80 tokens). RADV mostly polls its sync
  objects instead.

**Where llama.cpp's own HIP kernels stand.** On a sister chip, a Radeon 840M reporting gfx1152, they decode about
7% slower than Vulkan and prefill 1.15-1.6x faster (unslothai/unsloth PR 21611). That is the case for R2 below.

## The hardware

- **GPU:** Radeon 840M. PCI `1002:1902`; RADV reports it as `GFX1153`.
- **IP blocks:** GC 11.5.3 (RDNA 3.5), PSP 14.0.5, SDMA 6.1.3, SMU 14.0.5, DCN 3.6.0. The pairing comes from the
  Linux 6.15 enablement list.
  - **Verify on the box:** read `ip_discovery` under Pop.
- **Memory:** an APU. The GPU reaches the same LPDDR5X as the CPU through GPUVM; a small carveout ("VRAM") holds the
  GOP framebuffer.
- **Already in Akuma:**
  - `akuma-amdgpu` and `crates/akuma-drivers-amd64/src/amdgpu.rs` map the register BAR and talk to the SMU over
    both mailboxes (GFXOFF, FCLK ceiling, metrics).
  - They program DCN for stutter.
  - Nothing initialises GFX.
- **Firmware:** from `linux-firmware`, redistributable binaries, no source involved:
  - `gc_11_5_3_{imu,rlc,mec,me,pfp,mes1,mes_2}.bin`
  - `psp_14_0_5_{toc,ta}.bin`
  - `sdma_6_1_3.bin`

  There is **no `psp_14_0_5_sos.bin`**: on an APU the platform firmware has already started the PSP's secure OS, so the
  driver only talks to its ring.

## What a compute-only driver has to do

The minimum to run one compute shader that writes to memory the CPU can read. In order:

1. **PSP ring.** Create the ring through the `MPASP_SMN_C2PMSG_*` mailbox.
2. **TMR.** Load the TOC to learn the TMR size, then set the TMR up in the carveout.
3. **IP firmware.** Load each block's firmware with `LOAD_IP_FW`: RLC lists, MEC, IMU and SDMA. Then ask for RLC
   autoload, which gfx11 needs.
4. **GMC / GPUVM.**
   - Set up the GC hub and the MM hub.
   - Give VMID 0 a page table so the driver's own rings, MQDs and fences are mapped.
   - Give a second VMID the user process's buffers. Those PTEs are system pages marked snooped, so the CPU and GPU
     stay coherent without cache flushes.
5. **GFX init, compute half only.**
   - Program `SH_MEM_CONFIG`/`SH_MEM_BASES` per VMID.
   - Set the MEC doorbell range and enable the MEC.
6. **One compute queue, programmed straight into a hardware queue descriptor (HQD) on the MEC**, through an MQD and
   `CP_HQD_*`.
   - This skips MES entirely, as tinygrad's AM driver does on RDNA3.
   - MES is the closed scheduler firmware, and it is the piece people have had trouble with.
7. **PM4 submission.** Use `INDIRECT_BUFFER`, `SET_SH_REG` (kernel address, user SGPRs), `DISPATCH_DIRECT` and
   `RELEASE_MEM` (fence write).
   - Completion is polled; no interrupt handler (IH ring) at first.
8. **Power.** Disallow GFXOFF while a queue is live and allow it again at idle; the message exists already.
   `powersaved`'s FCLK ceiling must count GPU load as load, or decode will run at a 400 MHz fabric.

**Not needed:** display (DCN stays as it is), graphics rings, SDMA (copies can be shaders, and the memory is shared
anyway), VCN, MES, KIQ, RAS and interrupts.

## Where the knowledge may come from

The licence rule in `CLAUDE.md` applies, together with the 2026-12-19 decision about AMD's MIT-licensed files in
OpenBSD's tree.

- **Allowed:**
  - Most of amdgpu's `.c` files and every `asic_reg` header, as imported into OpenBSD `sys/dev/pci/drm/amd/`, are
    AMD-copyright MIT. Check each file's header, read them in OpenBSD's tree, and credit them.
    - The relevant ones: `gfx_v11_0.c`, `gmc_v11_0.c`, `gfxhub_v11_5_0.c`, `mmhub_v3_3.c`, `psp_v14_0.c`,
      `amdgpu_psp.c`, `soc21.c`, `nbio_v7_11.c` and `gc_11_5_0_{offset,sh_mask}.h`.
  - **tinygrad**, MIT. `tinygrad/runtime/support/am/` is a complete userspace AMD driver in ~1,200 lines of Python:
    PSP, GMC, IH, SDMA, GFX, and an MEC queue without MES. It targets discrete RDNA3/RDNA4 (`RCC_CONFIG_MEMSIZE`
    VRAM, a SOS bootloader path), so the APU differences are ours to work out.
  - **Mesa** (RADV, ACO, `ac_*`), MIT: PM4 packet layouts and gfx11 compute dispatch state.
  - **LLVM**, Apache-2.0 with the LLVM exception, which covers the AMDGPU backend.
  - AMD's RDNA 3.5 ISA guide.
- **Allowed, by observation:** run Linux amdgpu on Pop and watch it.
  - Dump registers through `amdgpu_regs` debugfs, as `overlays/yoga7/dcn-survey.py` already does for DCN.
  - Read the firmware versions in `amdgpu_firmware_info`.
  - Read the carveout size from `mem_info_vram_total`.
- **Not allowed:** Linux's own tree, GPL `drm` core files and `amdkfd`. Some amdkfd files are GPL; check the header of
  each.

## Options

### Where the driver lives

**K1: in the kernel.**
- What it is:
  - A pure, host-tested crate (`akuma-amdgpu-gfx`: PSP command structs, MQD layout, PM4 encoder, GPUVM PTE format)
    plus wiring in `akuma-drivers-amd64` under an `amdgpu-compute` feature.
  - Userspace gets `/dev/gpu0` with five Akuma ioctls: create a buffer from user pages, map it, submit an IB, wait on
    a fence, destroy.
- **Good:** fits the tree's rules (`forbid(unsafe)`, MMIO through `MmioWindow`, DMA through `akuma-dma`). The kernel
  can check what a process maps.
- **Bad:** every bring-up step costs the yoga deploy cycle (reboot to Pop, stage, arm, reboot). PSP bring-up is all
  trial and error, and that could be dozens of cycles.

**K2: a userspace driver first, the kernel half later.**
- What the kernel adds:
  - A root-only `/dev/pci/0000:c1:00.0` with `mmap` of its BARs.
  - A pinned, physically contiguous DMA allocator that reports physical addresses.
  - A way to pin a user mapping (the model file) and get its frames.
- The driver is then a userspace Rust program, which is how tinygrad works. A failed experiment is a process restart,
  not a reboot.
- **Bad:** with no IOMMU, it is root-equals-kernel: a buggy page table lets the GPU write anywhere. That is acceptable
  on a one-user laptop for bring-up. The design is the same as K1, so the code moves into the kernel crate once it
  works.

**K3: pass the GPU through to a Linux guest under Akuma's SVM hypervisor.** Zero driver code.
- It needs an AMD-Vi IOMMU driver, which Akuma does not have.
- Integrated-GPU passthrough is fragile: a VBIOS image, no function-level reset, and the guest's amdgpu reprograms the
  display Akuma is using.
- Inference would run in the guest, not on Akuma. Listed for completeness; not recommended.

**Recommendation: K2 for bring-up, then K1.**

### What runs on it

**R1: llama.cpp Vulkan, unmodified, over RADV, with Akuma implementing a subset of the amdgpu DRM uAPI.**
- The header (`amdgpu_drm.h`) and `libdrm_amdgpu` are MIT.
- **Good:** reproduces the Linux row exactly, so 66/697 is the target.
- **Bad:**
  - The uAPI is large: `AMDGPU_INFO` alone has dozens of queries, plus GEM, VA, CS, contexts and syncobj.
  - RADV expects a graphics ring.
  - The Vulkan loader and Mesa have to build against musl, and that is a big port.
- The right end state if Akuma ever wants a general GPU. Too much for a first milestone.

**R2: a ggml backend of our own (`ggml-akuma`), with kernels written in HIP C++ and compiled offline by clang
(`-target amdgcn-amd-amdhsa -mcpu=gfx1153`) to code objects.**
- **Runtime:** our loader reads the ELF, finds the kernel descriptor and dispatches it.
- **Kernels:**
  - Start with the ones decode spends its time in: Q4_K/Q6_K mat-vec, RMS norm, RoPE, attention and the LFM short
    convolution.
  - Report `supports_op` only for those, and ggml's scheduler leaves the rest on the CPU.
- **Memory:** unified, so the weights are not copied; the model's `mmap` is mapped into GPUVM.
- **Kernel sources:**
  - llama.cpp's own CUDA/HIP kernels (`ggml-cuda`, MIT) compile for gfx11 under HIP and can be reused as source.
  - Only the device code is needed, plus the MIT HIP headers. ROCr and the rest of ROCm are not.
- **Good:** smallest runtime; reuses tuned kernels; one stage at a time.
- **Bad:** a per-op round trip with the CPU costs ~60-100 dispatches per token.

**R3: tinygrad on Akuma** (Python runs here), with a device backend over K2. tinygrad generates its own RDNA3 code.
- The LFM3 architecture would have to be written in tinygrad.
- Its kernels are not llama.cpp's, so comparing against the Linux row would be comparing two programs.
- Useful as a bring-up oracle: run its AM driver's logic against our device files. Not as the product.

**Recommendation: R2.** Then R1 if Akuma wants Vulkan for other reasons.

**R2 as a HIP runtime shim (2026-12-26).** R2 is done as a thin `libamdhip64` over our driver rather than as a new
ggml backend. llama.cpp's own `ggml-hip` then builds unchanged: every kernel, its launch choices, flash
attention and `SSM_CONV`.

- **The HIP surface it needs.** The prebuilt gfx1153 `libggml-hip.so` (AMD-Ecosystem, MIT) imports 51 HIP runtime
  functions and 11 hipBLAS ones.
  - About 30 of the runtime functions matter: device queries, malloc/free, memcpy/memset (a CPU copy and a fence
    on unified memory), streams, events, fat-binary registration and `hipLaunchKernel`.
  - Graph capture (6) is switched off with `GGML_HIP_GRAPHS=OFF`, and peer access (3) has nothing to do with one
    GPU.
  - hipBLAS serves only float matmuls; LFM3's quantized matmuls never call it.
- **The toolchain.** Device code is built by the gfx1153 ROCm SDK tarball (TheRock `therock-dist-linux-gfx1153-10.2.0`,
  AMD clang 24). It runs from a directory and needs no install.
  - A HIP object carries a `.hip_fatbin` section: a `__CLANG_OFFLOAD_BUNDLE__` with the gfx1153 code object.
  - That code object's `amdhsa.kernels` metadata note lists the kernel arguments, followed by hidden ones (block
    counts, group sizes, remainders, ...) that the launcher fills in.
- **What the driver adds:**
  - Parsing the offload bundle and the metadata note (host-tested in `akuma-amdgpu`).
  - Filling in the hidden arguments.
  - Memory from GPU page tables over pinned process RAM, because the 1 GB model does not fit the 512 MiB carveout.
  - Streams on the PM4 queue, with events as `RELEASE_MEM` fences.

## Phases

Each phase ends on a number or a visible result.

0. **Measure under Pop, no code.**
   - Dump `ip_discovery`, `amdgpu_firmware_info`, the carveout size, and the GC/MM hub and CP registers after amdgpu
     init, as an observed reference state.
   - Run the Vulkan build with matmul-only offload (`-ot` / partial `-ngl`) to estimate what R2's first stage
     (mat-vec only) would give.
1. **The device file and DMA pinning** (K2 kernel half). Read the GPU's ID and `GRBM_STATUS` from userspace.
2. **The PSP ring up.**
   - TOC loaded and TMR set; `LOAD_IP_FW` for MEC/RLC/IMU, then RLC autoload completes (`RLC_RLCS_BOOTLOAD_STATUS`).
   - **The riskiest phase.** If the APU sequence differs from the dGPU one in tinygrad, phase 0's register dump is the
     reference.
3. **GPUVM and one MEC queue.** Pass/fail: a `WRITE_DATA` PM4 packet writes a constant to a CPU buffer, then a
   `RELEASE_MEM` fence lands.
4. **First dispatch.** Pass/fail: a clang-built `gfx1153` kernel adds two buffers and the CPU checks the result.
5. **llama.cpp's ggml-hip over a HIP shim** (R2, shim form above).
   - a. **Bundle and metadata.** Parse the offload bundle and the `amdhsa.kernels` note, and fill in the hidden
     arguments. Pass/fail: a HIP-built `vadd` runs under `gpu` with the CPU checking the result.
   - b. **GPU page tables for system RAM.** The 4-level GPUVM for VMID 1, and pinned pages from Akuma through
     `/dev/gpu0`. Pass/fail: `vadd` reads and writes malloc'd process memory.
   - c. **The shim.** About 30 HIP functions, built as `libamdhip64.so` for musl. Pass/fail: llama.cpp's
     `test-backend-ops` passes for LFM3's 16 ops.
   - d. **`llama-bench` on Akuma.** Compare against the CPU row (317 / 50.4) and Vulkan's (695 / 65.9).
6. **More ops, fewer round trips.** Capture a token's graph into one IB so a token is one submission.
   - **Targets:** decode ≥ 60 tok/s, prefill ≥ 600 tok/s.
7. **Into the kernel** (K1): the crate, the feature, `/dev/gpu0`, the `forbid`/`unsafe` budget. `powersaved` learns
   GPU load.

## Results

### Phase 0 (2026-12-26, Pop, Linux 7.3.9, observation only)

Read from amdgpu's sysfs and debugfs; raw files kept on the yoga7 in `/root/gpu-phase0`.

- **BARs** (`resource`): BAR0 VRAM `0x4800000000`, 512 MiB; BAR2 doorbells `0xb0000000`, 2 MiB; BAR5 registers
  `0xb0400000`, 512 KiB.
- **IP discovery** (`amdgpu_discovery`, 10 KiB) starts with `0x28211407` and is the same table as the top 64 KiB of
  VRAM; it has an `IPDS` header at 0x3c. The driver can locate every block's registers from it without Linux's tables.
- **Firmware loaded by Linux:** MEC 0x24, ME 0x21, PFP 0x35, RLC/RLCP 0x1154050a, IMU 0x0b342600, SDMA0 0x0b, MES 0x96,
  MES_KIQ 0x75, TOC 0x0b, SMU 101.61.0, DMCUB 0x09005a00, VCN 0x09118037. **SOS is 0**: there is no PSP SOS stage to
  load; the platform firmware starts the PSP, as expected.
- **Linux runs MES.** This driver will not (phase 3 programs an MEC HQD directly).
- **Clocks:** sclk 600 / 678 / 2900 MHz; mclk 400 / 800 / 1000 MHz; fclk 400..2000 MHz in 8 steps.
- `mem_info_vram_total` 512 MiB, all of it CPU-visible; GTT 7.47 GiB.

### Phase 1 (2026-12-26, Akuma, kernel 443c11d5, `gpuprobe`)

`/dev/gpu0` offered at boot. Every `gpuprobe` check passed on the hardware:

- INFO: `1002:1902` rev `c0`, `vram_mc_base 0x8000000000`; the BARs match Linux's `resource` exactly.
- Reserved ranges: the fbcon framebuffer `[0x4800000000, 0x48008ca000)` and the SMU pages `[0x4800a00000, 0x4800a02000)`.
- BAR5 mapped: SMU `C2PMSG_90` reads 1.
- The top 64 KiB of VRAM, mapped write-combining: `28211407 00000001 057870c9 6637003c ...`, byte-for-byte the head of
  Linux's `amdgpu_discovery`.
- Refusals: framebuffer EPERM, `MAP_PRIVATE` EINVAL, `PROT_EXEC` EACCES, second owner EBUSY.

Open: `/dev/gpu0` opens but `ls /dev/gpu0` does not list it (it is a control path, like the other host-root nodes).

## Open questions

- Does the APU need IMU firmware loaded by the driver, or does the PSP's RLC autoload cover it? tinygrad loads
  `gc_*_imu.bin` for gfx11 dGPUs.
- Where does the TMR go: the carveout or system memory? How large is the carveout on this BIOS, and can it grow?
- GFXOFF already works with no graphics driver. Does a live HQD survive the GFX block powering off, or must GFXOFF stay
  disallowed while the device is open?
- How do the GPU's and the CPU's bandwidth combine during prefill, when both are busy?
- Does Akuma's DCN programming conflict with RLC/GFX init? It should not: DCN and GC are separate blocks. But the
  stutter and watermark work showed that the fabric couples them.

## Sources

- tinygrad AM driver: https://docs.tinygrad.org/developer/am/ and `tinygrad/runtime/support/am/` (MIT).
- IP versions: https://www.phoronix.com/news/AMDGPU-Linux-6.15 and the kernel's AMD hardware list,
  https://www.kernel.org/doc/html/latest/gpu/amdgpu/amd-hardware-list-info.html (documentation, not source).
- Firmware names: `linux-firmware` `amdgpu/` (as installed on the workstation).
- Baseline numbers: gym `evidence/lfm3/gpu/llama-bench-b13710.md`.
- Related: `docs/archive/POWER_EXPERIMENT_YOGA7.md` (SMU, GFXOFF, FCLK), `docs/reference/subsystems/power.md`,
  `crates/akuma-amdgpu/`.
