# Real-phone lane (Horcrux Console, Android)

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
