# overlays/yoga7

Staging for Akuma on yoga7, the Lenovo Yoga Slim 7 14AGP11 at `192.168.1.183`
(`docs/archive/AKUMA_YOGA7.md`). It will grow into a copy of `overlays/ryzen/`
(stage, QEMU rehearsal, install, one-shot boot) once the disk is prepared.

| file | |
|---|---|
| `w0-trace.sh` | wifi stage W0: records Linux's `mt7925e` loading the MT7925 (`sh w0-trace.sh`, mmiotrace) and joining (`JOIN=1`, mt76 tracepoints + command probes). Detaches itself, puts the network back on every exit path, and redacts keys and network names. `--check` changes nothing. Results: `docs/archive/AKUMA_WIFI_MT7925.md` § 8 |

Run it from the workstation:

```bash
python3 -c 'import subprocess; print(subprocess.run(["ssh","root@192.168.1.183",
  "cat > /root/w0-trace.sh && sh /root/w0-trace.sh"], input=open("overlays/yoga7/w0-trace.sh").read(),
  capture_output=True, text=True).stdout)'
```

Fetch a run as a tar (`tar -C /var/tmp/akuma-w0 -cf - <run>` over the same ssh), to `~/.akuma/yoga7-w0/`.
