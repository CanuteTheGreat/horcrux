# CI lanes: one file per lane

Add a test lane = add ONE new file `ci/lanes/<group>/<name>.sh`. Do not edit `.forgejo/workflows/ci.yml`.

| group | runs in | when |
|---|---|---|
| `check` | the Check job (linux-any) | every push, light tier included |
| `shard-it`, `shard-s1` .. `shard-s4` | Test shard `it`/`s1`..`s4` of `test-shards`, after the built binaries are unpacked (`target/debug/horcrux-api`, ...) | full tier (landing run, `[ci full]`) |

File: bash, run from the repo root with the job's environment, `bash -e`.

    #!/usr/bin/env bash
    # lane: nas-zfs-auto            <- the file name without .sh
    # why: NAS snapshot policies and replication on real ZFS pools
    HX_REQUIRE_ZFS=1 bash horcrux-api/tests/nas_zfs_auto_e2e.sh target/debug/horcrux-api

Rules: lanes run in file-name order (prefix `10-` to run earlier); every lane of the group runs even if one fails and the
step is red if any failed. A lane that would not be picked up is RED, never silently missing: `python3 ci/run-lanes.py verify`
(Check job, so also on branch pushes) fails for an unknown group, a shard that is not in the matrix, a file that is not
`NAME.sh`, a missing or wrong `# lane:` / `# why:` header, an empty lane, or a ci.yml without the step that runs the group.
Binaries a lane runs from `target/debug/` must travel in the hx-bins-api artifact (`ci/check-shard-binaries.py` reads these files too).
