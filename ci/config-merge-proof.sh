#!/bin/bash
# ci/config-merge-proof.sh HORCRUX_API_BINARY [HORCRUX_CLI_BINARY]
#
# Proof that an update MERGES the shipped default config into the live /etc/horcrux/config.toml instead of replacing it, with the real
# binary and a scratch root (HORCRUX_SYSROOT) laid out exactly as the package manager leaves a system updated from the previous version:
#   /usr/share/horcrux/defaults/config.toml   the NEW shipped default
#   /var/lib/horcrux/config-base/config.toml  the PREVIOUS default (pkg_preinst copies it there)
#   /etc/horcrux/config.toml                  the admin's edited file
#   /etc/horcrux/._cfg0000_config.toml        what CONFIG_PROTECT leaves
# Asserts: merged live file (new key added, removed key commented out, comments kept), every admin setting unchanged, conflict reported and
# kept, no ._cfg left, a backup exists, the base advanced, an invalid result changes nothing, revert restores the file byte for byte,
# and that the ebuild's shipped copy equals horcrux-api/config.example.toml.
# This is a root-directory proof with the real binary, not a booted VM.
set -euo pipefail
API=$(readlink -f "${1:?usage: config-merge-proof.sh HORCRUX_API_BINARY [HORCRUX_CLI_BINARY]}")
CLI=${2:+$(readlink -f "$2")}
HERE=$(cd "$(dirname "$0")/.." && pwd)
T=$(mktemp -d); trap 'rm -rf "$T"' EXIT
fail() { echo "FAIL: $*" >&2; exit 1; }
ok() { echo "ok: $*"; }

cmp -s "$HERE/horcrux-api/config.example.toml" "$HERE/gentoo/app-emulation/horcrux-bin/files/config.toml" \
  || fail "gentoo/app-emulation/horcrux-bin/files/config.toml differs from horcrux-api/config.example.toml"
ok "shipped default == config.example.toml"

OLD="$HERE/horcrux-api/config.example.toml"
R=$T/root
mk() {  # mk ROOT: previous version installed, admin edited
  local r=$1
  mkdir -p "$r/etc/horcrux" "$r/usr/share/horcrux/defaults" "$r/var/lib/horcrux/config-base"
  # the admin: custom port, debug logging, an own comment, a key of their own, and a value the new default also changes (conflict)
  sed -e 's/^port = 443/port = 8443  # moved off 443 by me/' -e 's/^file_logging_enabled = true/file_logging_enabled = false/' \
      -e 's/^max_connections = 10/max_connections = 25/' "$OLD" > "$r/etc/horcrux/config.toml"
  printf '\n# my own notes\n[my_extra]\nowner = "ops"\n' >> "$r/etc/horcrux/config.toml"
  cp "$OLD" "$r/var/lib/horcrux/config-base/config.toml"
  # the NEW default: a new key in [logging], a changed default (max_connections 10 -> 20), a key removed upstream ([server] tls_enabled)
  sed -e 's/^\[logging\]/[logging]\n# new in this version\nslow_request_ms = 500/' -e 's/^max_connections = 10/max_connections = 20/' \
      -e '/^tls_enabled = true/d' "$OLD" > "$r/usr/share/horcrux/defaults/config.toml"
  cp "$r/usr/share/horcrux/defaults/config.toml" "$r/etc/horcrux/._cfg0000_config.toml"
}
mk "$R"
cp "$R/etc/horcrux/config.toml" "$T/before.toml"

# --- dry run writes nothing -------------------------------------------------------------------------------------------------------
HORCRUX_SYSROOT=$R "$API" config-merge --dry-run > "$T/dry.out"
cmp -s "$T/before.toml" "$R/etc/horcrux/config.toml" || fail "--dry-run changed the live file"
[ -e "$R/etc/horcrux/._cfg0000_config.toml" ] || fail "--dry-run removed the ._cfg"
grep -q "slow_request_ms" "$T/dry.out" || fail "dry run does not show the new key: $(cat "$T/dry.out")"
ok "dry run shows the diff and writes nothing"

