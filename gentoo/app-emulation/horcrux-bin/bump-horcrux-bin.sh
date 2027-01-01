#!/bin/bash
# Cut a new, strictly newer horcrux-bin version for a new manager tarball (see the STALE BINPKGS note in files/horcrux-bin.ebuild.template).
#   bump-horcrux-bin.sh [--dir DIR] [--stamp YYYYMMDDHHMM] [--base X.Y.Z] [--sha256-x86_64 H] [--sha256-aarch64 H] [--keep N] [--immutable]
#   (--immutable: the tarball is the payload's versioned asset horcrux-manager-<version>-<arch>.tar.zst, see ci/payload-publish.sh)
#   bump-horcrux-bin.sh --release X.Y.Z [--dir DIR] [--sha256-x86_64 H] [--sha256-aarch64 H]
# Version scheme (docs/VERSIONING.md): a DAILY is horcrux-bin-<base>_pre<stamp>.ebuild, base = the X.Y.Z of the workspace version in Cargo.toml
# (main carries X.Y.Z-dev between releases, so a daily sorts above the last release and below the release it leads up to), stamp = UTC build
# time of the tarball (default now). KEYWORDS are the template's; channels are decided on the machine (sys-apps/horcrux-repo-config: horcrux-channel).
# A RELEASE is horcrux-bin-X.Y.Z.ebuild whose tarball is the one the vX.Y.Z release publishes (horcrux-manager-vX.Y.Z-<arch>.tar.zst).
# Both copy files/horcrux-bin.ebuild.template (the template: NOT an ebuild of the overlay, so it is no version and no release, 2026-12-31), fill in the
# tarball checksums and prune: all but the newest N (default 3) dailies, all but the newest 2 releases become ALIAS ebuilds (never deleted). Idempotent: when the newest daily
# already carries these checksums nothing changes (exit 0, prints "unchanged <file>"). A version not newer than the newest existing one is
# refused (exit 2): Portage versions only go up, an older one would be invisible to `emerge -u`.
# Also cuts sys-apps/horcrux-release (os-release VERSION/BUILD_ID) with the same version.
set -eu
dir="$(cd "$(dirname "$0")" && pwd)"; stamp=""; sx=""; sa=""; keep=3; base=""; rel=""; immutable=""
while [ $# -gt 0 ]; do
  case "$1" in
    --dir) dir=$2; shift 2;;
    --stamp) stamp=$2; shift 2;;
    --base) base=$2; shift 2;;
    --release) rel=$2; shift 2;;
    --immutable) immutable=1; shift;;
    --sha256-x86_64) sx=$2; shift 2;;
    --sha256-aarch64) sa=$2; shift 2;;
    --keep) keep=$2; shift 2;;
    *) echo "bad argument: $1" >&2; exit 64;;
  esac
done
relkit=""; for c in "$dir/relkit.py" "$dir/../../../ci/relkit.py" "$(dirname "$0")/../../../ci/relkit.py"; do [ -f "$c" ] && { relkit=$c; break; }; done
[ -n "$relkit" ] || { echo "ci/relkit.py not found" >&2; exit 66; }
aliaser=""; for c in "$dir/overlay-aliases.py" "$(dirname "$relkit")/overlay-aliases.py" "$dir/../../../ci/overlay-aliases.py" "$(dirname "$0")/../../../ci/overlay-aliases.py"; do [ -f "$c" ] && { aliaser=$c; break; }; done
[ -n "$aliaser" ] || { echo "ci/overlay-aliases.py not found" >&2; exit 66; }
vcmp() { python3 -I "$relkit" vercmp "$1" "$2"; }
for h in "$sx" "$sa"; do [ -z "$h" ] || [ "${#h}" = 64 ] || { echo "sha256 must be 64 hex digits" >&2; exit 64; }; done
tmpl="$dir/files/horcrux-bin.ebuild.template"
[ -s "$tmpl" ] || { echo "no $tmpl" >&2; exit 66; }
fill() { sed -e "s/^HORCRUX_MANAGER_SHA256_x86_64=\"\"/HORCRUX_MANAGER_SHA256_x86_64=\"$sx\"/" -e "s/^HORCRUX_MANAGER_SHA256_aarch64=\"\"/HORCRUX_MANAGER_SHA256_aarch64=\"$sa\"/" ${immutable:+-e 's/^HORCRUX_MANAGER_IMMUTABLE=""/HORCRUX_MANAGER_IMMUTABLE="1"/'} "$1"; }
# versions of every real ebuild of a package dir (the template 0.1.0 is not one), highest first
versions() { (cd "$1" && ls "$2"-[0-9]*.ebuild 2>/dev/null | sed -e "s/^$2-//" -e 's/\.ebuild$//' | grep -vx '0\.1\.0' || true) | python3 -I "$relkit" order $(cat) 2>/dev/null | tac; }

