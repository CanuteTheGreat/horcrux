#!/bin/bash
# Inside the gui-smoke container: (1) every binary of the kiosk stack resolves all its symbols, (2) cage starts on a headless wlroots
# backend and runs the installer's GTK UI up to its first page (the same file the image tests wait for: gui-status.json).
fail=0
for b in /usr/bin/cage; do
	bad=$(ldd -r "$b" 2>&1 | grep -E "undefined symbol|not found" || true)
	[ -z "$bad" ] || { echo "FAIL: $b does not resolve:"; echo "$bad" | head -10; fail=1; }
done
[ $fail = 0 ] || exit 1
export XDG_RUNTIME_DIR=/run/user/0 WLR_BACKENDS=headless WLR_RENDERER=pixman LIBSEAT_BACKEND=builtin GSK_RENDERER=cairo GDK_DISABLE=gl,vulkan,dmabuf \
       LIVEINST_RESULT=/run/live-installer/gui-result NO_AT_BRIDGE=1
mkdir -p "$XDG_RUNTIME_DIR" /run/live-installer; chmod 700 "$XDG_RUNTIME_DIR"
dbus-run-session -- cage -s -- /usr/bin/live-installer --ui gui > /run/live-installer/gui.log 2>&1 &
pid=$!
for i in $(seq 1 90); do
	if [ -s /run/live-installer/gui-status.json ]; then
		echo "OK: the graphical installer reached its first page after ${i}s:"; head -c 300 /run/live-installer/gui-status.json; echo
		kill "$pid" 2>/dev/null; wait "$pid" 2>/dev/null; exit 0
	fi
	kill -0 "$pid" 2>/dev/null || break
	sleep 1
done
echo "FAIL: no first page of the graphical installer (cage/live-installer exited or stalled); gui.log:"; tail -30 /run/live-installer/gui.log
kill "$pid" 2>/dev/null; exit 1
