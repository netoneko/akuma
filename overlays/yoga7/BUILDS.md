# What is on the yoga, built from what, with what, where

Every binary placed on the yoga7 (192.168.1.183) by hand, outside the rootfs image `build.sh`
makes. One row per artifact: where it lives, its md5 (check with `md5sum` before trusting it),
its source, the toolchain, and the machine that built it. **Add or update the row in the same
change that ships the file**, and mark a row superseded rather than deleting it.

Machines: **ryzen** = the workstation (Pop!_OS x86_64); **akuma** = the yoga's own Akuma (Alpine
latest-stable userland, `apk`), building natively; **pop** = the yoga's Pop!_OS.

Why it is a mess: three compilers produce GPU code (TheRock's AMD clang 24, Alpine clang 23,
the TheRock bitcode), two libcs exist (musl on Akuma, glibc on Pop), and host code comes from
both ryzen (Rust, cross) and the yoga (C/C++, native). A HIP object's device bitcode must come
from a clang no newer than the one that links it.

## Kernel

| On the yoga | md5 | Source | Toolchain | Built on |
|---|---|---|---|---|
| ESP `EFI/akuma/akuma-amd64` | `035693d7bfed3e260db3764181ec849a` | akuma `page-cache-reclaim` dd3bdc17 (file-cache pages come back under pressure) | `--features no-tests,yoga7` | ryzen, 2026-12-31 |
| ESP `EFI/akuma/akuma-amd64.3d1bf630` (the kernel before) | `7cfd8234fbcc698fd7033c839e77094a` | akuma `box-gpu` 3d1bf630 (interrupts off before a new process enters user mode) | rustc 1.100.0-nightly (420ed2a0c 2026-09-18), `--release --features no-tests,yoga7` (31.1 MB, mt7925 present) | ryzen, 2026-12-29 18:28 |
| ~~the same~~, kept as Pop `/root/akuma-amd64.8774c20a` | `f0fd1879f8bdce7e44a81e438052ac99` | akuma `stack-guard` 8774c20a (8650e626 + guard pages, `#DF`/`#MC` stacks, `CR4.MCE`) | rustc 1.100.0-nightly (420ed2a0c 2026-09-18), `--release --features no-tests,yoga7` (31.1 MB, mt7925 present) | ryzen, 2026-12-29 |
| ~~the same~~, kept as Pop `/root/akuma-amd64.8650e626` | `f82f6c97cba3a385462be2ad3042fbd1` | akuma `box-gpu` 8650e626 | same | ryzen, 2026-12-28 |
| Pop `/root/esp-moved/akuma-amd64.avx512` | (moved off the full ESP 2026-12-29) | an older kernel, 2026-12-24 | | |
| ~~the same~~ | `e60e4ca06e139e4bd6b05df8d5c77cd6` | akuma `amdgpu-user` 926bbb6d | rustc 1.100.0-nightly (420ed2a0c 2026-09-18), `--release --features no-tests,yoga7` (30.9 MB, mt7925 present) | ryzen, 2026-12-26 |

## GPU userspace (Akuma)

