#!/usr/bin/env bash
# lane: ci-yml-steps
# why: a check added as a step or job of ci.yml makes every other branch wait behind it in the landing train (60 waits, 39 branch-hours in 3 days); a check is a file in ci/lanes/<group>/
python3 -I ci/test-check-ci-yml-steps.py
python3 -I ci/check-ci-yml-steps.py
