"""Inventory actual router registrations, clap commands and Leptos clients."""

import argparse
import collections
import datetime
import json
from pathlib import Path
import re
import subprocess
import sys

# the rules for gaps, exceptions and review dates are the shared ones (ctg-infrastructure ci/cli-web-parity/core.py, copied by sync.sh)
sys.path.insert(0, str(Path(__file__).resolve().parent / "parity"))
import core  # noqa: E402

API = Path("horcrux-api/src")
# the handler modules live in their own crate since the compile-peak split (docs/design/api-crate-split.md)
API_DIRS = [API, Path("crates/horcrux-api-handlers/src")]
# the web UI is four crates since the compile-peak split (docs/design/ui-crate-split.md); a file keeps its old path under `src/`
# (pages/x.rs, ui2/..., api.rs), so the generated docs name the same pages as before
UI_ROOT = Path("horcrux-api/horcrux-ui")
UI_SRCS = [UI_ROOT / "src", UI_ROOT / "crates/base/src", UI_ROOT / "crates/pages/src", UI_ROOT / "crates/v2/src"]


def ui_files():
    """(file, path relative to its crate's src) of every web UI source file, in the old tree's order."""
    return sorted(((f, f.relative_to(r)) for r in UI_SRCS for f in r.rglob("*.rs")), key=lambda x: str(x[1]))
CLI = Path("horcrux-cli/src/commands")
OUT = Path("docs/features")
METHOD = r"get|put|post|delete|patch|head|options|any|trace"


def drop_test_items(code):
    """Remove every #[cfg(test)] item (module, fn, impl): routes of a test are not product routes."""
    out, pos = [], 0
    for m in re.finditer(r"#\[(?:cfg\(test\)|test|tokio::test[^\]]*)\]", code):
        if m.start() < pos:
            continue
        brace = code.find("{", m.end())
        semi = code.find(";", m.end())
        if brace < 0 or 0 <= semi < brace:  # `#[cfg(test)] use x;`
            out.append(code[pos : m.start()])
            pos = semi + 1 if semi >= 0 else len(code)
            continue
        depth, i = 0, brace
        while i < len(code):
            c = code[i]
            if c == '"':  # skip a string literal, braces inside it do not count
                i += 1
                while i < len(code) and code[i] != '"':
                    i += 2 if code[i] == "\\" else 1
            elif c == "{":
                depth += 1
            elif c == "}":
                depth -= 1
                if depth == 0:
                    break
            i += 1
        out.append(code[pos : m.start()])
        pos = i + 1
    out.append(code[pos:])
    return "".join(out)


def test_only_modules():
    """Modules a parent declares as `#[cfg(test)] mod name;`: the whole file is test code."""
    names = set()
    for file in [f for d in API_DIRS for f in d.rglob("*.rs")]:
        names.update(
            re.findall(
                r"#\[cfg\(test\)\]\s*(?:pub(?:\([^)]*\))?\s+)?mod\s+(\w+)\s*;",
                file.read_text(),
            )
        )
    return names


TEST_MODULES = None


def is_test_file(file):
    global TEST_MODULES
    if TEST_MODULES is None:
        TEST_MODULES = test_only_modules()
    stem = file.parent.name if file.stem == "mod" else file.stem
    return (
        stem in TEST_MODULES
        or "tests" in file.parts
        or file.stem in ("tests", "test")
        or file.stem.endswith(("_tests", "_test"))
    )


def source(file):
    if is_test_file(file):
        return ""
    return re.sub(r"(?m)^\s*//.*", "", drop_test_items(file.read_text()))


def routes():
    found = set()
    files = [f for d in API_DIRS for f in d.rglob("*.rs")] + [Path("crates/horcrux-core/src/features.rs")]
    for file in files:
        code = source(file)
        constants = dict(re.findall(r'const (\w+): &str = "(/[^"]+)";', code))
        for m in re.finditer(r"\.route\s*\(\s*([^,]+),", code):
            expr = m[1].strip()
            path = constants.get(expr, expr.strip('"'))
            if not path.startswith("/"):
                raise ValueError(f"unresolved route in {file}: {expr}")
            end, depth = m.end(), 1
            while depth and end < len(code):
                depth += (code[end] == "(") - (code[end] == ")")
                end += 1
            methods = re.findall(rf"\b({METHOD})\s*\(", code[m.end() : end])
            if not methods:
                raise ValueError(f"unresolved method in {file}: {m[1]}")
            found.update(f"{verb.upper()} {path}" for verb in methods)
    if len(found) < 300:
        raise ValueError("route scan incomplete")
    return sorted(found)


def normalize(path):
    path = re.sub(r"\{[^}]*\}|:[\w-]+|\*[\w-]+", ":", path.split("?")[0])
    return re.sub(r"(?<=[a-z0-9]):$", "", path)


def kebab(name):
    return re.sub(r"(?<=[a-z0-9])(?=[A-Z])", "-", name).lower().replace("_", "-")


