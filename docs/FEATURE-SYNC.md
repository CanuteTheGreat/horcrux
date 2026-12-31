# Finding the web and CLI equivalents

Each file in [features](features/) describes one method and path, or a command
whose route could not be resolved. The `web` keys identify page source and
client function. `commands` contains the matching clap leaves with option
help, required flags, defaults and allowed values. `privilege` comes from
the server's RBAC resolver on the route template. A missing match is a review
item. A generic API request command does not count as a dedicated command.

To list the web actions with no matched command, run this from the repository root.

```sh
python3 - <<'PY'
import json, pathlib
for f in sorted(pathlib.Path("docs/features").glob("*.json")):
    v = json.loads(f.read_text())
    if v["web"] and not v["commands"]:
        print(v.get("open", "exception"), v["feature"], *v["web"])
PY
```

P1 covers guest, storage, cluster and network operations visible in the web
page. P2 covers other web operations and unmatched commands. P3 needs a
review of both clients, including internal endpoints. The scan follows literal
Axum registrations, client paths, match arms and page calls. Computed paths,
aliases, helpers, dynamically populated choices and indirect calls can be
unresolved or attributed to the wrong action. Verify those against the source
before implementing a missing operation.

## Updating a feature

Run `bash ci/lanes/check/feature-sync.sh` on a build host. The light lane
builds the command tree from clap and evaluates privileges in horcrux-auth.
Use `--write` to refresh generated files and review the diff. Remove stale
files for retired operations. The counts are read from the feature files; no shared number file exists, so two branches that add features merge without a conflict.
The full-history privilege job also compares the counts (open gaps, routes without a command) and each changed feature against the merge base. It rejects a newly open gap or a one-sided control change even after regeneration.
New unmatched features need a file containing the feature key
and an exception, for example
`{"feature":"horcrux example","exception":{"reason":"Local recovery must work when the API is offline","review":"2027-03-01"}}`.
Review dates use ISO dates. The lane fails after the review date.

For the disk and ESXi fields, edit the inline schemas in `docs/openapi.yaml`
and run `python3 ci/import-schema.py --write` to refresh the shared Rust
constants. Other areas still rely on captured clap and Leptos controls.
The snapshots detect changes against the reviewed version. They do not prove
that all existing values in both clients are equivalent.

## Follow-up for the web interface

Add a **Copy command** control to each action. Use the generated command
entry and typed form values. Escape each shell argument, omit secrets and
authentication tokens, and show an explicit placeholder for password files.
Start with the six import sources and test the copied command against the
recording server before rolling the control out to every page.

## Reviewing a new entry

`ci/feature-sync.py --write` stops on a new route or command that has no partner on the other side. After looking at the code, give each one a priority with `--open "ROUTE=P1|P2|P3"` (or `--open @file`, one per line), or add a dated `exception` with a reason a user would accept (for example a node-to-node call). Routes and commands inside test code (`#[cfg(test)]`, `#[test]`, `tests/`) are not read by the scan.

## The shared rules

The rule for an exception (a reason a user would accept and a review date that has not passed) is the shared one in
`ci/parity/core.py`, copied byte for byte from `ctg-infrastructure/ci/cli-web-parity/core.py` (`sync.sh <this repo>`) and
pinned by `ci/parity/CORE-SHA256`; `ci/test-core-pin.py` (in this lane) is red when the copy was edited here. Patronus uses
the same file for its whole check. The feature files themselves (`docs/features/*.json`, with per-argument contracts) and the
priority rule (a route with neither side counts as a gap here) stay Horcrux's own.
