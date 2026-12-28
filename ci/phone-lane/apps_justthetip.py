"""Real-phone lane config of JustTheTip (no server, no account: the other side of the phone is nothing)."""
from apps_common import app

STORE = "com.canutethegreat.justthetip"
DEBUG = STORE + ".debug"
DEBUG_TEST = DEBUG + ".test"

CFG = app(
    "justthetip", forgejo_repo="CanuteTheGreat/justthetip", branch="main",
    pkgs=[STORE, DEBUG, DEBUG_TEST],
    relevant=[r"^shared/", r"^androidApp/", r"^gradle/", r"^build\.gradle\.kts$", r"^settings\.gradle\.kts$", r"^gradle\.properties$",
              r"^ci/release-launch-smoke\.sh$", r"^ci/emulator-tests\.sh$", r"^ci/check-release-dex\.py$"],
    ship=["jtt/build.sh"],       # scp'd to <remote_dir>/build.sh (the lane runs {RW}/build.sh)
    driver="drv_jtt", play_pkg=STORE, tracks=("production", "internal"), release_needs_bundle=False,
    # The published artifact first (2.2.1 crashed at launch for every user because QA only ran debug builds): the R8 release
    # build, debug-signed, so the Play-signed app is uninstalled first (the lane reinstalls it from the pulled copy).
    scenarios_main=[
        {"name": "release-launch", "kind": "release-launch", "apk_remote": "app-release-debugsigned.apk", "uninstall": [STORE],
         "timeout": 1200},
        {"name": "instrumented", "kind": "instrumented", "apk_remote": ["app-debug.apk", "app-debug-androidTest.apk"],
         "uninstall": [DEBUG, DEBUG_TEST], "timeout": 2400, "min_tests": 26},
    ],
    # Play's universal APK of the current production versionCode: same signature as the store app, so it is installed over it.
    scenarios_release=[
        {"name": "play-launch", "kind": "release-launch", "uninstall": [], "timeout": 1200},
    ],
)
