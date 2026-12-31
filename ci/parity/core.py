"""Project-neutral part of the command line / web page sync check (ctg-infrastructure docs/cli-web-parity.md).

Nothing here knows Patronus. A project supplies the facts it generated from its code (see ci/feature-sync.py):

    features = { name: {"text": str, "api": [str], "page": [str], "command": [str], "privilege": str} }

and this module turns them into one small file per feature (`surface/NAME.toml`), judges them, and keeps the
ratchet.

CANONICAL COPY: ctg-infrastructure ci/cli-web-parity/core.py (README there). Each repo vendors it byte for byte
(`ci/cli-web-parity/sync.sh <repo>` writes it to <repo>/ci/parity/core.py) and a test in the repo
(ci/test-feature-sync.py, case "vendored core") fails when the copy differs from the canonical sha256 in
ci/parity/CORE-SHA256. Change it only in ctg-infrastructure, then re-sync every repo.

A feature file:

    feature   = "api-firewall-rules"
    text      = "List the firewall rules"
    api       = ["GET /api/firewall/rules", "POST /api/firewall/rules"]
    page      = ["ui2/js/fw-rules.js"]
    command   = ["firewall rule list", "firewall rule add"]
    privilege = "firewall"
    status    = "both"          # both | page-only | cli-only | api-only | none-needed
    priority  = ""              # P1 | P2 | P3, required for page-only and cli-only (the open gaps)
    reason    = ""              # required for none-needed
    review_by = ""              # YYYY-MM-DD, required for none-needed; the check fails when it has passed

api, page, command, privilege, text and (unless none-needed) status are GENERATED; a file that differs from what
the code says is a failure ("run ci/feature-sync.py --write"). priority, reason and review_by are written by a person.
"""

import datetime
import json
import re
from pathlib import Path

STATUSES = ("both", "page-only", "cli-only", "api-only", "none-needed")
PRIORITIES = ("P1", "P2", "P3")
GAP_STATUSES = ("page-only", "cli-only")
GENERATED = ("text", "api", "page", "command", "privilege")
HUMAN = ("priority", "reason", "review_by")
ORDER = ("feature", "text", "api", "page", "command", "privilege", "status", "priority", "reason", "review_by")
LISTS = ("api", "page", "command")


# ---------------------------------------------------------------- files (a flat, TOML-compatible subset)

def slug(text):
    return re.sub(r"[^a-z0-9]+", "-", text.lower()).strip("-")


def dump(row):
    lines = []
    for key in ORDER:
        if key not in row:
            continue
        v = row[key]
        lines.append(f"{key} = {json.dumps(v, ensure_ascii=False)}")
    return "\n".join(lines) + "\n"


def load(text, where="?"):
    row = {}
    for n, line in enumerate(text.splitlines(), 1):
        if not line.strip() or line.startswith("#"):
            continue
        key, eq, value = line.partition(" = ")
        if not eq or key not in ORDER:
            raise ValueError(f"{where}:{n}: not a feature line: {line!r}")
        try:
            row[key] = json.loads(value)
        except ValueError as e:
            raise ValueError(f"{where}:{n}: bad value: {e}") from None
    return row


def read_all(directory):
    """name -> row of every file; the file name must be `<feature>.toml`."""
    rows = {}
    for f in sorted(Path(directory).glob("*.toml")):
        row = load(f.read_text(), str(f))
        if row.get("feature") != f.stem:
            raise ValueError(f"{f}: file name and feature = {row.get('feature')!r} differ")
        rows[f.stem] = row
    return rows


# ---------------------------------------------------------------- judging

def status_of(f):
    """What the code says: where the user can reach the feature."""
    page, cmd = bool(f["page"]), bool(f["command"])
    if page and cmd:
        return "both"
    if page:
        return "page-only"
    if cmd:
        return "cli-only"
    return "api-only"


def expected(generated, old):
    """The file a feature must have: generated fields from the code, human fields from the old file."""
    row = {"feature": None}
    row.update({k: generated[k] for k in GENERATED})
    manual = old.get("status") == "none-needed"
    row["status"] = "none-needed" if manual else status_of(generated)
    for k in HUMAN:
        if old.get(k):
            row[k] = old[k]
    return row


def gap(row):
    return row["status"] in GAP_STATUSES


def judge(generated, saved, today=None, ignore_human=False):
    """Every reason the saved files do not match the code. Returns a list of messages."""
    today = today or datetime.date.today()
    errors = []
    for name in sorted(generated.keys() - saved.keys()):
        errors.append(f"{name}: new on one side, no file in surface/ (run ci/feature-sync.py --write and review it)")
    for name in sorted(saved.keys() - generated.keys()):
        errors.append(f"{name}: the route or command is gone, delete surface/{name}.toml (--write does)")
    for name in sorted(generated.keys() & saved.keys()):
        old = saved[name]
        want = expected(generated[name], old)
        want["feature"] = name
        for k in GENERATED + ("status",):
            if old.get(k) != want.get(k):
                errors.append(
                    f"{name}: {k} changed in the code only: file says {old.get(k)!r}, code says {want.get(k)!r}"
                    " (change the other side too, or run --write and give the new gap a priority)"
                )
        st = old.get("status")
        if st not in STATUSES:
            errors.append(f"{name}: status must be one of {', '.join(STATUSES)}")
        if st in GAP_STATUSES and old.get("priority") not in PRIORITIES:
            errors.append(f"{name}: an open gap ({st}) needs priority P1, P2 or P3")
        if st not in GAP_STATUSES and old.get("priority"):
            errors.append(f"{name}: priority is only for open gaps; remove it (the gap is closed)")
        if st == "none-needed":
            if not old.get("reason", "").strip():
                errors.append(f"{name}: none-needed needs a reason a user would accept")
            try:
                if datetime.date.fromisoformat(old.get("review_by", "")) < today:
                    errors.append(f"{name}: review_by {old['review_by']} has passed, look at it again")
            except ValueError:
                errors.append(f"{name}: none-needed needs review_by = YYYY-MM-DD")
        elif old.get("reason") or old.get("review_by"):
            errors.append(f"{name}: reason and review_by belong to none-needed only")
        if st == "both" and not (old.get("api") or old.get("command")):
            errors.append(f"{name}: both, but nothing is listed")
    return errors


def counts(rows):
    c = {p: 0 for p in PRIORITIES}
    for r in rows.values():
        if gap(r) and r.get("priority") in c:
            c[r["priority"]] += 1
    return c


# ---------------------------------------------------------------- ratchet (surface/RATCHET: the most open gaps allowed)

def read_ratchet(path):
    out = {}
    for line in Path(path).read_text().splitlines():
        if line.strip() and not line.startswith("#"):
            k, _, v = line.partition("=")
            out[k.strip()] = int(v)
    return out


def write_ratchet(path, c):
    Path(path).write_text(
        "# Most open gaps allowed per priority. The check fails when a count goes up; when it went down,\n"
        "# lower the number here (`ci/feature-sync.py --ratchet`) so it cannot come back.\n"
        + "".join(f"{p} = {c[p]}\n" for p in PRIORITIES)
    )


def judge_ratchet(c, ceiling):
    errors = []
    for p in PRIORITIES:
        if c[p] > ceiling.get(p, 0):
            errors.append(f"open gaps {p}: {c[p]} is more than the {ceiling.get(p, 0)} allowed in surface/RATCHET")
    return errors, [p for p in PRIORITIES if c[p] < ceiling.get(p, 0)]
