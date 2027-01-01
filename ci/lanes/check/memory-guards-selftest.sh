#!/usr/bin/env bash
# lane: memory-guards-selftest
# why: big-crate lock chain and the "job memory limit" line (moved here from ci.yml as the first lane)
bash ci/test-rustc-big-lock.sh
python3 -I ci/test-rustc-peak-fork.py
bash ci/test-mem-probe.sh
bash ci/test-sysctl-guard.sh
