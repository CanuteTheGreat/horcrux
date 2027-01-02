#!/usr/bin/env bash
# lane: guest-file
# why: a guest file write whose close answers late (Windows agent stall) must never reopen the still-open file (run 76258)
python3 -I ci/test-guest-file.py
