#!/bin/bash
# A stand-in for `zfs` for the swtpm test in a container (no ZFS kernel module there): the same commands, key rules and exit codes horcrux-measured uses.
# State in $FAKEZFS_DIR (one dir per dataset: key, loaded, mounted). The real zfs is exercised in nested KVM (tools/vmtest/scenarios/occlumency_measured.py).
set -u
S=${FAKEZFS_DIR:?}; mkdir -p "$S"
cmd=$1; shift
last="${!#}"; d="$S/${last//\//_}"
case $cmd in
list) [ -d "$d" ] && echo "$last" || { echo "cannot open '$last': dataset does not exist" >&2; exit 1; } ;;
create) [ -d "$d" ] && { echo exists >&2; exit 1; }
  read -r k; [ ${#k} -eq 64 ] || { echo "bad key" >&2; exit 1; }
  mkdir -p "$d"; echo "$k" > "$d/key"; echo 1 > "$d/loaded"; echo 0 > "$d/mounted" ;;
get) [ -d "$d" ] || { echo "no such dataset" >&2; exit 1; }
  case ${4:-} in keystatus) [ "$(cat $d/loaded)" = 1 ] && echo available || echo unavailable ;; mounted) [ "$(cat $d/mounted)" = 1 ] && echo yes || echo no ;; *) exit 1 ;; esac ;;
load-key) [ -d "$d" ] || exit 1; dry=0; for a in "$@"; do [ "$a" = -n ] && dry=1; done
  read -r k; [ "$k" = "$(cat $d/key)" ] || { echo "Key load error: Incorrect key provided" >&2; exit 1; }
  [ $dry = 1 ] || echo 1 > "$d/loaded" ;;
unload-key) [ -d "$d" ] && echo 0 > "$d/loaded"; exit 0 ;;
mount) [ -d "$d" ] && [ "$(cat $d/loaded)" = 1 ] || { echo "encryption key not loaded" >&2; exit 1; }; echo 1 > "$d/mounted" ;;
unmount) [ -d "$d" ] && echo 0 > "$d/mounted"; exit 0 ;;
*) echo "fake zfs: $cmd" >&2; exit 1 ;;
esac
