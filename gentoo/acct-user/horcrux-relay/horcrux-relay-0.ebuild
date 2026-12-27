# Copyright 2026 Errant Solutions
# Distributed under the terms of the GNU General Public License v2
EAPI=8
# The account horcrux-relay runs as: no login, no home, no supplementary groups. It owns nothing and is given
# nothing but the descriptors horcrux-api hands it (crates/horcrux-relay).
inherit acct-user
DESCRIPTION="Horcrux console relay service user"
ACCT_USER_ID=-1
ACCT_USER_GROUPS=( horcrux-relay )
ACCT_USER_HOME=/var/empty
ACCT_USER_HOME_PERMS=0755
acct-user_add_deps
