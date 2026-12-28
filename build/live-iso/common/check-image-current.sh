#!/bin/sh
# Image build gate: right after the build, how many packages would the installer's update merge? On the day of the build: (almost) none.
# The installer (liveinst/pkgupdate.py) merges what changed since the image was built; an image whose base is already out of date makes every
# install download and merge the system again (run 64429: 204 packages, hours on a small ARM box). Red above PENDING_MAX (default 10).
# Counts the same plan as the installer: --update --newuse --changed-use --deep @world, binaries or sources, --rebuilt-binaries=n.
set -u
max=${PENDING_MAX:-10}
out=$(emerge -p --update --newuse --changed-use --deep --with-bdeps=n --rebuilt-binaries=n --color=n --nospinner @world 2>&1); rc=$?
n=$(printf '%s\n' "$out" | grep -c '^\[\(binary\|ebuild\)')
echo "image-current: $n package(s) the installer would merge right after the build (limit $max)"
if [ "$n" -gt "$max" ]; then
    printf '%s\n' "$out" | grep '^\[\(binary\|ebuild\)' | head -40 | cut -c1-160
    echo "image-current: FAILED: the image is not current (stale base layer or tree?)"; exit 1
fi
[ "$rc" -eq 0 ] || { echo "image-current: emerge -p failed (rc=$rc)"; printf '%s\n' "$out" | tail -15; exit 1; }
