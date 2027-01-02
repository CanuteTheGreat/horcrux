# Sourced by hx_console_android_e2e.sh and hx_console_android_mask_e2e.sh: what an emulator run needs from its host.
# A starved host is a result of its own, never a red of the app and never a green: exit 75 and "NOT RUN: host too slow ...".
# (Runs 76924, 76889, 76256, 76020: "System UI isn't responding" over the app, the journey's taps and reads went to the dialog.
# The main journey already settled its emulator and hid foreign ANR dialogs; the mask journey did neither, ran with 2 cores,
# and both started on 8-core hosts that were already busy: PSI cpu some avg60 of 12 to 61 % with 5 to 7 emulator processes.)

# hxa_not_run OUT REASON: the run ends here as NOT RUN (marker file for the workflow's summary step)
hxa_not_run() {
  local out=$1; shift
  echo "NOT RUN: host too slow: $*. The app and the node were not judged; this is neither a pass nor a failure of the app."
  mkdir -p "$out"; echo "NOT RUN $(hostname): $*" > "$out/NOT-RUN"
  exit 75
}

# hxa_capacity_gate HERE OUT: the shared rule (ci/wait-for-capacity.sh, same as etphonehome's): 4 idle cores for the emulator,
# waited for within one budget (CAPACITY_STATE shared by every emulator step of the job), else NOT RUN.
hxa_capacity_gate() {
  local here=$1 out=$2 rc=0
  bash "$here/../../ci/wait-for-capacity.sh" "${HXA_NEED_CORES:-4}" || rc=$?
  [ "$rc" = 0 ] && return 0
  [ "$rc" = 75 ] && hxa_not_run "$out" "no idle CPU for the emulator on $(hostname) (ci/wait-for-capacity.sh)"
  return "$rc"
}

# hxa_emu_cores: the emulator's vCPUs, the same for every journey (2 on a small box, 4 from 6 cores)
hxa_emu_cores() { echo "${HXA_CORES:-$(( $(nproc) >= 6 ? 4 : 2 ))}"; }

# hxa_settle ADB OUT: after sys.boot_completed wait BY CONDITION until the system answers and the guest is quiet:
# system UI has the focus and answers `dumpsys window` in time, no "Not Responding" dialog on top, and the guest CPU is
# >= 70 % idle for 6 samples of 2 s in a row. At most HXA_SETTLE_S seconds (default 420); not settled = NOT RUN.
hxa_settle() {
  local adb=$1 out=$2 quiet=0 idle="?" n=0 end=$(( $(date +%s) + ${HXA_SETTLE_S:-420} )) win
  "$adb" shell settings put global hide_error_dialogs 1 || true
  while [ "$(date +%s)" -lt "$end" ]; do
    n=$((n+1))
    win=$(timeout 30 "$adb" shell dumpsys window 2>/dev/null | grep "mCurrentFocus=" | head -1 || true)
    if [ -z "$win" ]; then quiet=0; echo "$(date +%T) system does not answer dumpsys window" >> "$out/settle.log"; sleep 2; continue; fi
    case "$win" in *"Not Responding"*) "$adb" shell input keyevent KEYCODE_BACK || true; quiet=0; continue;; esac
    idle=$("$adb" shell 'a=$(head -1 /proc/stat); sleep 2; b=$(head -1 /proc/stat); echo $a $b' 2>/dev/null | awk '{for(k=2;k<=9;k++){ta+=$k;tb+=$(k+11)} d=tb-ta; print (d>0)?int(100*($16-$5)/d):0}')
    echo "$(date +%T) idle ${idle:-?} focus ${win#*mCurrentFocus=}" >> "$out/settle.log"
    if [ "${idle:-0}" -ge 70 ]; then quiet=$((quiet+1)); else quiet=0; fi
    [ "$quiet" -ge 6 ] && { echo "settle: guest idle ${idle}% after $n samples (quiet streak $quiet)"; return 0; }
  done
  hxa_not_run "$out" "the emulator did not settle in ${HXA_SETTLE_S:-420} s (guest idle ${idle}%, quiet streak $quiet of 6)"
}

# hxa_host_facts OUT CORES MB: what this run had and what else was on the host, for the next red (psi is host-wide)
hxa_host_facts() {
  local out=$1; mkdir -p "$out"
  { echo "host: $(nproc) cpus, $(free -m | awk '/Mem:/{print $2" MB RAM, "$7" MB available"}'), emulator -cores $2 -memory $3"
    echo "load: $(cut -d' ' -f1-3 /proc/loadavg)  psi cpu: $(head -1 /proc/pressure/cpu 2>/dev/null)"
    echo "emulator/qemu processes visible: $(pgrep -c 'qemu' 2>/dev/null || echo 0)"; } > "$out/host-facts.txt"
  cat "$out/host-facts.txt"
}
