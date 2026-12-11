#!/usr/bin/env python3
"""Generate .forgejo/workflows/live-iso-nightly.yml: the ONE scheduled ISO build of this repo (all variants in one run).

Inputs: the per-variant workflows .forgejo/workflows/live-iso-<img>.yml (ISO id = <DE|server>-<init>-<arch>). Their job header (runs-on, container, ...)
and `steps:` are copied verbatim, so the nightly builds exactly what a release (v* tag) builds. Differences by design:
  - no timeout-minutes cap beyond a generous ceiling (stalls are caught by ci/iso-stall-guard.sh, not by the clock);
  - jobs are chained per runner label so a repo never takes more than LANES x86 slots + 1 arm64 slot at once;
  - a `gate` job skips the whole run when an earlier ISO run is still going (no stacking); a `finish` job prints the status table and refreshes the site.
Usage: gen-iso-nightly.py [--check]    (CI: iso-guard runs --check; edit the per-variant files or this script, then re-run)
Per repo consts: CRON (UTC), X86_LANES.
"""
import glob, os, re, sys

HERE = os.path.dirname(os.path.abspath(__file__))
WF = os.path.join(HERE, "..", ".forgejo", "workflows")
OUT = os.path.join(WF, "live-iso-nightly.yml")
CRON = "0 9 * * *"   # UTC: 09:00 = 01:00 PST (02:00 PDT). Patronus uses 30 10 (90 min later) so the two repos never start on the same slots together
X86_LANES = 2
ORDER = ["server-openrc", "server-systemd", "gnome-light-openrc", "gnome-light-systemd", "xfce-openrc"]


def variants():
    vs = []
    for f in sorted(glob.glob(os.path.join(WF, "live-iso-*-*-*.yml"))):
        img = os.path.basename(f)[len("live-iso-"):-len(".yml")]
        vs.append((img, f))
    def key(v):
        base = v[0].rsplit("-", 1)[0]
        return (ORDER.index(base) if base in ORDER else 99, v[0])
    return sorted(vs, key=key)


def split(path):
    t = open(path).read()
    m = re.search(r"(?ms)^jobs:\n  live-iso:\n(?P<head>.*?)^    steps:\n(?P<steps>.*)\Z", t)
    if not m:
        raise SystemExit(f"{path}: cannot find the live-iso job")
    head = [l for l in m.group("head").splitlines() if l.strip() and not re.match(r"\s+(name|timeout-minutes):", l)]
    return head, m.group("steps")


def label(head):
    for l in head:
        m = re.match(r"\s+runs-on:\s*(\S+)", l)
        if m:
            return m.group(1)
    raise SystemExit("no runs-on")


SHARDS = {"kvm": 5, "arm64": 3, "nightly-arm64": 3}   # parallel QEMU test shards per image, by runner label prefix (ci-run.sh PHASE=test SHARD=i/N)
BUILD_LANES = {"kvm": 3, "arm64": 2, "nightly-arm64": 2}   # concurrent ISO BUILDS per label: two builds on one host OOM-kill each other (run 43873: rc=137 on server-systemd + gnome-light-openrc)
RETENTION = 1   # days the build->test hand-off artifact (the ISO) is kept


def nshards(lab):
    for k, v in SHARDS.items():
        if lab.startswith(k):
            return v
    return 2


def step_parts(steps):
    """(steps before the Build/test/publish step, its env lines, its run body lines)"""
    m = re.search(r"(?ms)^(?P<pre>.*?)^      - name: Build, test, publish\n        env:\n(?P<env>.*?)^        run: \|\n(?P<run>.*)\Z", steps)
    if not m:
        raise SystemExit("cannot find the 'Build, test, publish' step")
    return m.group("pre"), m.group("env").rstrip("\n").splitlines(), m.group("run").rstrip("\n").splitlines()


def runbody(run, build):
    """the per-variant run body with ci-run.sh wrapped by the stall guard; only the build job keeps the 'already published' skip"""
    out = []
    for l in run:
        if not build and ("ci-already-published" in l or l.strip().startswith("# nightly: nothing new")):
            continue
        l = re.sub(r'(?m)^(\s*)(FORGEJO_TOKEN= )?bash (\S+/ci-run\.sh) "\$mode"',
                   lambda m: f'{m.group(1)}{m.group(2) or ""}bash ci/iso-stall-guard.sh --watch "$PWD/iso-out-*" -- bash {m.group(3)} "$mode"', l)
        out.append(l)
    return out


