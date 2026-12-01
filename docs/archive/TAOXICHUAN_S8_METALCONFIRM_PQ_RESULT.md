# Taoxichuan stage 8, session pq — RESULT (metal confirm of the supervisor's TCG fixes; no new code)

Task: build the branch tip, boot it on the metal (KVM, this box), run the fixed checks, report.
NO kernel code written this session (harness checkout only: `git checkout litter/taoxichuan-s4 -- scripts/kvm/goose/run_stallrate.sh`).
Repo `/src/github.com/netoneko/akuma`, branch `metal-confirm`. Nothing pushed except notes.
Baseline being compared against: RESULT-pj (battery), RESULT-pl (stall: 3 of 6 valid apk boots stalled).

## Premise rows

| # | premise | value | evidence |
|---|---|---|---|
| 1 | tip hash | `14213b00` (`litter/rust-org-il-experiment`; later than `49de01f2`; brief-09o commit; no live `[tmp]` prints — only historical comments at exec_twin.rs:115/520) | `git log --oneline -1`, `grep -rn '\[tmp\]' taoxichuan/src/` at setup |
| 2 | kbuild | `kbuild -p taoxichuan -j 4 --features no-tests` exit 0 | `kbuild-pq0.log` (02:08 UTC); kernel md5 `154b4d07cb015b1b9d7b8be0b022fd72`, 1,140,768 B |
| 3 | install line of boot_dev.sh | `"$REPO/scripts/install_kernel_amd64.sh" "$KERNEL" /boot/akuma-guest-dev` (boot_dev.sh:59; KERNEL default `/root/ktarget/x86_64-unknown-none/release/taoxichuan`; conf template written to BOTH herd confs from `vm-dev.stage7.conf`, vm_outbound=true) | boot_dev.sh read at setup |

## Per-boot log (appended after every boot)

### boot pq-1 — check 1, the battery (tip 14213b00, kernel md5 154b4d07cb015b1b9d7b8be0b022fd72)
- `BOOT OK disk=/boot/akuma-dev-root-ssh.img outbound=1 ready_in=49s` (pq-b1.boot).
- F1: console `[SSH] Exit status: 0` (pq-b1-F1PK1.console:19), client bytes `x\n2 /tmp/f\n` (F1-pq.client, od -c).
- PK1: console `Exit status: 0` (:44), client bytes `20000\n` (PK1-pq.client).
- P1-P5: PASS PASS PASS PASS PASS + `PASS no-faults` (gates-P.txt); bytes `hi\n`/`3\n`/`2\n2\n`/`hi\n`/`done\n` (od -c, P1..P5.client); gates-P.faults 0 bytes.
- **Verdict: CLEAN. No difference from RESULT-pj's battery.**

