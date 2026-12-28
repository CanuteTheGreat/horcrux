#!/bin/bash
# ETPhoneHome real-phone scenarios (run by the lane inside the phone lock; see drv_etph.py for the other side of the phone).
#   scenario.sh usb-tunnel | wifi-tls | release-smoke
# Env from the lane/driver: PL_OUT PL_PKG ANDROID_SERIAL ETPH_DESK ETPH_PHONE_IP ETPH_RELAY ETPH_APK(release-smoke).
# Exit 0 = pass; a line "FAIL ..." + exit 1 = the app failed a check that ran; "INFRA ..." + exit 2 = environment (nothing learnt).
set -u
KIND=${1:?kind}
HERE=$(dirname "$(readlink -f "${BASH_SOURCE[0]}")")
EVD=$(mkdir -p "$PL_OUT" && readlink -f "$PL_OUT")
OUT=$EVD/work; mkdir -p "$OUT"
PKG=${PL_PKG:-solutions.errant.etph}
C=${ETPH_DESK:-hxpl-etph-desk}
export ANDROID_SERIAL=${ANDROID_SERIAL:-R5CR70PMMQR}
. "$HERE/lib.sh"
cleanup() {
  client_stop
  adb shell am broadcast -n $PKG/com.etphonehome.billing.TestHookReceiver --es pro clear >/dev/null 2>&1
  adb shell am force-stop $PKG 2>/dev/null
  adb logcat -d > "$OUT/logcat.txt" 2>&1
  docker cp $C:/w/logs "$OUT/desk-logs" >/dev/null 2>&1
}
trap cleanup EXIT
adb get-state >/dev/null 2>&1 || infra "phone not on adb"
docker exec $C true 2>/dev/null || infra "desk container $C is not running"
BASE_ROUTES=$(X 'ip -4 route | sort')
X 'ip route | grep -q "^default"' && infra "desk container has a default route (isolation broken)"
adb shell pm grant $PKG android.permission.POST_NOTIFICATIONS >/dev/null 2>&1
wake; adb shell am force-stop $PKG

