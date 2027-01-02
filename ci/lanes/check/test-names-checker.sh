#!/usr/bin/env bash
# lane: test-names-checker
# why: the last job of Test reads every test name out of the logs; a line it cannot read turned a green landing red (run 76720)
set -euo pipefail
python3 ci/test_check_test_names.py