if [ -n "$rel" ]; then
  case "$rel" in [0-9]*.[0-9]*.[0-9]*) ;; *) echo "release must be X.Y.Z: $rel" >&2; exit 64;; esac
  [ -n "$sx" ] || { echo "a release needs --sha256-x86_64" >&2; exit 64; }
  pv=$rel
else
  [ -n "$stamp" ] || stamp=$(date -u +%Y%m%d%H%M)
  case "$stamp" in [0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9][0-9]) ;; *) echo "stamp must be YYYYMMDDHHMM: $stamp" >&2; exit 64;; esac
  if [ -z "$base" ]; then
    cargo="$dir/../../../Cargo.toml"; [ -f "$cargo" ] || { echo "no --base and no Cargo.toml at $cargo" >&2; exit 64; }
    base=$(cd "$(dirname "$cargo")" && python3 -I "$relkit" base)
  fi
  case "$base" in [0-9]*.[0-9]*.[0-9]*) ;; *) echo "base must be X.Y.Z: $base" >&2; exit 64;; esac
  pv=${base}_pre$stamp
fi

newest=$(versions "$dir" horcrux-bin | head -1)
if [ -z "$rel" ] && [ -n "$newest" ]; then
  cur="$dir/horcrux-bin-$newest.ebuild"
  case "$newest" in *_pre[0-9]*|*_p[0-9]*)
    if [ -n "$sx$sa" ] && grep -q "^HORCRUX_MANAGER_SHA256_x86_64=\"$sx\"" "$cur" && grep -q "^HORCRUX_MANAGER_SHA256_aarch64=\"$sa\"" "$cur"; then
      echo "unchanged $cur"; exit 0
    fi;;
  esac
fi
[ ! -e "$dir/horcrux-bin-$pv.ebuild" ] || [ -n "$rel" ] || { echo "version $pv already exists" >&2; exit 2; }
if [ -n "$newest" ] && [ "$(vcmp "$pv" "$newest")" != 1 ]; then echo "version $pv is not newer than the existing $newest" >&2; exit 2; fi
out="$dir/horcrux-bin-$pv.ebuild"
# A release says so in its ebuild (`# horcrux-release-date:`): horcrux-update-policy counts a plain X.Y.Z ebuild as a Stable build only with it, so a
# template or a hand-made X.Y.Z can never become "the release" by accident (the 0.1.0 template held every default install back, 2026-12-31).
mark=""; [ -z "$rel" ] || mark="# horcrux-release-date: $(date -u +%Y-%m-%d)"
{ [ -z "$mark" ] || echo "$mark"; fill "$tmpl"; } > "$out"
echo "created $out"
# A pruned build is NEVER deleted: it becomes an alias (ci/overlay-aliases.py), the identity of the build with no source and no phases. A machine
# that was installed or updated to it keeps a visible ebuild, so a plain `emerge -uUND @world` does not plan a downgrade to the 0.1.0 template or stop
# with "masked or don't exist" (2026-12-27). Aliases do not count as dailies/releases here.
prune() { # dir pkg: keep N dailies, 2 releases, the rest become aliases
  local d=$1 p=$2 n_d=0 n_r=0 v
  for v in $(versions "$d" "$p"); do
    grep -q '^# horcrux-alias' "$d/$p-$v.ebuild" && continue
    case "$v" in
      *_pre[0-9]*|*_p[0-9]*) n_d=$((n_d+1)); [ "$n_d" -le "$keep" ] || python3 -I "$aliaser" convert "$d/$p-$v.ebuild";;
      *) n_r=$((n_r+1)); [ "$n_r" -le 2 ] || python3 -I "$aliaser" convert "$d/$p-$v.ebuild";;
    esac
  done
}
prune "$dir" horcrux-bin
# the os-release moves with every manager build: VERSION/BUILD_ID come from the horcrux-release ebuild's PV (sys-apps/horcrux-release)
relpkg="$dir/../../sys-apps/horcrux-release"
if [ -f "$relpkg/files/horcrux-release.ebuild.template" ]; then
  { [ -z "$mark" ] || echo "$mark"; cat "$relpkg/files/horcrux-release.ebuild.template"; } > "$relpkg/horcrux-release-$pv.ebuild"
  echo "created $relpkg/horcrux-release-$pv.ebuild"
  prune "$relpkg" horcrux-release
fi
# Aliases of builds older than the ALIAS HORIZON (gentoo/app-emulation/horcrux-bin/alias-horizon: the oldest build a supported image can carry) are deleted:
# no machine can have them any more. Only aliases, never a real ebuild; a missing horizon file deletes nothing.
python3 -I "$aliaser" prune "$dir/../.."
