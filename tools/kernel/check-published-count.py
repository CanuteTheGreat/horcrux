#!/usr/bin/env python3
"""check-published-count.py LOC.json PUBLISHED.json: the number the docs publish must be the number the build measured.
PUBLISHED.json carries {kernel, builtin_code_lines, builtin_files, module_code_lines, config_options, fragment_lines}. A mismatch fails and prints the new file,
so a changed pin, base or fragment cannot ship with a stale published number (design section 1: "measure ... and publish the number instead of quoting papers")."""
import json, sys
m = json.load(open(sys.argv[1])); p = json.load(open(sys.argv[2]))
got = {"builtin_code_lines": m["builtin"]["code_lines"], "builtin_files": m["builtin"]["files"], "module_code_lines": m["modules"]["code_lines"]}
bad = {k: (p.get(k), v) for k, v in got.items() if p.get(k) != v}
if bad:
    print("published number differs from the measured one (published, measured):", bad)
    print("update docs/occlumency-kernel-count.json and docs/OCCLUMENCY-KERNEL.md with:\n" + json.dumps(got, indent=1))
    sys.exit(1)
print("published count matches the build:", got)