def page_index():
    calls = collections.defaultdict(set)
    controls = {}
    for file, rel in ui_files():
        if "pages" not in rel.parts and "components" not in rel.parts:
            continue
        code = source(file)
        page = str(rel)
        for name in re.findall(r"\b((?:\w+::)?\w+)\s*(?:::<[^;]*?>)?\(", code):
            calls[name].add(page)
        # Include the defaults and option values rendered by Leptos, even
        # when the request is sent through a shared client helper.
        controls[page] = sorted(
            re.findall(
                r'(?:create_(?:rw_)?signal\((?:true|false|[\d.]+|".*?")\)|'
                r'<option\s+value="[^"]*"|(?:default|checked|value)="[^"]*")',
                code,
            )
        )
    return calls, controls


def expand_paths(code):
    """Follow local path constants and the small URL builders used by CLI areas."""
    for name, value in re.findall(r'const (\w+): &str = "(/api/[^"]*)";', code):
        code = re.sub(rf"\b{name}\b(?=\s*[,)])", lambda _: json.dumps(value), code)
    for name, value in re.findall(
        r'fn (\w*path)\([^)]*\)\s*->[^{{]+\{\s*(?:format!\(\s*)?"(/api/[^"]+)"', code
    ):
        code = re.sub(rf"(?<!fn )\b{name}\([^()]*\)", lambda _: json.dumps(value), code)
    return code


def inventory(tree, registered, privileges):
    calls, controls = page_index()
    by_path = collections.defaultdict(list)
    records = {}
    for key, privilege in zip(registered, privileges, strict=True):
        method, path = key.split()
        by_path[normalize(path)].append((method, key))
        records[key] = dict(route=key, privilege=privilege, commands={}, web={})
    leaves = {k: v for k, v in tree.items() if v["leaf"]}
    referenced = set()
    for web, files in [(True, ui_files()), (False, [(f, f.relative_to(CLI)) for f in sorted(CLI.rglob("*.rs"))])]:
        for file, rel in files:
            code = source(file)
            if not web:
                code = expand_paths(code)
            funcs = list(re.finditer(r"\bfn\s+(\w+)", code))
            arms = list(re.finditer(r"\b(\w+)::([A-Z]\w*)\s*(?:[({]|=>)", code))
            for m in re.finditer(r'"(/[^"\s]*)"', code):
                path = m[1]
                if web and not path.startswith("/api/"):
                    path = "/api" + path
                matches = by_path.get(normalize(path))
                if not matches:
                    continue
                prefix = code[max(0, m.start() - 180) : m.start()]
                verbs = re.findall(
                    r"\b(fetch|get|put|post|patch|delete)(?:_\w+)?\s*(?:::<[^;]*?>)?\(",
                    prefix,
                )
                verb = verbs[-1].replace("fetch", "get").upper() if verbs else None
                func = next((f for f in reversed(funcs) if f.start() < m.start()), None)
                if not web and not verb:
                    # An assigned URL may be consumed by a request below.
                    assignment = re.search(r"let (\w+)(?::[^=]*)?\s*=\s*[^;]*$", prefix)
                    if assignment:
                        use = re.search(
                            rf"\.(get|post|put|delete|patch)(?:_\w+)?\(\s*&?{assignment[1]}\b",
                            code[m.end() : m.end() + 450],
                        )
                        if use:
                            verb = use[1].upper()
                if not func:
                    continue
                if web:
                    if not verb or ";" in prefix.split("(")[-1]:
                        continue
                    pages = (
                        {str(rel)}
                        if "pages" in rel.parts
                        else (calls[file.stem + "::" + func[1]] or calls[func[1]])
                    )
                    if len(pages) > 12 and file.stem != "api":
                        pages = {p for p in pages if file.stem in p}
                    for method, key in matches:
                        if verb == method:
                            for page in sorted(pages):
                                records[key]["web"][page + "#" + func[1]] = (
                                    controls.get(page, [])
                                )
                else:
                    arm = next(
                        (
                            a
                            for a in reversed(arms)
                            if func.start() < a.start() < m.start()
                            and a[1]
                            not in (
                                "Value",
                                "Self",
                                "Option",
                                "Some",
                                "String",
                                "Ok",
                                "Err",
                                "OutputFormat",
                            )
                        ),
                        None,
                    )
                    area = kebab(file.stem)
                    if not arm:
                        if "horcrux " + area not in leaves:
                            continue
                        leaf = area
                    else:
                        leaf = kebab(arm[2])
                    candidates = [
                        name
                        for name in leaves
                        if name.endswith(" " + leaf)
                        and (
                            area in name.split()
                            or (
                                arm
                                and kebab(arm[1].removesuffix("Commands"))
                                in name.split()
                            )
                        )
                    ]
                    group = None
                    if area == "import" and arm and arm[1].endswith("Commands"):
                        group = kebab(arm[1].removesuffix("Commands"))
                        groups = {"image", "hyperv"} if group == "disk" else {group}
                        if "/cleanup" in path:
                            groups = {"proxmox", "libvirt", "ova"}
                        candidates = [n for n in candidates if n.split()[-2] in groups]
                    if area == "import" and leaf == "plan" and group in {"ova", "disk"}:
                        candidates += [
                            n.removesuffix("plan") + "list" for n in candidates
                        ]
                    if area == "import" and leaf == "status" and group == "disk":
                        candidates += [
                            n
                            for n in leaves
                            if n.endswith((" ova status", " esxi status"))
                        ]
                    for method, key in matches:
                        if area == "inspect":
                            verb = "GET"
                        if method != verb and not (verb is None and len(matches) == 1):
                            continue
                        for name in candidates:
                            records[key]["commands"][name] = leaves[name]
                            referenced.add(name)
    for name in leaves.keys() - referenced:
        records[name] = dict(commands={name: leaves[name]}, web={})
    if len({filename(k) for k in records}) != len(records):
        raise ValueError("feature filename collision")
    return records