### check 2 — stall rate, 8 apk boots (harness `run_stallrate.sh 8 apk`, boots pq-2..pq-9; every boot BOOT OK first)
- Verdict line: `STALLRATE clean=1/total=8 mode=apk boots=8` (stallrate-pq-apk.log).
- Run boot 1 (pq-2) **CLEAN**: `apk add git` exit 0 within its window; clean boots save no console (harness discipline).
- Run boots 2-8 (pq-3..pq-9) **STALL@apk**. Every window: `[SSH] Exec: /bin/sh ["-c", "apk add git"]` then `[TICK pre] n=2582/2919/2922/2926/2936/2937/2938` and silence (no [tmp] ladder — tip has none). Machine ALIVE in all 7: exits 177k-197k and climbing, relay open (established or close_wait), gw_frames_from_guest 2.9-3.3k, cpu0=halted in 6, cpu0=run in boot4's last sample (boot5's window also shows the child reached `[cx] established` + GET before flatlining — pl-2's shape).
- Context counts: `nosys=0` and `err=0` in ALL 7 windows (no unserved-syscall lines at all; plain build has no [err] anyway).
- Windows saved as `STALLq-bootK.console` (K = the run's boot index 2..8; copies of `STALLrate-bootK-gateapk.console`).
- **Result: 1 CLEAN / 7 STALL of 8 — WORSE than pl's baseline (3 stalled of 6 valid). The spawn-slot RUNNING/TERMINATED crossing fix did NOT remove the stall on the metal: the box reproduces the same exec-crossing park signature at a higher rate, with no preemption switch and no [tmp] prints needed to see it. Per the brief: no new investigation started; check stopped.**

### check 3 — git over git:// (host side: repo = 2 commits, big.bin 1 MiB md5 `7f8599a14847a0caed18f330a2703272`; served on 0.0.0.0:9418)
- Host git 2.54.0 has NO `git daemon` binary (`git: 'daemon' is not a git command`; nothing in /usr/libexec/git-core). Stand-in (host tooling, session-only, not committed): `gpq-gitd.sh` = busybox `nc -lk -p 9418 -e gpq-wrap.sh`; the wrapper reads the request pkt-line and execs `git-upload-pack .../gsrv/r.git`. Verified from the HOST first: clone over git://127.0.0.1:9418 OK, md5 + 2 commits exact.
### boot pq-10 (clone boot c1): STALL at apk exec
- `apk add git` no exit line in 130 s (ssh rc=143). Window `STALLq-clone-c1.console`: `[SSH] Exec: apk add git` → `[TICK pre] n=2935` → cpu0=halted, exits climbing, relay healthy; nosys=0 err=0. Clone never attempted (channel done as evidence).
### boot pq-11 (clone boot c2): apk CLEAN — git:// transport CONFIRMED, full clone BLOCKED by an image gap
- apk add git exit 0 (no stall). `git clone git://192.168.1.159:9418/r.git /tmp/c1`: console `Exit status: 0`; client: `rc=0`, `Cloning into '/tmp/c1'...`, then `error: cannot run index-pack: No such file or directory` + `fatal: fetch-pack: unable to fork off index-pack`. So: TCP connect to 192.168.1.159:9418, ref advertisement, negotiation and pack transfer all RAN on the metal; the checkout phase could not start because `index-pack` does not exist in the guest's git package (probe exec: `ls /usr/libexec/git-core/index-pack` → ENOENT; `apk info -L git` has no index-pack; guest git version 2.54.0). `git -C /tmp/c1 log --oneline | wc -l` = `0`; `md5sum /tmp/c1/big.bin` exit 1 (file absent). VERDICT: kernel verdict N/A for completion (image gap: frozen mirror's git lacks index-pack); transport verdict CLEAN (connect+negotiate+fetch ran; the exec that failed was git's own exec of a MISSING FILE, matching `ls`'s ENOENT — not a spawn fault).
### boot pq-12 (clone boot c3): STALL at apk exec
- Same signature as pq-3..pq-9 and pq-10: `[SSH] Exec: apk add git` → `[TICK pre]` → silence; window `STALLq-clone-c3.console`; nosys=0 err=0. Later execs skipped.
- Note: threads check (4) skipped per brief — no compiler in the image; the clone's sideband thread is the only thread exercise (c2's clone ran it: connect + fetch + sideband "Cloning into..." progress reached the console).

## Verdict table (final)

| check | boots | CLEAN / STALL | evidence |
|---|---|---|---|
| 1. battery F1+PK1+P1-P5, one clean boot | pq-1 | CLEAN / 0 (identical to RESULT-pj) | pq-b1.boot, F1-pq.client `x\n2 /tmp/f\n`, PK1-pq.client `20000\n`, pq-b1-F1PK1.console:19/:44, gates-P.txt 5×PASS, gates-P.faults 0 B |
| 2. stall rate, `apk add git` per boot | pq-2..pq-9 (8) | 1 CLEAN / 7 STALL (pl baseline: 3 of 6) | stallrate-pq-apk.log, STALLq-boot{2..8}.console (all: Exec apk → TICK pre → silence, machine alive, nosys=0 err=0) |
| 3. git over git:// | pq-10..pq-12 (3) | transport CLEAN on the 1 boot that got past apk; full clone N/A (image lacks index-pack); 2 of 3 boots stalled at apk | STALLq-clone-{c1,c3}.console; c2: clone-c2.client (index-pack ENOENT after pack transfer), probe-c2.client, logn-c2.client `0`, md5-c2.client exit 1 |
| 4. threads | — | SKIPPED per brief (no compiler in image) | — |

**Bottom line: the battery is unchanged-green on the metal. The spawn/exec-crossing stall is CONFIRMED ON THE METAL at tip 14213b00 — and at a HIGHER rate than pl's baseline (7/8 vs 3/6 valid), same signature (park at the heavy exec crossing, tick + relay alive), no nosys/err trail. The supervisor's TCG fixes (battery, spawn-slot RUNNING/TERMINATED marking) did not regress the battery, but the metal stall the TCG preemption switch used to hide is NOT fixed by the crossing change. git:// transport works to the fetch level; a completed clone is impossible on this image until the frozen mirror carries an index-pack.**
