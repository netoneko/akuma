# Third-party notices

Akuma is BSD-2-Clause (see `LICENSE`). This file reproduces the notices that
code derived from, or built into, Akuma requires. Files that are not listed
here are original. Fonts and the `akuma-fbcon` dependencies have their own file:
`crates/akuma-fbcon/THIRD_PARTY_LICENSES.md`.

## Derived from other projects

| Where | Derived from | Licence | Notice |
|---|---|---|---|
| `crates/akuma-seccomp/src/bpf.rs` | NetBSD `sys/net/bpf.h` | BSD-3-Clause | Below |
| `crates/akuma-mt7925`, `crates/akuma-ieee80211`, `crates/akuma-drivers-amd64/src/mt7925*` | FreeBSD `sys/contrib/dev/mediatek/mt76/` | BSD-3-Clause-Clear | Below and in `crates/akuma-mt7925/src/lib.rs` |
| `crates/akuma-rtw89` | Linux `drivers/net/wireless/realtek/rtw89/` (v6.17) | GPL-2.0 OR BSD-3-Clause, used as BSD-3-Clause | In `crates/akuma-rtw89/src/lib.rs` |
| `crates/akuma-bt-mtk` | Linux `drivers/bluetooth/btmtk.{c,h}` (v6.18) — only those two files, which carry an ISC SPDX line | ISC | `crates/akuma-bt-mtk/PROVENANCE.md` |
| `userspace/bt/src/headset.rs` (pairing/streaming policy: grace period, PnP record, page and supervision timeouts, SBC frame packing) | bt-classic-rs's ESP32 A2DP-source example | MIT OR Apache-2.0 | Crate docs |
| `userspace/rumpkernel/rumpuser/src/fiber.rs` | NetBSD `lib/librumpuser/rumpfiber.c`, itself partly from Xen MiniOS `sched.c` | BSD-2-Clause, and MIT (Xen MiniOS) | Below |
| `userspace/rumpkernel/rumpuser/virtif_user_instr.c` | NetBSD `sys/rump/net/lib/libvirtif/virtif_user.c` (instrumentation added) | BSD-2-Clause | Below |
| `userspace/rumpkernel/rumpuser/sp_serve_fd.c` | NetBSD `lib/librumpuser/rumpuser_sp.c` (`#include`d unmodified; the serve loop is reduced from `spserver`) | BSD-2-Clause | Below |
| `overlays/{ryzen,devbox}/rootfs/etc/profile` | The **Tokyo Night** colour palette: values from `folke/tokyonight.nvim` (Folke Lemaitre), a port of the `tokyo-night-vscode-theme` (Enkia) | Apache-2.0 (tokyonight.nvim); MIT (Tokyo Night VS Code theme) | Below, and `third_party/tokyo-night/` |

The NetBSD rump kernel sources themselves are the `userspace/rumpkernel/src-netbsd`
submodule and keep their own per-file notices.

### SSH protocol specifications

