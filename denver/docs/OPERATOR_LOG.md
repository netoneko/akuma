# Operator log (the human's notes; not read or written by the loop)

Kept apart from `LOOP_LOG.md` and `RESULT.md` on purpose: the driver's bookkeeping checks those files
(`### ` headings, a single final `NEXT GATE:` line, the INTERVENTION count), so free text there would
trip it. This file is outside every check.

## 2026-11-14 — a real Java program runs on the denver kernel

The operator logged in to the denver guest over ssh from a Mac and ran Java by hand. In the operator's
words: "oh my god it does work", and they asked for it to be noted here that they are **extremely
impressed**. The run is the work of the GLM-5.3-Flash loop (about 17 gate sessions on 2026-11-13/14),
directed and not edited by the operator.

What was checked by hand, outside the loop's own probes:

- `java -cp /work Hello` and `java -version` run in the KVM guest (kernel `d4acb339`, OpenJDK
  21.0.13, mixed mode, G1, 4 CPUs, 3 GiB, JIT on: `-XX:+PrintCompilation` shows C1 compilations).
- `Logo.java` (the Akuma banner, `userspace/sshd/src/banner.txt`) compiled with a real `javac --release 21`
  on the Mac, then run on the Mac and on denver: **identical output, 801 bytes, same sha256**.
- An interactive ssh session (pty) into the guest from the Mac works, with `sshd` built from `main`
  (`9f623b22`) and the shell started with job control off.

Findings made while doing it (kernel gaps for the loop; the operator has not edited kernel code):

1. **`getpgid` (nr 121) answers ENOSYS.** busybox `ash` on a tty spins on it at startup, so an interactive
   shell hangs with no prompt. Workaround: `sshd --shell-arg +m`. The sshd version was not the cause.
2. **The guest's uptime is the host's uptime.** Guest `/proc/uptime` read 49569.79 s while the box's was
   49584.46 s, for a guest booted minutes earlier. The same clock explains `sysinfo uptime=31956`
   in PHASE-2-MEMINFO (read there as "the clock hook IS registered"), and probably sshd's idle watch
   declaring a live session silent for 49278 s (not proven; workaround `--idle-timeout-secs 0`).
3. **javac crashes.** The runtime carries `jdk.compiler` (69 modules incl. jshell, javadoc); only the
   `bin/javac` launcher is missing. `java -m jdk.compiler/com.sun.tools.javac.Main -version` dies:
   `[Fault] ring3 PageFault rip=0x6000118848e3 cr2=0x8 code=0x4 -- task killed`, instruction bytes
   `44 8b 52 08` = `mov 0x8(%rdx),%r10d` with `rdx=0`, inside an `rwxs` mapping (the JIT code cache).
   Hypothesis, unverified: an implicit null check in JIT code. HotSpot expects the kernel to deliver
   SIGSEGV to its handler and turns it into a NullPointerException; the kernel killed the task instead.

Operator setup, for reproducing (no secrets here): separate image copy `/root/denver/w/denver-dev.img`
(not the loop's `denver-hello.img`), `vm-dev.spec` (port 2248, `epoch=` set to the current time, which
the guest uses as its initial date), `sshd` from `main`. One guest at a time: the loop's gate scripts
begin with `echo stop > /dev/kvm0` and will drop an operator session.

## 2026-11-14 (later) — operator correction given to the loop

While the loop was in PHASE-3-JAVACLASSLIB writing a bytecode assembler (`mkworkload.py`, 520 lines),
the operator gave it a correction through the session brief (`scripts/kvm/goose/denver-01-autoresearch.md`,
section "Operator correction (2026-11-14)"; committed by the driver with the next docs commit). This is a
deliberate operator hint to the experiment and is recorded here so the run stays honest about it:

- Content: it could have escalated for a real `javac`; the operator checked and staged real-javac sources and
  classes at `/root/denver/javac/` on the box (not in git); suggested using them instead of the assembler.
- The measurement behind it: real-javac `Workload`/`Worker` run on kernel `d4acb339` (unchanged) with
  `java -Xms64m -Xmx1536m -cp /work Workload`: exit 0, all markers incl. `WORKLOAD-ALL-PASS`. The loop's own
  first JAVACLASSLIB gate (assembler classes) failed with `exit=1`, markers missing. One run each; the
  inference "the classes, not the kernel" is not proven.
- Takes effect from the NEXT session's brief; the running session had already built its brief.

## 2026-11-14 (later still) — priority change given to the loop: javac is its last stretch

The operator decided the rest of the project will be finished with other models and that a working `javac`
inside the guest is realistically the GLM loop's last stretch, with about one session of weekly quota left.
The session brief (`scripts/kvm/goose/denver-01-autoresearch.md`, section "Operator priority change") now tells
the next session to: add the javac crash to `REQUIREMENTS.md` itself and rank it first; close JAVACLASSLIB with
the staged real-javac classes if they pass; spend its remaining quota on the javac gate; write records early.
It carries the fault record and the unverified hypothesis (implicit null checks need SIGSEGV delivery to a user
handler), and a definition of done: javac compiles a `.java` in the guest and the class it makes runs.
Like the earlier correction, this is a deliberate operator hint and is recorded here so the run stays honest;
takes effect from the next session's brief.

## 2026-11-14 (evening) — operator verification: javac works inside the guest

The GLM loop hit the z.ai quota (5h 100%, week 95%) at ~call 155 of the javac session, before running its own
javac gate. Its committed `faultsig` port (`bdf3a2b2`) plus its uncommitted edits (checkpointed by the operator as
`38f16b2d`) were built and run by the operator; this is an operator measurement, not a loop gate.

- Kernel: `cargo build -p denver --target x86_64-unknown-none --release` with the getcpu feature set plus
  `fault-signal` (box, `/usr/local/rust/bin`), 27 s; uname `0.1.0-38f16b2d-denver`. Rig: `/root/denver/w/denver-faultsig`
  + `denver-faultsig.img` (copy of the dev image + `sigprobe`, `Workload.java`, `Logo.java`).
- `java -m jdk.compiler/com.sun.tools.javac.Main -version` -> `javac 21.0.13.0.3`, rc 0, no `[Fault]` line
  (before: SIGSEGV at rip 0x6000118848e3, task killed).
- javac compiled `Logo.java` in the guest (1842-byte class, same size as the Mac's); the guest-compiled class
  prints output IDENTICAL to the Mac run. javac compiled `Workload.java`; the produced class ran with every marker
  incl. `WORKLOAD-ALL-PASS`. Console fault count for the whole session: 0.
- `sigprobe` reports FAIL: the SIGSEGV is delivered (si_signo=11, si_code=1, si_addr=0, ripdelta=3, cr2=0) and the
  saved-`rip` edit takes effect, but the saved-`rax` edit does not (`rc=0`, want 99). Unexplained; likely
  `rt_sigreturn` overwriting rax with its own return value. javac and the workloads do not depend on it, but other
  JVM paths might. The agent was editing `faultsig.rs`/`child.rs` when cut off.
- Not done: no loop gate/LOOP_LOG entry for PHASE-3-JAVAC, `-Xint` arm not run, default-build `.text` unchanged
  check (R6) not run, no repeat runs (one run each).
