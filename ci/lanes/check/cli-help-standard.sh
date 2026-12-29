#!/usr/bin/env bash
# lane: cli-help-standard
# why: `horcrux --help` and every command below it follow the help standard (no empty or "Manage X" text, every command in a group, an example on every leaf that parses, 80 columns, bare command = help + exit 2) and every command name of the last release still works (tests/old-commands.txt, generated from that binary; new words and old words run the same command)
set -euo pipefail
cargo test -p horcrux-cli --test help_standard --test old_commands
cargo test -p horcrux-cli --bin horcrux layout::