| On the yoga | md5 | Source | Toolchain | Built on |
|---|---|---|---|---|
| ~~`/bin/gpu`~~, now `/opt/hip/variants/gpu-2ef3a10a` | `2ef3a10a920be58eb4ac9dead9481568` | akuma `amdgpu-user`, the commit that adds `AMDGPU_DRIVER_REVIEW_FIXES.md` (forced queue reset, recovery sequence); the one before is `/opt/hip/variants/pre-review/gpu` | as the row below | ryzen, 2026-12-28 |
| ~~`/bin/gpu`~~ | `c048000a04a57d168d8ab8513c519250` | akuma ebcde68d (typed GPU addresses); the one before is `/opt/hip/variants/pre-merge/gpu` | `cargo build --release -p gpu --target x86_64-unknown-none` | ryzen, 2026-12-28 |
| ~~`/bin/gpu`~~ | `ef0ebf46f8f10bab126b69c83ebcafb8` | akuma `amdgpu-user`, the commit that adds `AMDGPU_GART_INVALIDATE_RANGE.md` (invalidation range, `mtype=mix` default, `gpu reg`) | same toolchain as the rows below | ryzen, 2026-12-27 |
| ~~`/bin/gpu`~~ | `fcd4e5a8275336c4cb40b2e687a9250c` | akuma `amdgpu-user`, the `gpu gart mtype=` commit after 834047c8 | same toolchain as the row below | ryzen, 2026-12-26 |
| ~~`/bin/gpu`~~ | `9d24fdf66ae08cc418321495a514deb5` | akuma `amdgpu-user`, the scratch + `SH_MEM_BASES` commit after 3c94e874 | rustc nightly above, `x86_64-unknown-none` (libakuma, static) | ryzen, 2026-12-26 |
| ~~`/bin/gpu`~~ | `7385f84f4db6b5a7cd0449b192178afb` | superseded: d45acacf (`frag=`/`bigk=`) | | ryzen |
| ~~`/bin/gpu`~~ | `c8559df49104a7612c0f6c101aba4c88` | superseded: 9a5aa60e (HDP read-back) | | ryzen |
| ~~`/bin/gpu`~~ | `b5f5931886d019915f6fd9a8b4ab00a0` | superseded: between ccc1f639 and 436d2453 | | ryzen |
| `/opt/hip/variants/batch/libamdhip64.so` | `bbd0ee29a5a98a1f49d9b2a5207b07bb` | akuma `amdgpu-user`, batched doorbells and no per-launch allocations; never actually loaded by a test (no soname) | same toolchain as the rows below | ryzen, 2026-12-26 |
| `/opt/hip/lib/libamdhip64.so` | `5fb902dd503f7e8cc523eceeed160c3e` | akuma `amdgpu-user`, the driver review commit (launch stack per thread, faults cleared, one-store write pointer); the one before is `variants/pre-review/` | as the row below | ryzen, 2026-12-28 |
| ~~`/opt/hip/lib/libamdhip64.so`~~ | `45a9868ef5256509c839af7ca45af64c` | akuma ebcde68d (typed GPU addresses); the one before is `variants/pre-merge/` | `x86_64-unknown-linux-musl`, `-C target-feature=-crt-static`, musl-gcc | ryzen, 2026-12-28 |
| ~~`/opt/hip/lib/libamdhip64.so`~~ | `b9945410e7e5ca428d33eb44a6f74dd8` | akuma `amdgpu-user`, the commit that adds `REPORT-astra.md` (built before a lint-only edit): invalidation kept after a refused launch, `drain` checks for a timeout | same toolchain as the rows below | ryzen, 2026-12-27 |
| ~~`/opt/hip/lib/libamdhip64.so`~~, `variants/park/`, `variants/before-audit/` | `5c2cec872084c52f7dd4f8b59e4d071d` | akuma `amdgpu-user`: drains the queue at start, parks on the fence (`AKUMA_HIP_WAIT`), soname; the one before is `variants/mode4/` | same toolchain as the rows below | ryzen, 2026-12-27 |
| ~~`/opt/hip/lib/libamdhip64.so`~~ | `8219b26cbf25d6e7535bfa0ba866bd00` | akuma `amdgpu-user`, async launch mode 4 (default; `AKUMA_HIP_LAUNCH=3` for the synchronous path); the previous build is kept as `/root/libamdhip64.so.mode3-30aaf030` | same toolchain as the row below | ryzen, 2026-12-26 |
| ~~`/opt/hip/lib/libamdhip64.so` | `30aaf03089be34f0c8f08d6bdf75c875` | akuma `amdgpu-user`, the `mtype`/GL2_INV/`AKUMA_HIP_STATS` commit after 834047c8 | same toolchain as the row below | ryzen, 2026-12-26~~ |
| ~~`/opt/hip/lib/libamdhip64.so`~~ | `7aa881282cb62eb5ae2a1d75eedef09e` | akuma `amdgpu-user`, the kernel-cache commit after d17d67c3 | rustc nightly above, `x86_64-unknown-linux-musl` cdylib, as below | ryzen, 2026-12-26 |
| ~~`/opt/hip/lib/libamdhip64.so`~~ | `a19c1613e16a716d405767a49f2267e0` | superseded: d17d67c3 (scratch, `SH_MEM_BASES`) | | ryzen |
| ~~`/opt/hip/lib/libamdhip64.so`~~ | `2d9c09953a3410c1152d88252d97260c` | superseded: 3c94e874 (ggml-hip surface) | | ryzen |
| ~~`/opt/hip/lib/libamdhip64.so`~~ | `3b2343496968e6bfd44ce3fd465b3b26` | superseded: 9a5aa60e (mode 3 default) | | ryzen |
| ~~`/opt/hip/lib/libamdhip64.so`~~ | `8ad002b5b3a7899599472d61c0672ad3` | superseded: akuma `amdgpu-user` 926bbb6d, `userspace/hip` | rustc nightly above, `x86_64-unknown-linux-musl` cdylib, linker `x86_64-linux-musl-gcc` 11.2.1 (`~/.local/bin`), `-crt-static` off: needs `libc.so` + `libgcc_s.so.1` | ryzen, 2026-12-26 |
| `/opt/hip/include` | (tree) | TheRock gfx1153 SDK 10.2.0 (`therock-gfx1153-10.2.0.tar.gz`, sha256 `6bd9cc39…`), HIP 7.17.26434 headers (MIT) | — | unpacked on ryzen |
| `/opt/hip/amdgcn/bitcode/*.bc` | tar `e195f877557fc36e43cf73bdb5815e13`; `ocml.bc` `d1ef7057fda89941144a85aaea08f8ea`, `ockl.bc` `ce645e13ad1e25f3ce6b11ffbf2b602e` | ROCm/llvm-project `amd-staging` e09bb730 `amd/device-libs` (NCSA) | Alpine clang 23.1.6 in an Alpine 3.25.1 root under bwrap: `sh overlays/yoga7/hip-devlibs.sh DIR` | ryzen, 2026-12-26 |
| `/opt/hip/share/hip/version` | — | written by `hip-devlibs.sh` (7.17.26434, matching the headers) | — | ryzen |
| `/opt/hip/lib/llvm/amdgcn/bitcode` | — | **superseded**: TheRock's LLVM-24 bitcode; warns on every clang23 link. Use `--rocm-device-lib-path=/opt/hip/amdgcn/bitcode` | AMD clang 24.0.0git | TheRock |
| `/lib/gpu/vadd.co`, `/root/hip/vadd-therock.co` | `417f421ec1c4bf7f8d86c5e7f6e1bb90` | `vadd.hip` (scratch probe) | TheRock AMD clang 24.0.0git (bdc35841) | ryzen |
| `/root/hip/vadd-alpine.co` | `3de05ea084bf081e4a9bdeb6a1a66c03` | same `vadd.hip` | Alpine clang 23.1.6, `-nogpulib` | akuma |
| `/root/hip/gpubench` | `4eedc40fc0008f76895502021f77485f` | akuma `userspace/hip/tests/gpubench.hip` (with the `rows`/shared-vector reads) | Alpine clang 23.1.6, `-O3`, device libs from `/opt/hip/amdgcn/bitcode`, linked as below | akuma |
| `/root/hip/kqmv` | `8a8f70e3f0c68f6b3d931477274df465` | akuma `userspace/hip/tests/kqmv.hip` (Vulkan-style Q4_K/Q6_K mat-vec prototype) | as `gpubench` | akuma |
| `/root/hip/sol/matvec-bench` | `2f128ccb69472829546a8a33a3b527fb` | akuma `userspace/hip/tests/matvec/` (Q4_K/Q6_K/fused gate-up mat-vec, checked against a CPU reference) | as `gpubench`, `-std=c++17` | akuma |
| `/bin/ssh` (and `ssh-keygen`) | `5ff5686de599669ae55fa093236ca1d9` | akuma `ssh-client-stall`: never sends a command twice (`docs/archive/SSH_COMMAND_RUN_TWICE.md`); also `/usr/local/bin/ssh` in the box `albert`; the one before is `/bin/ssh.old` (`4af9b6dc8dad7ffa15973a3b499ab74a`) | rustc nightly, `x86_64-unknown-none` | ryzen, 2026-12-28 |
| `/bin/sshd` | `9db5a44b7c9c64c472e81aeb850915b7` | akuma `ssh-client-stall`: answers a client's keepalive while a command runs (`docs/archive/SSH_COMMAND_RUN_TWICE.md`); in place, runs from the next restart; the same binary has served the trashcan since 2026-12-28; the one before is `/bin/sshd.old` (`6039c7e8978b99e3285c628d5a566b00`) | rustc nightly, `x86_64-unknown-none` | ryzen, 2026-12-28 |
| `/bin/powersaved` | `715aca7eee655331ca7e83a9dcc17034` | akuma `amdgpu-user`, `userspace/powersaved`: the fabric ceiling follows GPU power | rustc nightly, `x86_64-unknown-none` | ryzen, 2026-12-26 |
| ~~kernel~~, replaced the same day | `ebff50844e5850df19cdee2626a6d39b` | akuma `tcp-rx-window` 4c62b4ef (buffer sizes as settings, full queues wait, resets on close) | `--features no-tests,yoga7` | ryzen, 2026-12-28 |
| ~~kernel~~, now `akuma-amd64.prev2` | `49fa701311b2252741bef6b679ccb32a` | the same branch, tree of e90d0723 | `--features no-tests,yoga7` | ryzen, 2026-12-28 |
| `/root/httpd` (not started at boot; `/bin/httpd` is the old one) | `74cd1d920d4ec5dd69bc6e7306f237a3` | akuma `tcp-rx-window` 4c62b4ef | rustc nightly, `x86_64-unknown-none` | ryzen, 2026-12-28 |
| `/root/tcpbench`, also in the image `benchnet` | `3ec753bacffe914b59d6bd9b0aa17b7e` | `userspace/probes/forktest/c_stress/tcpbench.c`, e90d0723 | `x86_64-linux-musl-gcc -static -O2` | ryzen, 2026-12-28 |
| ~~kernel~~, replaced the same day | `34593373922090717b1318365f3b1ed3` | akuma `tcp-rx-window` d4d27625 (paths through linked directories) | `--features no-tests,yoga7` | ryzen, 2026-12-28 |
| ~~kernel~~, now `akuma-amd64.prev2` | `03b8c7327e2cf01fa427598a702998b1` | akuma `tcp-rx-window` 3f0ec27d (128 KiB receive buffers, containers reaped); `akuma-amd64.prev` is a0fec8e3 below | `--features no-tests,yoga7` | ryzen, 2026-12-28 |
| `/bin/box` (the one before: `/bin/box.old`, `6ef31e951b1182aab2df757b03356b98`) | `c8370699d97b05369a13a71d00a35d3a` | akuma `tcp-rx-window` 97c0878a's tree (`box` as in main 6990b1a6) | `userspace/build.sh` through `amd64/mkdisk.sh` | ryzen, 2026-12-28 |
| `/root/.../gemma-4-E2B-it-Q4_K_M-hip.gguf` (3,012,980,832 B) | not taken | Gemma 4 E2B Q4_K_M with 71 float matrices converted to Q8_0 (the HIP build has no kernel for float) | own Python script | yoga, 2026-12-28 |
| ~~kernel `/boot/efi/EFI/akuma/akuma-amd64`~~, now `akuma-amd64.prev` | `a0fec8e3281018c28433d1908188ea7c` | akuma ebcde68d, merged to main as dc2f6392: the gate's own yoga7 build; the one before is `akuma-amd64.prev` | `--features no-tests,yoga7` | ryzen, 2026-12-28 |
| ~~kernel `/boot/efi/EFI/akuma/akuma-amd64`~~ | `2537fafff883b98f14529813e89daba4` | akuma `amdgpu-user` bc2bd300's tree (`accept` on a shut listener), `--features no-tests,yoga7`; the one before is `akuma-amd64.prev` | rustc nightly | ryzen, 2026-12-27 |
| `/root/hip/vaddtest` | `9aa774097be94b3ccd046d25ec3bf058` | akuma `userspace/hip/tests/vaddtest.hip` | Alpine clang 23.1.6, `-nogpulib`, linked `-L/opt/hip/lib -lamdhip64 -Wl,-rpath,/opt/hip/lib` | akuma |

