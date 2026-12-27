#!/bin/bash
# Installs the lane on the lane host: the entry script and the user timer. Idempotent; does not touch the phone.
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
install -m 755 "$HERE/hx-phone-lane" "$HOME/.ctg/scripts/hx-phone-lane"
mkdir -p "$HOME/.config/systemd/user"
install -m 644 "$HERE"/systemd/hx-phone-lane.service "$HERE"/systemd/hx-phone-lane.timer "$HOME/.config/systemd/user/"
systemctl --user daemon-reload
systemctl --user enable --now hx-phone-lane.timer
systemctl --user list-timers hx-phone-lane.timer --no-pager