def art_up(name, path, cond="always()", keep=True):
    # Forgejo stores artifacts on Backblaze B2, which intermittently answers the v3 "Finalize artifact upload" with 500
    # (bursts of 5/5 internal attempts failing; a finished ISO build was lost that way, runs 12519/12393). Retry the whole
    # upload twice more after a pause; only the last attempt can fail the job.
    ident = "up_" + "".join(c if c.isalnum() else "_" for c in name)
    body = f"""        uses: actions/upload-artifact@v3
        with:
          name: {name}
          path: {path}
          retention-days: {RETENTION}
          if-no-files-found: {"error" if keep else "ignore"}
"""
    return (f"""      - name: Upload {name}
        id: {ident}_1
        continue-on-error: true
        if: ${{{{ {cond} }}}}
""" + body + f"""      - name: Upload {name} (retry 2 after B2 500)
        id: {ident}_2
        continue-on-error: true
        if: ${{{{ ({cond}) && steps.{ident}_1.outcome == 'failure' }}}}
        run: sleep 45
      - name: Upload {name} (attempt 2)
        id: {ident}_2u
        continue-on-error: true
        if: ${{{{ ({cond}) && steps.{ident}_1.outcome == 'failure' }}}}
""" + body + f"""      - name: Pause before upload attempt 3 of {name}
        if: ${{{{ ({cond}) && steps.{ident}_2u.outcome == 'failure' }}}}
        run: sleep 120
      - name: Upload {name} (attempt 3)
        if: ${{{{ ({cond}) && steps.{ident}_2u.outcome == 'failure' }}}}
""" + body)


def art_down(name, path, cond="", soft=False):
    c = f"        if: ${{{{ {cond} }}}}\n" if cond else ""
    return f"""      - name: Download {name}
{c}        {"continue-on-error: true" + chr(10) + "        " if soft else ""}uses: actions/download-artifact@v3
        with:
          name: {name}
          path: {path}
"""


