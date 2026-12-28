"""Helper for the per-app configs (see apps.py for the meaning of the keys)."""
SHARED = "/var/lib/agent-work/canutethegreat/plphone"       # on the build host: ONE sdk + gradle cache for the Android apps (<15 GB in all)
FORGEJO = "CanuteTheGreat/"


def app(name, **kw):
    d = dict(state=f"~/.ctg/state/phone-lane-{name}", remote_dir=f"{SHARED}/{name}", build_lock=f"{SHARED}/build.lock",
             shared_dir=SHARED, ship=["build.sh"], key_paths=[], release_needs_bundle=False, status_context=f"phone-lane-{name}")
    d.update(kw)
    d["repo_url"] = f"https://git.canutethegreat.com/{d['forgejo_repo']}.git"
    return d


