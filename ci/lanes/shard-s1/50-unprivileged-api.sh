#!/usr/bin/env bash
# lane: 50-unprivileged-api
# why: horcrux-api as the plain account `horcrux` next to the root helper: VM start/stop (with a NIC: tun, tap on a bridge), firewall rules, hostile requests refused, no start without the helper (RED when a finished family needs root again)
bash "$GITHUB_WORKSPACE/ci/mem-probe.sh" mark "Unprivileged API"
bash horcrux-api/tests/unprivileged_api_e2e.sh target/debug/horcrux-api
