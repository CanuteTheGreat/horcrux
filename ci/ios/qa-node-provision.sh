#!/bin/bash
# Prepare a Horcrux node as the iOS app's CI test node (run as root ON that node; any installed Horcrux node the macOS
# runner can reach over the network):
#   ci/ios/qa-node-provision.sh <user>      the new password is read from stdin (never an argument)
# - a system user that signs in through PAM, in the node's admin group (it creates/starts the QA VM, opens its
#   console and reads the session stats), with no home and no shell;
# - the QA guest's boot ISO: Tiny Core Linux (~25 MB, boots to an X desktop in 512 MB; GPL, downloaded here, not
#   shipped), in the node's images directory.
# Then store HXC_QA_NODE (https://host:port), HXC_QA_USER and HXC_QA_PASSWORD as secrets of the repository (Forgejo
# Actions secrets; secrets keep the address out of the public job logs). ci/ios/qa-node.py creates the VM itself.
set -euo pipefail
U=${1:?usage: $0 <user>  (password on stdin)}
IFS= read -r PW
[ -n "$PW" ] || { echo "empty password on stdin"; exit 1; }
GROUP=${HORCRUX_QA_GROUP:-horcrux-admin}
IMAGES=${HORCRUX_IMAGES:-/var/lib/horcrux/images}
getent group "$GROUP" >/dev/null || { echo "group $GROUP missing: is this a Horcrux node?"; exit 1; }
getent passwd "$U" >/dev/null || useradd -M -d /nonexistent -s /sbin/nologin -c "Horcrux iOS app CI (ci/ios/qa-node.py)" "$U"
usermod -aG "$GROUP" "$U"
printf '%s:%s\n' "$U" "$PW" | chpasswd
mkdir -p "$IMAGES"
if [ ! -s "$IMAGES/tinycore.iso" ]; then
  for v in 17.x 16.x 15.x; do
    if curl -fsSL --retry 3 -o "$IMAGES/tinycore.iso.part" "http://tinycorelinux.net/$v/x86/release/TinyCore-current.iso"; then
      mv "$IMAGES/tinycore.iso.part" "$IMAGES/tinycore.iso"; break
    fi
  done
fi
[ -s "$IMAGES/tinycore.iso" ] || { echo "could not download the Tiny Core ISO"; exit 1; }
echo "qa node ready: user $U in $GROUP, ISO $IMAGES/tinycore.iso ($(stat -c %s "$IMAGES/tinycore.iso") bytes)"
