#!/bin/sh
# Horcrux Console portable tarball: install for the current user (default) or
# system-wide, register the menu entry and the horcrux-console:// link handler.
#   ./install.sh                 -> ~/.local (no root needed)
#   sudo ./install.sh --prefix /usr/local
#   ./install.sh --uninstall [--prefix P]
# Prefer your distribution's package (.deb / .rpm / Gentoo app-emulation/
# horcrux-console-bin) where one exists: it is upgraded with the system.
# The program itself runs from this directory too: ./bin/horcrux-console
set -eu
here=$(cd "$(dirname "$0")" && pwd)
prefix="${HOME}/.local"; uninstall=0
while [ $# -gt 0 ]; do
  case "$1" in
    --prefix) prefix=$2; shift 2;;
    --uninstall) uninstall=1; shift;;
    -h|--help) sed -n '2,10p' "$0"; exit 0;;
    *) echo "unknown argument: $1" >&2; exit 64;;
  esac
done
apps="$prefix/share/applications"; icons="$prefix/share/icons/hicolor"
files="bin/horcrux-console share/applications/horcrux-console.desktop share/horcrux-console/console.toml.example"
refresh() {
  command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q "$apps" 2>/dev/null || true
  command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t -f "$icons" 2>/dev/null || true
}
if [ "$uninstall" = 1 ]; then
  for f in $files; do rm -f "$prefix/$f"; done
  rm -f "$icons"/*/apps/horcrux-console.png
  rmdir "$prefix/share/horcrux-console" 2>/dev/null || true
  refresh; echo "Horcrux Console removed from $prefix"; exit 0
fi
for f in $files; do mkdir -p "$(dirname "$prefix/$f")"; cp -f "$here/$f" "$prefix/$f"; done
chmod 755 "$prefix/bin/horcrux-console"
for d in "$here"/share/icons/hicolor/*/apps; do
  s=$(basename "$(dirname "$d")"); mkdir -p "$icons/$s/apps"; cp -f "$d/horcrux-console.png" "$icons/$s/apps/"
done
# the menu entry must find the program even when $prefix/bin is not on PATH
sed -i "s|^Exec=horcrux-console |Exec=$prefix/bin/horcrux-console |" "$apps/horcrux-console.desktop"
refresh
command -v xdg-mime >/dev/null 2>&1 && xdg-mime default horcrux-console.desktop x-scheme-handler/horcrux-console 2>/dev/null || true
echo "Horcrux Console installed in $prefix (menu entry + horcrux-console:// links)."
"$prefix/bin/horcrux-console" --self-test || echo "WARNING: no working H.264 decoder yet: install FFmpeg's libavcodec (see README)."
