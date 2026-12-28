# overlays/yoga7

Staging for Akuma on yoga7, the Lenovo Yoga Slim 7 14AGP11 at `192.168.1.183`
(`docs/archive/AKUMA_YOGA7.md`), cut down from `overlays/ryzen/`. Akuma's root is `nvme0n1p5` (88 GiB ext2, label `akuma`,
made by the user 2026-11-28, filled by `install-p5.sh`); `root.img` on the ESP is the fallback
when p5 holds no ext2. herd runs `klog` from p5, so each boot's kernel log is in p5's
`/var/log/ryzen/klog-N.all` (klogd's directory name) for Pop to read after the reset.

| file | |
|---|---|
| `BUILDS.md` | **the registry of hand-placed binaries**: every file shipped to the yoga outside `root.img`, with its md5, source commit, toolchain and the machine that built it. Update it in the change that ships the file |
| `hip-devlibs.sh` | workstation: ROCm device libraries (ocml/ockl) built by the yoga's own Alpine clang 23 in a bwrap'd Alpine root, for `/opt/hip/amdgcn/bitcode` |
| `build.sh` | anywhere with Rust (yoga7 has none, so the workstation): clones `BRANCH` (default `yoga7`, from `REPO`), builds the `no-tests` and self-test kernels with every driver, makes a 256 MiB `root.img` holding the MT7925 firmware from `FW_DIR` (default `/lib/firmware/mediatek/mt7925`). Output in `$W/out` (default `~/akuma-yoga7`) |
| `install.sh` | root on yoga7: copies `out/` to `/boot/efi/EFI/akuma/` (refuses if the 539 MiB-free ESP would run short), embeds `grub.cfg` into a standalone `grubx64.efi`, adds the systemd-boot entry `akuma.conf`. Arms nothing; Pop stays the default |
| `install-p5.sh` | root on yoga7: copies `root.img`'s files into p5. Refuses unless p5's start, length and PARTUUID are the ones measured 2026-11-28, it is unmounted ext2, and empty (`FORCE=1` copies over an existing tree). Keeps the user's filesystem: no mkfs, dd or resize |
| `rootfs/` | layered onto `root.img` by `build.sh`: `klog`, `powersave` (powersaved, the backlight dim) and `backlight-cap` (one-shot at boot: the firmware leaves the panel at 100 %, this lowers it to 60 %, or to `/etc/yoga7/backlight.cap` when present; 30 % during the power experiment) enabled; `powersave` is held flat (no idle dim) for that experiment, its staircase config backed up as `available/powersave-staircase.conf`; the p5 GRUB entries that list services name `backlight-cap` too |
| `rootfs/usr/local/bin/kiosk-servo`, `servo-bundle.sh` | Servo on the panel: `servo-bundle.sh OUT [tarball]` (workstation) packs a glibc Servo (the official nightly, or our Boa build as a tarball in the nightly's layout) with the workstation's glibc loader, libraries, Mesa's software EGL, a CA bundle and DejaVu fonts; copy OUT to p5 as `/root/servo-root`; `kiosk-servo [url]` runs it under `/bin/kiosk` (default live.akuma.sh, log `/var/log/kiosk-servo.log`). Needs a kernel built with `linux-tid` (`build.sh` has it): winit checks `gettid() == getpid()`. `docs/archive/SERVO_KIOSK_YOGA7.md`; Servo on Boa booting live.akuma.sh here: `docs/archive/SERVO_ON_BOA_AKUMA.md` |
| `rootfs/usr/local/bin/kiosk-{chromium,ff,mpv}` | hand testing on the panel under `/bin/kiosk` (Super+q or Alt+F4 quits): `kiosk-chromium [url\|file]`, `kiosk-ff [url\|file]` (Firefox), `kiosk-mpv file [mpv options]` (picture and sound; clips on p5: `/root/khorne-berserker.mp4`, `/root/video-test/bbb-1080-audio.mp4`; needs the mpv bundle in `/root/mpv-root` and a kiosk with `wp_viewporter`). Logs in `/var/log/kiosk-*.log`. `MPV_AO=bt kiosk-mpv file` plays on the paired Bluetooth headphones instead, through `bt auto`'s `/run/bt.pcm` (entry 13; `userspace/bt/README.md`). Otherwise sound goes ALSA → `rootfs/etc/asound.conf` → `/dev/dsp`; `build.sh` builds the kernel with `--features sound` (HDA, `/dev/dsp`, `/dev/mixer`; `vol` sets the level) and it needs, on p5, `alsa-plugins-oss` and `alsa-utils` (installed by hand with `apk.static --root`, like Chromium and Firefox). libpulse needs the kernel's PI futexes (12679d0c); on an older kernel `KIOSK_NOPI=1` preloads `/root/mpv-root/nopi.so` |
| `arm.sh [n]` | root on yoga7: boot GRUB entry `n` (default 0) once, then Pop again on any reset |
| `grub.cfg` | 0: **default**: the everyday boot, all cores, `bt`, herd with no arguments (it runs p5's `/etc/herd/enabled`: console, klog, sshd on 2222, `wifi auto`, `bt auto`, powersaved), stays up; 1: wifi W1 on p5 (`mt7925`, `nosmp fbverbose`, klog); 2: plain, p5; 3: wifi W1, RAM root; 4: **unattended** (console, klog, `autoreboot`: resets to Pop after `/etc/yoga7/autoreboot.delay` s, default 90); 5: the self-test kernel; 6: back to Pop; 7: **unattended wifi** (`mt7925wifi`, herd's `wifi auto` and sshd on 2222, `autoreboot`); 8: **everyday wifi**: splash, console, sshd, `wifi auto`, stays up, one core; 9: **kiosk** (`kiosk.conf` instead of the console: Chromium on the panel, `autoreboot`; `docs/archive/KIOSK_RS_WGPU_FRAMEBUFFER.md`); 10: **herdr + kiosk** (kiosk in herdr's right pane, `herdr-kiosk.conf`); 11: entry 10 attended; 12: entry 11 on one core; 13: **Bluetooth, unattended** (entry 7 plus `bt`; `docs/runbooks/bluetooth.md`); 14: **power experiment**: `smp=8` (8 of 12 threads), no Bluetooth, an explicit herd service list with `powerlog`, `nvme-apst` and `display-power` (the 960 MHz display clock floor with stutter: socket 5.7 -> 2.7 W; `docs/archive/POWER_EXPERIMENT_YOGA7.md`); 15: **power experiment, unattended**: entry 14 without `display-power` (jobs measure from the boot state) plus `power-job` (runs a staged `/etc/yoga7/power-job/run.sh` once, log in `/root/power-job/`) and `autoreboot` (`cycle.py 15 --delay S`). 16: **KVM**: entry 0 plus `kvmctl kvmmem=3072 kvmcores=8,10` (one guest at a time from the VM boxes in `available/`, none started at boot: `herd enable vm-linux` / `vm-netbsd` / `vm-freebsd`, ssh on host port 2224 / 2225 / 2226; `guests/README.md`; `vm-openbsd` runs QEMU on `/dev/kvm` here). 17: **KVM, unattended**: entry 16's hypervisor with the services named one by one and `autoreboot` (`cycle.py 17 --delay S`), no Bluetooth; herd's `enable` does not start a box on it (start `/etc/yoga7/vm-*.sh` by hand). Every `cycle.py` run ships `/bin/bt`, `/bin/hciprobe` and the firmware from Pop's linux-firmware |
| `cycle.py [entry]` | workstation: one loop cycle — kernel and `grub.cfg` to the ESP (md5-checked), `rootfs/` onto p5, arm (default entry 4), wait for Pop, print the boot's `[mt7925]` lines from p5. `--wait`, `--show` resume a cycle. First run 2026-11-28: boot 3, Pop back ~30 s after the reset |
| `w0-trace.sh` | wifi stage W0: records Linux's `mt7925e` loading the MT7925 (`sh w0-trace.sh`, mmiotrace) and joining (`JOIN=1`, mt76 tracepoints + command probes). Detaches itself, puts the network back on every exit path, and redacts keys and network names. `--check` changes nothing. Results: `docs/archive/AKUMA_WIFI_MT7925.md` § 8 |

W1 on the metal (the install is the user's step):

```bash
FW_DIR=~/.akuma/yoga7-w0/fw sh overlays/yoga7/build.sh      # workstation, ~/akuma-yoga7/out
# copy ~/akuma-yoga7/out and overlays/yoga7/*.sh, grub.cfg to yoga7, then as root there:
OUT=/root/akuma-yoga7/out sh install-p5.sh && OUT=/root/akuma-yoga7/out sh install.sh && sh arm.sh 1
```

Expect `[mt7925] fw ready: rev 0x79250000, patch <build>, ram <build>` and `[mt7925] mac ..` on the
panel and in p5's `/var/log/ryzen/klog-*.all`, then `card handed back to its firmware`. A failure line names the stage
(`docs/archive/AKUMA_WIFI_MT7925.md` § 10).

Over wifi (entry 7), from the workstation:

```bash
python3 overlays/yoga7/cycle.py 7 --delay 420     # boot it; ~40 s after Pop goes, Akuma is joined
ssh -p 2222 root@192.168.1.183                     # Akuma's sshd, over the MT7925
```

Akuma uses the card's own MAC, the one Pop's wifi uses, so DHCP gives it Pop's address, .183. Its sshd is on
**2222** (port 22 is refused, so `cycle.py`'s port-22 check for Pop cannot be fooled). The key must be in p5's
`/etc/sshd/authorized_keys`: the user's three ed25519 keys, plus the workstation's `late_sh.ed25519` (added
2026-11-29). Expect `[mt7925] eapol: message 3 answered, keys installed`, `[SmolNet] DHCP configured`, and a
`[mt7925] link:` report every minute. `group` above 0 there means broadcasts (ARP) are being decrypted
(`docs/archive/AKUMA_WIFI_MT7925.md` § 13).

`w0-trace.sh`, run from the workstation:

```bash
python3 -c 'import subprocess; print(subprocess.run(["ssh","root@192.168.1.183",
  "cat > /root/w0-trace.sh && sh /root/w0-trace.sh"], input=open("overlays/yoga7/w0-trace.sh").read(),
  capture_output=True, text=True).stdout)'
```

Fetch a run as a tar (`tar -C /var/tmp/akuma-w0 -cf - <run>` over the same ssh), to `~/.akuma/yoga7-w0/`.
