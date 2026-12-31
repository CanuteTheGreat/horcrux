#!/usr/bin/env bash
# The old name of ci/bump-image.sh --image netvm. The binhost lane's cut script called this name until it moved to the generic one; kept so that a lane
# that still has the old script cuts the net VM package. Nothing else uses it.
exec bash "$(dirname "$0")/bump-image.sh" --image netvm "$@"
