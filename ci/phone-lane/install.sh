#!/bin/bash
# Installs the lane on the lane host: the entry scripts and the user timers. Idempotent; does not touch the phone.
# install.sh [APP...]   default: the Horcrux timer only (its own unit); with APPs also phone-lane@APP.timer
set -euo pipefail
HERE=$(cd "$(dirname "$0")" && pwd)
install -m 755 "$HERE/phone-lane" "$HOME/.ctg/scripts/phone-lane"
install -m 755 "$HERE/hx-phone-lane" "$HOME/.ctg/scripts/hx-phone-lane"
mkdir -p "$HOME/.config/systemd/user"
install -m 644 "$HERE"/systemd/hx-phone-lane.service "$HERE"/systemd/hx-phone-lane.timer \
  "$HERE"/systemd/phone-lane@.service "$HERE"/systemd/phone-lane@.timer "$HOME/.config/systemd/user/"
systemctl --user daemon-reload
systemctl --user enable --now hx-phone-lane.timer
for app in "$@"; do systemctl --user enable --now "phone-lane@$app.timer"; done
systemctl --user list-timers 'hx-phone-lane.timer' 'phone-lane@*.timer' --no-pager
