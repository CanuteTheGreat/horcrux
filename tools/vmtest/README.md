vmtest: see docs/design/vmtest.md.  Quick start:
    python3 -m vmtest run scenarios/selftest_alpine.py --out /tmp/vmt     # 3 OpenRC guests, ~1-2 min with KVM
    python3 -m unittest discover -s tests                                 # no QEMU needed

## Prepared images (install once, start every run from an overlay)

Installing the published image, its first boot, the tree sync, restore-dev and the normal update do not depend on the code under test. They are
done ONCE per image and package index and saved as a qcow2 base; every run takes a copy-on-write overlay on top (a base is never written).
Code: `vmtest/imgstore.py`, tests `tests/test_imgstore.py`, CI check `ci/check-vmtest-installs.py`.

| stage | content | key = hash of |
|---|---|---|
| A | published image installed, first boot finished, clean power off | image identity (pinned sha256, else ETag + Last-Modified of the URL) + the install recipe (`vmtest/recipes.py`, the scenario's `define_base`) |
| B | A + guests with data seeded through the product's own API | A + the seed recipe |
| C | B + the bridge + restore-dev | B + the package index of the day |
| D | C + the normal update | C |

Built so far: **A** (occlumency-measured, occlumency-move-card, frames-migrated-install) and **A to D** for migrate-old-installs (below). upgrade-path-nightly is next
(queue: `ci/vmtest-install-todo.txt`).

### A road in stages: `vmtest/imgchain.py`, `chains/migrate-old-installs.json`
A chain file lists the stages; `python3 -m vmtest.imgchain --chain ... --target D --lineage LEG ...` resolves the TARGET from the top: a hit copies ONE image and
touches no other stage, a miss builds from the nearest stored stage. A stage's key = its recipe (`file::func`, or `file::@name` = the lines between
`# >>> recipe: name` and `# <<< recipe: name` in a scenario) + the repo directories it installs (`tree`) + the day of the package index (`daily`; the day turns at 03:00 UTC,
before the daily run) + the KEY OF ITS PARENT. So an edit of the steps of stage C rebuilds C and D, never A or B; an edit of the steps the leg runs itself (after stage D)
rebuilds nothing. The build command of a stage runs the scenario with its checks and must exit non-zero when one fails: nothing is stored, the job is red. That is the rule
"a stored image never hides a broken step" (`tests/test_imgchain.py::test_a_broken_step_goes_red_and_the_saved_image_does_not_hide_it`): what a stage's recipe covers is checked
again whenever it changes, and what it does not cover is checked by the daily run, which builds every stage again from the published image (`VMT_IMG_FRESH=1`).

migrate-old-installs: A installed + first boot finished (not stored), B + guests with data + tree sync + the bridge (not stored), C + restore-dev (not stored), D + the normal update
and its checks (STORED, about 9 GB per leg; the store cap for this workflow is 24 GB). Every leg then runs check, start, back and the power cuts on an overlay of D
(`from_stage=D`, and first proves the image is in the state recorded when it was built). Only D is stored because the limit is disk, not time: the hosts that run these jobs have
70 GB free, and a stored B per leg would be another 6 GB for 20 minutes.

Where they live: the Docker volume `hxc-vmt-img` ON THE RUNNER HOST (like `hxc-win-img`, `ci/windows-test-image-cached.sh`), reached from the job with
`docker run -v hxc-vmt-img:/c`; `VMT_IMG_DIR=/dir` uses a directory instead. No docker and no directory: nothing is saved, every run builds as before.

    # in a workflow: build on a miss, copy on a hit, export MEASURED_BASE_DISK / MEASURED_BASE_KEY to the next steps
    python3 -B -u -m vmtest.imgstore ensure --stage A --lineage measured-baseline --id-url URL --id-sha SHA \
        --recipe 'vmtest/recipes.py,scenarios/X.py::define_base' --out /tmp/vmt-base --env-prefix MEASURED_BASE -- \
        bash -c '... run the scenario with --arg mode=base --arg out_base=@DISK@ --arg out_key=@KEY@'
    # then the scenario: --arg base=$MEASURED_BASE_DISK --arg key=$MEASURED_BASE_KEY   (Disk(path=base) = an overlay)

Rules: a lock per key (of two jobs that miss, one builds, the other waits; a builder without a heartbeat for 10 min is taken over); the file is written
as `.part` and renamed, the `.meta` goes in last; one lineage keeps ONE key (a new image replaces the old one); total cap `VMT_IMG_MAX_GB` (16), entries
unused for `VMT_IMG_MAX_DAYS` (4) are removed, nothing is saved when it would leave less than `VMT_IMG_MIN_FREE_GB` (40) free (hosts 02 and 06 are at
83-88 % disk: the job then runs from its own copy). `python3 -m vmtest.imgstore list|prune` shows or cleans the store of the host it runs on.

The daily run (`schedule`, `VMT_IMG_FRESH=1`) ignores a saved image, walks the WHOLE road from the published image and writes the result, so the road itself
stays tested and no image is older than a day. A neighbour or the hub: `VMT_IMG_PEERS="http://host/path ..."` is tried on a miss (`<key>.qcow2`,
`<key>.key`, `<key>.qcow2.sha256`); it is unset until a host serves the images (no such server exists yet: nothing is shared between runners today).

CI rule (`ci/check-vmtest-installs.py`): a scenario that calls `unattended_install(` itself fails, unless the call is marked `# vmtest: install-ok` (it builds
a stage image, or it is the daily road) or the scenario is on `ci/vmtest-install-todo.txt` (not converted yet; the list only shrinks).
A scenario's key must only hold what the BASE depends on: hash the builder part (`file.py::define_base+_spec`), not the test steps, or every edit of a check
rebuilds the base.
