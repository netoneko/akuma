# yoga7: Alpine userland purged by `apk add --initdb`, restore, helix vim keys

**Status (2026-12-02): DONE.** New kernel booted on yoga7 (`uname`:
`a51b7677-release-smp-shared`); the purged Alpine userland is back (302 packages,
every one of the original 250 among them); helix has vim keys (`dd`/`P` checked in
hx) and eight grammars; Chromium 158 renders text in the kiosk pane (§ 7).

Also in this round: the herdr freeze and the console BKL fix that the new kernel
carries (§ 1).

## 1. The kernel on the ESP

Branch `yoga7-herdr-efault-freeze`, two commits:

| commit | what |
|---|---|
| `4ebe640e` | a console `write` past 64 KiB is a short write, not `EFAULT`. herdr froze on 2026-12-01 19:07 when a full repaint of a 1920x1200 truecolor tab went past 64 KiB in one `write`: every present failed `Bad address` (`herdr-client.log`), each retry was the same full frame, and the panel kept the last good one. Same signature on 10-20, 11-10, 11-13. Repro: `dd if=/dev/zero bs=65537 count=1` at the console shell |
| `a51b7677` | the console arm of `sys_write` outputs with the BKL dropped (per 256-byte chunk; the user copy stays BKL-held) and a `CONSOLE_WRITER` lock keeps a whole `write` unbroken. KVM probe: the other core's shell resumed 18 s behind a 64 KiB console write before, at once after; 7 `[BKL] stuck` lines before, 0 after; self-test 851/0 both |

Built on the workstation (`--features no-tests,vfat,ext4`, every driver, the
`build.sh` "use" kernel), md5 `285dbb3e917a1892470737e669d1ef51`, copied to
`/boot/efi/EFI/akuma/akuma-amd64` from Pop. The previous kernel is
`akuma-amd64.pre-console-bkl` beside it (md5 `e0e2597f…`). **Not booted yet**:
there is no point while p5 has no `/bin/sh`.

Local KVM note: `amd64/run.sh -accel kvm` sits after `[power] source=none`.
That is not the power code: the next step reads the CMOS RTC, and `-M microvm`
has no RTC under KVM unless asked (`-M microvm,rtc=on`); every read is `0xFF`,
UIP looks stuck, and `akuma-cmos-rtc` polls 1 M times, each a VM exit to QEMU.
Pass `-cpu host -M microvm,rtc=on`.

## 2. What happened to p5

`/root/claude_blunder.log` on p5 (copied out unchanged) is the box-side agent's
own reconstruction. In short, on 2026-12-01 ~22:14, trying to install redis for
`~/tmp/back-to-python`:

```
apk update              -> Unable to read database        (no /etc/apk/world, repositories)
apk --initdb update     -> unrecognized option 'initdb'
apk add --initdb        -> (250/250) Purging musl (1.2.6-r3)   OK: 0 B in 0 packages
```

`apk add` with no package names and an empty world wants nothing, so it removed
all 250 installed packages, musl last. After that every dynamic binary exits
127: no `ld-musl-x86_64.so.1`, no `/bin/busybox`, so no `/bin/sh` either, and
the 428 busybox applet links in `/bin` point at nothing. What survived is what
apk never owned: Akuma's own binaries (`herd`, `sshd`, `klogd`, `box`, …), `/usr/local`
(hx, claude, codex, goose, rust-analyzer, kiosk, herdr scripts), `/root`, the gcompat
glibc shims in `/lib`.

The lesson for any agent on an Akuma box: read `/lib/apk/db/installed` and
`/etc/apk/world` before touching apk. An empty or missing world on a populated
root means the world was never written (the tree was copied or staged with
`apk.static --root`), not that apk is unset.

## 3. Recovering the package list

Not from the box: the agent piped apk through `tail -3`, its scratchpad
(`/tmp/claude-0/…`) held three throwaway files and no `tool-results/` output,
and the session transcripts carry only those three lines. `root.img` on the ESP
has no apk database at all.

