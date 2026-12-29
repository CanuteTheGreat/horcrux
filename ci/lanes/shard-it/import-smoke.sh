#!/usr/bin/env bash
# lane: import-smoke
# why: exercise the shipped CLI against a recording HTTP server for all import sources and inspection commands
set -euo pipefail
python3 ci/import-smoke.py target/debug/horcrux
