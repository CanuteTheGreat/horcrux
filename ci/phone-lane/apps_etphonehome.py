"""ETPhoneHome (solutions.errant.etph): the phone app IS the server (no accounts, no backend). The other side of the phone is a
throwaway desktop-client container on the lane host that has no route out except through the phone (drv_etph.py)."""
from apps_common import app

CFG = app(
    "etphonehome", forgejo_repo="CanuteTheGreat/etphonehome", branch="main",
    pkgs=["solutions.errant.etph"],           # the legacy com.etphonehome (vc 7, data only) is never touched
    relevant=[r"^android/", r"^desktop/", r"^protocol/", r"^\.forgejo/scripts/build-linux-release\.sh$"],
    ship=["etph/build.sh", "../fetch-verified.py"],
    driver="drv_etph", play_pkg="solutions.errant.etph", tracks=("internal", "production"),
    release_needs_bundle=False,
    # main: the CI debug APK with the billing test hooks (Pro forced by `am broadcast`, no purchase)
    scenarios_main=[
        {"name": "usb-tunnel", "kind": "usb-tunnel", "apk_remote": "app-debug-hooks.apk", "timeout": 900, "fail_rcs": []},
        {"name": "wifi-tls", "kind": "wifi-tls", "apk_remote": "app-debug-hooks.apk", "timeout": 900, "fail_rcs": []},
    ],
    # release: Play's universal APK, no hooks (Free tier, channel PLAY); installing it needs the debug-signed copy removed first
    scenarios_release=[
        {"name": "release-smoke", "kind": "release-smoke", "uninstall": ["solutions.errant.etph"], "timeout": 900, "fail_rcs": []},
    ],
)
