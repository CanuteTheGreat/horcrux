#!/usr/bin/env bash
# test-console-linux-install.sh DIST_DIR [IMAGE...]
# Install the Horcrux Console Linux packages from DIST_DIR (ci/build-console-linux.sh output) into CLEAN
# distribution containers with the distribution's own package manager, the way a user would, and check:
# the package resolves its dependencies from the distribution's repositories, the program runs
# (--version), the system H.264 decoder decodes the built-in test stream (--self-test), the menu entry is
# valid and registers the horcrux-console:// handler, the icon is installed, and removal leaves nothing behind.
# The portable tarball is checked as an unprivileged user (install.sh into ~/.local, uninstall).
# Containers are created and fed with `docker cp` (works from inside a CI job container that talks to the
# host's Docker daemon, where bind mounts would name host paths).
# Default images: debian:12 debian:13 ubuntu:22.04 ubuntu:24.04 fedora:42 fedora:43 (amd64 and arm64 alike).
set -euo pipefail
dist=$(cd "${1:?usage: test-console-linux-install.sh DIST_DIR [IMAGE...]}" && pwd); shift
images=("$@"); [ ${#images[@]} -gt 0 ] || images=(debian:12 debian:13 ubuntu:22.04 ubuntu:24.04 fedora:42 fedora:43)
deb=$(ls "$dist"/horcrux-console_*.deb | head -1); rpm=$(ls "$dist"/horcrux-console-*.rpm | head -1)
tgz=$(ls "$dist"/horcrux-console-*-linux-*.tar.gz | head -1)
fail=0; tag="hxc-inst-$$"
cleanup() { docker ps -aq --filter "name=$tag" | xargs -r docker rm -f >/dev/null 2>&1 || true; }
trap cleanup EXIT
run_in() { # image script files...
  local img=$1 script=$2; shift 2
  local c="$tag-$(echo "$img" | tr ':/.' '---')"
  docker rm -f "$c" >/dev/null 2>&1 || true
  docker pull -q "$img" >/dev/null
  docker create --name "$c" "$img" sh /t/test.sh >/dev/null
  local tmp; tmp=$(mktemp -d); cp "$script" "$tmp/test.sh"; for f in "$@"; do cp "$f" "$tmp/"; done
  docker cp "$tmp/." "$c:/t"; rm -rf "$tmp"
  if docker start -a "$c"; then echo "ok - $img"; else echo "FAIL - $img"; fail=1; fi
  docker rm -f "$c" >/dev/null
}
s=$(mktemp)
cat > "$s" <<'T'
set -eu
cd /t
step() { echo "--- $*"; }
if command -v apt-get >/dev/null; then
  export DEBIAN_FRONTEND=noninteractive
  apt-get update -qq >/dev/null
  step "apt install ./horcrux-console_*.deb (dependencies from the distribution)"
  apt-get install -y -qq --no-install-recommends ./horcrux-console_*.deb >/tmp/apt.log 2>&1 || { tail -20 /tmp/apt.log; exit 1; }
  apt-get install -y -qq --no-install-recommends desktop-file-utils >/dev/null 2>&1
  remove() { apt-get purge -y -qq horcrux-console >/dev/null; }
else
  step "dnf install ./horcrux-console-*.rpm (dependencies from the distribution)"
  dnf install -y -q ./horcrux-console-*.rpm desktop-file-utils >/tmp/dnf.log 2>&1 || { tail -20 /tmp/dnf.log; exit 1; }
  remove() { dnf remove -y -q horcrux-console >/dev/null; }
fi
step version; horcrux-console --version
step "self-test (system H.264 decoder)"; horcrux-console --self-test
step "menu entry"; desktop-file-validate /usr/share/applications/horcrux-console.desktop
grep -q '^MimeType=x-scheme-handler/horcrux-console;' /usr/share/applications/horcrux-console.desktop
test -s /usr/share/icons/hicolor/256x256/apps/horcrux-console.png
test -s /usr/share/horcrux-console/console.toml.example
step "remove"; remove
test ! -e /usr/bin/horcrux-console && test ! -e /usr/share/applications/horcrux-console.desktop
echo "package install, self-test, menu entry, removal OK"
T
for img in "${images[@]}"; do
  case "$img" in fedora*|rocky*|alma*|centos*) run_in "$img" "$s" "$rpm";; *) run_in "$img" "$s" "$deb";; esac
done
# portable tarball as an unprivileged user (Debian: libavcodec and libasound2 from the distribution)
cat > "$s" <<'T'
set -eu
export DEBIAN_FRONTEND=noninteractive
apt-get update -qq >/dev/null && apt-get install -y -qq --no-install-recommends libavcodec59 libasound2 >/dev/null
useradd -m tester; cp /t/horcrux-console-*.tar.gz /home/tester/; chown tester /home/tester/*.tar.gz
su tester -c 'set -eu; cd ~; tar -xzf horcrux-console-*.tar.gz; d=$(ls -d horcrux-console-*-linux-*/)
  ./"$d"bin/horcrux-console --self-test
  ./"$d"install.sh
  ~/.local/bin/horcrux-console --version
  grep -q "^Exec=$HOME/.local/bin/horcrux-console %u" ~/.local/share/applications/horcrux-console.desktop
  test -s ~/.local/share/icons/hicolor/128x128/apps/horcrux-console.png
  ./"$d"install.sh --uninstall
  test ! -e ~/.local/bin/horcrux-console'
echo "portable tarball: run in place, install.sh, uninstall OK"
T
run_in debian:12 "$s" "$tgz"
rm -f "$s"
exit $fail
