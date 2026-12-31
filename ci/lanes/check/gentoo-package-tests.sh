#!/usr/bin/env bash
# lane: gentoo-package-tests
# why: the Occlumency package fixes (util-linux caps USE, the shipped release key) have tests next to their ebuilds that nobody ran; other packages' tests are not listed (not all pass on a CI runner)
set -euo pipefail
for t in gentoo/sys-apps/horcrux-repo-config/tests/test_role_package_use.py gentoo/sys-apps/horcrux-netvm/tests/test_trust_key.py; do
  echo "== $t"
  python3 -I "$t"
done
