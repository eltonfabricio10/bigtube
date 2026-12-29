#!/usr/bin/env bash
# Build a self-contained BigTube AppImage from an already-staged install tree.
#
# Usage (from the repo root, after `cargo build --release`):
#   bash rust/packaging/stage-tree.sh /tmp/stage
#   bash rust/packaging/build-appimage.sh /tmp/stage "$VERSION"
#
# Bundles GTK4/libadwaita via linuxdeploy + its gtk plugin; libmpv (the
# preview engine, linked directly) and its ffmpeg/libplacebo dependencies
# are deployed by linuxdeploy following the binary's DT_NEEDED, so the
# AppImage runs on any reasonably current x86_64 glibc system without
# installing GTK or mpv from the distro. yt-dlp/deno are still fetched at runtime into the user's
# data dir, so they are intentionally NOT bundled.
set -euo pipefail

stage="${1:?usage: build-appimage.sh <stage-dir> <version>}"
version="${2:?usage: build-appimage.sh <stage-dir> <version>}"
appid="io.bigtube.BigTube"

workdir="${APPIMAGE_WORKDIR:-$PWD/.appimage}"
tools="$workdir/tools"
appdir="$workdir/AppDir"
mkdir -p "$tools"
rm -rf "$appdir"
mkdir -p "$appdir"
cp -a "$stage/usr" "$appdir/usr"

# The shared FFmpeg libraries used by libmpv do not include the command-line
# tools yt-dlp needs for merging, metadata and conversion.
ffmpeg_bin=$(command -v ffmpeg) || { echo "ERROR: ffmpeg is required" >&2; exit 1; }
ffprobe_bin=$(command -v ffprobe) || { echo "ERROR: ffprobe is required" >&2; exit 1; }

# Fetch linuxdeploy and the GTK plugin (cached in $tools).
fetch() {
  local url="$1" out="$tools/$2"
  [ -f "$out" ] || { echo "downloading $2"; curl -fsSL -o "$out" "$url"; }
  chmod +x "$out"
}
# linuxdeploy ships as a release AppImage; the plugins are raw scripts in their
# repos (no release asset), so pull those from the default branch.
gh="https://github.com/linuxdeploy"
raw="https://raw.githubusercontent.com/linuxdeploy"
fetch "$gh/linuxdeploy/releases/download/continuous/linuxdeploy-x86_64.AppImage" linuxdeploy
fetch "$raw/linuxdeploy-plugin-gtk/master/linuxdeploy-plugin-gtk.sh" linuxdeploy-plugin-gtk.sh
# The GTK plugin may export X11 explicitly on Wayland, which prevents GTK 4
# applications from using the native Wayland backend on affected distributions.
# Remove the forced backend from the downloaded plugin before creating the AppDir.
sed -i -E '/^[[:space:]]*export[[:space:]]+GDK_BACKEND=(x11|X11)([[:space:]]|$)/d' \
  "$tools/linuxdeploy-plugin-gtk.sh"
# GTK 4's module directory is optional. On a minimal Arch installation it
# may not exist until an input-method module is installed. The upstream
# plugin otherwise tries to copy it unconditionally and aborts the bundle.
sed -i 's#^[[:space:]]*copy_lib_tree "\$gtk4_libdir" "\$APPDIR/"#        [ ! -d "$gtk4_libdir" ] || copy_lib_tree "$gtk4_libdir" "$APPDIR/"#' \
  "$tools/linuxdeploy-plugin-gtk.sh"
# appimagetool packages the AppDir in a separate step (we package by hand so the
# RELR fixup below lands between deploy and packaging).
fetch "https://github.com/AppImage/appimagetool/releases/download/continuous/appimagetool-x86_64.AppImage" appimagetool

export PATH="$tools:$PATH"
# Nested AppImages (linuxdeploy, appimagetool) run without FUSE — works in CI.
export APPIMAGE_EXTRACT_AND_RUN=1
# Tell the GTK plugin we use GTK 4.
export DEPLOY_GTK_VERSION=4
# linuxdeploy bundles an old `strip` that chokes on modern `.relr.dyn` sections
# (glibc 2.36+ / recent binutils), aborting the build. Skip stripping — our own
# binary is already stripped by the release profile and the libs are system libs.
export NO_STRIP=1
export OUTPUT="BigTube-${version}-x86_64.AppImage"

# Deploy GTK + libmpv into the AppDir, but DON'T package yet — we package
# after the RELR fixup below.
"$tools/linuxdeploy" \
  --appdir "$appdir" \
  --desktop-file "$appdir/usr/share/applications/${appid}.desktop" \
  --icon-file "$appdir/usr/share/icons/hicolor/512x512/apps/bigtube.png" \
  --executable "$ffmpeg_bin" \
  --executable "$ffprobe_bin" \
  --plugin gtk