The SSH client follows the SSH transport and rekey specifications
[RFC 4253](https://www.rfc-editor.org/rfc/rfc4253),
[RFC 4344](https://www.rfc-editor.org/rfc/rfc4344) and
[RFC 8731](https://www.rfc-editor.org/rfc/rfc8731). The strict-KEX extension
names and sequence-number rules are specified in
[OpenSSH PROTOCOL](https://github.com/openssh/openssh-portable/blob/V_9_6_P1/PROTOCOL).
The loopback suite runs OpenSSH as an interoperability peer.

### MediaTek mt76 (MT7925)

The MT7925 port uses the BSD-3-Clause-Clear files in FreeBSD's copy of
`sys/contrib/dev/mediatek/mt76/`. The copyright notice, redistribution
conditions and disclaimer are in [akuma-mt7925](crates/akuma-mt7925/src/lib.rs).
The HT20 and Block Ack work uses the following parts.

| Files within mt76 | Facts used |
|---|---|
| `mac80211.c`, `mt7925/init.c` | HT stream masks, short GI, TX MCS definition, 64 KiB A-MPDU support and MPDU density choices |
| `mt76_connac_mcu.c`, `mt76_connac_mcu.h` | PHY mode and PHY type bitmaps, NIC capability and STA record tags, HT, PHY and RA layouts, BA direction codes |
| `mt7925/mcu.c`, `mt7925/mcu.h` | PHY capability NSS, BSS mode and 20 MHz RLM stream counts, STA TLV order, HT capabilities, A-MPDU factor and density, rate mask, UNI BA record layout, TID enable bitmap, SSN and window |
| `mt7925/mac.c`, `mt76_connac3_mac.h` | QoS aggregation trigger, ADDBA management TID, fixed-rate and host-status BA exclusion, TX status framing, format, PID, WCID and sequence fields, RX aggregate indication and QoS reorder eligibility, RXD DW1 cipher-mismatch flags withholding "decrypted" rather than dropping, the RXD DW3 FCS-error and DW1 band-index bits |
| `mt7925/main.c`, `tx.c` | Host TX start and operational phases, BA stop and RX start, tracking the next QoS sequence |
| `agg-rx.c` | Host receive window, pre-start, No Ack and duplicate handling, BAR and timeout release, priority timeouts and teardown |

The management frame formats follow IEEE 802.11. Akuma uses fixed receive
slots and samples the hardware TX sequence before requesting Block Ack.

### Tokyo Night colour palette (Folke Lemaitre; Enkia)

The shell theme in `overlays/ryzen/rootfs/etc/profile` and
`overlays/devbox/rootfs/etc/profile` uses the colour values of the **Tokyo Night**
palette, "night" variant, as given by
[tokyonight.nvim](https://github.com/folke/tokyonight.nvim)
(`lua/tokyonight/colors/night.lua`, over `storm.lua`; checked against commit
`cdc07ac78467a233fd62c493de29a17e0cf2b2b6`).

tokyonight.nvim is Copyright its authors (Folke Lemaitre, `folke`, and contributors),
licensed under the **Apache License, Version 2.0**; the full text is in
`third_party/tokyo-night/LICENSE-tokyonight.nvim`, and the licence may also be
obtained at <http://www.apache.org/licenses/LICENSE-2.0>. Upstream names no copyright
holder in its `LICENSE` and ships no `NOTICE` file.

tokyonight.nvim is a port of the **Tokyo Night** theme for Visual Studio Code by
Enkia, <https://github.com/tokyo-night/tokyo-night-vscode-theme>:

```text
The MIT License (MIT)

Copyright (c) 2018-present Enkia

Permission is hereby granted, free of charge, to any person obtaining
a copy of this software and associated documentation files (the
"Software"), to deal in the Software without restriction, including
without limitation the rights to use, copy, modify, merge, publish,
distribute, sublicense, and/or sell copies of the Software, and to
permit persons to whom the Software is furnished to do so, subject to
the following conditions:

The above copyright notice and this permission notice shall be
included in all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND,
EXPRESS OR IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF
MERCHANTABILITY, FITNESS FOR A PARTICULAR PURPOSE AND
NONINFRINGEMENT. IN NO EVENT SHALL THE AUTHORS OR COPYRIGHT HOLDERS BE
LIABLE FOR ANY CLAIM, DAMAGES OR OTHER LIABILITY, WHETHER IN AN ACTION
OF CONTRACT, TORT OR OTHERWISE, ARISING FROM, OUT OF OR IN CONNECTION
WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE SOFTWARE.
```

What was taken: fourteen colour values, copied unchanged into `export TN_*` lines
(the other palette entries are unused). What was not: the `TN_*` names, the xterm-256
approximations, the `LS_COLORS` / `GREP_COLORS` mappings and the prompt are written
for Akuma; `TN_BLACK` (`#15161e`) is not defined in upstream's `night.lua` or
`storm.lua`. No upstream file is included or modified (Apache-2.0 section 4(b)).
Details: `third_party/tokyo-night/README.md`.

### NetBSD `rumpfiber.c` (Antti Kantee, Justin Cormack)

```text
Copyright (c) 2007-2013 Antti Kantee.  All Rights Reserved.
Copyright (c) 2014 Justin Cormack.  All Rights Reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions
are met:
1. Redistributions of source code must retain the above copyright
   notice, this list of conditions and the following disclaimer.
2. Redistributions in binary form must reproduce the above copyright
   notice, this list of conditions and the following disclaimer in the
   documentation and/or other materials provided with the distribution.

THIS SOFTWARE IS PROVIDED BY THE AUTHOR ``AS IS'' AND ANY EXPRESS
OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED
WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE AUTHOR OR CONTRIBUTORS BE LIABLE
FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION)
HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT
LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY
OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF
SUCH DAMAGE.
```

### NetBSD `virtif_user.c` (Antti Kantee)

```text
Copyright (c) 2013 Antti Kantee.  All Rights Reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions
are met:
1. Redistributions of source code must retain the above copyright
   notice, this list of conditions and the following disclaimer.
2. Redistributions in binary form must reproduce the above copyright
   notice, this list of conditions and the following disclaimer in the
   documentation and/or other materials provided with the distribution.

THIS SOFTWARE IS PROVIDED BY THE AUTHOR ``AS IS'' AND ANY EXPRESS
OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED
WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE AUTHOR OR CONTRIBUTORS BE LIABLE
FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION)
HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT
LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY
OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF
SUCH DAMAGE.
```

### NetBSD `rumpuser_sp.c` (Antti Kantee)

```text
Copyright (c) 2010, 2011 Antti Kantee.  All Rights Reserved.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions
are met:
1. Redistributions of source code must retain the above copyright
   notice, this list of conditions and the following disclaimer.
2. Redistributions in binary form must reproduce the above copyright
   notice, this list of conditions and the following disclaimer in the
   documentation and/or other materials provided with the distribution.

THIS SOFTWARE IS PROVIDED BY THE AUTHOR ``AS IS'' AND ANY EXPRESS
OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE IMPLIED
WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE ARE
DISCLAIMED. IN NO EVENT SHALL THE AUTHOR OR CONTRIBUTORS BE LIABLE
FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS OR
SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION)
HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT
LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY
OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF
SUCH DAMAGE.
```

### Xen MiniOS `sched.c` (via `rumpfiber.c`)

```text
(C) 2005 - Grzegorz Milos - Intel Research Cambridge

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to
deal in the Software without restriction, including without limitation the
rights to use, copy, modify, merge, publish, distribute, sublicense, and/or
sell copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in
all copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING
FROM, OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER
DEALINGS IN THE SOFTWARE.
```

### NetBSD `sys/net/bpf.h` (University of California Regents)

The classic BPF encodings and instruction layout in `akuma-seccomp` come from
NetBSD CVS revision 1.82, Git commit `57b869a1b1e93e77e35bfee34f52e94075019aac`.
Include this notice in materials accompanying binary distributions of Akuma.

```text
Copyright (c) 1990, 1991, 1993
        The Regents of the University of California.  All rights reserved.

This code is derived from the Stanford/CMU enet packet filter,
(net/enet.c) distributed as part of 4.3BSD, and code contributed
to Berkeley by Steven McCanne and Van Jacobson both of Lawrence
Berkeley Laboratory.

Redistribution and use in source and binary forms, with or without
modification, are permitted provided that the following conditions
are met:
1. Redistributions of source code must retain the above copyright
   notice, this list of conditions and the following disclaimer.
2. Redistributions in binary form must reproduce the above copyright
   notice, this list of conditions and the following disclaimer in the
   documentation and/or other materials provided with the distribution.
3. Neither the name of the University nor the names of its contributors
   may be used to endorse or promote products derived from this software
   without specific prior written permission.

THIS SOFTWARE IS PROVIDED BY THE REGENTS AND CONTRIBUTORS ``AS IS'' AND
ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
ARE DISCLAIMED.  IN NO EVENT SHALL THE REGENTS OR CONTRIBUTORS BE LIABLE
FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR CONSEQUENTIAL
DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF SUBSTITUTE GOODS
OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS INTERRUPTION)
HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN CONTRACT, STRICT
LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE) ARISING IN ANY WAY
OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE POSSIBILITY OF
SUCH DAMAGE.
```

## Written from observation, not copied

The Realtek RTL8169 driver (`crates/akuma-net-rtl8169`), xHCI, EHCI, NVMe, HDA
and EC code were written against hardware and public specifications; no driver
source was copied. Where another project's source told us a fact, it is credited
here:

| Where | The fact | From | Licence |
|---|---|---|---|
| `crates/akuma-oss/src/lib.rs` (mixer/PLAYVOL constants) | VOLUME/PCM control indices, support masks, and GET/SETPLAYVOL request number 24 | FreeBSD `sys/sys/soundcard.h` (supplied as `freebsd-soundcard.h`), Hannu Savolainen / 4Front Technologies, Luigi Rizzo | BSD-2-Clause |
| `crates/akuma-oss/src/capture.rs` | `SNDCTL_DSP_GETISPACE`/`GETIPTR`/`SETDUPLEX` request numbers, `PCM_ENABLE_INPUT`, `DSP_CAP_INPUT`/`DSP_CAP_DUPLEX` | FreeBSD `sys/sys/soundcard.h`, Hannu Savolainen / 4Front Technologies, Luigi Rizzo | BSD-2-Clause |
| `crates/akuma-virtqueue/src/snd.rs` | virtio-snd request/status codes, format and rate indices and struct sizes, cross-checked against the specification | `virtio-drivers` 0.13 `src/device/sound.rs` (the rcore-os developers) | MIT / Apache-2.0 |
| `crates/akuma-hda/src/controller.rs` (`AMD_SNOOP_REG`, `amd_snoop`) | AMD HD Audio controllers enable PCIe snoop through config byte `0x42`: mask `0xf8`, enable `0x02` | FreeBSD `sys/dev/sound/pci/hda/hdac.c` (`hdac_pcie_snoop[]`), by Stephane E. Potvin, Ariff Abdullah and Alexander Motin | BSD-2-Clause |
| `crates/akuma-cppc-amd64` (`Caps::window`, the CPPC field names) | `CPPC_CAPABILITY_1`/`CPPC_REQUEST` field layout, CPUID `8000_0008h` EBX bit 27, the full-range fallback for unsorted capabilities | FreeBSD `sys/x86/cpufreq/hwpstate_amd.c` (Nate Lawson and others, ShengYi Hung, The FreeBSD Foundation) and `sys/x86/include/specialreg.h` | BSD-2-Clause / BSD-3-Clause |
| `crates/akuma-amdgpu` (`smu14`, `Mailbox`) | SMU 14.0.0 message numbers (`AllowGfxOff` 0x19 and others), MP1 `C2PMSG_66/82/90` mailbox offsets, the send/poll protocol and response codes | OpenBSD's amdgpu import: `sys/dev/pci/drm/amd/pm/swsmu/inc/pmfw_if/smu_v14_0_0_ppsmc.h`, `pm/swsmu/smu14/smu_v14_0_0_ppt.c`, `pm/swsmu/smu_cmn.c`, Copyright Advanced Micro Devices, Inc. | MIT |
| `crates/akuma-amdgpu` (`dcn36`, `metrics`, display mailbox) | DCN 3.6 register names, segment offsets and field masks (`DCHUBBUB_*`, `HUBP*`, `HUBPREQ*`, `HUBPRET*`, `DOMAIN*_PG_*`); `SmuMetrics_t` and `Watermarks_t` layouts; display mailbox registers and messages (`SetHardMinDcfclkByFreq`, `TransferTableDram2Smu`, …); how the watermark-ranges table is filled; the HUBP blank sequence | OpenBSD's amdgpu import: `sys/dev/pci/drm/amd/include/asic_reg/dcn/dcn_3_6_0_offset.h`, `dcn_3_6_0_sh_mask.h`, `pm/swsmu/inc/pmfw_if/smu14_driver_if_v14_0_0.h`, `display/dc/clk_mgr/dcn35/dcn35_smu.c`, `dcn35_clk_mgr.c`, `display/dc/pg/dcn35/dcn35_pg_cntl.c`, `display/dc/hubbub/dcn35/dcn35_hubbub.c`, `display/dc/hubp/dcn20/dcn20_hubp.c`, Copyright Advanced Micro Devices, Inc. | MIT |
| `crates/akuma-amdgpu` (`dcn36::WM_SET_A`, `SCANOUT`, `LINUX_SAT_LEVEL`) | register values that reproduce Linux's display state | read off the yoga7's hardware while Pop!_OS's amdgpu drove the panel (`amdgpu_regs` debugfs, `overlays/yoga7/dcn-survey.py`); no source code, Linux or otherwise | — (observed) |
| `crates/akuma-amdgpu` (`discovery`, `psp`, `ucode`, `gc11`) and `userspace/gpu` | IP discovery table layouts and signatures; PSP 14 mailbox registers, ring create/destroy and write-pointer protocol, command ids, `psp_gfx_cmd_resp`/`psp_gfx_rb_frame`/`psp_gfx_resp` layouts, `LOAD_TOC`/`SETUP_TMR`/`LOAD_IP_FW`/`AUTOLOAD_RLC` sequence and the 14.0.5 specifics (TOC, no SOS, driver-allocated TMR); firmware header layouts, how each file is cut into pieces, their PSP type numbers and load order; GC 11.5 status registers and the RLC autoload-complete test; that HDP flushes are no-ops on x86 APUs | OpenBSD's amdgpu import: `sys/dev/pci/drm/amd/include/discovery.h`, `amdgpu/amdgpu_psp.c`, `amdgpu_psp.h`, `psp_v14_0.c`, `psp_gfx_if.h`, `amdgpu_ucode.c`, `amdgpu_ucode.h`, `amdgpu_rlc.c`, `gfx_v11_0.c`, `amdgpu_discovery.c`, `amdgpu_device.c`, `amdgpu_gmc.c`, `nbio_v7_11.c`, `include/asic_reg/gc/gc_11_5_0_offset.h`, `gc_11_0_0_sh_mask.h`, Copyright Advanced Micro Devices, Inc. | MIT |
| `crates/akuma-amdgpu` (`psp`, `gc11`) and `userspace/gpu` | MP0/MMHUB/GC register offsets used to locate the PSP mailbox and VRAM (`mp_14_0_2`, `mmhub_3_3_0`, `gc_11_5_0` tables); the userspace bring-up order this driver follows | tinygrad `tinygrad/runtime/support/am/` and `runtime/autogen/am/` (the tiny corp) | MIT |
| `crates/akuma-amdgpu` (`gart`) and `userspace/gpu` | GPUVM PTE bits (`AMDGPU_PTE_*`, the GFX10/11 memory-type field), memory types, context-0 page-table, FB-location, system-aperture, L2 and invalidation-engine registers and fields; a flat GART over snooped, uncached system pages and the invalidate-and-wait sequence | `amdgpu/amdgpu_vm.h`, `include/soc21_enum.h`, `include/asic_reg/gc/gc_11_5_0_offset.h`, `gc_11_5_0_sh_mask.h` (OpenBSD's amdgpu import and tinygrad's copies), Copyright Advanced Micro Devices, Inc.; tinygrad `tinygrad/runtime/support/am/ip.py` (the tiny corp) | MIT |
| `crates/akuma-amdgpu` (`hsameta`, `msgpack`, `testdata/vadd.bundle`) | the clang offload-bundle layout and HIP target ids; the `NT_AMDGPU_METADATA` note and its code object v5 keys and argument kinds, hidden ones included; the MessagePack encoding; the test kernel is compiled by AMD's ROCm SDK (TheRock 10.2.0) from our own source | LLVM `clang/docs/ClangOffloadBundler.rst` and `llvm/docs/AMDGPUUsage.rst` (Apache-2.0 WITH LLVM-exception); the MessagePack specification (msgpack.org) | Apache-2.0 WITH LLVM-exception; spec |
| `crates/akuma-amdgpu` (docs) | host bridge `1022:1122` is Krackan Point | FreeBSD `sys/dev/amdsmu/amdsmu_reg.h` (The FreeBSD Foundation) | BSD-2-Clause |

The record of what was read, when and by whom: `docs/archive/SOUND_SOURCE_PROVENANCE.md`. `crates/akuma-ieee80211` and `crates/akuma-wpa` implement the
standards and are tested against RFC/FIPS vectors and frames captured from Linux.

## Rust dependencies compiled into Akuma binaries

Notices for these are in each crate's published source (licence files) and
should be reproduced if binaries are redistributed.

- BSD-3-Clause: `curve25519-dalek`, `ed25519-dalek`, `x25519-dalek`, `subtle`, `sha1_smol`
- MPL-2.0 (unmodified): `fdt`
- `arm_pl031`: offered as GPL-3.0-or-later OR Apache-2.0 OR MulanPSL-2.0; used under Apache-2.0
- 0BSD: `smoltcp`, `managed`
- MIT: `talc`, `virtio-drivers`, `libm`, `generic-array`
- Apache-2.0: `embedded-tls` (fork, pinned in `userspace/Cargo.toml`; modified
  from upstream), `picojson`, `ab_glyph`, `ab_glyph_rasterizer`, `owned_ttf_parser`
- MIT OR Apache-2.0: `bt-core`, `bt-classic-core`, `bt-classic-a2dp`, `bt-classic-sbc` (bt-classic-rs,
  in `userspace/bt` only; to be replaced, `docs/archive/AKUMA_BLUETOOTH.md` § Open)
- All other dependencies are MIT, Apache-2.0, or dual-licensed with them.

Firmware is never in this repository or its images: the MT7925 Bluetooth firmware is copied on the machine
from its own linux-firmware package, whose `LICENCE.mediatek` permits use with MediaTek devices.

Regenerate the list with `cargo metadata` in the repository root and in
`userspace/`.

## Fetched at build time, not in this repository

busybox, `apk-tools-static` (both GPL-2.0), `tcc` (LGPL-2.1), musl (MIT), CA certificates
(MPL-2.0) and other Alpine packages are downloaded by `scripts/populate_disk.sh`,
`amd64/mkdisk.sh` and `overlays/devbox/bootstrap.sh`. They keep their own licences.