def render():
    vs = variants()
    out, publish_ids = [], []
    counts, lane_prev = {}, {}
    only = "(github.event.inputs.only == '' || contains(github.event.inputs.only, '%s'))"
    for img, f in vs:
        head, steps = split(f)
        lab = label(head)
        n = nshards(lab)
        pre, env, run = step_parts(steps)
        base = "iso_" + re.sub(r"[^a-z0-9]", "_", img)
        hd = "\n".join(head)
        sec_free = [l for l in env if "secrets." not in l]   # test shards never see the signing/publish secrets
        body_b = "\n".join(runbody(run, True))
        body_tail = "\n".join(runbody(run, False))
        def job(jid, name, needs, cond, steps_txt, outputs=""):
            return f"""  {jid}:
    name: {name}
    needs: [{", ".join(needs)}]
    if: ${{{{ {cond} }}}}
{hd}
    timeout-minutes: 1440   # no wall-clock cap of our own (the runner's platform limit still applies): a stalled job is killed by ci/iso-stall-guard.sh on lack of progress
{outputs}    steps:
{steps_txt.rstrip()}
"""
        go = "needs.gate.outputs.go == 'yes' && " + only % img
        lanes = next((v for k, v in BUILD_LANES.items() if lab.startswith(k)), 1)
        cnt = counts.get(lab, 0); counts[lab] = cnt + 1
        lane = (lab, cnt % lanes)
        bneeds = ["gate"] + ([lane_prev[lane]] if lane in lane_prev else [])
        lane_prev[lane] = f"{base}_build"
        # --- build ---
        envb = "\n".join(env + ["          PHASE: build"])
        b = pre.rstrip() + f"""

      - name: Build the ISO (unit tests + image build)
        id: b
        env:
{envb}
        run: |
{body_b}
""".replace("exit 0; fi", 'echo "skip=yes" >> "$GITHUB_OUTPUT"; exit 0; fi') + art_up(f"{img}-handoff", "handoff/", "steps.b.outputs.skip != 'yes'") \
          + art_up(f"{img}-p-build", "phase-out/", "always() && steps.b.outputs.skip != 'yes'", keep=False)
        out.append(job(f"{base}_build", f"Nightly ISO build ({img})", bneeds, f"!cancelled() && {go}", b,
                       "    outputs:\n      skip: ${{ steps.b.outputs.skip }}\n"))
        # --- test shards ---
        tids = []
        for k in range(1, n + 1):
            envt = "\n".join(sec_free + [f"          PHASE: test", f"          SHARD: {k}/{n}"])
            t = pre.rstrip() + "\n\n" + art_down(f"{img}-handoff", "handoff/") + f"""
      - name: QEMU test shard {k}/{n}
        env:
{envt}
        run: |
{body_tail}
""" + art_up(f"{img}-p-t{k}", "phase-out/", "always()", keep=False)
            jid = f"{base}_t{k}"; tids.append(jid)
            out.append(job(jid, f"Nightly ISO tests {k}/{n} ({img})", [f"{base}_build"],
                           f"!cancelled() && needs.{base}_build.result == 'success' && needs.{base}_build.outputs.skip != 'yes'", t))
        # --- publish ---
        envp = "\n".join(env + ["          PHASE: publish", f"          EXPECT_SHARDS: {n}"])
        pp = pre.rstrip() + "\n\n" + art_down(f"{img}-handoff", "handoff/", f"needs.{base}_build.result == 'success'", soft=True)
        for nm in [f"{img}-p-build"] + [f"{img}-p-t{k}" for k in range(1, n + 1)]:
            pp += art_down(nm, f"parts/{nm}", "", soft=True)
        pp += f"""
      - name: Merge results, SBOM, sign, publish
        env:
{envp}
        run: |
{body_tail}
"""
        out.append(job(f"{base}_publish", f"Nightly ISO publish ({img})", ["gate", f"{base}_build"] + tids,
                       f"!cancelled() && {go} && needs.{base}_build.outputs.skip != 'yes'", pp))
        publish_ids.append(f"{base}_publish")
    order = publish_ids
    ids = " ".join(v[0] for v in vs)
    head = f"""# GENERATED by ci/gen-iso-nightly.py from the per-variant live-iso-*.yml (edit those or the generator, then re-run it; iso-guard runs --check).
# THE nightly ISO build of this repo (Ron 2026-12-07: ISO builds at most once a day). One scheduled run builds main HEAD for ALL variants:
#   {ids}
# Pushes, branches, train branches and PRs never start an ISO build (they get the cheap iso-guard checks instead). The per-variant
# live-iso-<variant>.yml files now trigger on v* tags (a release gets its ISOs there) and workflow_dispatch only.
# Manual build: workflow_dispatch of THIS file (inputs: mode=daily publishes to the rolling `daily` pre-release, dry = build + test only;
# only = comma list of variant ids to limit the run). Release: push a v* tag (per-variant files, stable ISO attached to the tag).
# No stacking: the `gate` job skips the run when any other live-iso run of this repo is still running/waiting.
# Red nightly: the run goes red, ci-red-tracker (scheduled runs on main) opens/refreshes its entry; releases are blocked by ci/iso-nightly-gate.sh release.
# Shape per image (2026-12-07, iso-speed): build job -> N parallel QEMU test shards (ci-run.sh PHASE=test SHARD=i/N, balanced by estimated cost) -> publish job (merges the shards, fails when any planned test did not run, then SBOM/sign/publish).\n# The ISO travels as a 1-day artifact. Slots: a variant holds one runner for its build, then up to N for its shards.
name: Live ISO nightly (all variants)

on:
  schedule:
    - cron: '{CRON}'
  workflow_dispatch:
    inputs:
      mode:
        description: 'daily (publish to the rolling pre-release) or dry (build + test only)'
        required: false
        default: 'dry'
      only:
        description: 'optional comma list of variant ids to build (empty = all)'
        required: false
        default: ''

# one nightly at a time; a newer dispatch never cancels a running build (the gate job skips it instead)
concurrency:
  group: "live-iso-nightly-${{{{ github.ref }}}}"
  cancel-in-progress: false

jobs:
  gate:
    name: No-stacking gate
    runs-on: linux-any
    container: catthehacker/ubuntu:act-latest
    timeout-minutes: 10
    outputs:
      go: ${{{{ steps.g.outputs.go }}}}
    steps:
      - name: Checkout
        uses: actions/checkout@v4
        with:
          fetch-depth: 1
      - name: Skip when an earlier ISO run is still going
        id: g
        env:
          FORGEJO_TOKEN: ${{{{ secrets.GITHUB_TOKEN }}}}
        run: bash ci/iso-nightly-gate.sh gate

"""
    tail = f"""  finish:
    name: Status table + site refresh
    needs: [gate, {", ".join(order)}]
    if: ${{{{ always() && needs.gate.outputs.go == 'yes' }}}}
    runs-on: linux-any
    container: catthehacker/ubuntu:act-latest
    timeout-minutes: 15
    steps:
      - name: Checkout
        uses: actions/checkout@v4
        with:
          fetch-depth: 1
      - name: Status of every image
        env:
          FORGEJO_TOKEN: ${{{{ secrets.GITHUB_TOKEN }}}}
        run: |
          bash ci/iso-nightly-gate.sh status --all | tee -a "${{GITHUB_STEP_SUMMARY:-/dev/null}}"
      - name: Refresh the download pages (build date)
        env:
          FORGEJO_TOKEN: ${{{{ secrets.GITHUB_TOKEN }}}}
        run: |
          [ -f .forgejo/workflows/deploy-site.yml ] || exit 0
          curl -fsS -m 30 -X POST -H "Authorization: token $FORGEJO_TOKEN" -H 'Content-Type: application/json' \\
            "$GITHUB_SERVER_URL/api/v1/repos/$GITHUB_REPOSITORY/actions/workflows/deploy-site.yml/dispatches" -d '{{"ref":"main"}}' \\
            || echo "::warning::could not dispatch deploy-site (the scheduled site rebuild picks up the new build date)"
"""
    return head + "\n".join(out) + tail


def main():
    t = render()
    if "--check" in sys.argv:
        cur = open(OUT).read() if os.path.exists(OUT) else ""
        if cur != t:
            print(f"STALE {OUT}: run ci/gen-iso-nightly.py"); sys.exit(1)
        print("live-iso-nightly.yml is up to date"); return
    open(OUT, "w").write(t); print("wrote", OUT)


if __name__ == "__main__":
    main()