Compile line on Akuma (device math needs the bitcode and the version file):

```sh
/usr/lib/llvm23/bin/clang++ -x hip --offload-arch=gfx1153 -O2 -I/opt/hip/include \
    --rocm-path=/opt/hip --rocm-device-lib-path=/opt/hip/amdgcn/bitcode -c x.hip
/usr/lib/llvm23/bin/clang++ x.o -o x -L/opt/hip/lib -lamdhip64 -Wl,-rpath,/opt/hip/lib
```

## Toolchains on Akuma (apk, Alpine latest-stable)

`clang23` 23.1.6, `lld23`, `llvm23`, `clang23-extra-tools` (`clang-offload-bundler`), `gcc` 15.2.0
(`build-base`). Installed 2026-12-26.

## llama.cpp

| On the yoga | md5 | Source | Toolchain | Built on |
|---|---|---|---|---|
| `/root/build-noomp/bin/llama-server` | `fda86ca1b8fd10636ff4e9089713aba7` | `/src/github.com/netoneko/llama.cpp` 05b3348 | Alpine gcc 15.2.0 (musl), Release, `BUILD_SHARED_LIBS=ON`, `GGML_NATIVE=ON`, `GGML_OPENMP=OFF` | akuma |
| `/root/build-noomp/bin/libggml-cpu.so` | `8a804d27d6eea4fbbb540f0bee1fd9cd` | same | same | akuma |
| `/opt/llama-hip/{libllama.so.1,libllama-common.so.1,libllama-server-impl.so}`, `variants/adapt/` | `8fb343b795a769cebf990d9ae5894a18`, `b6c77d966addbe035c3a4ded8d8e39e8` (`LLAMA_NGRAM_LOG`; before that `de0b5c6aa06e779a5f4ebdc1c093a538`, blended guesses, in `variants/blend/`, `5142ad45bf4d69f60e2a71e3bd4ebb0b` in `variants/prevguess/`, in `variants/adapt/` `b166474ab1c59796595539438f6bde3f`), `c711ee903c12479b277499e412097837` | llama.cpp fork `akuma-hip`: `LLAMA_NGRAM_ADAPT`, graph reuse for Ministral 3; the three before are `variants/before-adapt/` | Alpine root under bwrap, as the rows below | ryzen, 2026-12-27 |
| `/opt/llama-hip/variants/q2p/libllama-server-impl.so` (a variant only) | `51efcf4680693e1a8fff24163083c372` | llama.cpp fork `akuma-hip` a5c906e23 (up to 128 new tokens are read in one pass; `LLAMA_SERVER_TAIL_UNSPLIT=0` for the old split) | same toolchain as the rows below | ryzen, 2026-12-29 |
| `/opt/llama-hip/variants/q2p/libggml-hip.so.1` (a variant only) | `e1bd2a857ea1929b920dd6ef942fb801` | llama.cpp fork `akuma-hip` 8af832456 (Q2_0 batch kernel, weights rearranged in place: 9B prefill 147 -> 192 tok/s, 27B 43 -> 56 and decode 13.3) | same toolchain as the rows below | ryzen, 2026-12-29 |
| `/opt/llama-hip/variants/q2s/libggml-hip.so.1` (a variant only; `test-backend-ops` beside it) | `b2b772ba333b3db821c65be8b3ab4e5a` | llama.cpp fork `akuma-hip` 50b8d13f2 (own Q2_0 decode kernel: 9B 40.6 tok/s, 27B 11.2) | same toolchain as the rows below | ryzen, 2026-12-29 |
| `/opt/llama-hip/variants/q2f4/libggml-hip.so.1` (a variant only) | `71b8e773f66bcaf34a3d8dfa14f254f6` | llama.cpp fork `akuma-hip` 4654334ed (Q2_0 decode: Ternary-Bonsai 9B 17.8 -> 33.5 tok/s, 2.5-27B 5.8 -> 10.5). `q2rows`, `q2both`, `q2unpack`, `q2crumbs`, `q2w*`, `q2f8` are steps of the same work, superseded | same toolchain as the rows below | ryzen, 2026-12-29 |
| `/opt/llama-hip/variants/split/libggml-hip.so.1` (a variant only; `/opt/llama-hip` keeps `lane`) | `b355443fe42818a45b0619df2ed18f53` | llama.cpp fork `akuma-hip-f32-batch` 38c858da5 (F32 products over 8 columns on the GPU, for Ternary-Bonsai) | same toolchain as the rows below | ryzen, 2026-12-29 |
| `/opt/llama-hip/variants/lane/libggml-hip.so.1`, **also in `/opt/llama-hip`** | `3a447a889620ef0d2e7e0af95c8607a1` | llama.cpp fork `akuma-hip` 80449b456 (Q6_K eight rows a lane, 2-4 columns from packed weights) | same toolchain as the rows below | ryzen, 2026-12-27 |
| `/opt/llama-hip/variants/stream/libggml-hip.so.1`, now `variants/prev-default/` | `0d7b2219cff53fc582422e4e56edad4e` | llama.cpp fork `akuma-hip` 340d53000 (one run of memory a wave) | same toolchain as the rows below | ryzen, 2026-12-27 |
| `/opt/llama-hip/variants/gate3/libggml-hip.so.1`, superseded | `54bb7b7be27d064b8aeae2d438dbaecf` | llama.cpp fork `akuma-hip` 5815b65c3 (three rows in gate/up) | same toolchain as the rows below | ryzen, 2026-12-27 |
| `/opt/llama-hip/variants/bias/libggml-hip.so.1`, superseded | `27854335d491f9aa587342b3a407a3b5` | llama.cpp fork `akuma-hip` 62759245a (products with a residual add) | same toolchain as the rows below | ryzen, 2026-12-27 |
| `/opt/llama-hip/variants/topk/{libllama.so.1, libllama-common.so.1, libllama-server-impl.so}`, **also in `/opt/llama-hip`** | `07e652e24e5d782623d5feb0ca8bf72b`, `bcfa8bbf6ba757ef57596a4a7ea3bfbe`, `c711ee903c12479b277499e412097837` | llama.cpp fork `akuma-hip` ac84360f1 (direct top-k) | same toolchain as the rows below | ryzen, 2026-12-27 |
| `/opt/llama-hip/variants/mini/libggml-hip.so.1`, **also in `/opt/llama-hip`** (with `lowb`'s other two) | `81eeb19a05eb8cdda917c244498a2215` | llama.cpp fork `akuma-hip` 47e79e6a4 (Ministral 3 3B's sizes); **the default** | same toolchain as the rows below | ryzen, 2026-12-27 |
| `/opt/llama-hip/variants/lowb/`: `libggml-hip.so.1`, `libllama-common.so.1`, `libllama-server-impl.so`, **also in `/opt/llama-hip`** | `4daad71415e5d7d2e07428ff398b093a`, `d28075978119ce16bb54216db4239520`, `c711ee903c12479b277499e412097837` | llama.cpp fork `akuma-hip` 19b38a712 (batches of 2-24 on our kernel, rollback for prompt lookup) | same toolchain as the rows below | ryzen, 2026-12-27 |
| `/opt/llama-hip/variants/strict/libggml-hip.so.1`, `libllama.so.1`, **both also in `/opt/llama-hip`** | `9fd9418ed8c9312a317ebc0585c775d2`, `07e652e24e5d782623d5feb0ca8bf72b` | llama.cpp fork `akuma-hip` a8bc601ee (fused prefill gate/up and convolution, no CPU fallback; pp512 1118, tg128 66) | same toolchain as the rows below | ryzen, 2026-12-27 |
| `/opt/llama-hip/variants/conv/libggml-hip.so.1` | `aa67bbd9eea8871ee10fde8d2c531738` | llama.cpp fork `akuma-hip` c121148f5 (gated convolution fused; pp512 1009, tg128 67) | same toolchain as the rows below | ryzen, 2026-12-27 |
| `/opt/llama-hip/variants/mm/libggml-hip.so.1` | `1cdbe84135076e6e3f30cbf17ede93f5` | llama.cpp fork `akuma-hip` a797d03ce (FP16 WMMA prefill; pp512 1009, tg128 66) | same toolchain as the rows below | ryzen, 2026-12-27 |
| `/opt/llama-hip/variants/pair/libggml-hip.so.1` | `31f95578fd3f7428eaf3037713f8000b` | llama.cpp fork `akuma-hip` 547b39fec (two rows per lane group for Q4_K, all Q4_K packed; tg128 66.4); the default before that, now `variants/prev-default/` | same toolchain as the rows below | ryzen, 2026-12-26 |
| `/opt/llama-hip/variants/stage/libggml-hip.so.1` | `7e8b82a52b46767ef497614d7ee3c4cc` | llama.cpp fork `akuma-hip` 97ad7e9e6 (batched activation loads, packed Q4_K down; tg128 57.9); not the default | same toolchain as the rows below | ryzen, 2026-12-26 |
| `/opt/llama-hip/variants/pack/libggml-hip.so.1` | `014609ff5cfc5fa0b2310ba965895326` | llama.cpp fork `akuma-hip` 7eda2e560 (packed gate/up and Q6_K down; tg128 53.9); not the default | same toolchain as the rows below | ryzen, 2026-12-26 |
| `/opt/llama-hip/variants/sol/libggml-hip.so.1`, `test-backend-ops` | `0e94d01ec8cbf5ccd67c0157a491cf22`, `de9a6e3c6a467facf9aeabdeee9584f2` | llama.cpp fork `akuma-hip` 2520c2100 (RDNA3.5 decode kernels, Q6_K kept on the GPU); not the default: put `variants/sol` first in `LD_LIBRARY_PATH` | same toolchain as the rows below | ryzen, 2026-12-26 |
| ~~`/opt/llama-hip/libggml-hip.so{,.1}`~~ | `c9567b966046f174ba548d1780d054d3` | llama.cpp fork `akuma-hip` 91961ffdb (RDNA3.5 mmvq 4x4); variants for the sweep in `/opt/llama-hip/variants/w{1r1,1r2,1r4,2r2,4r4}/` | same toolchain as the row below | ryzen, 2026-12-26 |
| ~~`/opt/llama-hip/libggml-hip.so{,.1}`~~ | `984acbd41e297c30be12c5db9afaa2e3` | llama.cpp fork `akuma-hip` b3421c1d6, Alpine 3.25.1 + clang 23.1.6 in bwrap | | ryzen |
| ~~`/opt/llama-hip/libggml-hip.so`~~ | `7610e23d2aecc2560a1672193b198965` | netoneko/llama.cpp `akuma-hip` 34db30ca6 (on `akuma` 877d0cb3c) | Alpine 3.25.1 clang 23.1.6 in the scratch Alpine root under bwrap (`overlays/yoga7/hip-devlibs.sh` layout), HIP language against `/opt/hip` with the minimal `hip`/`hip-lang` CMake packages beside `libamdhip64`, `GPU_TARGETS=gfx1153 GGML_HIP_NO_HIPBLAS=ON GGML_HIP_GRAPHS=OFF GGML_HIP_NO_VMM=ON GGML_NATIVE=OFF BUILD_SHARED_LIBS=ON`, Release | ryzen, 2026-12-26 |
| `/opt/llama-hip/test-backend-ops` | `352fb264ea568ba34279ef855d800f37` | same | same | ryzen |
| `/opt/llama-hip/llama-bench` | `5927d11bc3604c7b4244d4fdc28100c6` | same (with `libllama-bench-impl.so` and the other `lib*.so` in `/opt/llama-hip`) | same | ryzen |
| `/opt/llama-hip/libggml-cpu.so` | `aaa11c803819b4d6eef2f1870da99ae5` | same (`GGML_NATIVE=OFF`: not the build to compare CPU speed with) | same | ryzen |
| ~~kernel~~ `/boot/efi/EFI/akuma/akuma-amd64` | `f82f6c97cba3a385462be2ad3042fbd1` | akuma `box-gpu`, the commit that adds `SMU_SILENCE_BKL_FREEZE.md` (built from its tree, so `uname` says 8650e626) | `--features no-tests,yoga7` | ryzen, 2026-12-28 |
| ~~kernel~~, now `akuma-amd64.prev2` | `531e96c3fc3fb6e40b79568b34f1a6c1` | akuma `box-gpu` 8650e626 (devices mounted into boxes) | `--features no-tests,yoga7` | ryzen, 2026-12-28 |
| `/bin/box` (`box ls`, `--device`); the one before is `/root/box.prev` | `6550774eeb13f93834e0d9e99159161a` | the same tree as the kernel | rustc nightly, `x86_64-unknown-none` | ryzen, 2026-12-28 |
| `/bin/gpu` (`gpu up`) | `5d08ec4ebcb364a2902f8656c5c8a31d` | the same tree as the kernel | rustc nightly, `x86_64-unknown-none` | ryzen, 2026-12-28 |
| `/bin/herd` in image `kotowice:albert` (the laptop's own `/bin/herd` is unchanged) | `120a600687cad07d54b2dd09c3cb7262` | akuma `herd-control-port` 217d0569 (`/etc/herd/port`) | rustc nightly, `x86_64-unknown-none` | ryzen, 2026-12-28 |
| `/opt/python/rustpython` in image `kotowice:albert` | `49c2626f4333fda80410560f513d996e` | RustPython 0.6.1 a201d773 + `box/patches/rustpython-strict-self-signed.patch` of the kotowice repo; features `threading,stdlib,stdio,importlib,ssl-rustls-aws-lc,host_env,freeze-stdlib,ucd_3_2_0` | rustc 1.100.1 in the Alpine root under bwrap | ryzen, 2026-12-28 |

## Gym: Sage and Socrates (2026-12-30)

Built in an Alpine 3.25 root on ryzen. Socrates needs the GPU to itself: `/root/socrates/run` refuses while the Bonsai server runs.

| On the yoga | md5 | Source | Toolchain | Built on |
|---|---|---|---|---|
| `/root/socrates/socrates` | `f93075d42845fcea4b72e8f4e9f9daf2` | gym `sage/sage-socrates` bc2ba8a (older than the gym's: no `next`, no `run all`) | Alpine 3.25 root | ryzen, 2026-12-30 |
| `/root/gym-b2/socrates` (`--reuse`, `--digest`) | `8ee52796df595474275c03fb1b1b7948` | gym `sage/sage-socrates` 7963a5a, with the libraries of `/root/socrates/lib` | same | ryzen, 2026-12-31 |
| `/root/gym-b2/trace/sage-profile` (`--odds`) | `7ea48b1e4894356b5c5cadcc4cdee5d5` | gym `sage/sage/src/bin/profile.rs` 69e6ab8, with the libraries of `/root/socrates/lib` | same | ryzen, 2026-12-31 |
| `/root/socrates/lib/libllama.so.1`, `libggml-base.so.1` | `a1bf75d24f4531db63f6bf81f32b4ec0`, `96da0a18f7cdcb75b863250697a65ebd` | llama.cpp fork a5c906e23, with the yoga's own `variants/q2p/libggml-hip.so.1` | same | ryzen, 2026-12-30 |
| `/root/socrates/sage-profile` | `4fda2c601747a79212f440d5dde581fe` | gym `sage/sage/src/bin/profile.rs` (`--no-mmap`, committed as 84d6b92) | same | ryzen, 2026-12-30 |
| `/root/socrates/rewind/rewind` | `1c62769e1ea6a5286461133e3ed9a9ab` | gym `sage/sage-socrates` rewind (committed as e40616b) | same | ryzen, 2026-12-30 |
| `/root/gym-b2/socrates-live` | `c51e29a0e4c063754752671d4767be3c` | gym `sage/sage-socrates` with `tokens` and `text` (committed as 6277dea); driven over ssh, the sandbox is on ryzen | same | ryzen, 2027-01-01 |
| `/root/gym-b2/socrates-live3` | `7e43a49717c82edcac1909e92442f9f6` | gym `sage/sage-socrates`: a readable call inside an open thought is an action (the gym commit "Lost commands"); the older `socrates-live` stays | same | ryzen, 2027-01-01 |
| `/root/loca/socrates` | `04b6b0b2c39f9f9f96810e614438a6f0` | gym `sage/sage-socrates` for the long-context runs (branch `loca`) | same | ryzen, 2027-01-01 |
| `/root/act/capture-long` | `9d1438130941420447bed0ee4ea84dd7` | the gym's `capture.c` (`experiments/tool-activations/bonsai`), a variant for long prompts; exact commit not written down | the yoga's gcc against `/opt/llama-hip`, like `capture` beside it | akuma, December 2026 (from the build script of `capture`, not from a record) |