# ---------------------------------------------------------------------------
# Undo patchelf's RELR corruption.
#
# linuxdeploy runs `patchelf --set-rpath` on every bundled lib/helper to make
# them find each other. patchelf 0.18 mangles ELF objects that use RELR
# (relative-relocation) sections — the default on glibc>=2.36 distros (Arch,
# Ubuntu 23.10+, Fedora 38+). The result segfaults inside ld-linux during
# relocation, *before* main(), so the AppImage won't even start on those hosts.
#
# Fix: restore every RELR object to its pristine system copy (byte-identical to
# what linuxdeploy bundled, minus the broken rpath) and let an AppRun hook set
# LD_LIBRARY_PATH so they still find their bundled deps on any host.
# ---------------------------------------------------------------------------
echo "restoring RELR objects mangled by patchelf..."
declare -A SYSLIB
while IFS= read -r p; do
  b=$(basename "$p"); [ -n "${SYSLIB[$b]:-}" ] || SYSLIB[$b]="$p"
done < <(find /usr/lib /usr/lib64 /lib /lib64 -xtype f \
           -name '*.so*' 2>/dev/null)
restored=0
while IFS= read -r obj; do
  readelf -d "$obj" 2>/dev/null | grep -q '(RELR)' || continue
  src="${SYSLIB[$(basename "$obj")]:-}"
  [ -n "$src" ] || continue            # no system twin (e.g. our own binary) -> leave it
  cp -f --no-preserve=mode "$(readlink -f "$src")" "$obj" && restored=$((restored+1))
done < <(find "$appdir/usr/lib" -type f -name '*.so*')
echo "  restored $restored objects"

# Keep the original executables after linuxdeploy has collected their
# dependencies. This also avoids patchelf RELR corruption in the executables.
install -Dm755 "$ffmpeg_bin" "$appdir/usr/bin/ffmpeg"
install -Dm755 "$ffprobe_bin" "$appdir/usr/bin/ffprobe"

# Bundle libmpv and its media dependencies explicitly. linuxdeploy follows
# DT_NEEDED, but its excludelist may skip ffmpeg-family libraries, and a
# missing libmpv.so.2 would keep the AppImage from starting at all (the
# binary links it directly). Copy what is absent; never overwrite a lib
# linuxdeploy already deployed.
for lib in libmpv.so.2 libavcodec.so.* libavformat.so.* libavutil.so.* \
           libavfilter.so.* libswscale.so.* libswresample.so.* \
           libplacebo.so.* libass.so.* libuchardet.so.* libbluray.so.* \
           libdvdnav.so.* libdvdread.so.* libvulkan.so.1; do
  ls "$appdir"/usr/lib/$lib >/dev/null 2>&1 && continue
  src=$(find /usr/lib /usr/lib64 /lib /lib64 -name "$lib" -print -quit 2>/dev/null)
  if [ -n "$src" ]; then
    cp -f --no-preserve=mode "$(readlink -f "$src")" "$appdir/usr/lib/$(basename "$src")"
    echo "bundled $(basename "$src") from $src"
  fi
done
if ! ls "$appdir"/usr/lib/libmpv.so.2 >/dev/null 2>&1; then
  echo "ERROR: libmpv.so.2 not bundled; AppImage would not start" >&2
  exit 1
fi

# Bundle libwayland-client from the build system. linuxdeploy excludes it
# (it is on the AppImage excludelist as a host library), but the bundled
# GTK 4.18 then talks to the host's much newer libwayland-client through
# the bundled libffi and segfaults in gtk_init on current Arch/Wayland
# hosts (measured 2026-12-18, BigTube 2.4.58/2.4.59). Shipping the client
# library that matches the bundled GTK keeps the whole stack one vintage;
# the protocol itself is stable across versions.
for lib in libwayland-client.so.0; do
  src=$(find /usr/lib /usr/lib64 /lib /lib64 -name "$lib" -print -quit 2>/dev/null)
  if [ -n "$src" ]; then
    cp -f --no-preserve=mode "$(readlink -f "$src")" "$appdir/usr/lib/$lib"
    echo "bundled $lib from $src"
  else
    echo "WARNING: $lib not found on build system; AppImage may crash on Wayland" >&2
  fi
done

# Build the linux-dmabuf v6 workaround interposer (see appimage-wlfix.c):
# the bundled GTK (< 4.20) segfaults in gtk_init on compositors offering
# zwp_linux_dmabuf_v1 v6. The AppRun hook below LD_PRELOADs it.
script_dir=$(cd "$(dirname "$0")" && pwd)
cc -shared -fPIC -O2 -o "$appdir/usr/lib/bigtube-wlfix.so" \
  "$script_dir/appimage-wlfix.c" -ldl
echo "built bigtube-wlfix.so"

# Bundle the WebP pixbuf loader. The trixie gdk-pixbuf decodes JPEG/PNG
# built in but has no WebP decoder, and most YouTube covers arrive as
# WebP -- in the AppImage they silently failed to decode and rows showed
# no cover (measured 2026-12-18). The app now also rewrites cover URLs
# to JPEG, but shipping the decoder makes WebP work everywhere else too.
webp_loader=$(find /usr/lib /usr/lib64 /lib /lib64 \
  -name 'libpixbufloader-webp.so' -print -quit 2>/dev/null)
