#!/usr/bin/env bash
# lane: needs-feature-builds
# why: the rule that decides whether every feature is compiled alone; a hole in it let a broken build of 16 features onto main (runs 76859, 77155)
set -euo pipefail
python3 -I ci/needs-feature-builds.py --self-test
