#!/usr/bin/env bash
# Assemble the install tree (rooted at "$1/usr") shared by every package format:
# the Arch prebuilt tarball, the .deb and the .rpm. Run from the repo root, after
# `cargo build --release`. Keeps the layout identical across distros so a glitch
# in one format can't silently diverge from the others.
set -euo pipefail

stage="${1:?usage: stage-tree.sh <stage-dir>}"

install -Dm755 rust/target/release/bigtube "$stage/usr/bin/bigtube"

install -Dm644 rust/packaging/io.bigtube.BigTube.desktop \
  "$stage/usr/share/applications/io.bigtube.BigTube.desktop"
install -Dm644 rust/packaging/io.bigtube.BigTube.metainfo.xml \
  "$stage/usr/share/metainfo/io.bigtube.BigTube.metainfo.xml"

# The 512x512 PNG is generated from the SVG at packaging time, so the repo
# keeps a single icon source (assets/bigtube.svg) and the PNG can never go
# stale against it. Prefer rsvg-convert; fall back to gdk-pixbuf-thumbnailer
# (which needs librsvg's SVG loader installed to read the SVG).
icon_png="$(mktemp --suffix=.png)"
trap 'rm -f "$icon_png"' EXIT
if command -v rsvg-convert >/dev/null 2>&1; then
  rsvg-convert -w 512 -h 512 assets/bigtube.svg -o "$icon_png"
elif command -v gdk-pixbuf-thumbnailer >/dev/null 2>&1; then
  if ! gdk-pixbuf-thumbnailer -s 512 assets/bigtube.svg "$icon_png"; then
    echo "erro: gdk-pixbuf-thumbnailer não conseguiu gerar o PNG 512 do ícone a partir de assets/bigtube.svg (provavelmente falta o loader SVG do librsvg; instale librsvg2-common/librsvg2 ou o rsvg-convert)" >&2
    exit 1
  fi
else
  echo "erro: nenhum rasterizador SVG encontrado para gerar o PNG 512 do ícone; instale o rsvg-convert (librsvg) ou o gdk-pixbuf-thumbnailer com o loader SVG do librsvg" >&2
  exit 1
fi

install -Dm644 "$icon_png" \
  "$stage/usr/share/icons/hicolor/512x512/apps/bigtube.png"
install -Dm644 assets/bigtube.svg \
  "$stage/usr/share/icons/hicolor/scalable/apps/bigtube.svg"
# Also install the icon under the app ID so the window icon (which KDE and others
# resolve by app_id) shows up, not just the launcher icon.
install -Dm644 "$icon_png" \
  "$stage/usr/share/icons/hicolor/512x512/apps/io.bigtube.BigTube.png"
install -Dm644 assets/bigtube.svg \
  "$stage/usr/share/icons/hicolor/scalable/apps/io.bigtube.BigTube.svg"

for po in po/*.po; do
  [ -e "$po" ] || continue
  lang="$(basename "$po" .po)"
  install -d "$stage/usr/share/locale/$lang/LC_MESSAGES"
  msgfmt "$po" -o "$stage/usr/share/locale/$lang/LC_MESSAGES/bigtube.mo"
done

install -Dm644 LICENSE "$stage/usr/share/licenses/bigtube/LICENSE"
