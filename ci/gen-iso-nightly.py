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
CRON = "47 18 * * 2"   # UTC, TUESDAY ONLY (Ron 2026-12-26: one build of the collected image changes per week, after the weekly release job at 15:17/16:17 UTC). Patronus uses 17 20 (90 min later) so the two repos never start together
X86_LANES = 2
ORDER = ["server-openrc", "server-systemd", "gnome-light-openrc", "gnome-light-systemd", "xfce-openrc", "kde-openrc", "kde-systemd"]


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
REUSE_SHA_ENV = 'GITHUB_SHA="${REUSE_SHA:-$GITHUB_SHA}" '   # reuse_run: test/publish see the commit the images were BUILT from (SBOM version, release text, status marker)
REUSE = "github.event.inputs.reuse_run"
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
        if "iso-plan.py" in l or "image policy (ci/iso-plan" in l or "git fetch -q --unshallow" in l:
            continue       # the per-variant guard (dry test / urgent only); the nightly's own gate job ran the plan for the whole set
        if not build and ("ci-already-published" in l or l.strip().startswith("# nightly: nothing new")):
            continue
        l = re.sub(r'(?m)^(\s*)(FORGEJO_TOKEN= )?bash (\S+/ci-run\.sh) "\$mode"',
                   lambda m: f'{m.group(1)}{m.group(2) or ""}bash ci/iso-stall-guard.sh --watch "$PWD/iso-out-*" -- bash {m.group(3)} "$mode"', l)
        if not build:   # reuse_run: ci-run.sh must see the commit the images were BUILT from (a no-op string when not reusing)
            l = re.sub(r'(?m)^(\s*)(FORGEJO_TOKEN= )?(bash ci/iso-stall-guard\.sh )', lambda m: f"{m.group(1)}{m.group(2) or ''}{REUSE_SHA_ENV}{m.group(3)}", l)
        out.append(l)
    return out


def art_up(name, path, cond="always()", keep=True):
    return f"""      - name: Upload {name}
        if: ${{{{ {cond} }}}}
        uses: actions/upload-artifact@v3
        with:
          name: {name}
          path: {path}
          retention-days: {RETENTION}
          if-no-files-found: {"error" if keep else "ignore"}
"""


def art_up_retry(name, path, cond):
    """The handoff upload is the one artifact every test shard needs; the Forgejo artifact service flakes (503 / finalize
    timeout, horcrux run 13441) and v3 retries only 5x in ~1 min. Re-attempt twice after a pause before failing the job."""
    def one(n, extra):
        return f"""      - name: Upload {name}{extra[0]}
        id: up{n}
        if: ${{{{ {extra[1]} }}}}
        {"continue-on-error: true" + chr(10) + "        " if n < 3 else ""}uses: actions/upload-artifact@v3
        with:
          name: {name}
          path: {path}
          retention-days: {RETENTION}
          if-no-files-found: error
"""
    pause = lambda n: f"""      - name: Pause before handoff upload retry {n}
        if: ${{{{ steps.up{n}.outcome == 'failure' }}}}
        run: sleep 120
"""
    return (one(1, ("", cond)) + pause(1)
            + one(2, (" (retry 1)", f"steps.up1.outcome == 'failure'")) + pause(2)
            + one(3, (" (retry 2)", f"steps.up2.outcome == 'failure'")))


def art_down(name, path, cond="", soft=False):
    c = f"        if: ${{{{ {cond} }}}}\n" if cond else ""
    return f"""      - name: Download {name}
{c}        {"continue-on-error: true" + chr(10) + "        " if soft else ""}uses: actions/download-artifact@v3
        with:
          name: {name}
          path: {path}
"""


def shard_on(k):
    """reuse_shards: only the listed shards run again (empty = all)"""
    return f"(github.event.inputs.reuse_shards == '' || contains(format(',{{0}},', github.event.inputs.reuse_shards), ',{k},'))"


def reuse_fetch(name, path, run=None, cond=None):
    """reuse_run: take the artifact from the earlier nightly run (download-artifact@v3 only sees its own run)"""
    run = run or "github.event.inputs.reuse_run"
    cond = cond or f"{REUSE} != ''"
    return f"""      - name: Fetch {name} of run ${{{{ {run} }}}}
        if: ${{{{ {cond} }}}}
        env:
          FORGEJO_TOKEN: ${{{{ secrets.GITHUB_TOKEN }}}}
        run: python3 -I ci/iso-reuse.py fetch --run "${{{{ {run} }}}}" --name {name} --dest {path}
"""