def gap(record):
    return not record["commands"] or not record["web"]


def exception_errors(key, record, review, today):
    """An exception needs a reason a user would accept and a review date that has not passed: the shared rule of core.py
    (the same for every project). Horcrux also counts a route with neither side as a gap, which the shared file model
    calls api-only, so the priority rule stays here."""
    generated = dict(
        text=key,
        api=[key],
        page=sorted(record["web"]),
        command=sorted(record["commands"]),
        privilege=str(record.get("privilege", "")),
    )
    row = core.expected(
        generated,
        dict(status="none-needed", reason=review.get("reason", ""), review_by=review.get("review", "")),
    )
    row["feature"] = key
    return core.judge({key: generated}, {key: row}, today)


def validate(current, saved, today):
    errors = []
    for key in sorted(current.keys() | saved.keys()):
        if key not in current or key not in saved:
            errors.append(f"{key}: added or removed, review both interfaces")
            continue
        old = saved[key].copy()
        review = old.pop("exception", None)
        priority = old.pop("open", None)
        if review and priority:
            errors.append(f"{key}: choose an exception or an open gap")
        if review:
            errors += exception_errors(key, current[key], review, today)
        elif gap(current[key]) and priority not in ("P1", "P2", "P3"):
            errors.append(f"{key}: missing command or page")
        if current[key] != old:
            errors.append(
                f"{key}: route, privilege, command, options, defaults or web action changed"
            )
    return errors


def filename(key):
    return (
        re.sub("[^a-z0-9_-]+", "-", key.lower().replace(":", "by-")).strip("-")
        + ".json"
    )


def main():
    parser = argparse.ArgumentParser()
    parser.add_argument("tree", type=Path)
    parser.add_argument("resolver")
    parser.add_argument("--write", action="store_true")
    parser.add_argument(
        "--open",
        action="append",
        default=[],
        metavar="FEATURE=P1|P2|P3",
        help="priority of a new gap after review (--write only)",
    )
    args = parser.parse_args()
    registered = routes()
    result = subprocess.run(
        [args.resolver],
        input="\n".join(registered) + "\n",
        text=True,
        capture_output=True,
        check=True,
    )
    tree = json.loads(args.tree.read_text())
    current = inventory(tree, registered, result.stdout.splitlines())
    if not tree:
        raise ValueError("empty command tree")
    saved = {}
    for file in OUT.glob("*.json"):
        data = json.loads(file.read_text())
        key = data.pop("feature")
        if file.name != filename(key) or key in saved:
            raise ValueError(f"duplicate or misnamed feature {file}")
        saved[key] = data
    today = datetime.date.today()
    lines = []
    for x in args.open:  # "@file" = one FEATURE=PRIORITY per line
        lines += Path(x[1:]).read_text().splitlines() if x[0] == "@" else [x]
    reviewed = dict(x.rsplit("=", 1) for x in lines if x.strip())
    unreviewed = []
    if args.write:
        OUT.mkdir(parents=True, exist_ok=True)
        for file in OUT.glob("*.json"):  # a removed route or command leaves no stale file
            if file.name not in {filename(k) for k in current}:
                file.unlink()
        for key, record in current.items():
            row = dict(feature=key, **record)
            old = saved.get(key, {})
            if "exception" in old:
                row["exception"] = old["exception"]
            elif gap(record):
                if "open" in old:
                    row["open"] = old["open"]
                elif key in reviewed:
                    row["open"] = reviewed[key]
                else:
                    unreviewed.append(key)
                    continue
            (OUT / filename(key)).write_text(
                json.dumps(row, indent=2, sort_keys=True, ensure_ascii=False) + "\n"
            )
        if unreviewed:
            sys.exit(
                "new gaps need a command and page, or --open KEY=P1|P2|P3 after review:\n"
                + "\n".join(unreviewed)
            )
        return
    errors = validate(current, saved, today)
    missing = sum("route" in r and not r["commands"] for r in current.values())
    print(
        f"{len(registered)} routes, {missing} without a matched command, {sum(gap(r) for r in current.values())} open features"
    )
    for error in errors[:40]:
        print(error, file=sys.stderr)
    if errors:
        sys.exit(1)


if __name__ == "__main__":
    main()
