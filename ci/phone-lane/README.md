# Real-phone lane (Horcrux Console, SSHerpa, ETPhoneHome, JustTheTip; Android)

Runs the console's Android checks on the dedicated test phone (Samsung SM-N986U, Android 13, USB on the lane host)
instead of only on an emulator (`console-android.yml`). Read the header of `lane.py` for the picture.

| file | where | what |
|---|---|---|
| `lane.py` | lane host | `tick` (timer), `run --sha/--play-vc/--bundle`, `status`; phone snapshot/restore/verify; commit status |
| `hx-phone-lane` | lane host (`~/.ctg/scripts`) | entry script, runs the lane code of origin/main |
| `build.sh`, `node-host.sh` | rw-man-02 | build APKs + node + test images; throwaway node container (127.0.0.1 only) |
| `phone_soak.py` | lane host, in the phone lock | rotations, display-size changes, print round trips; the picture on the PHONE'S screen must follow the guest |
| `e2e_shim.py` | lane host | runs `horcrux-api/tests/hx_console_android_e2e.py` unchanged, smoothing two Samsung quirks |
| `play-fetch.js` | lane host | read-only Play API: newest version of a track, download of the universal APK |
| `install.sh`, `systemd/` | lane host | the user timer `hx-phone-lane.timer` (every 10 min) |

Rules the lane keeps: the phone only through `~/.ctg/scripts/with-ssherpa-phone`; no builds on the lane host; the phone
is left as found (test build and accounts removed, store version reinstalled from the copy pulled first, settings,
display size and density back, screen asleep again); nothing is uploaded or promoted.

Waiting is not failing: wrapper exit 75 (busy), 76 (missing), 77 (guard down), a build still running, a node that
did not come up: outcome `waiting`/`inconclusive`, commit status `pending`, retried by the next tick. Only a `FAIL `
line of a check that really ran is `fail` / `failure`. `python3 test_lane.py` covers the mapping.

Path to the node: phone Wi-Fi -> the lane host's LAN address, port 2222 (socat, `range=<phone ip>/32`; 2222 is already
open to the LAN in the package-managed firewall, which is never hand-edited) -> `ssh -L` -> rw-man-02 `127.0.0.1:18006`
-> node container. All TCP. The node has `wan.enabled` + `wan.force_relay` on for the run, so the console media goes
as TURN over TLS on that one port (the e2e checks the session's `path` is `relay`); the real LAN path would be UDP.

Phone facts: with a `wm size` override the phone scales injected touches by 0.75, so the lane resets the size while
it drives the phone; uiautomator reports all-caps text ("SIGN OUT") and `[0,0][0,0]` bounds for the print notice
buttons; `wm density reset` does not clear the Samsung density override (set the physical value); the phone is
asleep when found (the lane wakes it and dismisses the keyguard, then sleeps it again).

Never `pkill -f`/`pgrep -f` with a bare pattern (it matches your own shell): bracket one letter or use pid files.
If a run was killed, `lane.py _restore RUNDIR` (inside the lock) puts the phone back from that run's `phone-before.json`.

## Other apps (one lane per app, one phone)

`lane.py` is generic: `HXPL_APP=horcrux|ssherpa|etphonehome|justthetip` (or `~/.ctg/scripts/phone-lane APP tick|run|status`) picks
`apps_<app>.py` (repo, branch, packages, trigger paths, build script, scenarios of a main run and of a release run, Play package/tracks)
and `drv_<app>.py` (what is on the other side of the phone). State per app in `~/.ctg/state/phone-lane-APP`, commit status context
`phone-lane-APP`, timer `phone-lane@APP.timer` (every 15 min; `install.sh APP...`). ONE phone lock (`with-ssherpa-phone`) and ONE
`Phone.snapshot/restore/verify` serve all of them; they also cover several packages per app, new files in `/sdcard` and `/data/local/tmp`,
airplane mode/Wi-Fi, `adb forward/reverse` and disabled packages. Builds: rw-man-02 only, `/var/lib/agent-work/canutethegreat/plphone`
(one Android SDK + gradle home for the three Android apps, one build at a time, `lane.py cleanup-host --shared` deletes it all).

| app | repo/branch | main run (after a relevant change) | release run (Play universal APK) | other side of the phone |
|---|---|---|---|---|
| SSHerpa | SSHerpa / master | debug APK: Quick Connect to a throwaway sshd, copy/paste, ssh-config import (2 variants); then the R8 release build | production vc, installed as Play does (`-i com.android.vending`; without it Play's licence check puts the Play sign-in page over the app): the same four checks | `openssh-server` container on rw-man-02 via `DOCKER_HOST=ssh://`, `ssh -L 2399`, the script's `adb reverse` |
| ETPhoneHome | etphonehome / main | debug APK with billing test hooks (Pro forced by the hook): USB tunnel and Wi-Fi TLS with the desktop client | production vc: installs, signer, starts, logs channel PLAY, ignores the test hook. NOT its UI: this phone has no Google account and the app's Play billing client puts Google Play's sign-in page over it | no server: a capped desk container on the lane host with no route out except through the phone; client = CI artifact of main (verified) |
| JustTheTip | justthetip / main | the instrumented suite on the debug APK, and the R8 release build (debug-signed, airplane mode on so no real ad id asks for ads) launched and driven | production vc: launch smoke + UI flow | none |

Waiting is not failing here either (exit 75/76/77 -> `waiting`, status `pending`); only a `FAIL ` line of a check that ran is red.