**From the ryzen.** yoga7's p5 tree was a copy of the ryzen's Akuma root
(`nvme0n1p3`, label `AKUMA-RYZEN`, mounted at `/media/akuma` on the workstation),
and that tree still has exactly **250** installed packages, `musl 1.2.6-r3` and
`xvidcore 1.3.7-r2` among them, the last two lines the purge printed. Its world
(top-level packages, the rest are dependencies):

```
bash chromium curl e2fsprogs e2fsprogs-extra font-adobe-source-code-pro
font-dejavu font-noto font-noto-emoji g++ gcc git less libgcc linux-headers
make openjdk21-jre-headless patch python3 rust-analyzer ttf-liberation
```

Repositories `latest-stable/{main,community}`, `x86_64`, the five Alpine keys
in `/media/akuma/etc/apk/keys`. chromium there is `152.0.7977.82-r0`, busybox
`1.37.0-r31`.

## 4. The restore (done 2026-12-02, from Pop)

```sh
# backup first: /root/p5-backup-20261202.tar on yoga7's Pop
#   (etc/apk lib/apk root/.config/helix root/claude_blunder.log)
mount /dev/nvme0n1p5 /mnt/akuma-p5
# world + keys from the ryzen tree (workstation: tar -C /media/akuma/etc/apk -cf - world keys | ssh ... tar -x)
cd /root/apkstatic        # apk-tools-static 3.0.11-r0 from latest-stable/main, as overlays/ryzen/stage-dev.sh
./apk.static --root /mnt/akuma-p5 --no-scripts --no-cache add $(cat /mnt/akuma-p5/etc/apk/world)
#   OK: 1728.0 MiB in 302 packages   (log: /root/apkstatic/restore.log on Pop)
chroot /mnt/akuma-p5 /usr/bin/fc-cache -f          # --no-scripts skipped fontconfig's trigger
```

Against the ryzen's 250: **none missing, 52 new**. `latest-stable` has moved on:
chromium is **158.0.8127.36-r0** (ryzen: 152.0.7977.82-r0), and it now pulls
gstreamer, gst-plugins-{base,bad}, gtk4.0, vulkan-loader, mesa-gl and their codec
libraries (faac, fdk-aac, libde265, openexr, …), plus tzdata and python3-ndbm. musl
`1.2.6-r3` is the same; busybox is `1.37.0-r32` (ryzen: r31). `/bin/busybox` and
`/bin/sh` are back, and the 428 applet links resolve again. Lists, workstation side:
`~/akuma-yoga7/deploy-20261202/apk-installed-{250-from-ryzen,after-restore}.txt`.

`fc-list` on the booted box: DejaVu (Sans, Serif, Mono, Math), Liberation
(Sans, Serif, Mono, Sans Narrow), Noto (Sans, Serif, Mono, Math, Symbols, Symbols 2,
Color Emoji, and Sans/Serif/Mono CJK in HK/JP/KR/SC/TC), Open Sans, Source Code Pro.

## 5. helix

`/root/.config/helix/`; the originals are `config.toml.bak-20261202` and
`languages.toml.bak-20261202` beside them.

- **`config.toml`**: the [`HELIX_SETUP.md`](HELIX_SETUP.md) settings unchanged,
  plus vim keys. `0 $ ^ G`, `x`, `p`/`P`, `D C Y V`, `C-r` redo, and the
  operator prefixes `dd dw de db d$ d0 dj dk`, `yy yw y$`, `cc cw ce c$`. In
  select mode `d y c p` act at once, as vim's visual mode does. Every command
  name was checked against the installed `hx` 25.07.1 binary first (helix
  refuses to start on an unknown one).
- **`dd` then `P`** works because helix pastes **linewise when the register ends in
  a newline**: `dd` is `extend_to_line_bounds` + `delete_selection` (which yanks
  the line, newline included, into `"`), and `P`/`p` (`paste_before`/`paste_after`)
  then put it above/below the cursor line, as in vim.
