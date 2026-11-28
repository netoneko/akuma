# overlays/yoga7

Staging for Akuma on yoga7, the Lenovo Yoga Slim 7 14AGP11 at `192.168.1.183`
(`docs/archive/AKUMA_YOGA7.md`), cut down from `overlays/ryzen/`. RAM root only: Akuma has no
partition on yoga7 yet, so every boot runs from `root.img` on the ESP and nothing persists.

| file | |
|---|---|
| `build.sh` | anywhere with Rust (yoga7 has none, so the workstation): clones `BRANCH` (default `yoga7`, from `REPO`), builds the `no-tests` and self-test kernels with every driver, makes a 256 MiB `root.img` holding the MT7925 firmware from `FW_DIR` (default `/lib/firmware/mediatek/mt7925`). Output in `$W/out` (default `~/akuma-yoga7`) |
| `install.sh` | root on yoga7: copies `out/` to `/boot/efi/EFI/akuma/` (refuses if the 539 MiB-free ESP would run short), embeds `grub.cfg` into a standalone `grubx64.efi`, adds the systemd-boot entry `akuma.conf`. Arms nothing; Pop stays the default |
| `arm.sh [n]` | root on yoga7: boot GRUB entry `n` (default 0) once, then Pop again on any reset |
| `grub.cfg` | 0: wifi W1 (`mt7925`, `nosmp fbverbose`); 1: plain RAM root; 2: the self-test kernel; 3: back to Pop |
| `w0-trace.sh` | wifi stage W0: records Linux's `mt7925e` loading the MT7925 (`sh w0-trace.sh`, mmiotrace) and joining (`JOIN=1`, mt76 tracepoints + command probes). Detaches itself, puts the network back on every exit path, and redacts keys and network names. `--check` changes nothing. Results: `docs/archive/AKUMA_WIFI_MT7925.md` § 8 |

W1 on the metal (the install is the user's step):

```bash
FW_DIR=~/.akuma/yoga7-w0/fw sh overlays/yoga7/build.sh      # workstation, ~/akuma-yoga7/out
# copy ~/akuma-yoga7/out and overlays/yoga7/*.sh, grub.cfg to yoga7, then as root there:
OUT=/root/out sh install.sh && sh arm.sh 0
```

Expect `[mt7925] fw ready: rev 0x79250000, patch <build>, ram <build>` and `[mt7925] mac ..` on the
panel, then `card handed back to its firmware`. A failure line names the stage
(`docs/archive/AKUMA_WIFI_MT7925.md` § 10).

`w0-trace.sh`, run from the workstation:

```bash
python3 -c 'import subprocess; print(subprocess.run(["ssh","root@192.168.1.183",
  "cat > /root/w0-trace.sh && sh /root/w0-trace.sh"], input=open("overlays/yoga7/w0-trace.sh").read(),
  capture_output=True, text=True).stdout)'
```

Fetch a run as a tar (`tar -C /var/tmp/akuma-w0 -cf - <run>` over the same ssh), to `~/.akuma/yoga7-w0/`.
