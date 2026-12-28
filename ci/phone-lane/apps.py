"""Per-app configuration of the real-phone lane. One entry per app; lane.py reads CFG = APPS[$HXPL_APP].

  pkgs            packages the lane may touch on the phone (store package first, then debug/test variants): pulled before the
                  run and reinstalled after it if they were there, removed if they were not
  relevant        regexes of the repo paths that start a run after a change on the app's main branch
  ship            lane files copied to the build host (build.sh + helpers); build.sh RW SHA12 KEY builds into RW/bundles/SHA12
  scenarios_main  what runs after a change on main (apks come from the bundle on the build host)
  scenarios_release  what runs before a release, on Play's universal APK (apk_file is filled in)
  tracks / play_pkg  where the release gate looks (read-only Play API)
  driver          module with up(ctx)->env, command(ctx, sc, env)->(argv, env), down(ctx): the other side of the phone
A scenario script reports like the Horcrux e2e: a line "FAIL ..." and a non-zero exit = a check ran and failed (red);
"INFRA ..." / any other non-zero exit = nothing learnt (inconclusive, waiting, retried). `fail_rcs` lists exit codes a script
uses for "the app failed".
"""
SHARED = "/var/lib/agent-work/canutethegreat/plphone"       # on the build host: ONE sdk + gradle cache for the Android apps (<15 GB in all)
FORGEJO = "CanuteTheGreat/"


def app(name, **kw):
    d = dict(state=f"~/.ctg/state/phone-lane-{name}", remote_dir=f"{SHARED}/{name}", build_lock=f"{SHARED}/build.lock",
             shared_dir=SHARED, ship=["build.sh"], key_paths=[], release_needs_bundle=False, status_context=f"phone-lane-{name}")
    d.update(kw)
    d["repo_url"] = f"https://git.canutethegreat.com/{d['forgejo_repo']}.git"
    return d


APPS = {
    "horcrux": dict(
        state="~/.ctg/state/hx-phone-lane", remote_dir="/var/lib/agent-work/canutethegreat/hxphone", build_lock=None, shared_dir=None,
        forgejo_repo=FORGEJO + "horcrux", repo_url="https://git.canutethegreat.com/CanuteTheGreat/horcrux.git", branch="main",
        status_context="phone-lane", driver="drv_horcrux", play_pkg="solutions.errant.horcrux", tracks=("internal", "alpha"),
        pkgs=["solutions.errant.horcrux"], release_needs_bundle=True, ship=["build.sh", "node-host.sh"],
        key_paths=["crates/horcrux-guest-tools", "ci/linux-test-image.py", "ci/mobile-console-guest.sh", "ci/build-guest-tools-pkgs.sh",
                   "ci/build-guest-tools-iso.sh", "ci/install-rust.sh", "rust-toolchain.toml"],
        relevant=[r"^horcrux-mobile-android/", r"^crates/horcrux-console-client/", r"^crates/horcrux-console-ffi/",
                  r"^horcrux-api/tests/hx_console_android_", r"^crates/horcrux-guest-tools/", r"^ci/linux-test-image\.py$",
                  r"^ci/build-guest-tools-", r"^crates/horcrux-vm/src/console/", r"^ci/mobile-console-guest\.sh$",
                  r"^ci/phone-lane/(?!apps\.py|drv_(ssherpa|etph|jtt)|ssherpa/|etph/|jtt/)", r"^\.forgejo/workflows/console-android"],
        scenarios_main=[{"name": "e2e-debug", "kind": "e2e-debug", "apk_remote": "app-debug-hooks.apk", "timeout": 3600},
                        {"name": "e2e-release", "kind": "e2e-release", "apk_remote": "app-release.apk", "timeout": 3600},
                        {"name": "soak", "kind": "soak", "apk_remote": "app-debug-hooks.apk", "rotations": 3, "resizes": 2, "prints": 2,
                         "shots": "fail", "timeout": 3600}],
        scenarios_release=[{"name": "e2e-play-universal", "kind": "e2e-release", "timeout": 3600}],
    ),
}
