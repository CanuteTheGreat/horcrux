#!/usr/bin/env python3
"""l1-run.py HOST_KERNEL L1.img ART_DIR OUT_DIR [steps] [v]: boot the nested USB VM / audio VM test and judge it.

L0 (this machine, KVM) runs L1 = the hardened reference host kernel (no USB, no sound) + the Debian rootfs of make-l1.sh, under an emulated Intel IOMMU, with an
emulated xHCI controller (a hub, three keyboards, a disk behind it) and an emulated Intel HDA codec whose output L0's QEMU writes to a WAV file. Inside L1, /l1-init
claims both PCI functions with vfio-pci, runs the REAL supervisor (`horcrux svcvm run`) which starts the USB VM and the audio VM (L2), and plays the owner with the real
CLI. This script reads the `OCC1|key|value` report from the serial console and listens to the WAV L0's codec wrote (Goertzel filters).
Nested KVM with an emulated IOMMU and emulated devices: NOT real hardware, NOT real DMA isolation, NOT a real keyboard or sound card (docs/OCCLUMENCY-USB-AUDIO.md)."""
import array, json, math, os, re, subprocess, sys, time

kernel, l1img, art, out = sys.argv[1:5]
steps = sys.argv[5] if len(sys.argv) > 5 else "all"
init = os.environ.get("HX_L1_INIT", "openrc")  # the host leg: openrc (the lab's init is PID 1) or systemd (real systemd, the packaged unit)
assert init in ("openrc", "systemd"), init
os.makedirs(out, exist_ok=True)
log = os.path.join(out, "l1-serial.log"); wav = os.path.join(out, "hda.wav"); disk = os.path.join(out, "usbdisk.img")
with open(disk, "wb") as f: f.truncate(16 * 1024 * 1024)
cmd = ["qemu-system-x86_64", "-machine", "q35,accel=kvm,kernel-irqchip=split", "-cpu", "host", "-smp", "4", "-m", "3072", "-nographic", "-no-reboot",
       "-device", "intel-iommu,intremap=on,caching-mode=on",
       "-kernel", kernel, "-append", f"console=ttyS0 root=/dev/vda rw {'init=/lib/systemd/systemd systemd.show_status=no systemd.log_level=warning' if init == 'systemd' else 'init=/l1-init'} hx_init={init} intel_iommu=on iommu.strict=1 iommu.passthrough=0 panic=-1 hx_steps={steps}",
       "-drive", f"file={l1img},if=none,id=d0,format=raw,snapshot=on", "-device", "virtio-blk-pci,drive=d0",
       "-device", "qemu-xhci,id=xhci",
       "-device", "usb-hub,bus=xhci.0,port=3",
       "-device", "usb-kbd,bus=xhci.0,port=1,serial=KBDA", "-device", "usb-kbd,bus=xhci.0,port=2,serial=KBDB", "-device", "usb-kbd,bus=xhci.0,port=3.1,serial=KBDC",
       "-drive", f"file={disk},if=none,id=ud0,format=raw", "-device", "usb-storage,bus=xhci.0,port=4,drive=ud0,serial=DISK1",
       "-audiodev", f"wav,id=a0,path={wav},out.frequency=48000,out.channels=2,out.format=s16",
       "-device", "intel-hda", "-device", "hda-output,audiodev=a0"]
idle = float(os.environ.get("L1_IDLE_SECS", "600"))
t0 = time.time()
with open(log, "wb") as lf:
    p = subprocess.Popen(cmd, stdout=lf, stderr=subprocess.STDOUT, stdin=subprocess.DEVNULL)
    last, size = time.time(), 0
    while p.poll() is None:
        time.sleep(2)
        s = os.path.getsize(log)
        if s != size: size, last = s, time.time()
        elif time.time() - last > idle:
            p.kill(); print(f"STALL: no console output for {idle}s"); break
txt = open(log, errors="replace").read().replace("\r", "")
rep = {}
for m in re.finditer(r"^OCC1\|([\w.-]+)\|(.*)$", txt, re.M):
    rep.setdefault(m.group(1), []).append(m.group(2).strip())
def g(k, i=0, d=None):
    v = rep.get(k); return v[i] if v and len(v) > i else d
def num(k, d=-1):
    try: return int(re.sub(r"\D", "", (g(k, 0, "") or "").split()[0] if g(k) else "") or d)
    except (ValueError, IndexError): return d
def rc(k):  # "<rc> text" -> rc
    try: return int((g(k) or "x").split()[0])
    except ValueError: return -1
