#!/usr/bin/env bash
# lane: job-memory
# why: a job whose --memory is above the limit of the runners carrying its label is refused by the runner in 1 second (run 66498, 2026-12-28); ci/runner-memory.txt holds the limits
python3 -I ci/test-check-job-memory.py
python3 -I ci/check-job-memory.py
