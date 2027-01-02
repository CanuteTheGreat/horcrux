"""A road cut into stages, each one a stored image (PM/Ron 2026-12-31..2027-01-02: "install once, save the result outside the job, every run works on an
overlay of the saved image").

    python3 -B -u -m vmtest.imgchain --chain chains/migrate-old-installs.json --target D --lineage migrate-baseline-openrc-zfs \
        --id-url URL --id-sha SHA --var fs=zfs --var cpus=4 --out /tmp/stages --env-prefix MIG

A chain file lists the stages in order. Every stage has
  recipe  files (or `file::func+func`, `file::@region+region`) whose content is part of its key (imgstore.recipe_hash),
  tree    repo directories whose content is part of its key (the ebuilds a stage installs: gentoo/sys-apps/horcrux-core),
  daily   true = the package index of the day is part of the key (the bridge, restore-dev and the update read the binhost: an image is never older than the daily run),
  store   false = built when needed and not saved (a stage that is cheap, or whose image would only cost disk),
  cmd     the build command: `@BASE@`/`@BASEKEY@` = the parent stage's disk and key, `@DISK@`/`@KEY@` = what it must write, `@out@` = a work dir,
          `@name@` = a --var. It must exit non-zero when a check of the stage fails: then NOTHING is stored and the job is red.
The key of a stage contains the key of its parent, so an edit of a stage's recipe rebuilds that stage and every later one, and nothing earlier.
The target is resolved from the top: a hit on the target copies ONE image and touches no other stage; a miss builds from the nearest stage that is stored.
The daily run (VMT_IMG_FRESH=1) builds every stage again from the published image and writes the results.
"""
from __future__ import annotations

import argparse
import json
import os
import subprocess
import sys
import time

from . import imgstore
from .imgstore import say


def _fill(cmd, repl):
    out = []
    for c in cmd:
        for k, v in repl.items():
            c = c.replace(f"@{k}@", v)
        out.append(c)
    return out


class Chain:
    def __init__(self, spec, lineage, ident, variables, work, store="default", fresh=None, root="."):
        self.spec, self.lineage, self.ident, self.vars, self.work, self.root = spec, lineage, ident, dict(variables), work, root
        self.store, self.fresh = store, fresh
        self.stages = spec["stages"]
        self.how = {}
        self.keys = self._keys()

    def _inputs(self, i, parent_key):
        st = self.stages[i]
        inp = {"recipe": {r: imgstore.recipe_hash(os.path.join(self.root, r) if "::" not in r else os.path.join(self.root, r.split("::", 1)[0]) + "::" + r.split("::", 1)[1])
                          for r in st.get("recipe", [])},
               "vars": {k: self.vars.get(k, "") for k in st.get("vars", [])}}
        if st.get("tree"):
            inp["tree"] = {t: imgstore.tree_hash(os.path.join(self.root, t)) for t in st["tree"]}
        if st.get("daily"):
            inp["day"] = imgstore.day_stamp()
        inp["parent"] = parent_key if parent_key else {"image": self.ident}
        return inp

    def _keys(self):
        keys, parent = [], None
        self._in = []
        for i, st in enumerate(self.stages):
            inp = self._inputs(i, parent)
            self._in.append(inp)
            parent = imgstore.key_for(st["stage"], f"{self.lineage}:{st['stage']}", inp)
            keys.append(parent)
        return keys

    def resolve(self, target):
        """-> {name: path} of the stage `target`, built or taken from the store; builds the stages before it only when they are needed"""
        i = [s["stage"] for s in self.stages].index(target)
        st = self.stages[i]
        os.makedirs(self.work, exist_ok=True)

        def build(paths):
            repl = dict(self.vars, DISK=paths["qcow2"], KEY=paths["key"], out=os.path.join(self.work, f"stage-{st['stage']}"), root=self.root)
            if i > 0:
                parent = self.resolve(self.stages[i - 1]["stage"])
                repl.update(BASE=parent["qcow2"], BASEKEY=parent["key"])
            cmd = _fill(st["cmd"], repl)
            say(f"stage {st['stage']}: building: " + " ".join(cmd)[:300])
            t0 = time.time()
            subprocess.run(cmd, check=True)          # a failed check of the stage is a non-zero exit: the chain stops, nothing is stored
            say(f"stage {st['stage']}: built in {time.time() - t0:.0f} s")
            if i > 0:                                # the parent's copy is not needed any more (the store keeps its own): 8 GB less on the runner
                for p in parent.values():
                    try:
                        os.unlink(p)
                    except OSError:
                        pass
        store = self.store if st.get("store", True) else None
        paths, how = imgstore.ensure(st["stage"], f"{self.lineage}:{st['stage']}", self._in[i], build, os.path.join(self.work, "images"), names=("qcow2", "key"),
                                     fresh=self.fresh, store=store)
        self.how[st["stage"]] = how
        return paths


def main(argv=None):
    ap = argparse.ArgumentParser(prog="vmtest.imgchain")
    ap.add_argument("--chain", required=True)
    ap.add_argument("--target", required=True)
    ap.add_argument("--lineage", required=True)
    ap.add_argument("--id-url", default="")
    ap.add_argument("--id-sha", default="")
    ap.add_argument("--var", action="append", default=[])
    ap.add_argument("--out", required=True)
    ap.add_argument("--root", default=os.environ.get("GITHUB_WORKSPACE", "."))
    ap.add_argument("--env-prefix", default="")
    ap.add_argument("--store", default="", help="comma separated stages to save (overrides the `store` flags of the chain file: a lane that needs only stage A saves A)")
    a = ap.parse_args(argv)
    spec = json.load(open(a.chain))
    if a.store:
        keep = set(a.store.split(","))
        for st in spec["stages"]:
            st["store"] = st["stage"] in keep
    variables = dict(x.split("=", 1) for x in a.var)
    variables.setdefault("iso_url", a.id_url)
    variables.setdefault("iso_sha", a.id_sha)
    ident = imgstore.url_identity(a.id_url, a.id_sha) if (a.id_url or a.id_sha) else "none"
    if ident is None:
        # no sha and no validators: there is no way to know the image did not change, so nothing is stored (slow, never stale)
        say("the image has no sha and the server gives no ETag/Last-Modified: the chain is built without saving")
        ident, store = f"uncached:{time.time()}", None
    else:
        store = "default"
    ch = Chain(spec, a.lineage, ident, variables, a.out, store=store, root=a.root)
    t0 = time.time()
    paths = ch.resolve(a.target)
    say("IMGCHAIN " + " ".join(f"{k}={v}" for k, v in sorted(ch.how.items())) + f" seconds={time.time() - t0:.0f}")
    print("IMGSTORE_PATHS " + json.dumps(paths))
    with open(os.path.join(a.out, "chain.json"), "w") as f:
        json.dump({"how": ch.how, "keys": ch.keys, "target": a.target}, f)
    if a.env_prefix and os.environ.get("GITHUB_ENV"):
        with open(os.environ["GITHUB_ENV"], "a") as f:
            f.write(f"{a.env_prefix}_DISK={paths['qcow2']}\n{a.env_prefix}_KEY={paths['key']}\n{a.env_prefix}_HOW={ch.how.get(a.target, '')}\n")
    return 0


if __name__ == "__main__":
    sys.exit(main())
