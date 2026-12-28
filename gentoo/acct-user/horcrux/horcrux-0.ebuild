# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2
EAPI=8
# The account horcrux-api runs as when the unprivileged switch is on (docs/HORCRUX-PRIVILEGES.md): no login, no home, no
# supplementary groups. Until the switch is turned on the manager still runs as root and this account owns nothing.
inherit acct-user
DESCRIPTION="Horcrux manager service user (unprivileged switch)"
ACCT_USER_ID=-1
ACCT_USER_GROUPS=( horcrux )
ACCT_USER_HOME=/var/empty
ACCT_USER_HOME_PERMS=0755
acct-user_add_deps
