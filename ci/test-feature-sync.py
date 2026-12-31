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
no_reason = deepcopy(expired)
no_reason[key]["exception"] = {"reason": " ", "review": str(today + timedelta(days=30))}
red("exception without a reason", changed, no_reason)
fine = deepcopy(expired)
fine[key]["exception"]["review"] = str(today + timedelta(days=30))
assert not validate(changed, fine, today), "a dated exception with a reason is accepted"

# Routes inside test code are not product routes.
drop = runpy.run_path("ci/feature-sync.py")["drop_test_items"]
sample = (
    'fn r() { app.route("/api/real", get(h)); }\n'
    '#[cfg(test)]\nmod checks {\n  fn t() { let s = "}"; app.route("/api/x/:a", get(h)); }\n}\n'
    'fn after() { app.route("/api/after", get(h)); }\n'
)
cleaned = drop(sample)
assert "/api/real" in cleaned and "/api/after" in cleaned and "/api/x/" not in cleaned
print("ignored routes of a test module")

# Two branches that each add a feature merge cleanly and pass the ratchet.
import json, os, subprocess, tempfile  # noqa: E402

ratchet = runpy.run_path("ci/feature-ratchet.py")["check"]


def row(route, **extra):
    return dict(feature=route, route=route, commands={"horcrux a": {}}, web={"p.rs#f": []}, **extra)


with tempfile.TemporaryDirectory() as tmp:
    def git(*a):
        return subprocess.run(
            ["git", "-c", "user.name=t", "-c", "user.email=t@t", *a],
            cwd=tmp, check=True, capture_output=True, text=True,
        ).stdout

    def add(name, data):
        os.makedirs(tmp + "/docs/features", exist_ok=True)
        with open(f"{tmp}/docs/features/{name}.json", "w") as f:
            json.dump(data, f)
        git("add", "-A")
        git("commit", "-qm", name)

    git("init", "-q", "-b", "main")
    add("get-api-base", row("GET /api/base"))
    base = git("rev-parse", "HEAD").strip()
    for br, route in (("a", "GET /api/a"), ("b", "POST /api/b")):
        git("checkout", "-q", "-b", br, base)
        add(br, row(route))
    git("checkout", "-q", "a")
    git("merge", "-q", "--no-edit", "b")  # raises on a conflict
    cwd = os.getcwd()
    os.chdir(tmp)
    try:
        ratchet(base)
        # a gap added without an exception is still refused after the merge
        add("c", dict(row("GET /api/c"), commands={}, open="P2"))
        try:
            ratchet(base)
            raise RuntimeError("accepted a new open gap")
        except SystemExit as e:
            print("rejected after merge:", str(e).splitlines()[0])
    finally:
        os.chdir(cwd)
print("two branches with a feature each merged without a conflict")
