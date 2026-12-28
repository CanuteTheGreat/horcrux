#!/usr/bin/env bash
# lane: runs-on-labels
# why: a workflow whose runs-on label no runner carries (ubuntu-latest, 2026-12-28) waits forever and blocks a landing; ci/runner-labels.txt lists the labels that exist
python3 -I ci/test-check-runs-on-labels.py
python3 -I ci/check-runs-on-labels.py