if [ -z "$webp_loader" ] && command -v apt-get >/dev/null 2>&1; then
  apt-get install -y --no-install-recommends webp-pixbuf-loader >/dev/null 2>&1 || true
  webp_loader=$(find /usr/lib /usr/lib64 /lib /lib64 \
    -name 'libpixbufloader-webp.so' -print -quit 2>/dev/null)
fi
if [ -n "$webp_loader" ]; then
  loaders_dir="$appdir/usr/lib/gdk-pixbuf-2.0/2.10.0/loaders"
  mkdir -p "$loaders_dir"
  cp -f --no-preserve=mode "$(readlink -f "$webp_loader")" "$loaders_dir/"
  for lib in libwebp.so.7 libwebpmux.so.3 libwebpdemux.so.2; do
    src=$(find /usr/lib /usr/lib64 /lib /lib64 -name "$lib" -print -quit 2>/dev/null)
    [ -n "$src" ] && cp -f --no-preserve=mode "$(readlink -f "$src")" "$appdir/usr/lib/$lib"
  done
  cache="$appdir/usr/lib/gdk-pixbuf-2.0/2.10.0/loaders.cache"
  if [ -f "$cache" ] && ! grep -q 'libpixbufloader-webp' "$cache"; then
    cat >> "$cache" <<'CACHE'
"libpixbufloader-webp.so"
"webp" 5 "gdk-pixbuf" "WebP" "LGPL"
"image/webp" ""
"webp" ""
"RIFF    WEBP" "xxxx    xxxx" 100
CACHE
  fi
  echo "bundled WebP pixbuf loader from $webp_loader"
else
  echo "WARNING: libpixbufloader-webp.so not found; WebP covers will not decode" >&2
fi

# Bundle the Adwaita icon theme. linuxdeploy doesn't bundle icon themes, so a
# libadwaita app loses its symbolic icons (window controls, etc.) on hosts that
# don't ship Adwaita. Copy it (and a hicolor index) into the AppDir.
mkdir -p "$appdir/usr/share/icons"
for theme in Adwaita hicolor; do
  src="/usr/share/icons/$theme"
  [ -d "$src" ] && cp -an "$src" "$appdir/usr/share/icons/" 2>/dev/null || true
done
command -v gtk-update-icon-cache >/dev/null 2>&1 \
  && gtk-update-icon-cache -qtf "$appdir/usr/share/icons/Adwaita" 2>/dev/null || true

# Runtime env so the pristine (rpath-less) libs resolve.
cat > "$appdir/apprun-hooks/zz-bigtube-fixup.sh" <<EOF
export PATH="\$APPDIR/usr/bin:\$PATH"
export LD_LIBRARY_PATH="\$APPDIR/usr/lib:\$APPDIR/usr/lib/x86_64-linux-gnu\${LD_LIBRARY_PATH:+:\$LD_LIBRARY_PATH}"
# BigTube is a libadwaita app. linuxdeploy's gtk hook forces GTK_THEME=Adwaita:<variant>,
# which layers the legacy GTK Adwaita CSS on top of libadwaita's own stylesheet and
# renders broken/ugly. Unset it so libadwaita styles natively (it still picks up
# light/dark from the desktop portal, which the gtk hook already queried).
unset GTK_THEME
# Cap the linux-dmabuf bind at v5 for the bundled GTK (appimage-wlfix.c).
export LD_PRELOAD="\$APPDIR/usr/lib/bigtube-wlfix.so\${LD_PRELOAD:+:\$LD_PRELOAD}"
EOF
# Make sure the hook is sourced by AppRun.
if ! grep -q zz-bigtube-fixup "$appdir/AppRun"; then
  sed -i 's#\(source "\$this_dir"/apprun-hooks/"linuxdeploy-plugin-gtk.sh"\)#\1\nsource "$this_dir"/apprun-hooks/"zz-bigtube-fixup.sh"#' "$appdir/AppRun"
fi

if ! grep -q zz-bigtube-fixup "$appdir/AppRun"; then
  echo "ERROR: AppRun did not include the BigTube runtime hook" >&2
  exit 1
fi

# Check the bundled tools with the same library paths used at runtime.
for tool in ffmpeg ffprobe; do
  PATH="$appdir/usr/bin:$PATH" \
  LD_LIBRARY_PATH="$appdir/usr/lib:$appdir/usr/lib/x86_64-linux-gnu${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}" \
    "$appdir/usr/bin/$tool" -version >/dev/null
done

# Package the fixed AppDir.
ARCH=x86_64 "$tools/appimagetool" "$appdir" "$OUTPUT"

echo "built: $OUTPUT"
ls -lh "$OUTPUT"