checks = []
def chk(name, ok, detail=""): checks.append({"name": name, "ok": bool(ok), "detail": str(detail)[:300]})
def phase(n): return steps == "all" or n in steps.split(",")
def states(): return [l.split("OCCU|state|", 1)[1] for l in txt.splitlines() if "OCCU|state|" in l]  # only for diagnostics

# ---- what L0's codec wrote: tone amplitude per 0.1 s block, Goertzel with a Hann window, judged against the floor of the same block (audio_check.py)
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import audio_check
FREQ = {"work1": 440, "bad1_muted": 977, "unknown": 2711, "bad1_unmuted": 1531}
RAWMAX = 0; peak = {}; blocks = {}; secs = 0; ASUM = {}
if phase("audio"):
    try: mono = audio_check.read_mono(wav)
    except OSError: mono = []
    ares = audio_check.analyze(mono, list(FREQ.values())); secs = ares["secs"]; RAWMAX = ares["rawmax"]
    LOUD = audio_check.loud_level(ares, 440)
    peak = {f: max(v, default=0.0) for f, v in ares["amp"].items()}
    # blocks[f]: blocks in which f stands out of its own block's noise floor by 12 dB and is >= 1 % of the loud tone (a leak of 2 to 5 % is found, a dropout block is not)
    blocks = {f: audio_check.present(ares, f, LOUD) for f in ares["amp"]}
    ASUM = audio_check.summary(ares, list(FREQ.values()), 440)
    print("AUDIO-SUMMARY " + json.dumps(ASUM), flush=True)

chk("l1-finished", g("done") == "all", g("done"))
# ---- the host has no USB and no sound
chk("host_has_no_usb_or_sound.kernel-has-no-usb-or-sound-built-in", g("host-usb-sound-config") == "0", g("host-usb-sound-config"))
chk("host_has_no_usb_or_sound.no-usb-or-sound-module-loaded", g("host-modules") is not None and not re.search(r"usb|xhci|hid|snd|sound|uvc", " ".join(rep.get("host-modules", []))), g("host-modules"))
chk("host_has_no_usb_or_sound.no-usb-device-no-sound-card-no-snd-node-no-usb-input", [g("host-usb-bus-devices"), g("host-sound-cards"), g("host-dev-snd"), g("host-input-devices")] == ["0", "0", "0", "0"],
    [g("host-usb-bus-devices"), g("host-sound-cards"), g("host-dev-snd"), g("host-input-devices"), g("host-input-names")])
chk("lockdown-integrity", "[integrity]" in (g("lockdown") or "") or "[confidentiality]" in (g("lockdown") or ""), g("lockdown"))
chk("controllers-found", re.match(r"\d{4}:", g("xhci") or "") and re.match(r"\d{4}:", g("hda") or ""), f"xhci={g('xhci')} hda={g('hda')}")
chk("controllers-had-no-driver-on-the-host", g("xhci-driver-before") == "none" and g("hda-driver-before") == "none", f"{g('xhci-driver-before')} {g('hda-driver-before')}")
chk("claim-by-vfio-pci", g("xhci-driver-after") == "vfio-pci" and g("hda-driver-after") == "vfio-pci", f"{g('xhci-driver-after')} {g('hda-driver-after')}")
chk("vIOMMU-groups", num("iommu-groups") > 0, g("iommu-groups"))
chk("config-check-ok", "ok" in (g("config-check") or "").lower() or "valid" in (g("config-check") or "").lower(), g("config-check"))
# ---- the two VMs
chk("usbvm-up", g("usbvm-up") == "yes", g("usbvm-up"))
chk("audiovm-up", g("audiovm-up") == "yes", g("audiovm-up"))
chk("svcvm_unprivileged.usbvm-uid", num("usbvm-uid") >= 300000, g("usbvm-uid"))
chk("svcvm_unprivileged.audiovm-uid", num("audiovm-uid") >= 300000, g("audiovm-uid"))
chk("svcvm_unprivileged.seccomp-filter", g("usbvm-seccomp") == "2" and g("audiovm-seccomp") == "2", f"{g('usbvm-seccomp')} {g('audiovm-seccomp')}")
chk("svcvm_unprivileged.no-new-privs-empty-caps", g("usbvm-nonewprivs") == "1" and (g("usbvm-capeff") or "x").strip("0") == "", f"{g('usbvm-nonewprivs')} {g('usbvm-capeff')}")
chk("svcvm_unprivileged.owns-the-vfio-group", num("usbvm-vfio-fd") >= 1 and num("audiovm-vfio-fd") >= 1, f"{g('usbvm-vfio-fd')} {g('audiovm-vfio-fd')}")
chk("svcvm_unprivileged.no-disk-no-net-on-the-usb-vm", g("usbvm-cmdline-has-disk-or-net") == "0", g("usbvm-cmdline-has-disk-or-net"))
chk("supervisor-reports-isolated", (g("supervisor-isolated") or "").lower() == "true", g("supervisor-isolated"))
# ---- both VMs run the PACKAGES: the kernel and the initramfs of the manifest, from the host's own verified store copy, under the release key the host pins
for vm, pre in (("usbvm", "usbvm"), ("audiovm", "audiovm")):
    k = g(f"{vm}-kernel") or ""
    chk(f"packaged_images.{vm}-boots-the-packaged-kernel-from-the-verified-store", re.search(rf"-kernel \S*occlumency/{pre}/images/\S*vmlinuz", k) is not None, k)
    st = g(f"{vm}-image-status") or ""
    chk(f"packaged_images.{vm}-image-active-and-verified", "active:" in st and "Some" in st.split("active:")[1].split("|")[0], st)
