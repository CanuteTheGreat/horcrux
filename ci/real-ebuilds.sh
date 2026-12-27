#!/bin/bash
# Print the paths of the REAL ebuilds of the given files or globs: the alias ebuilds (first line `# horcrux-alias`, ci/overlay-aliases.py) are left out.
# Shell twin of build/live-iso/common/tests/overlay_ebuilds.py; use it wherever a script loops over horcrux-bin-*.ebuild / horcrux-release-*.ebuild.
#   for f in $(ci/real-ebuilds.sh "$dir"/horcrux-bin-*.ebuild); do ...
for f in "$@"; do
  [ -f "$f" ] || continue
  head -c 512 "$f" | grep -q '^[[:space:]]*# horcrux-alias' && continue
  printf '%s\n' "$f"
done