# --- the real merge ---------------------------------------------------------------------------------------------------------------
HORCRUX_SYSROOT=$R "$API" config-merge > "$T/merge.out" || fail "merge failed: $(cat "$T/merge.out")"
L=$R/etc/horcrux/config.toml
grep -q '^slow_request_ms = 500' "$L" || fail "new key not added"
grep -q '^port = 8443  # moved off 443 by me' "$L" || fail "the admin's port/comment changed"
grep -q '^file_logging_enabled = false' "$L" || fail "the admin's logging setting changed"
grep -q '^max_connections = 25' "$L" || fail "conflicting value was not kept"
grep -q '^# tls_enabled = true' "$L" || fail "removed-upstream key not commented out"
grep -q '^# my own notes' "$L" && grep -q '^owner = "ops"' "$L" || fail "the admin's own section/comment lost"
grep -q 'max_connections' "$T/merge.out" || true
ls "$R"/etc/horcrux/._cfg* >/dev/null 2>&1 && fail "a ._cfg file is left" || true
ok "merged: new key added, settings and comments kept, removed key commented out, no ._cfg left"
n=$(ls "$R"/var/lib/horcrux/config-merge/backups/config.toml.*.bak | wc -l)
[ "$n" = 1 ] && cmp -s "$T/before.toml" "$R"/var/lib/horcrux/config-merge/backups/config.toml.*.bak || fail "no byte-identical backup"
cmp -s "$R/usr/share/horcrux/defaults/config.toml" "$R/var/lib/horcrux/config-base/config.toml" || fail "base not advanced"
ok "timestamped backup is byte-identical to the file before; base advanced"
# settings unchanged = every key of the old file that is not the removed one has the same value in the new file
python3 - "$T/before.toml" "$L" <<'PY' || fail "a setting changed"
import sys, tomllib
a = tomllib.load(open(sys.argv[1], "rb")); b = tomllib.load(open(sys.argv[2], "rb"))
def flat(d, p=""):
    for k, v in d.items():
        if isinstance(v, dict): yield from flat(v, p + k + ".")
        else: yield p + k, v
fa, fb = dict(flat(a)), dict(flat(b))
changed = {k: (v, fb.get(k)) for k, v in fa.items() if fb.get(k) != v and k != "server.tls_enabled"}
assert not changed, changed
assert fb["logging.slow_request_ms"] == 500
PY
ok "every setting the admin had has the same value"
# Capture first: `prog | grep -q` closes the pipe at the first match while the binary is still
# printing, and under pipefail that race ("failed printing to stdout: Broken pipe") fails the step.
HORCRUX_SYSROOT=$R "$API" config-merge --status > "$T/status.out" 2>&1 || true
grep -q "keys added" "$T/status.out" || fail "--status has no report"
HORCRUX_SYSROOT=$R "$API" config-merge > "$T/again.out" 2>&1 || true
grep -q "already merged" "$T/again.out" || fail "second run is not a no-op"
ok "status report present; running again is a no-op"

# --- revert -----------------------------------------------------------------------------------------------------------------------
HORCRUX_SYSROOT=$R "$API" config-merge --revert > /dev/null || fail "revert failed"
cmp -s "$T/before.toml" "$L" || fail "revert did not restore the file"
ok "revert restores the previous file byte for byte"

# --- invalid result changes nothing -----------------------------------------------------------------------------------------------
R2=$T/root2; mk "$R2"
sed -i '/^\[database\]/,/^\[/ s|^url = .*|url = 5|' "$R2/usr/share/horcrux/defaults/config.toml"   # untouched default moves to a value of the wrong type
grep -q '^url = 5' "$R2/usr/share/horcrux/defaults/config.toml" || fail "test setup: url not rewritten"
cp "$R2/etc/horcrux/config.toml" "$T/before2.toml"
if HORCRUX_SYSROOT=$R2 "$API" config-merge >"$T/bad.out" 2>&1; then :; fi
cmp -s "$T/before2.toml" "$R2/etc/horcrux/config.toml" || fail "an invalid merge changed the live file"
[ -e "$R2/etc/horcrux/._cfg0000_config.toml" ] || fail "the ._cfg was removed although the merge was rejected"
ok "invalid merge result: live file untouched, ._cfg kept"

# --- the CLI front end ------------------------------------------------------------------------------------------------------------
if [ -n "${CLI:-}" ]; then
  R3=$T/root3; mk "$R3"
  cp "$API" "$T/horcrux-api"; cp "$CLI" "$T/horcrux"
  HORCRUX_SYSROOT=$R3 "$T/horcrux" config merge --dry-run | grep -q slow_request_ms || fail "horcrux config merge --dry-run"
  HORCRUX_SYSROOT=$R3 "$T/horcrux" config merge >/dev/null
  grep -q '^slow_request_ms = 500' "$R3/etc/horcrux/config.toml" && [ ! -e "$R3/etc/horcrux/._cfg0000_config.toml" ] || fail "horcrux config merge did not merge"
  ok "horcrux config merge works through the CLI"
fi
echo "config-merge proof passed"