chk("packaged_images.usbvm-initramfs-is-the-packaged-one", re.search(r"-initrd \S*occlumency/usbvm/images/\S*initrd\.img", g("usbvm-initrd") or "") is not None, g("usbvm-initrd"))
chk("packaged_images.no-refusal-note-while-the-images-are-good", (lambda n: n.get("refused") is None and n.get("verified") is True)(json.loads(g("usbvm-image-note") or "{}")), g("usbvm-image-note"))
chk("audio-vm-sees-the-codec", "pcm=yes" in (g("audiovm-console-sound") or ""), g("audiovm-console-sound"))

if phase("usb"):
    seen = g("usb-seen") or ""
    chk("new_keyboard_asks.all-new-devices-seen-and-held", all(k in seen for k in ("KBDA", "KBDB", "DISK1")) and "hold" in seen, seen)
    before = g("usb-before-answer") or ""
    chk("new_keyboard_asks.nothing-bound-before-the-owner-answers", before != "" and not re.search(r"serial=(KBD|DISK)\w* auth=1", before) and "bound=0" in before and re.search(r"input=0 sd=0", before), before)
    chk("new_keyboard_asks.prompts-for-keyboards-disk-and-hub-keyboard", all(re.search(rf"{k}=\S+", g("usb-prompts") or "") for k in ("kbda", "kbdb", "disk")), g("usb-prompts"))
    chk("keyboards_never_go_to_a_domain", rc("refuse-keyboard-to-domain") != 0, g("refuse-keyboard-to-domain"))
    chk("storage_goes_to_one_chosen_domain.not-to-the-host-not-to-nobody", rc("refuse-storage-to-host") != 0 and rc("refuse-storage-without-domain") != 0, f"{g('refuse-storage-to-host')} / {g('refuse-storage-without-domain')}")
    chk("owner-answers-accepted", g("allow-kbda") == "0" and g("deny-kbdb") == "0" and g("allow-disk-to-work1") == "0", f"{g('allow-kbda')} {g('deny-kbdb')} {g('allow-disk-to-work1')}")
    after = g("usb-after-answer") or ""
    chk("approved_device_binds_in_the_usb_vm", "serial=KBDA auth=1" in after and re.search(r"serial=KBDA auth=1 bound=[1-9]", after) and "serial=DISK1 auth=1" in after, after)
    chk("denied_keyboard_stays_dead", re.search(r"serial=KBDB auth=0 bound=0", after) is not None, after)
    chk("unanswered_keyboard_behind_the_hub_stays_dead", re.search(r"serial=KBDC auth=0 bound=0", after) is not None, after)
    chk("storage_grant_recorded_for_work1_read_only", "DISK1" in (g("usb-devices-doc") or "") and "work1" in (g("usb-devices-doc") or ""), g("usb-devices-doc"))
    chk("timeout_is_deny", num("usb-timeout-pending") == 0 and num("usb-timeout-audit") >= 1 and re.search(r"serial=KBDC auth=0", g("usb-after-timeout") or ""), f"pending={g('usb-timeout-pending')} audit={g('usb-timeout-audit')} {g('usb-after-timeout')}")
    chk("revoke_deauthorizes", g("revoke-disk") == "0" and re.search(r"serial=DISK1 auth=0", g("usb-after-revoke") or "") is not None, f"{g('revoke-disk')} {g('usb-after-revoke')}")
