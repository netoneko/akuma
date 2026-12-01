# overlays/yoga7

Staging for Akuma on yoga7, the Lenovo Yoga Slim 7 14AGP11 at `192.168.1.183`
(`docs/archive/AKUMA_YOGA7.md`), cut down from `overlays/ryzen/`. Akuma's root is `nvme0n1p5` (88 GiB ext2, label `akuma`,
made by the user 2026-11-28, filled by `install-p5.sh`); `root.img` on the ESP is the fallback
when p5 holds no ext2. herd runs `klog` from p5, so each boot's kernel log is in p5's
`/var/log/ryzen/klog-N.all` (klogd's directory name) for Pop to read after the reset.

| file | |
|---|---|
| `build.sh` | anywhere with Rust (yoga7 has none, so the workstation): clones `BRANCH` (default `yoga7`, from `REPO`), builds the `no-tests` and self-test kernels with every driver, makes a 256 MiB `root.img` holding the MT7925 firmware from `FW_DIR` (default `/lib/firmware/mediatek/mt7925`). Output in `$W/out` (default `~/akuma-yoga7`) |
| `install.sh` | root on yoga7: copies `out/` to `/boot/efi/EFI/akuma/` (refuses if the 539 MiB-free ESP would run short), embeds `grub.cfg` into a standalone `grubx64.efi`, adds the systemd-boot entry `akuma.conf`. Arms nothing; Pop stays the default |
| `install-p5.sh` | root on yoga7: copies `root.img`'s files into p5. Refuses unless p5's start, length and PARTUUID are the ones measured 2026-11-28, it is unmounted ext2, and empty (`FORCE=1` copies over an existing tree). Keeps the user's filesystem: no mkfs, dd or resize |
| `rootfs/` | layered onto `root.img` by `build.sh`: `klog` and `powersave` (powersaved, the backlight dim) enabled |
| `arm.sh [n]` | root on yoga7: boot GRUB entry `n` (default 0) once, then Pop again on any reset |
| `grub.cfg` | 9: **herdr + kiosk** (kiosk in herdr's right pane, `herdr-kiosk.conf`); 8: **kiosk** (`kiosk.conf` instead of the console: Chromium on the panel, `autoreboot`; `docs/archive/KIOSK_RS_WGPU_FRAMEBUFFER.md`); 0: wifi W1 on p5 (`mt7925`, `nosmp fbverbose`, klog); 1: plain, p5; 2: wifi W1, RAM root; 3: **unattended** (console, klog, `autoreboot`: resets to Pop after `/etc/yoga7/autoreboot.delay` s, default 90); 4: the self-test kernel; 5: back to Pop; 6: **unattended wifi** (`mt7925wifi`, herd's `wifi auto` and sshd on 2222, `autoreboot`); 7: **everyday wifi**: splash, console, sshd, `wifi auto`, stays up |
| `cycle.py [entry]` | workstation: one loop cycle — kernel and `grub.cfg` to the ESP (md5-checked), `rootfs/` onto p5, arm (default entry 3), wait for Pop, print the boot's `[mt7925]` lines from p5. `--wait`, `--show` resume a cycle. First run 2026-11-28: boot 3, Pop back ~30 s after the reset |
| `w0-trace.sh` | wifi stage W0: records Linux's `mt7925e` loading the MT7925 (`sh w0-trace.sh`, mmiotrace) and joining (`JOIN=1`, mt76 tracepoints + command probes). Detaches itself, puts the network back on every exit path, and redacts keys and network names. `--check` changes nothing. Results: `docs/archive/AKUMA_WIFI_MT7925.md` § 8 |

W1 on the metal (the install is the user's step):

```bash
FW_DIR=~/.akuma/yoga7-w0/fw sh overlays/yoga7/build.sh      # workstation, ~/akuma-yoga7/out
# copy ~/akuma-yoga7/out and overlays/yoga7/*.sh, grub.cfg to yoga7, then as root there:
OUT=/root/akuma-yoga7/out sh install-p5.sh && OUT=/root/akuma-yoga7/out sh install.sh && sh arm.sh 0
```

Expect `[mt7925] fw ready: rev 0x79250000, patch <build>, ram <build>` and `[mt7925] mac ..` on the
panel and in p5's `/var/log/ryzen/klog-*.all`, then `card handed back to its firmware`. A failure line names the stage
(`docs/archive/AKUMA_WIFI_MT7925.md` § 10).

Over wifi (entry 6), from the workstation:

```bash
python3 overlays/yoga7/cycle.py 6 --delay 420     # boot it; ~40 s after Pop goes, Akuma is joined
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
