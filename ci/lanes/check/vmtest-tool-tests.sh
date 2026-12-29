#!/usr/bin/env bash
# lane: vmtest-tool-tests
# why: the vmtest harness tests (4 s) ran only in vmtest.yml / mgmt-redundancy.yml after a landing, so a scenario that names an init system (rc-service, systemctl) was red on main, never on its own branch
python3 -I -m unittest discover -s tools/vmtest/tests
