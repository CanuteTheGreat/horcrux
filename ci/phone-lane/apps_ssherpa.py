"""SSHerpa real-phone lane config (see apps.py). Repo CanuteTheGreat/SSHerpa, branch master.
Main run: the debug APK (app.ssherpa.debug, beside the store app) and, last, the R8 release-like build (debug-signed app.ssherpa).
Release run: Play's universal APK of the production versionCode, same checks against app.ssherpa."""
from apps_common import app

DBG = "app.ssherpa.debug"
STORE = "app.ssherpa"
_DEBUG_APK = dict(apk_remote="app-debug.apk", package=DBG, uninstall=[DBG], fail_rcs=[1])


def _sc(name, kind, base, **kw):
    d = dict(base, name=name, kind=kind, timeout=900)
    d.update(kw)
    return d


CFG = app(
    "ssherpa", forgejo_repo="CanuteTheGreat/SSHerpa", branch="master",
    pkgs=[STORE, DBG, DBG + ".test", "app.ssherpa.sessionstest"],
    play_pkg=STORE, tracks=("production", "internal"),
    driver="drv_ssherpa", ship=["ssherpa/build.sh"],
    relevant=[r"^android/", r"^shared/", r"^plugin-sdk/", r"^sshj-patched/", r"^terminal-emulator-patched/", r"^terminal-view-patched/",
              r"^dev-scripts/qa-device-evidence\.py$", r"^build\.gradle\.kts$", r"^settings\.gradle\.kts$", r"^gradle/", r"^gradle\.properties$",
              r"^ci/phone-lane/(?:apps_ssherpa\.py|drv_ssherpa\.py|ssherpa/)"],
    scenarios_main=[
        _sc("device-evidence", "device-evidence", _DEBUG_APK),
        _sc("copy-paste", "copy-paste", _DEBUG_APK),
        _sc("config-import-wildcard", "config-import", _DEBUG_APK, variant="wildcard"),
        _sc("config-import-order", "config-import", _DEBUG_APK, variant="order"),
        # R8 build, debug-signed, applicationId app.ssherpa: cannot update over the Play-signed store app, so it runs last
        # (uninstall = [app.ssherpa]); the lane reinstalls the pulled store copy at the end.
        _sc("device-evidence-r8-release", "device-evidence", dict(apk_remote="app-release.apk", package=STORE, uninstall=[STORE], fail_rcs=[1])),
    ],
    # Play universal APK of the current production vc: same Play signing, so `install -r` over the store app works; the app is
    # uninstalled first anyway so the run starts with no data, no old known hosts and the install-time grants of the lane.
    scenarios_release=[
        _sc("device-evidence-play", "device-evidence", dict(package=STORE, uninstall=[STORE], fail_rcs=[1], installer="com.android.vending")),
        _sc("copy-paste-play", "copy-paste", dict(package=STORE, uninstall=[STORE], fail_rcs=[1], installer="com.android.vending")),
        _sc("config-import-wildcard-play", "config-import", dict(package=STORE, uninstall=[STORE], fail_rcs=[1], installer="com.android.vending"), variant="wildcard"),
        _sc("config-import-order-play", "config-import", dict(package=STORE, uninstall=[STORE], fail_rcs=[1], installer="com.android.vending"), variant="order"),
    ],
    release_needs_bundle=False,
)
