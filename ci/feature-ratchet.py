"""Compare reviewed feature files against the full-history job's merge base."""

import json
from pathlib import Path
import subprocess
import sys


def git(*args):
    return subprocess.check_output(["git", *args], text=True)


def contract(row):
    return {
        name: {
            key: (arg["required"], arg["defaults"], arg["values"])
            for key, arg in cmd["args"].items()
        }
        for name, cmd in row["commands"].items()
    }


def counts(base):
    """open gaps and routes without a command, read from docs/features at BASE (None = work tree)."""
    rows = []
    if base:
        names = git("ls-tree", "-r", "--name-only", base, "--", "docs/features").split()
        rows = [json.loads(git("show", f"{base}:{n}")) for n in names if n.endswith(".json")]
    else:
        rows = [json.loads(p.read_text()) for p in Path("docs/features").glob("*.json")]
    return {
        "open": sum("open" in r for r in rows),
        "routes_without_command": sum(
            "route" in r and not r["commands"] and "exception" not in r for r in rows
        ),
    }


def check(base):
    # The counts come from the per-feature files themselves, so two branches that
    # each add a feature never touch one shared number (no merge conflict).
    if not git("ls-tree", base, "--", "docs/features"):
        print("First feature inventory")
        return
    errors = []
    previous, current = counts(base), counts(None)
    errors += [
        f"{key} increased from {previous[key]} to {current[key]}"
        for key in previous
        if current[key] > previous[key]
    ]
    for change in git(
        "diff", "--no-renames", "--name-status", base, "HEAD", "--", "docs/features"
    ).splitlines():
        status, path = change.split("\t")
        if status == "D" or not path.endswith(".json"):
            continue
        row = json.loads(Path(path).read_text())
        if "exception" in row:
            continue  # feature-sync validates the reason and review date
        old = json.loads(git("show", f"{base}:{path}")) if status != "A" else {}
        if "open" in row and "open" not in old:
            errors.append(f"{path}: new gap requires an exception")
        if not old:
            continue
        for side in ("commands", "web"):
            if old[side] and not row[side]:
                errors.append(f"{path}: lost {side}")
        if all(old[s] and row[s] for s in ("commands", "web")):
            if (contract(old) != contract(row)) != (old["web"] != row["web"]):
                errors.append(
                    f"{path}: one-sided option, command or web control change. Update both clients or explain the exception."
                )
    if errors:
        sys.exit("\n".join(errors))


if __name__ == "__main__":
    check(sys.argv[1])