def reuse_manifests():
    """reuse_run, publish job: the SBOM's Rust part is read from `git archive HEAD`; make HEAD carry the BUILD commit's Cargo manifests"""
    return f"""      - name: Cargo manifests of the build commit (SBOM)
        if: ${{{{ {REUSE} != '' }}}}
        run: |
          set -e
          git fetch --depth 1 origin "$REUSE_SHA"
          files=$(git ls-tree -r --name-only "$REUSE_SHA" | grep -E '(^|/)Cargo\\.(toml|lock)$')
          # shellcheck disable=SC2086
          git checkout "$REUSE_SHA" -- $files
          git -c user.name=ci -c user.email=ci@localhost commit -q -am "build commit manifests ($REUSE_SHA)" || true
          echo "SBOM manifests from $REUSE_SHA"
        env:
          REUSE_SHA: ${{{{ needs.gate.outputs.reuse_sha }}}}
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
        go = ("needs.gate.outputs.go == 'yes' && " + only % img
              + f" && ({REUSE} != '' || contains(format(',{{0}},', needs.gate.outputs.build_ids), ',{img},'))")   # the plan (ci/iso-plan.py) names the images that have changes
        nore = f"{REUSE} == ''"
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
""".replace("exit 0; fi", 'echo "skip=yes" >> "$GITHUB_OUTPUT"; exit 0; fi') + art_up_retry(f"{img}-handoff", "handoff/", "steps.b.outputs.skip != 'yes'") \
          + art_up(f"{img}-p-build", "phase-out/", "always() && steps.b.outputs.skip != 'yes'", keep=False)
        out.append(job(f"{base}_build", f"Nightly ISO build ({img})", bneeds, f"!cancelled() && {go} && {nore}", b,
                       "    outputs:\n      skip: ${{ steps.b.outputs.skip }}\n"))
        # --- test shards ---
        tids = []
        for k in range(1, n + 1):
            envt = "\n".join(sec_free + [f"          PHASE: test", f"          SHARD: {k}/{n}", "          REUSE_SHA: ${{ needs.gate.outputs.reuse_sha }}"])
            t = pre.rstrip() + "\n\n" + art_down(f"{img}-handoff", "handoff/", nore) + reuse_fetch(f"{img}-handoff", "handoff") + f"""
      - name: QEMU test shard {k}/{n}
        env:
{envt}
        run: |
{body_tail}
""" + art_up(f"{img}-p-t{k}", "phase-out/", "always()", keep=False)
            jid = f"{base}_t{k}"; tids.append(jid)
            out.append(job(jid, f"Nightly ISO tests {k}/{n} ({img})", ["gate", f"{base}_build"],
                           f"!cancelled() && {go} && {shard_on(k)} && (({REUSE} != '' && needs.{base}_build.result == 'skipped') || (needs.{base}_build.result == 'success' && needs.{base}_build.outputs.skip != 'yes'))", t))
        # --- publish ---
        envp = "\n".join(env + ["          PHASE: publish", f"          EXPECT_SHARDS: {n}", "          REUSE_SHA: ${{ needs.gate.outputs.reuse_sha }}"])
        pp = pre.rstrip() + "\n\n" + art_down(f"{img}-handoff", "handoff/", f"{nore} && needs.{base}_build.result == 'success'", soft=True) \
            + reuse_fetch(f"{img}-handoff", "handoff") + reuse_fetch(f"{img}-p-build", f"parts/{img}-p-build") + reuse_manifests() \
            + "".join(reuse_fetch(f"{img}-p-t{k}", f"parts/{img}-p-t{k}", "github.event.inputs.reuse_parts_run", f"github.event.inputs.reuse_shards != '' && !{shard_on(k)}") for k in range(1, n + 1))
        for nm in [f"{img}-p-build"] + [f"{img}-p-t{k}" for k in range(1, n + 1)]:
            pp += art_down(nm, f"parts/{nm}", nore if nm.endswith("-p-build") else "", soft=True)
        pp += f"""
      - name: Merge results, SBOM, sign, publish
        env:
{envp}
        run: |
{body_tail}
"""
        out.append(job(f"{base}_publish", f"Nightly ISO publish ({img})", ["gate", f"{base}_build"] + tids,
                       f"!cancelled() && {go} && (needs.{base}_build.outputs.skip != 'yes' || {REUSE} != '')", pp))
        publish_ids.append(f"{base}_publish")
    order = publish_ids
    ids = " ".join(v[0] for v in vs)
    nmap = ",".join(f"{v[0]}={nshards(label(split(v[1])[0]))}" for v in vs)   # shards per image, for reuse_shards
    head = f"""# GENERATED by ci/gen-iso-nightly.py from the per-variant live-iso-*.yml (edit those or the generator, then re-run it; iso-guard runs --check).
# THE image build of this repo. Ron 2026-12-26: image changes are COLLECTED, ONE build of the set per week (this schedule: Tuesday, after the weekly
# release job) and only the variants whose image inputs changed since their last passing image (ci/iso-inputs.json, ci/iso-plan.py gate). A single
# change never starts a build. Urgent exception: dispatch with urgent=security|cannot-install and a reason. One scheduled run builds main HEAD:
#   {ids}
# Pushes, branches, train branches, tags and PRs never start an ISO build (they get the cheap iso-guard checks instead). The per-variant
# live-iso-<variant>.yml files start nothing by themselves (a dry test of ONE variant, or an urgent fix, by dispatch).
# Manual build: workflow_dispatch of THIS file needs urgent=security|cannot-install + reason (any set), or mode=dry with only=<exactly one variant>.
# Everything else reaches people as packages: the installer updates the new system to the newest packages (liveinst/pkgupdate.py), the daily cheap
# test (live-iso-fresh-install.yml) installs from the EXISTING image and proves exactly that.
# No stacking: the `gate` job skips the run when any other live-iso run of this repo is still running/waiting.
# Red nightly: the run goes red, ci-red-tracker (scheduled runs on main) opens/refreshes its entry; releases are blocked by ci/iso-nightly-gate.sh release.
# Shape per image (2026-12-07, iso-speed): build job -> N parallel QEMU test shards (ci-run.sh PHASE=test SHARD=i/N, balanced by estimated cost) -> publish job (merges the shards, fails when any planned test did not run, then SBOM/sign/publish).\n# The ISO travels as a 1-day artifact. Slots: a variant holds one runner for its build, then up to N for its shards.
name: Live ISO nightly (all variants)
# reuse runs carry a distinct title so the no-stacking gate (ci/iso-nightly-gate.sh) does not count them as a build in flight
run-name: ${{{{ github.event.inputs.reuse_run != '' && format('Live ISO reuse of run {{0}} ({{1}})', github.event.inputs.reuse_run, github.event.inputs.only) || 'Live ISO nightly (all variants)' }}}}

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
        description: 'optional comma list of variant ids to build (empty = all that have image changes)'
        required: false
        default: ''
      urgent:
        description: 'security | cannot-install: a security hole in the live system or installer, or an image that cannot install any more (needs reason)'
        required: false
        default: ''
      reason:
        description: 'with urgent: what the hole is / why the image cannot install (listed in the change list of the image)'
        required: false
        default: ''
      reuse_shards:
        description: 'with reuse_run: comma list of test shard numbers to run again (the others are taken green from reuse_parts_run)'
        required: false
        default: ''
      reuse_parts_run:
        description: 'with reuse_shards: run id of an earlier reuse run of the same handoff whose other shards were green'
        required: false
        default: ''
      reuse_run:
        description: 'run id of an EARLIER main nightly of this repo: do not build, test its handoff artifacts with THIS commit harness and publish them under the build commit (needs only=<image>)'
        required: false
        default: ''

# one nightly at a time; a newer dispatch never cancels a running build (the gate job skips it instead)
concurrency:
  group: "${{{{ github.event.inputs.reuse_run != '' && format('live-iso-nightly-reuse-{{0}}-{{1}}', github.event.inputs.reuse_run, github.event.inputs.only) || format('live-iso-nightly-{{0}}', github.ref) }}}}"
  cancel-in-progress: false

jobs:
  gate:
    name: No-stacking gate
    runs-on: linux-any
    container: catthehacker/ubuntu:act-latest
    timeout-minutes: 10
    outputs:
      go: ${{{{ (steps.g.outputs.go == 'yes' && steps.p.outputs.go == 'yes' && 'yes') || steps.r.outputs.go }}}}
      build_ids: ${{{{ steps.p.outputs.build_ids }}}}
      reuse_sha: ${{{{ steps.r.outputs.reuse_sha }}}}
    steps:
      - name: Checkout
        uses: actions/checkout@v4
        with:
          fetch-depth: 0   # ci/iso-plan.py lists the image changes since each image's last passing build
      - name: Skip when an earlier ISO run is still going
        id: g
        if: ${{{{ github.event.inputs.reuse_run == '' }}}}
        env:
          FORGEJO_TOKEN: ${{{{ secrets.GITHUB_TOKEN }}}}
        run: bash ci/iso-nightly-gate.sh gate
      - name: Image build plan (what changed in the image since each image's last passing build; only those are built)
        id: p
        if: ${{{{ github.event.inputs.reuse_run == '' }}}}
        env:
          FORGEJO_TOKEN: ${{{{ secrets.GITHUB_TOKEN }}}}
        run: python3 ci/iso-plan.py gate --event "$GITHUB_EVENT_NAME" --only "${{{{ github.event.inputs.only }}}}" --mode "${{{{ github.event.inputs.mode }}}}" --urgent "${{{{ github.event.inputs.urgent }}}}" --reason "${{{{ github.event.inputs.reason }}}}"
      - name: Reuse the handoffs of an earlier nightly (no build; refused unless it is a main nightly of this repo with green builds)
        id: r
        if: ${{{{ github.event.inputs.reuse_run != '' }}}}
        env:
          FORGEJO_TOKEN: ${{{{ secrets.GITHUB_TOKEN }}}}
        run: |
          python3 -I ci/iso-reuse.py check --run "${{{{ github.event.inputs.reuse_run }}}}" --only "${{{{ github.event.inputs.only }}}}" \\
            --shards "${{{{ github.event.inputs.reuse_shards }}}}" --parts-run "${{{{ github.event.inputs.reuse_parts_run }}}}" --nshards-map "{nmap}"
          echo "go=yes" >> "$GITHUB_OUTPUT"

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
