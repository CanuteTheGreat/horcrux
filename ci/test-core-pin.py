#!/usr/bin/env python3
"""ci/parity/core.py is the shared copy from ctg-infrastructure (ci/cli-web-parity/): it must match the pinned sha256.

Edit the rules only in ctg-infrastructure and run its sync.sh here; a hand edit of this copy turns the lane red."""
import hashlib
import sys
from pathlib import Path

here = Path(__file__).resolve().parent / "parity"
have = hashlib.sha256((here / "core.py").read_bytes()).hexdigest()
want = (here / "CORE-SHA256").read_text().strip()
if have != want:
    sys.exit(f"ci/parity/core.py differs from the shared copy (sha256 {have[:12]}, pinned {want[:12]}): "
             "change it in ctg-infrastructure ci/cli-web-parity/core.py and run sync.sh <this repo>")
print("ci/parity/core.py is the shared copy", want[:12])
