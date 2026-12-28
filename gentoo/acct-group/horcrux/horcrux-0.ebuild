# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2
EAPI=8
# The group of the account horcrux-api runs as when the unprivileged switch is on (docs/HORCRUX-PRIVILEGES.md). The helper's
# socket belongs to this group. Nothing uses the account until the switch is turned on.
inherit acct-group
ACCT_GROUP_ID=-1
