"""Negative controls for the check executed on every branch."""

from copy import deepcopy
from datetime import date, timedelta
import runpy

validate = runpy.run_path("ci/feature-sync.py")["validate"]
today = date.today()
key = "POST /api/example"
name = "horcrux example"
saved = {
    key: {
        "route": key,
        "privilege": "Authenticated",
        "commands": {name: {"args": {"size": {"defaults": ["10"]}}}},
        "web": {"example.rs#create": ['value="10"']},
    }
}
assert not validate(saved, saved, today)


def red(case, changed, expected=saved):
    errors = validate(changed, expected, today)
    if not errors:
        raise RuntimeError(f"accepted {case}")
    print(f"rejected {case}: {errors[0]}")


changed = deepcopy(saved)
changed["GET /api/new"] = {
    "route": "GET /api/new",
    "web": {"new.rs#list": []},
    "commands": {},
}
red("web route without command", changed)
changed = deepcopy(saved)
changed["horcrux new"] = {"commands": {"horcrux new": {}}, "web": {}}
red("command without page", changed)
changed = deepcopy(saved)
changed[key]["commands"][name]["args"]["size"]["defaults"] = ["20"]
red("different default", changed)
changed = deepcopy(saved)
changed[key]["web"] = {}
expired = deepcopy(changed)
expired[key]["exception"] = {
    "reason": "local recovery when the web server is down",
    "review": str(today - timedelta(days=1)),
}
red("expired exception", changed, expired)
