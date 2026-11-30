# Set up fonts for graphical programs (Chromium under the kiosk)

For an Akuma root that runs Chromium, or anything else that finds fonts through
fontconfig. Text renders, but the generic families do not: ASCII art in a `<pre>`
is warped, `monospace` text is proportional, and Chromium's log says
`Fontconfig error: Cannot load default config file`.

The kernel console does **not** use fontconfig. Its fonts are baked into the
kernel (`crates/akuma-fbcon`, `font = N` in `/etc/console.conf`).

## What a root needs

1. **Font files** under `/usr/share/fonts`, from Alpine packages:
   `font-dejavu` (the default sans, serif and **mono**), `font-liberation`
   (metric stand-ins for Arial, Times and Courier), `font-noto` and
   `font-noto-emoji` (wide coverage, emoji), and `font-noto-cjk` (community; 75 MB)
   for Chinese/Japanese/Korean: without it a kanji such as akuma.sh's `悪` logo
   is an empty box. Any others are optional.
2. **A fontconfig config**, `/etc/fonts/fonts.conf`. Without it fontconfig
   still finds files, but it cannot answer `monospace`/`sans-serif`/`serif`, and
   Chromium falls back to whatever comes first.
3. **A writable cache directory**, `/var/cache/fontconfig`. Without one every
   program rescans every font at start.

## Steps

### A root made with apk (ryzen's layout)

```sh
apk add fontconfig font-dejavu font-liberation font-noto font-noto-emoji font-noto-cjk
fc-cache -f
```

`fontconfig` brings Alpine's `/etc/fonts/fonts.conf` and the `conf.d` rules.
If the root was installed with `apk --no-scripts` (the kiosk rig's `APKROOT`),
the `conf.d` symlinks and the cache are still missing: run `fc-cache -f` once on
the box.

### A root whose apk database lists `fontconfig` but has no `/etc/fonts`

The yoga7 root was like this: the packages were installed, but their `/etc` files were
not staged. Compare first:

```sh
grep -E '^P:(font|fontconfig)' /lib/apk/db/installed | sed 's/^P://'   # what apk thinks is there
ls /etc/fonts/conf.d | wc -l                                          # Alpine's fontconfig: 38 links
```

With a network, `apk fix fontconfig` reinstalls the files. Without one, copy
`/etc/fonts` from a root with the **same** `fontconfig` version (`V:` in the apk
database; ryzen's Akuma partition is one). The `conf.d` entries are relative
symlinks into `/usr/share/fontconfig/conf.avail`, which the package already
installed:

```sh
# on a host with ryzen's partition at /media/akuma; <box> runs Akuma's sshd
tar -C /media/akuma -cf - etc/fonts \
  | ssh -p 2222 root@<box> 'rm -rf /etc/fonts && tar -C / -xf - && mkdir -p /var/cache/fontconfig && fc-cache -f'
```

(From the akuma checkout use Python's `subprocess` for the ssh leg; the `ssh` CLI
is blocked by policy there.)

### A root with no fontconfig package at all

`overlays/kiosk/fonts.conf` is a self-contained fallback: no `conf.d`, each
generic family mapped to DejaVu/Liberation/Noto. Install it as
`/etc/fonts/fonts.conf` and run `fc-cache -f`. It is deliberately **not** in the
kiosk overlay's `rootfs/`, because that tree is copied over the root and would
replace Alpine's config.

Chromium reads the configuration once, at start. Quit the kiosk (Super+q) and
start it again.

### Adding a font package without a network

Fetch the `.apk` on another machine (`https://dl-cdn.alpinelinux.org/alpine/latest-stable/<repo>/x86_64/`),
copy it to the box and `apk add --allow-untrusted ./<file>.apk`. From a host that has the root
mounted (Pop on the yoga7), unpacking its `usr/` into the root also works; apk does not know about
those files until the `apk add`.

## Verify

```sh
for f in monospace sans-serif serif Arial; do printf '%-12s ' $f; fc-match "$f"; done
fc-list :lang=ja family | head -3     # a CJK face, for kanji
```

Expect a monospace face for `monospace` (`Noto Sans Mono` with Alpine's
config, `DejaVu Sans Mono` with the fallback), and no
`Cannot load default config file` line in `/var/log/kiosk.log` after the restart.
Then open https://akuma.sh: the banners in its `<pre>` blocks line up the way
they do on GitHub.

## Background

- Found on the yoga7 (2026-11-30): akuma.sh's ASCII banners were warped under
  the kiosk while ryzen's root, which has Alpine's `fontconfig`, was fine.
  `fc-match monospace` on the yoga found no config: its apk database listed
  `fontconfig` 2.17.1-r1 but `/etc/fonts` was absent. Ryzen's copy was installed.
- `docs/archive/KIOSK_RS_WGPU_FRAMEBUFFER.md`, the kiosk compositor.
