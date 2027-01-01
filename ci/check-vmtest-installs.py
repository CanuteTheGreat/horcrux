#!/usr/bin/env python3
"""A VM scenario must not install a published image on its own (PM 2026-12-31: "build a reusable image").

Installing the image, the first boot, the sync, restore-dev and the normal update do not depend on the code under test: they run ONCE per image and
package index and are saved as a base (tools/vmtest/vmtest/imgstore.py, stages A to D); a scenario starts from an overlay of it. So every call of
`unattended_install(` in tools/vmtest/scenarios/*.py must be one of
  * a call marked `# vmtest: install-ok` : it builds a stage image (mode=base, run through `python3 -m vmtest.imgstore ensure`), or it is the
    daily full road (the run that walks everything from the published image and writes the images: VMT_IMG_FRESH=1 on `schedule`);
  * in a scenario named in ci/vmtest-install-todo.txt: not converted yet. That list is the queue, ordered by hours per day; it may only shrink
    (a scenario that no longer needs an entry fails the check, so the entry is removed in the same commit as the conversion).
Anything else fails. Fixtures that are not published-image installs (an Alpine live ISO) never call `unattended_install`, so they are not touched.
usage: ci/check-vmtest-installs.py [repo-root]"""
import glob
import os
import re
import sys

root = sys.argv[1] if len(sys.argv) > 1 else os.path.join(os.path.dirname(os.path.abspath(__file__)), "..")
todo_file = os.path.join(root, "ci", "vmtest-install-todo.txt")
todo = set()
for line in open(todo_file):
    line = line.split("#", 1)[0].strip()
    if line:
        todo.add(line)
bad, seen_todo = [], set()
for path in sorted(glob.glob(os.path.join(root, "tools/vmtest/scenarios/*.py"))):
    name = os.path.basename(path)
    calls = [(i + 1, l) for i, l in enumerate(open(path)) if re.search(r"\bunattended_install\(", l) and not re.match(r"\s*(from|import|def)\b", l)]
    if not calls:
        if name in todo:
            bad.append(f"{name}: listed in ci/vmtest-install-todo.txt but it installs nothing: remove the line")
        continue
    unmarked = [(n, l) for n, l in calls if "vmtest: install-ok" not in l]
    if unmarked and name not in todo:
        for n, l in unmarked:
            bad.append(f"{name}:{n}: installs the image itself: start from a prepared image (vmtest/imgstore.py, tools/vmtest/README.md) or mark the daily/builder call `# vmtest: install-ok`")
    if not unmarked and name in todo:
        bad.append(f"{name}: converted (every install call is marked) but still listed in ci/vmtest-install-todo.txt: remove the line")
    if name in todo:
        seen_todo.add(name)
for name in sorted(todo - seen_todo):
    if not os.path.exists(os.path.join(root, "tools/vmtest/scenarios", name)):
        bad.append(f"{name}: in ci/vmtest-install-todo.txt but the scenario does not exist")
if bad:
    print("\n".join(bad))
    sys.exit(1)
print(f"vmtest installs: ok ({len(todo)} scenarios still to convert)")
