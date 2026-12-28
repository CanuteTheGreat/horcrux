#!/usr/bin/env bash
# lane: nas-zfs-auto
# why: NAS snapshot policies and replication on real ZFS pools: a policy makes and prunes snapshots on its cron schedule (held, foreign-prefix and manual ones stay); a replication task copies into a second pool and over ssh into a second node, full then incremental; a failed run shows its reason; the rows survive a restart. HX_REQUIRE_ZFS=1 makes "this runner cannot do ZFS" a failure.
HX_REQUIRE_ZFS=1 bash horcrux-api/tests/nas_zfs_auto_e2e.sh target/debug/horcrux-api