if phase("contain"):
    chk("usb_vm_crash_contained.restarted-with-memory", g("crash-restarted") == "yes" and num("crash-kbda-remembered") >= 1 and num("crash-kbdb-still-denied") >= 1, f"{g('crash-restarted')} {g('crash-state')}")
    chk("usb_vm_crash_contained.unanswered-asks-again", num("crash-kbdc-asks-again") >= 1, g("crash-kbdc-asks-again"))
    chk("usb_vm_crash_contained.audio-vm-and-domains-untouched", g("crash-audiovm-untouched") == "yes" and g("crash-domain-untouched") == "yes", f"{g('crash-audiovm-untouched')} {g('crash-domain-untouched')}")
    chk("lying_usb_vm_cannot_get_a_device_enabled.nothing-authorized", num("lie-authorized") == 0 and num("lie-fake-keyboards-held") >= 1, f"auth={g('lie-authorized')} fake_held={g('lie-fake-keyboards-held')} {g('lie-pending')}")
    chk("lying_usb_vm_cannot_get_a_device_enabled.untouched", g("lie-domain-untouched") == "yes" and g("lie-audiovm-untouched") == "yes", f"{g('lie-domain-untouched')} {g('lie-audiovm-untouched')}")
    chk("flooding_usb_vm_is_dropped.reports-refused-nothing-authorized", num("flood-bad-reports", 0) >= 1 and num("flood-authorized") == 0, f"bad={g('flood-bad-reports')} err={g('flood-last-error')} auth={g('flood-authorized')}")
    chk("flooding_usb_vm_is_dropped.host-stays-responsive-domains-untouched", num("flood-host-cli-ms") < 10000 and g("flood-domain-untouched") == "yes", f"{g('flood-host-cli-ms')}ms {g('flood-domain-untouched')}")
    chk("hung_usb_vm_is_killed_and_restarted", g("hang-restarted") == "yes" and "hung" in (g("hang-last") or "") and g("hang-domain-untouched") == "yes", f"{g('hang-restarted')} {g('hang-last')} {g('hang-domain-untouched')}")
chk("lab.long-lived-domains-booted-before-the-test", g("domains-booted") == "yes", g("domains-booted"))
if phase("contain") or phase("loop"):
    tl = g("loop-timeline") or ""
    chk("boot_looping_usb_vm_ends_failed.moves-on-every-step", g("loop-wait-rc") == "0" and g("loop-state") == "failed" and g("loop-up-marker") == "absent" and num("loop-qemu-left") == 0, f"rc={g('loop-wait-rc')} state={g('loop-state')} up={g('loop-up-marker')} qemu={g('loop-qemu-left')} last={g('loop-wait-last')} timeline={tl}")
    # fails closed in EVERY state of the loop, over every boot: the console log of the USB VM keeps all of them
    # a start whose guest never printed its boot line (run 72716: the first of four starts ran into the 90 s boot limit on a loaded host) has no line to count: boots <= restarts, every line that exists must be locked
    chk("boot_looping_usb_vm_fails_closed.every-boot-locked-nothing-ever-authorized", num("loop-boots") >= 2 and num("loop-boots") <= num("loop-restarts") and num("loop-boots-not-locked") == 0 and num("loop-ever-authorized") == 0 and num("loop-ever-bound") == 0 and num("loop-authorized") == 0, f"boots={g('loop-boots')} restarts={g('loop-restarts')} unlocked-boots={g('loop-boots-not-locked')} ever-auth={g('loop-ever-authorized')} ever-bound={g('loop-ever-bound')} now={g('loop-authorized')}")
    chk("boot_looping_usb_vm_leaves_audio_and_domains_alone", g("loop-domain-untouched") == "yes" and g("loop-audiovm-up") == "yes", f"{g('loop-domain-untouched')} {g('loop-audiovm-up')}")
if phase("contain"):
    chk("usb_vm_recovers_and_asks_again", g("recovery-usbvm-up") == "yes" and num("recovery-pending") >= 1 and g("recovery-domain-untouched") == "yes", f"{g('recovery-usbvm-up')} {g('recovery-pending')} {g('recovery-domain-untouched')}")