# --- common checks after Stop and at the end ------------------------------------------------------------------
after_stop() {   # $1 label
  local t0; t0=$(now); launch; tap stopButton
  wait_gone 20 && pass "$1 Stop: the desktop tunnel ended in $(( $(now) - t0 ))s" || fail "$1 Stop: the desktop tunnel (etph0) is still up 20 s after Stop"
  sleep 2
  [ "$(service_count)" = 0 ] && pass "$1 Stop: no service left on the phone" || fail "$1 Stop: a service is still running on the phone"
  adb shell ip -o link 2>/dev/null | grep -q ' tun0' && fail "$1 the phone has a tun0 (must never exist)" || pass "$1 the phone has no tun0"
  phone_online && pass "$1 the phone's own internet works after Stop" || echo "NOTE: the phone cannot ping 8.8.8.8 (outside)"
  client_stop; sleep 1
  [ "$(X 'ip -4 route | sort')" = "$BASE_ROUTES" ] && pass "$1 the desk container's routes are exactly as before" || fail "$1 the desk container's routes changed: $(X 'ip -4 route | sort' | tr '\n' ';')"
}
traffic() {      # $1 label: HTTPS + small download through the phone
  local r rc
  r=$(https_through_phone); rc=$?
  if [ $rc = 0 ]; then pass "$1 HTTPS through the phone ($r)"
  elif [ $rc = 2 ]; then infra "$1 the outside does not answer ($r)"
  else fail "$1 the tunnel is up but nothing goes through the phone ($r)"; fi
  r=$(download_small); rc=$?
  [ $rc = 0 ] && pass "$1 small download through the phone intact ($r)" || infra "$1 download from the outside failed ($r)"
}
phone_checks() { # $1 label $2 expected status regexp
  local st; sleep 3; st=$(text_of statusText); echo "$1 statusText: $st"
  echo "$st" | grep -Eq "$2" && pass "$1 phone UI says '$st'" || fail "$1 phone UI says '$st' (expected /$2/)"
  adb shell ip -o link 2>/dev/null | grep -q ' tun0' && fail "$1 the phone has a tun0 (must never exist)" || pass "$1 the phone has no tun0"
  phone_online && pass "$1 the phone keeps its own internet during the session" || echo "NOTE: the phone cannot ping 8.8.8.8 (outside)"
  shot "$KIND-$1-connected.png"
}
force_pro() {
  adb shell am force-stop $PKG
  adb shell am broadcast -n $PKG/com.etphonehome.billing.TestHookReceiver --es pro true >/dev/null; sleep 2
  local ps; launch; ps=$(text_of proStatusText)
  for _ in 1 2 3 4 5 6; do [ -n "$ps" ] && break; launch; sleep 3; ps=$(text_of proStatusText); done
  echo "proStatusText: '$ps'"
  echo "$ps" | grep -q "^ETPH Pro" && pass "Pro forced through the test hook (no purchase)" || { shot "$KIND-pro-failed.png"; fail "the test hook did not make the phone Pro ('$ps')"; return 1; }
}
usb_session() {  # $1 label (phone side: Start in USB mode, client over the adb forward)
  adb logcat -c
  X "timeout 4 bash -c '</dev/tcp/${ETPH_RELAY%:*}/${ETPH_RELAY#*:}'" 2>/dev/null || infra "the host relay ${ETPH_RELAY} is not reachable from the desk container"
  start_mode radioUsb
  wait_log "USB" 15 || echo "NOTE: no USB line in the app log yet"
  client usb --interface etph0 --reconnect --max-retries 0
  if ! wait_iface 30; then
    X 'tail -15 /w/logs/client.log'; shot "$KIND-$1-no-tunnel.png"
    fail "$1 USB: the desktop client got no tunnel (etph0) from the phone in 30 s"; return 1
  fi
  pass "$1 USB: tunnel up (etph0 10.0.0.1)"
  wait_log "Handshake complete" 10 && pass "$1 USB: the app logged 'Handshake complete'" || fail "$1 USB: no 'Handshake complete' in the app log"
  wait_log "Relay started" 10 && pass "$1 USB: the app logged 'Relay started'" || fail "$1 USB: no 'Relay started' in the app log"
}

case "$KIND" in
usb-tunnel)
  force_pro || exit 1
  usb_session usb || { after_stop usb; echo "usb-tunnel: $PASS passed, $FAILN failed"; exit 1; }
  traffic usb
  phone_checks usb "Desktop connected"
  after_stop usb
  ;;
wifi-tls)
  [ -n "${ETPH_PHONE_IP:-}" ] || infra "the phone has no Wi-Fi address"
  force_pro || exit 1
  adb logcat -c
  launch; tap radioWifi; sleep 1
  TOKEN=$(text_of wifiIpText | grep -o 'Auth Token: [^ ]*' | head -1 | cut -d' ' -f3)
  start_mode radioWifi
  [ -n "$TOKEN" ] || { shot wifi-no-token.png; fail "Wi-Fi mode shows no pairing token"; exit 1; }
  wait_log "WiFi server listening" 20 || { shot wifi-not-started.png; fail "Wi-Fi mode did not start (no 'WiFi server listening')"; exit 1; }
  pass "Wi-Fi mode started in the app (Pro), pairing token read from the panel"
  X "timeout 5 bash -c '</dev/tcp/$ETPH_PHONE_IP/8888'" 2>/dev/null || infra "the desk container cannot reach the phone's Wi-Fi address $ETPH_PHONE_IP:8888"
  # a wrong pairing token must be refused: no tunnel
  client wifi --host $ETPH_PHONE_IP --token "0000000000000000000000000000000000000000" --interface etph0 --max-retries 0
  if wait_iface 8; then fail "Wi-Fi: the phone accepted a wrong pairing token"; else pass "Wi-Fi: a wrong pairing token gets no tunnel"; fi
  client_stop; sleep 1
  # a wrong pairing token must be refused: no tunnel
  client wifi --host $ETPH_PHONE_IP --token "0000000000000000000000000000000000000000" --interface etph0 --max-retries 0
  if wait_iface 8; then fail "Wi-Fi: the phone accepted a wrong pairing token"; else pass "Wi-Fi: a wrong pairing token gets no tunnel"; fi
  client_stop; sleep 1
  client wifi --host $ETPH_PHONE_IP --token "$TOKEN" --interface etph0 --reconnect --max-retries 0
  if ! wait_iface 30; then X 'tail -15 /w/logs/client.log'; shot wifi-no-tunnel.png; fail "Wi-Fi: the desktop client got no tunnel from the phone in 30 s"; after_stop wifi; exit 1; fi
  pass "Wi-Fi: tunnel up (etph0 10.0.0.1)"
  wait_log "TLS handshake complete: TLSv1.3" 10 && pass "Wi-Fi: TLS 1.3 handshake with the app" || fail "Wi-Fi: no 'TLS handshake complete: TLSv1.3' in the app log"
  traffic wifi
  phone_checks wifi "Desktop connected \(WiFi, encrypted\)"
  after_stop wifi
  ;;
