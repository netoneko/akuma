#!/bin/sh
# Build /root/servo-root for the yoga7 from an official Servo nightly (a glibc binary): servoshell and its resources,
# the workstation's glibc loader and every library servoshell and Mesa's software EGL need, so it runs on Akuma's
# musl root without touching it. kiosk-servo runs it.
#
#   sh overlays/yoga7/servo-bundle.sh OUT [servo-x86_64-linux-gnu.tar.gz]   # workstation (glibc, Mesa >= 24.3)
#
# Without a tarball it downloads the latest nightly (gh release download, servo/servo-nightly-builds) and checks
# its sha256. Then copy OUT to the yoga7 as /root/servo-root (tar over ssh). PATCHELF names patchelf when it is not
# on PATH (`pip install --target DIR patchelf` gives one).
#
# The bundle keeps Akuma's own /lib and /usr/lib out of the glibc loader's search: servoshell's interpreter and
# RUNPATH name the bundle, and kiosk-servo sets LD_LIBRARY_PATH for what Mesa and winit dlopen.
set -eu
OUT=${1:?usage: servo-bundle.sh OUT [tarball]}
TAR=${2:-}
R=/root/servo-root
PATCHELF=${PATCHELF:-patchelf}
SYS=/usr/lib/x86_64-linux-gnu

work=$(mktemp -d)
trap 'rm -rf "$work"' EXIT
if [ -z "$TAR" ]; then
    gh release download --repo servo/servo-nightly-builds -D "$work" -p 'servo-x86_64-linux-gnu.tar.gz*'
    (cd "$work" && sha256sum -c servo-x86_64-linux-gnu.tar.gz.sha256)
    TAR=$work/servo-x86_64-linux-gnu.tar.gz
fi

rm -rf "$OUT"
mkdir -p "$OUT/lib/dri" "$OUT/share/glvnd/egl_vendor.d"
tar -C "$OUT" -xzf "$TAR"                     # -> $OUT/servo/{servoshell,resources}

# What is loaded at run time, not linked: Mesa's EGL vendor and its software driver, xkbcommon (winit).
# libEGL/libGLESv2/libGLdispatch are glvnd's dispatchers, which surfman opens by name.
dlopened="$SYS/libEGL.so.1 $SYS/libGLESv2.so.2 $SYS/libGLdispatch.so.0 $SYS/libEGL_mesa.so.0 $SYS/libxkbcommon.so.0 $SYS/libwayland-client.so.0 $SYS/libwayland-cursor.so.0 $SYS/libwayland-egl.so.1"
for d in swrast_dri.so kms_swrast_dri.so; do
    [ -e "$SYS/dri/$d" ] && cp -L "$SYS/dri/$d" "$OUT/lib/dri/" && dlopened="$dlopened $SYS/dri/$d"
done
# Every library those need, by the workstation's resolution (ldd lists the loader with a path of its own).
for f in "$OUT/servo/servoshell" $dlopened; do
    ldd "$f" | awk '/=> \//{print $3} /^\t\/lib64\//{print $1}'
done | sort -u > "$work/libs"
while read -r lib; do cp -L "$lib" "$OUT/lib/"; done < "$work/libs"
for f in $dlopened; do cp -L "$f" "$OUT/lib/"; done
cp -L /lib64/ld-linux-x86-64.so.2 "$OUT/lib/"

# glvnd: the Mesa vendor by absolute path, so it never searches.
printf '{ "file_format_version": "1.0.0", "ICD": { "library_path": "%s/lib/libEGL_mesa.so.0" } }\n' "$R" \
    > "$OUT/share/glvnd/egl_vendor.d/50_mesa.json"

# What a bare Akuma root may not have: a CA bundle (rustls reads SSL_CERT_FILE) and fonts with a fontconfig file of
# their own (FONTCONFIG_FILE); kiosk-servo points at both. DejaVu is under the Bitstream Vera licence; Droid Sans
# Fallback (Apache-2.0) covers CJK, which fontconfig falls back to for glyphs DejaVu lacks.
cp -L /etc/ssl/certs/ca-certificates.crt "$OUT/share/ca-certificates.crt"
mkdir -p "$OUT/share/fonts"
cp -L /usr/share/fonts/truetype/dejavu/DejaVuSans*.ttf /usr/share/fonts/truetype/dejavu/DejaVuSerif*.ttf \
    /usr/share/fonts/truetype/droid/DroidSansFallbackFull.ttf "$OUT/share/fonts/"
cat > "$OUT/share/fonts.conf" <<EOF
<?xml version="1.0"?>
<!DOCTYPE fontconfig SYSTEM "fonts.dtd">
<fontconfig>
  <dir>$R/share/fonts</dir>
  <cachedir>/tmp/fontconfig</cachedir>
  <alias><family>sans-serif</family><prefer><family>DejaVu Sans</family></prefer></alias>
  <alias><family>serif</family><prefer><family>DejaVu Serif</family></prefer></alias>
  <alias><family>monospace</family><prefer><family>DejaVu Sans Mono</family></prefer></alias>
</fontconfig>
EOF

"$PATCHELF" --set-interpreter "$R/lib/ld-linux-x86-64.so.2" --set-rpath "$R/lib" "$OUT/servo/servoshell"
echo "servo-bundle: $(wc -l < "$work/libs") libraries, $(du -sh "$OUT" | cut -f1) in $OUT"