if phase("audio"):
    chk("audio_rules_default_muted_for_untrusted", "bad1" in (g("audio-rules") or "") and "work1" in (g("audio-rules") or ""), g("audio-rules"))
    chk("domain_audio.domain-sent-its-stream", "done" in (g("dom-a1") or "") and "done" in (g("dom-b1") or ""), f"{g('dom-a1')} / {g('dom-b1')}")
    chk("domain_audio.unmuted-domain-tone-reaches-the-emulated-codec-output", blocks.get(440, 0) >= 5 and peak.get(440, 0) > 1000, f"440Hz peak={peak.get(440)} blocks={blocks.get(440)} wav={secs:.1f}s max-sample={RAWMAX}")
    chk("domain_audio.muted-domain-tone-does-not-reach-it", blocks.get(977, 1) < audio_check.MIN_BLOCKS, f"977Hz blocks standing out of the floor={blocks.get(977)} (need < {audio_check.MIN_BLOCKS}) peak={peak.get(977)} wav={secs:.1f}s {json.dumps(ASUM.get('tones', {}).get('977'))}")
    chk("domain_audio.unknown-domain-refused", blocks.get(2711, 1) < audio_check.MIN_BLOCKS, f"2711Hz blocks standing out of the floor={blocks.get(2711)} (need < {audio_check.MIN_BLOCKS}) peak={peak.get(2711)} {json.dumps(ASUM.get('tones', {}).get('2711'))}")
    chk("domain_audio.muted-stream-never-reached-the-audio-vm", audio_check.muted_stream_not_forwarded(g("audio-audit")), g("audio-audit"))
    chk("domain_audio.unmute-takes-effect", g("unmute-bad1") == "0" and blocks.get(1531, 0) >= 5 and peak.get(1531, 0) > 1000, f"1531Hz peak={peak.get(1531)} blocks={blocks.get(1531)}")
    chk("no_capture.port-4312-closed-by-host", "closed-by-host" in (g("dom-a1") or "") or "reset-by-host" in (g("dom-a1") or ""), g("dom-a1"))
    chk("no_capture.owner-cannot-allow-capture", rc("refuse-capture-via-cli") != 0 or "capture" in (g("refuse-capture-via-cli") or "").lower(), g("refuse-capture-via-cli"))
    chk("audio_vm_crash_contained", g("audio-crash-restarted") == "yes" and g("audio-crash-usbvm-untouched") == "yes" and g("audio-crash-domain-untouched") == "yes",
        f"{g('audio-crash-restarted')} {g('audio-crash-usbvm-untouched')} {g('audio-crash-domain-untouched')}")
if phase("image"):
    # a refused image: the VM does not start, USB stays locked / sound stays off, and the owner is told the real reason on the page's data and on the command line
    CASES = [("usb-changed", "usb", r"initrd\.img.*not the signed|changed"), ("usb-changed-kernel", "usb", r"vmlinuz.*not the signed|changed"),
             ("usb-unsigned", "usb", r"manifest\.json\.asc|missing signature"), ("usb-wrongkey", "usb", r"does not verify|signature"),
             ("usb-wrongkind", "usb", r"kind .* is not the USB VM image"), ("audio-changed", "audio", r"initrd\.img.*not the signed|changed")]
    for n, vm, why in CASES:
        who = "USB is locked" if vm == "usb" else "sound is off"
        chk(f"image_refused.{n}.state-never-up-backoff-failed-or-a-retry-starting", g(f"img-{n}-state") in ("backoff", "failed", "starting"), g(f"img-{n}-state"))
        chk(f"image_refused.{n}.vm-is-not-running", g(f"img-{n}-up") == "no" and g(f"img-{n}-qemu") == "0", f"up={g(f'img-{n}-up')} qemu={g(f'img-{n}-qemu')}")
        chk(f"image_refused.{n}.controller-stays-with-vfio-pci-host-bus-empty", g(f"img-{n}-driver") == "vfio-pci" and (vm != "usb" or g(f"img-{n}-host-usb") == "0"), f"{g(f'img-{n}-driver')} host-usb={g(f'img-{n}-host-usb')}")
        m = g(f"img-{n}-message") or ""
        chk(f"image_refused.{n}.page-message-says-the-real-reason", who in m and re.search(why, m, re.I) is not None, m)
        c = g(f"img-{n}-cli") or ""
        chk(f"image_refused.{n}.command-line-shows-it-too", c.startswith("!") and re.search(why, c, re.I) is not None, c)
        chk(f"image_refused.{n}.verify-command-gives-the-same-reason", re.search(why, g(f"img-{n}-verify") or "", re.I) is not None, g(f"img-{n}-verify"))
    chk("image_refused.usb-older.not-started-and-says-older", g("img-usb-older-up") == "no" and re.search(r"older", g("img-usb-older-message") or "", re.I) is not None, f"{g('img-usb-older-up')} {g('img-usb-older-message')}")
    chk("image_refused.good-packages-run-again-after-the-cases", g("img-restored") == "usb=yes audio=yes", g("img-restored"))