- **`languages.toml`**: `use-grammars` gained `python`, `javascript`, `html`, `bash`
  (the shell grammar) beside `rust`, `toml`, `markdown`, `markdown_inline`.

Grammars were built in a chroot from Pop (p5's own git/gcc/g++, Pop's network):

```sh
P=/mnt/akuma-p5
mount --bind /dev $P/dev; mount -t proc proc $P/proc
mount --bind /etc/resolv.conf $P/etc/resolv.conf     # p5's own file left untouched
chroot $P env -i HOME=/root PATH=/usr/local/bin:/usr/bin:/bin \
    HELIX_RUNTIME=/usr/local/lib/helix/runtime sh -c 'hx --grammar fetch && hx --grammar build'
umount $P/etc/resolv.conf $P/proc $P/dev
```

`hx --health <lang>`: parser ✓ and highlight queries ✓ for all of rust, python,
javascript, html, bash, markdown, toml. **`/proc` must be mounted** in the chroot
for this: without it `hx --health` panics at `helix-loader/src/lib.rs:74`
(`unwrap()` on `None`). That line needs `/proc` (likely `current_exe`), not a
config problem.

hx was not rebuilt: it is the dynamic musl binary from `HELIX_SETUP.md`, and runs
again with musl back. Grammars load at run time, so adding languages is a grammar
build, not a helix build.

**Keys tested in the real hx** (in the chroot, under a pty driven by a script:
`/root/hxkeys.py` on yoga7's Pop), on a five-line file `L1..L5`:

| keys | result | vim's |
|---|---|---|
| `j dd P` | L1 L2 L3 L4 L5 | same (line put back above) |
| `j dd p` | L1 L3 L2 L4 L5 | same |
| `yy P` | L1 L1 L2 L3 L4 L5 | same |
| `x` | 1 L2 L3 L4 L5 | same |
| `j dj` | L1 L4 L5 | same |
| `G dd gg p` | L1 L5 L2 L3 L4 | same |

Two things the pty driver has to do or hx draws nothing and takes no keys: set a
window size (`TIOCSWINSZ`; a fresh pty is 0x0) and answer the `ESC[c` (DA1) query
helix sends after its kitty-keyboard probe `ESC[?u`.

## 6. Permissions

The first restore attempt was refused by the agent's permission classifier
("undermining oversight") twice: remounting p5 read-write together with
writing Alpine's keys into its trust directory, and fetching and running
`apk-tools-static` as root. The user allowed both, and the restore went ahead.

## 7. Boot and Chromium

Armed GRUB entry 11 once (herdr + kiosk in a pane, attended, all cores; the
same commands as `overlays/yoga7/arm.sh 11`) and reset; Akuma answered ssh
30 s later.

- `uname -a`: `Akuma akuma 0.0.9 a51b7677-release-smp-shared x86_64`, the kernel from § 1.
- `/bin/sh` runs; herdr server and client up; `herdr-kiosk` started `kiosk` with
  Chromium 158 (`--ozone-platform=wayland`) on `https://akuma.sh` in the right pane.
- `fbshot` after ~1 minute: the page renders with proportional sans (the big
  "COMPOSE YOUR OWN KERNEL" heading and body text), monospace (the `main.rs`
  card, nav), the CJK glyph 悪 in the logo, and the arrow glyphs in the nav and
  buttons. No tofu, no fallback boxes. The left pane's shell prompt and herdr's
  clock are live.
- BKL: 22 `[bkls>]`/`[BKL] stuck` lines in the first minute, every tagged one
  `tag=59` (`execve`, x86_64 59): Chromium starting ~130 processes. None
  tagged `1` (`write`), so the console write path is no longer among the holders;
  the execve holds are their own, older issue.

Leftovers on yoga7's Pop, harmless: `/root/akuma-amd64.new`, `/root/apkstatic/`,
`/root/hxkeys.py`, `/root/hxdbg.py`, `/root/p5-backup-20261202.tar` (keep).