release-smoke)
  [ -s "${ETPH_APK:-}" ] || infra "no APK for the release smoke"
  # The app exactly as users get it: Play's universal APK, installed with Play as the installer. This phone has no Google account:
  # Google Play's billing client then sends Google Play ("Sign in") to the front the moment the app starts (even with a plain adb
  # install of the Play-signed APK; the debug-signed builds are not affected), so the UI cannot be driven in this form. What the
  # lane checks is what does not need the UI: the exact APK installs, its signer is not the debug key, it starts without a crash,
  # it knows it came from Play, and it ignores the billing test hook (a store build must not be forced to Pro).
  adb shell am force-stop $PKG; adb uninstall $PKG >/dev/null 2>&1
  timeout 120 adb install -g -t -i com.android.vending "$ETPH_APK" > "$OUT/install.log" 2>&1 || { cat "$OUT/install.log"; infra "install of the Play APK failed"; }
  adb shell dumpsys package $PKG | tr -d '\r' | grep -m1 -E 'versionName'
  SIG=$(adb shell dumpsys package $PKG | tr -d '\r' | grep -m1 -o 'signatures:\[[^]]*\]' | head -1)
  echo "signer $SIG"
  [ -n "$SIG" ] && pass "the Play APK is installed and signed ($SIG)" || fail "the Play APK has no signer"
  adb logcat -c; adb shell input keyevent KEYCODE_WAKEUP; adb shell wm dismiss-keyguard >/dev/null 2>&1
  adb shell am start -W -n $PKG/com.etphonehome.MainActivity > "$OUT/start.log" 2>&1; sleep 4
  grep -q "Status: ok" "$OUT/start.log" && pass "the Play APK starts (am start -W: Status ok)" || { cat "$OUT/start.log"; fail "the Play APK did not start"; }
  wait_log "ETPH Pro channel: PLAY (installer com.android.vending)" 15 && pass "channel: the Play copy logs 'ETPH Pro channel: PLAY'" || fail "channel: no 'ETPH Pro channel: PLAY' for the Play copy"
  if adb logcat -b crash -d | grep -q "Process: $PKG"; then adb logcat -b crash -d | tail -20; fail "the Play APK crashed at launch"; else pass "no crash in the crash buffer after launch"; fi
  echo "NOTE app pid after start: $(adb shell pidof $PKG | tr -d '\r')  (Google Play takes the foreground on this accountless phone, the process may end)"
  adb shell am broadcast -n $PKG/com.etphonehome.billing.TestHookReceiver --es pro true > "$OUT/hook.log" 2>&1; sleep 1
  adb logcat -d -s ETPhoneHome:* | grep -qi "test hook.*pro" && fail "the store build honours the billing test hook (it must not)" || pass "the store build ignores the billing test hook"
  FOC=$(adb shell dumpsys activity activities | grep -m1 ResumedActivity | tr -d '\r')
  echo "NOTE foreground after start: $FOC"
  adb shell am force-stop $PKG; adb shell am force-stop com.android.vending
  ;;
*) infra "unknown scenario kind $KIND" ;;
esac
echo "$KIND: $PASS passed, $FAILN failed"
[ "$FAILN" -eq 0 ]