# hardening.* : the packaged images have no login. Each is booted by hand on a serial line that takes input; what is typed at it (Enter, a user name, a command whose answer is not in what
# was typed, Ctrl-C, Ctrl-D, Esc) must be answered by nothing but the terminal's own echo of the keys. A control image with a shell on its console is treated the same way and must be seen to answer.
def leftover(after):
    # What comes back on the serial line may only be the tty echoing what the lab typed, and the echo can stop anywhere when the VM is gone (runs 76078 and 76457: "echo $((1", "ech").
    # So: drop blanks and the ^C ^D ^[ marks; what is left must be a PREFIX of what was typed. Anything else (a prompt, a reply, a number) is an answer and is returned.
    typed = "rootidecho$((1234*5678))"
    t = re.sub(r"\^[CD\[]|\s", "", after)
    return "" if typed.startswith(t) else t
if phase("nologin"):
    for n in ("usb", "audio"):
        a = g(f"nologin-{n}-after") or ""
        chk(f"hardening.no_login.{n}.booted-on-a-serial-line-and-its-agent-is-running", g(f"nologin-{n}-up") == "yes" and (g(f"nologin-{n}-alive") or "").startswith("yes exited=0"), f"{g(f'nologin-{n}-up')} {g(f'nologin-{n}-alive')}")
        chk(f"hardening.no_login.{n}.input-on-the-serial-line-is-answered-by-nothing", g(f"nologin-{n}-after") is not None and leftover(a) == "" and not re.search(r"7006652|login|password|uid=|#|\$ ", a, re.I), a[:200])
    c = g("nologin-control-after") or ""
    chk("hardening.no_login.control-a-console-shell-is-answered-and-seen", "7006652" in c and leftover(c) != "", c[:200])
# leg.* : what only the systemd leg can say: real systemd is PID 1 and the supervisor is the unit the PACKAGE installs (its capability bound is in force). They come ON TOP of
# the parity checks above, which are the same 99 on both legs and are counted separately.
if init == "systemd":
    chk("leg.pid1-is-systemd", g("pid1") == "systemd", g("pid1"))
    chk("leg.supervisor-is-the-packaged-unit-and-running", "ActiveState=active" in (g("unit") or "") and "FragmentPath=/usr/lib/systemd/system/horcrux-svcvm.service" in (g("unit") or "")
        and "horcrux-svcvm.service" in (g("unit-main-pid-cgroup") or ""), f"{g('unit')} {g('unit-main-pid-cgroup')}")
    try: caps = bin(int(g("unit-main-pid-capbnd") or "x", 16)).count("1")
    except ValueError: caps = -1
    chk("leg.supervisor-capability-bound-of-the-unit-is-in-force", caps == 7, f"CapBnd={g('unit-main-pid-capbnd')} ({caps} capabilities, the unit names 7)")
else:
    chk("leg.pid1-is-the-lab-init-and-the-supervisor-its-child", g("pid1") == "l1-init", g("pid1"))
par = [c for c in checks if not c["name"].startswith(("leg.", "hardening."))]
ok = all(c["ok"] for c in checks)
json.dump({"ok": ok, "init": init, "parity_checks": len(par), "parity_passed": sum(c["ok"] for c in par), "steps": steps, "secs": round(time.time() - t0), "checks": checks, "report": rep, "tones": {str(k): v for k, v in peak.items()}, "wav_secs": secs, "audio": ASUM}, open(os.path.join(out, "result.json"), "w"), indent=1)
for c in checks: print(("PASS " if c["ok"] else "FAIL ") + c["name"] + (f"  [{c['detail']}]" if not c["ok"] or len(sys.argv) > 6 else ""))
nleg = [c for c in checks if c["name"].startswith("leg.")]; nhard = [c for c in checks if c["name"].startswith("hardening.")]
print("RESULT", "PASS" if ok else "FAIL", f"({sum(c['ok'] for c in par)}/{len(par)})", f"init={init}", f"leg-checks={sum(c['ok'] for c in nleg)}/{len(nleg)}", f"hardening-checks={sum(c['ok'] for c in nhard)}/{len(nhard)}")
sys.exit(0 if ok else 1)
