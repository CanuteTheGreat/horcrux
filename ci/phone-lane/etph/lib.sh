#!/bin/bash
# Phone-UI + desk-container helpers for the ETPhoneHome lane scenarios (source it). Adapted from the owner's QA skill
# (etphonehome-real-device-qa: etph-phone-lib.sh, etph-desk-lib.sh); the skill is not modified.
# Expects: OUT (scratch dir), EVD (evidence dir), PKG, C (desk container), ANDROID_SERIAL exported.
# Reporting: fail() prints a line starting with "FAIL " (the app failed a check that ran); infra() prints "INFRA ..." and exits 2.
PASS=0; FAILN=0
pass() { echo "PASS: $*"; PASS=$((PASS + 1)); }
fail() { echo "FAIL $*"; FAILN=$((FAILN + 1)); }
infra() { echo "INFRA $*"; exit 2; }
now() { date +%s; }
# --- phone UI ---------------------------------------------------------------
dump() { adb shell uiautomator dump /sdcard/etph-ui.xml >/dev/null 2>&1; adb pull /sdcard/etph-ui.xml "$OUT/ui.xml" >/dev/null 2>&1; adb shell rm -f /sdcard/etph-ui.xml; }
ui() { python3 -I - "$OUT/ui.xml" "$PKG" "$1" <<'PY'
import re, sys, xml.etree.ElementTree as ET
for n in ET.parse(sys.argv[1]).getroot().iter("node"):
    if n.get("package") == sys.argv[2] and (n.get("resource-id") or "").endswith(":id/" + sys.argv[3]):
        a, b, c, d = map(int, re.findall(r"\d+", n.get("bounds")))
        if c <= a or d <= b: continue  # off-screen node in the ScrollView ([0,0][0,0]): scroll, never tap (0,0)
        print(f"{(a+c)//2} {(b+d)//2}|{n.get('text')}"); sys.exit(0)
sys.exit(1)
PY
}
tap() { local r; for _ in 1 2 3 4; do dump; r=$(ui "$1") && { adb shell input tap ${r%%|*}; return 0; }; adb shell input swipe 540 1600 540 1000 200; sleep 1; done; return 1; }
text_of() { dump; ui "$1" | cut -d'|' -f2-; }
wake() { adb shell input keyevent KEYCODE_WAKEUP; adb shell wm dismiss-keyguard >/dev/null 2>&1; }
# The phone has no Google account: with the Play-channel copy Google Play can come to the front with its "Sign in" page (the
# billing client). That is the phone, not the app: send Play away and bring the app back (at most 3 times), then it is INFRA.
launch() {
  wake
  for _ in 1 2 3 4; do
    adb shell am start -W -n $PKG/com.etphonehome.MainActivity >/dev/null; sleep 2
    adb shell dumpsys window 2>/dev/null | grep -m1 mCurrentFocus | grep -q "$PKG" && return 0
    adb shell am force-stop com.android.vending; adb shell input keyevent KEYCODE_HOME; sleep 1
  done
  infra "the app is not in the foreground after launch (focus: $(adb shell dumpsys window 2>/dev/null | grep -m1 mCurrentFocus))"
}
tap_allow() { python3 -I - "$OUT/ui.xml" <<'PY' | { read -r x y && adb shell input tap "$x" "$y"; }
import re, sys, xml.etree.ElementTree as ET
for n in ET.parse(sys.argv[1]).getroot().iter("node"):
    if n.get("resource-id","").endswith("permission_allow_button"):
        a,b,c,d=map(int,re.findall(r"\d+",n.get("bounds"))); print((a+c)//2,(b+d)//2); break
PY
}
start_mode() { launch; tap "$1"; sleep 1; tap startButton; sleep 2; dump; grep -q permission_allow_button "$OUT/ui.xml" && tap_allow; }
wait_log() { local n=$(($2 * 2)); for _ in $(seq 1 $n); do adb logcat -d -s ETPhoneHome:* 2>/dev/null | grep -q "$1" && return 0; sleep 0.5; done; return 1; }
service_count() { adb shell dumpsys activity services $PKG 2>/dev/null | grep -c ServiceRecord; }
shot() { adb exec-out screencap -p > "$EVD/$1"; }
phone_online() { [ "$(adb shell ping -c 3 -W 3 8.8.8.8 2>/dev/null | grep -o '[0-9]* received' | cut -d' ' -f1)" = 3 ]; }
# --- desk container (hxpl-etph-desk, created by the driver: no default route, only the phone leads out) -------------------------
X() { docker exec $C bash -c "$1"; }
client() { docker exec -d $C bash -c "export PATH=/w/shim:/qa:\$PATH RUST_LOG=info ETPH_CLIENT_ID=hxpl-etph-lane ETPH_RELAY=$ETPH_RELAY; exec etphonehome $* >/w/logs/client.log 2>&1"; }
client_stop() { X 'pkill -INT -x etphonehome; sleep 1; pkill -KILL -x etphonehome; true' >/dev/null 2>&1; }
iface_up() { X 'ip -4 addr show etph0 2>/dev/null | grep -q 10.0.0.1'; }
wait_iface() { local n=$(($1 * 5)); for _ in $(seq 1 $n); do iface_up && return 0; sleep 0.2; done; return 1; }
wait_gone() { local n=$(($1 * 5)); for _ in $(seq 1 $n); do X 'ip link show etph0 >/dev/null 2>&1' || return 0; sleep 0.2; done; return 1; }
# Traffic through the phone. Pass = any site answers. When none does: if a TCP connect to an IP literal works the tunnel is fine and
# the outside (DNS/site) is the problem = INFRA; if nothing at all passes while the phone itself is online = the app's relay failed.
https_through_phone() {
  local c s
  for s in https://example.com/ https://www.cloudflare.com/ https://www.wikipedia.org/; do
    for _ in 1 2; do
      c=$(X "curl -sS -m 20 -o /dev/null -w '%{http_code}' $s" 2>/dev/null)
      case "$c" in 2??|3??) echo "$c $s"; return 0 ;; esac
      sleep 2
    done
  done
  c=$(X "curl -sk -m 15 -o /dev/null -w '%{http_code}' https://1.1.1.1/" 2>/dev/null)
  if [ "$c" != 000 ] && [ -n "$c" ]; then echo "INFRA-OUTSIDE ip-literal $c"; return 2; fi
  phone_online || { echo "INFRA-OUTSIDE phone offline"; return 2; }
  echo "000 nothing through the phone"; return 1
}
# a small download through the phone (200 kB); the outside failing is INFRA
download_small() {
  local r got
  for u in "https://speed.cloudflare.com/__down?bytes=200000" "https://www.wikipedia.org/static/favicon/wikipedia.ico"; do
    r=$(X "curl -sS -m 40 -o /tmp/dl.bin -w '%{http_code} %{size_download}' '$u'" 2>/dev/null)
    echo "download $u -> $r"
    [ "${r%% *}" = 200 ] && [ "${r##* }" -ge 1000 ] && { echo "$r"; return 0; }
  done
  return 1
}
