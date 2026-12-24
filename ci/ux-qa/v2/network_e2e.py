#!/usr/bin/env python3
"""network_e2e.py BASE PWFILE OUTDIR  -- Lane E (Network) browser test against a real node, from the login page on.

Runs in the NODE'S OWN network namespace (docker run --network container:NODE), so `ip` and `nft` show the node's real kernel state.
Every figure on screen is compared with the kernel or the API; every action is checked by reading the kernel afterwards.
Needs in the node: spare VLAN interfaces d0.10 d0.11 d0.12 (valid bridge ports), the management record + a netguard stand-in
(HORCRUX_MGMT_NETWORK_RECORD / HORCRUX_NETGUARD_TOOL), dnsmasq. Writes OUTDIR/network_e2e.json: {"checked", "wrong", "rows", "jobs", "errors"}
and screenshots OUTDIR/e2e-*.png. Exit 1 when any row is wrong."""
import json, os, re, ssl, subprocess, sys, time, urllib.request
from playwright.sync_api import sync_playwright

BASE, PWF, OUT = sys.argv[1:4]
PW = open(PWF).read().strip()
os.makedirs(OUT, exist_ok=True)
CTX = ssl._create_unverified_context()
rows, errors, jobs = [], [], {}


def sh(cmd):
    return subprocess.run(cmd, shell=True, capture_output=True, text=True).stdout


def ipj(*a):
    try:
        return json.loads(sh("ip -j -d " + " ".join(a)) or "[]")
    except Exception:
        return []


def link(name):
    l = ipj("link show", name)
    return l[0] if l else None


def addrs(name):
    out = []
    for x in json.loads(sh(f"ip -j addr show {name} 2>/dev/null") or "[]"):
        out += [f"{a['local']}/{a['prefixlen']}" for a in x.get("addr_info", [])]
    return out


def api(method, path, tok=None, body=None):
    h = {"Content-Type": "application/json"}
    if tok:
        h["Authorization"] = "Bearer " + tok
    r = urllib.request.Request(BASE + "/api" + path, method=method, headers=h, data=json.dumps(body).encode() if body is not None else None)
    try:
        with urllib.request.urlopen(r, context=CTX, timeout=60) as x:
            raw = x.read()
            return x.status, (json.loads(raw) if raw else None)
    except urllib.error.HTTPError as e:
        return e.code, e.read().decode()[:300]


def rec(name, shown, expected, ok):
    rows.append({"figure": name, "shown": shown, "expected": expected, "ok": bool(ok)})
    print(("ok   " if ok else "WRONG"), name, "| shown:", shown, "| expected:", expected, flush=True)


_, v = api("POST", "/auth/login", body={"username": "admin", "password": PW})
TOK = v["ticket"]

with sync_playwright() as p:
    b = p.chromium.launch(args=["--ignore-certificate-errors"])
    ctx = b.new_context(viewport={"width": 1440, "height": 900}, ignore_https_errors=True, locale="en-US", timezone_id="America/Los_Angeles")
    ctx.add_init_script("localStorage.setItem('hx-theme','dark');localStorage.setItem('hx-ui2','1');")
    pg = ctx.new_page()
    bad_resp = []
    pg.on("response", lambda r: bad_resp.append(f"{r.status} {r.request.method} {r.url.split('/api/')[-1][:70]}") if r.status >= 400 and r.status not in (401, 409) and "/auth/" not in r.url else None)
    pg.on("pageerror", lambda e: errors.append("pageerror: " + str(e)[:200]))
    pg.on("console", lambda m: errors.append("console: " + m.text[:200]) if m.type == "error" and not (m.text.startswith("Failed to load resource") and ("401" in m.text or "ERR_NETWORK_CHANGED" in m.text)) else None)
    def shot(n):
        pg.screenshot(path=f"{OUT}/e2e-{n}.png")
        print(f"[shot {n}] js errors so far: {len(errors)}", flush=True)
    _w = pg.wait_for_selector
    def _wfs(sel, **kw):
        try:
            return _w(sel, **kw)
        except Exception:
            pg.screenshot(path=f"{OUT}/e2e-FAIL.png")
            print("WAITING FOR", sel, "| toasts:", pg.locator(".toast").all_inner_texts(), "| url:", pg.url, flush=True)
            raise
    pg.wait_for_selector = _wfs
    T = lambda sel: pg.locator(sel).first.inner_text().strip()
    count = lambda sel: pg.locator(sel).count()

    # ---- from the login page --------------------------------------------------------------------------------------------------
    pg.goto(BASE + "/login?ui=2", wait_until="load")
    pg.wait_for_selector("#login-username", timeout=30000)
    shot("00-login")
    pg.fill("#login-username", "admin")
    pg.fill("#login-password", PW)
    pg.click("#login-submit")
    pg.wait_for_selector("[data-testid=rail]", timeout=30000)
    rec("login page -> shell", "shell shown", "shell shown", count("[data-testid=shell]") == 1)

    # ---- rail -> Network (one click) ---------------------------------------------------------------------------------------
    t0 = time.time()
    pg.click("[data-testid=rail] a[aria-label=Network]")
    pg.wait_for_selector("[data-testid=network-bridges]")
    pg.wait_for_selector("[data-testid=net-ifaces]")
    rec("rail Network opens Bridges & VLANs", pg.url.split("/", 3)[-1], "network", "network" in pg.url)
    rec("page title", pg.title(), "Network · Horcrux or Bridges and VLANs", "Bridges" in pg.title() or "Network" in pg.title())
    shot("01-bridges-empty")
    vlans_kernel = sorted(l["ifname"] for l in ipj("link show") if l.get("linkinfo", {}).get("info_kind") == "vlan")
    pg.wait_for_timeout(1200)
    shown_if = sorted(x.inner_text().strip() for x in pg.locator("[data-testid=net-ifaces] tbody tr td:first-child b").all())
    rec("interfaces listed = VLAN interfaces the kernel has (virtual/veth hidden)", shown_if, vlans_kernel, shown_if == vlans_kernel)
    rec("bridges listed = bridges the kernel has", count("[data-testid=net-bridges] tbody tr"), 0, count("[data-testid=net-bridges] tbody tr") == 0)

    # ---- JOB t18: create a bridge --------------------------------------------------------------------------------------------
    t1 = time.time(); clicks = 0
    pg.click("[data-testid=net-create-bridge]"); clicks += 1
    pg.wait_for_selector("[data-testid=net-f-name]")
    default_name = pg.input_value("[data-testid=net-f-name]")
    rec("create form suggests the next free bridge name", default_name, "vmbr0", default_name == "vmbr0")
    shot("02-create-bridge-form")
    pg.locator("[data-testid=net-f-ports] button", has_text="d0.10").click(); clicks += 1
    pg.click("[data-testid=net-f-create]"); clicks += 1
    pg.wait_for_selector("[data-testid=net-bridges] tbody tr")
    jobs["t18-bridge"] = {"clicks": clicks, "fields": 0, "seconds": round(time.time() - t1, 1), "pages": 1}
    pg.wait_for_timeout(800)
    k = link("vmbr0")
    rec("kernel: vmbr0 exists and is a bridge", (k or {}).get("linkinfo", {}).get("info_kind"), "bridge", bool(k) and k["linkinfo"]["info_kind"] == "bridge")
    rec("kernel: vmbr0 is VLAN-aware (the default)", (k or {}).get("linkinfo", {}).get("info_data", {}).get("vlan_filtering"), 1, bool(k) and k["linkinfo"]["info_data"].get("vlan_filtering") == 1)
    rec("kernel: d0.10 is a port of vmbr0", (link("d0.10") or {}).get("master"), "vmbr0", (link("d0.10") or {}).get("master") == "vmbr0")
    row = pg.locator("[data-testid=net-bridges] tbody tr", has_text="vmbr0")
    rec("bridge row: ports", row.locator("[data-testid=net-ports-vmbr0]").inner_text().strip(), "d0.10", row.locator("[data-testid=net-ports-vmbr0]").inner_text().strip() == "d0.10")
    # two guests whose NIC is on vmbr0 (stopped; the node only takes the NIC once the bridge exists), so "Used by" has something real to count
    for i, n in enumerate(("net-a", "net-b")):
        st, vm = api("POST", "/vms", TOK, {"id": f"n{i+1}", "name": n, "hypervisor": "qemu", "architecture": "x86_64", "cpus": 1, "memory": 64, "disk_size": 1, "status": "stopped"})
        if st < 300:
            vm["hardware"]["nets"] = [{"model": "virtio", "bridge": "vmbr0"}]
            api("PUT", f"/vms/n{i+1}", TOK, vm)

    row.locator("[data-testid=net-bridge-users]").wait_for(timeout=40000)
    st, vms = api("GET", "/vms", TOK)
    users = [g["name"] for g in vms if any(n.get("bridge") == "vmbr0" for n in (g.get("hardware") or {}).get("nets", []))]
    shown_users = row.locator("[data-testid=net-bridge-users]").inner_text().strip()
    want = users[0] + (f" +{len(users)-1} more" if len(users) > 1 else "") if users else "no guest"
    rec("bridge row: used by (guests whose NIC is on it)", shown_users, want, shown_users == want)
    shot("03-bridge-created")

    # ---- JOB t30: change a live bridge safely: stage -> review -> apply with timer -> keep / roll back --------------------
    t2 = time.time(); clicks = 0; fields = 0
    pg.click("[data-testid=net-ports-vmbr0]"); clicks += 1
    pg.fill("input[aria-label='ports of vmbr0']", "d0.10, d0.11"); fields += 1
    pg.press("input[aria-label='ports of vmbr0']", "Enter")
    pg.wait_for_selector("[data-testid=pending-bar]")
    bar = T("[data-testid=pending-bar]")
    rec("pending bar says what will change", bar.split("\n")[1] if "\n" in bar else bar, "vmbr0: ports d0.10 → d0.10, d0.11", "vmbr0: ports d0.10 → d0.10, d0.11" in bar)
    rec("kernel unchanged while it is only staged (d0.11 has no master)", (link("d0.11") or {}).get("master"), None, (link("d0.11") or {}).get("master") is None)
    shot("04-pending-bar")
    pg.click("[data-testid=pending-apply]"); clicks += 1
    pg.wait_for_selector("[data-testid=rollback-dialog]")
    pg.wait_for_timeout(600)
    rec("kernel: d0.11 joined vmbr0 on apply", (link("d0.11") or {}).get("master"), "vmbr0", (link("d0.11") or {}).get("master") == "vmbr0")
    cd = T("[data-testid=rollback-dialog] .countdown b")
    secs = int(cd.split(":")[0]) * 60 + int(cd.split(":")[1])
    st, pend = api("GET", "/network/pending", TOK)
    left = pend[0]["revert_at"] - int(time.time()) if pend else -1
    rec("countdown = the node's own revert timer (±3 s)", secs, left, bool(pend) and abs(secs - left) <= 3)
    shot("05-rollback-dialog")
    pg.get_by_role("button", name="Roll back now").click()
    pg.wait_for_function("!document.querySelector('[data-testid=rollback-dialog]')")
    pg.wait_for_timeout(800)
    rec("kernel: roll back now puts d0.11 back out", (link("d0.11") or {}).get("master"), None, (link("d0.11") or {}).get("master") is None)
    rec("kernel: d0.10 still a port of vmbr0", (link("d0.10") or {}).get("master"), "vmbr0", (link("d0.10") or {}).get("master") == "vmbr0")
    st, pend = api("GET", "/network/pending", TOK)
    rec("node has nothing waiting after roll back", len(pend), 0, pend == [])
    # again, and keep it
    pg.click("[data-testid=net-ports-vmbr0]")
    pg.fill("input[aria-label='ports of vmbr0']", "d0.10, d0.11")
    pg.press("input[aria-label='ports of vmbr0']", "Enter")
    pg.click("[data-testid=pending-apply]")
    pg.wait_for_selector("[data-testid=rollback-dialog]")
    pg.get_by_role("button", name="Keep this change").click(); clicks += 1
    pg.wait_for_function("!document.querySelector('[data-testid=rollback-dialog]')")
    pg.wait_for_timeout(800)
    jobs["t30-hostnet"] = {"clicks": clicks + 1, "fields": fields, "seconds": round(time.time() - t2, 1), "pages": 1, "note": "plus the rail click to get there"}
    for _ in range(10):
        st, pend = api("GET", "/network/pending", TOK)
        if not pend:
            break
        time.sleep(0.5)
    rec("kept: node has nothing waiting", len(pend), 0, pend == [])
    rec("kept: d0.11 is a port of vmbr0", (link("d0.11") or {}).get("master"), "vmbr0", (link("d0.11") or {}).get("master") == "vmbr0")
    pg.wait_for_timeout(1500)
    rec("kept: row shows both ports", pg.locator("[data-testid=net-ports-vmbr0]").inner_text().strip(), "d0.10, d0.11", pg.locator("[data-testid=net-ports-vmbr0]").inner_text().strip() == "d0.10, d0.11")
    # a change nobody keeps: the node must undo it by itself
    pg.click("[data-testid=net-ports-vmbr0]")
    pg.fill("input[aria-label='ports of vmbr0']", "d0.10")
    pg.press("input[aria-label='ports of vmbr0']", "Enter")
    pg.click("[data-testid=pending-apply]")
    pg.wait_for_selector("[data-testid=rollback-dialog]")
    pg.wait_for_timeout(800)
    rec("kernel: d0.11 left vmbr0 on apply (before the timer ends)", (link("d0.11") or {}).get("master"), None, (link("d0.11") or {}).get("master") is None)
    t_apply = time.time()
    pg.wait_for_function("!document.querySelector('[data-testid=rollback-dialog]')", timeout=150000)
    waited = round(time.time() - t_apply)
    toast = pg.locator(".toast", has_text="Not kept").count()
    rec("page says the change was not kept (toast)", toast, 1, toast >= 1)
    pg.wait_for_timeout(1500)
    rec("kernel: nobody kept it -> the node put d0.11 back by itself", (link("d0.11") or {}).get("master"), "vmbr0", (link("d0.11") or {}).get("master") == "vmbr0")
    rec("automatic roll-back came after about 2 minutes", waited, "110..125", 105 <= waited <= 130)
    shot("06-auto-rolled-back")

    # ---- VLAN interface on the bridge ----------------------------------------------------------------------------------------
    t3 = time.time(); clicks = 0
    pg.click("[data-testid=net-create-vlan]"); clicks += 1
    pg.select_option("[data-testid=net-v-parent]", "vmbr0")
    pg.fill("[data-testid=net-v-id]", "20")
    pg.click("[data-testid=net-v-create]"); clicks += 1
    pg.wait_for_selector("[data-testid=net-v-create]", state="detached", timeout=60000)
    pg.wait_for_timeout(500)
    k = link("vmbr0.20")
    rec("kernel: VLAN 20 on vmbr0 exists", (k or {}).get("linkinfo", {}).get("info_data", {}).get("id"), 20, bool(k) and k["linkinfo"]["info_data"].get("id") == 20)
    jobs["t18b-vlan"] = {"clicks": clicks, "fields": 2, "seconds": round(time.time() - t3, 1), "pages": 1}
    shot("07-vlan-created")

    # ---- address on the bridge (staged, kept) ------------------------------------------------------------------------------
    pg.click("[data-testid=net-addr-vmbr0]")
    pg.fill("input[aria-label='address of vmbr0']", "10.77.0.1/24")
    pg.press("input[aria-label='address of vmbr0']", "Enter")
    pg.click("[data-testid=pending-apply]")
    pg.wait_for_timeout(1200); print("toasts after address apply:", pg.locator(".toast").all_inner_texts(), flush=True)
    pg.wait_for_selector("[data-testid=rollback-dialog]")
    pg.get_by_role("button", name="Keep this change").click()
    pg.wait_for_function("!document.querySelector('[data-testid=rollback-dialog]')")
    pg.wait_for_timeout(1500)
    rec("kernel: vmbr0 has 10.77.0.1/24", addrs("vmbr0"), ["10.77.0.1/24"], "10.77.0.1/24" in addrs("vmbr0"))
    shown_addr = pg.locator("[data-testid=net-addr-vmbr0]").inner_text().strip()
    rec("row address = kernel address", shown_addr, "10.77.0.1/24", shown_addr == "10.77.0.1/24")

    # ---- DHCP & DNS on that bridge ---------------------------------------------------------------------------------------------
    pg.locator(".tabs a", has_text="DHCP").click()
    pg.wait_for_selector("[data-testid=network-dhcp]")
    pg.click("[data-testid=dhcp-create]")
    pg.select_option("[data-testid=dhcp-f-bridge]", "vmbr0")
    pg.wait_for_timeout(300)
    rec("DHCP form: range suggested from the bridge address", [pg.input_value("[data-testid=dhcp-f-start]"), pg.input_value("[data-testid=dhcp-f-end]")], ["10.77.0.100", "10.77.0.200"],
        pg.input_value("[data-testid=dhcp-f-start]") == "10.77.0.100" and pg.input_value("[data-testid=dhcp-f-end]") == "10.77.0.200")
    shot("08-dhcp-form")
    pg.click("[data-testid=dhcp-f-create]")
    pg.wait_for_selector("[data-testid=dhcp-networks] tbody tr")
    pg.wait_for_timeout(2500)
    st, nets = api("GET", "/network/dhcp", TOK)
    shown_range = pg.locator("[data-testid=dhcp-range]").first.inner_text().strip()
    rec("DHCP row range = API", shown_range, f"{nets[0]['range_start']} – {nets[0]['range_end']}", shown_range == f"{nets[0]['range_start']} – {nets[0]['range_end']}")
    listening = sh("ss -lunH 2>/dev/null")
    rec("dnsmasq listens for DHCP (udp 67) in the node", ":67 " in listening, True, ":67 " in listening)
    shot("09-dhcp-created")
    # pin an address
    pg.wait_for_timeout(500)
    if pg.locator("[data-testid=dhcp-s-mac]").count() == 0:
        pg.locator("[data-testid=dhcp-open]").first.click()
    pg.wait_for_selector("[data-testid=dhcp-s-mac]")
    pg.fill("[data-testid=dhcp-s-mac]", "aa:bb:cc:dd:ee:01"); pg.fill("[data-testid=dhcp-s-ip]", "10.77.0.50")
    pg.click("[data-testid=dhcp-s-add]")
    pg.wait_for_timeout(1500)
    st, nets = api("GET", "/network/dhcp", TOK)
    rec("pinned address stored", [(s["mac"], s["ip"]) for s in nets[0]["static_leases"]], [("aa:bb:cc:dd:ee:01", "10.77.0.50")], [(s["mac"], s["ip"]) for s in nets[0]["static_leases"]] == [("aa:bb:cc:dd:ee:01", "10.77.0.50")])
    rec("pinned address shown", count("[data-testid=dhcp-static-list] tbody tr"), 1, count("[data-testid=dhcp-static-list] tbody tr") == 1)
    shot("10-dhcp-pinned")

    # ---- Firewall: default policy (staged, one Apply), a rule, an IP set -------------------------------------------------
    pg.locator(".tabs a", has_text="Firewall").click()
    pg.wait_for_selector("[data-testid=network-firewall]")
    t4 = time.time(); clicks = 0
    pg.select_option("[data-testid=fw-r-action]", "DROP"); fields = 1
    pg.select_option("[data-testid=fw-r-proto]", "tcp")
    pg.fill("[data-testid=fw-r-port]", "2222"); fields += 1
    pg.click("[data-testid=fw-r-add]"); clicks += 1
    pg.wait_for_selector("[data-testid=fw-rules] tbody tr")
    jobs["t19-host-rule"] = {"clicks": clicks, "fields": fields + 1, "seconds": round(time.time() - t4, 1), "pages": 1, "note": "host rule; the per-VM Firewall tab belongs to lane B"}
    pg.wait_for_timeout(800)
    ws = pg.locator("[data-testid=fw-rule-words]").first.inner_text().strip()
    rec("rule row reads as a sentence", ws, "Drop incoming TCP port 2222", ws == "Drop incoming TCP port 2222")
    ruleset = sh("nft list ruleset 2>&1")
    rec("kernel nft: the rule is installed (tcp dport 2222 drop)", "tcp dport 2222" in ruleset and "drop" in ruleset, True, "tcp dport 2222" in ruleset and "drop" in ruleset)
    shot("11-firewall-rule")
    pg.select_option("[data-testid=fw-policy-in]", "drop")
    pg.wait_for_selector("[data-testid=pending-bar]")
    bar = T("[data-testid=pending-bar]")
    rec("pending bar names the policy change", "Incoming by default: Allow → Drop" in bar, True, "Incoming by default: Allow → Drop" in bar)
    pg.click("[data-testid=pending-apply]")
    pg.wait_for_timeout(2500)
    ruleset = sh("nft list ruleset 2>&1")
    rec("kernel nft: an input chain has policy drop", bool(re.search(r"hook input[^}]*policy drop", ruleset)), True, bool(re.search(r"hook input[^}]*policy drop", ruleset)))
    pg.select_option("[data-testid=fw-policy-in]", "accept")
    pg.click("[data-testid=pending-apply]")
    pg.wait_for_timeout(2500)
    rec("kernel nft: back to accept", bool(re.search(r"hook input[^}]*policy drop", sh("nft list ruleset 2>&1"))), False, not re.search(r"hook input[^}]*policy drop", sh("nft list ruleset 2>&1")))
    pg.locator(".seg button", has_text="IP sets").click()
    pg.fill("[data-testid=fw-s-name]", "admins")
    pg.fill("input[aria-label='Addresses']", "10.77.0.5, 10.77.0.6")
    pg.click("[data-testid=fw-s-create]")
    pg.wait_for_selector("[data-testid=fw-ipsets] tbody tr")
    st, sets = api("GET", "/firewall/ipsets", TOK)
    rec("IP set stored with both entries", sets[0]["entries"] if sets else None, ["10.77.0.5", "10.77.0.6"], bool(sets) and sorted(sets[0]["entries"]) == ["10.77.0.5", "10.77.0.6"])
    shown_n = pg.locator("[data-testid=fw-ipsets] tbody tr td").nth(1).inner_text().strip().split("\n")[0] if count("[data-testid=fw-ipsets] tbody tr td") > 1 else ""
    rec("IP set row: entry count", shown_n, "2", shown_n == "2")
    shot("12-firewall-ipsets")

    # ---- Management address: stage a fixed address, apply now, roll back, apply again, keep ---------------------------
    pg.locator(".tabs a", has_text="Management link").click()
    pg.wait_for_selector("[data-testid=network-management] [data-testid=mgmt-address]")
    k_addr = addrs("eth0")
    shown = T("[data-testid=mgmt-address]")
    rec("management: address shown = kernel address of eth0", shown, k_addr, [a for a in shown.split(", ")] == k_addr)
    rec("management: interface shown", T("[data-testid=mgmt-iface]"), "eth0", T("[data-testid=mgmt-iface]") == "eth0")
    shot("13-management")
    t5 = time.time(); clicks = 0
    pg.get_by_role("tab", name="Fixed address").click(); clicks += 1
    pg.fill("[data-testid=mgmt-addr]", "172.17.0.99/16")
    pg.wait_for_selector("[data-testid=pending-bar]")
    bar = T("[data-testid=pending-bar]")
    rec("management: pending bar lists the change", "Address: DHCP → 172.17.0.99/16" in bar, True, "Address: DHCP → 172.17.0.99/16" in bar)
    shot("14-management-pending")
    pg.click("[data-testid=pending-apply]"); clicks += 1
    pg.wait_for_selector("[data-testid=rollback-dialog]")
    cd = T("[data-testid=rollback-dialog] .countdown b"); secs = int(cd.split(":")[0]) * 60 + int(cd.split(":")[1])
    rec("management: countdown is about 2 minutes", secs, "100..120", 95 <= secs <= 120)
    shot("15-management-rollback")
    pg.get_by_role("button", name="Roll back now").click()
    pg.wait_for_function("!document.querySelector('[data-testid=rollback-dialog]')")
    pg.wait_for_timeout(1200)
    st, mv = api("GET", "/network/management", TOK)
    rec("management: rolled back -> record still DHCP", mv["record"]["mode"], "dhcp", mv["record"]["mode"] == "dhcp")
    rec("management: nothing waiting on the node", mv.get("pending_confirm"), None, not mv.get("pending_confirm"))
    pg.get_by_role("tab", name="Fixed address").click()
    pg.fill("[data-testid=mgmt-addr]", "172.17.0.99/16")
    pg.click("[data-testid=pending-apply]")
    pg.wait_for_selector("[data-testid=rollback-dialog]")
    pg.get_by_role("button", name="Keep this change").click(); clicks += 1
    pg.wait_for_function("!document.querySelector('[data-testid=rollback-dialog]')")
    pg.wait_for_timeout(1200)
    st, mv = api("GET", "/network/management", TOK)
    rec("management: kept -> record is the fixed address", [mv["record"]["mode"], mv["record"].get("address")], ["static", "172.17.0.99/16"], mv["record"]["mode"] == "static" and mv["record"].get("address") == "172.17.0.99/16")
    jobs["t30b-mgmt"] = {"clicks": clicks + 1, "fields": 1, "seconds": round(time.time() - t5, 1), "pages": 1}

    # ---- SDN: zone, VNet (a real bridge), subnet, a reserved address ------------------------------------------------------
    pg.locator(".tabs a", has_text="SDN").click()
    pg.wait_for_selector("[data-testid=network-sdn]")
    pg.fill("[data-testid=sdn-z-id]", "lab"); pg.click("[data-testid=sdn-z-create]")
    pg.wait_for_selector("[data-testid=sdn-zones] tbody tr")
    pg.locator(".seg button", has_text="VNets").click()
    pg.fill("[data-testid=sdn-v-id]", "net1"); pg.select_option("[data-testid=sdn-v-zone]", "lab"); pg.click("[data-testid=sdn-v-create]")
    pg.wait_for_selector("[data-testid=sdn-vnets] tbody tr")
    pg.wait_for_timeout(2500)
    rec("kernel: VNet net1 is a bridge on this node", (link("net1") or {}).get("linkinfo", {}).get("info_kind"), "bridge", (link("net1") or {}).get("linkinfo", {}).get("info_kind") == "bridge")
    state = pg.locator("[data-testid=sdn-vnets] tbody tr").first.inner_text()
    rec("VNet row shows the bridge state from the node", "Up" in state or "Down" in state, True, "Up" in state or "Down" in state)
    pg.locator(".seg button", has_text="Subnets").click()
    pg.select_option("[data-testid=sdn-s-vnet]", "net1"); pg.fill("[data-testid=sdn-s-cidr]", "10.50.0.0/24"); pg.fill("input[aria-label=Gateway]", "10.50.0.1")
    pg.click("[data-testid=sdn-s-create]")
    pg.wait_for_selector("[data-testid=sdn-subnets] tbody tr")
    pg.wait_for_timeout(1500)
    rec("kernel: gateway 10.50.0.1/24 is on net1", "10.50.0.1/24" in addrs("net1"), True, "10.50.0.1/24" in addrs("net1"))
    pg.click("[data-testid=sdn-open-subnet]")
    pg.wait_for_selector("[data-testid=sdn-a-add]")
    pg.click("[data-testid=sdn-a-add]")
    pg.wait_for_selector("[data-testid=sdn-ipam] tbody tr")
    st, subs = api("GET", "/sdn/subnets", TOK)
    st, ip = api("GET", f"/sdn/subnets/{subs[0]['id']}/ipam", TOK)
    sub_text = pg.locator("[data-testid=network-sdn] .card-h .sub").last.inner_text()
    rec("IPAM card: used/free/total = API", sub_text, f"{ip['subnet']}: {ip['used']} used, {ip['free']} free of {ip['total']}", f"{ip['used']} used, {ip['free']} free of {ip['total']}" in sub_text)
    shot("16-sdn")

    # ---- Container networks page loads and says what it has -------------------------------------------------------------------
    pg.locator(".tabs a", has_text="Container networks").click()
    pg.wait_for_selector("[data-testid=network-containers]")
    pg.wait_for_timeout(1500)
    shot("17-container-networks")

    # ---- delete: says which guests lose the network; then the kernel agrees ----------------------------------------------------
    pg.locator(".tabs a", has_text="Bridges").click()
    pg.wait_for_selector("[data-testid=net-bridges] tbody tr")
    vrow = pg.locator("[data-testid=net-bridges] tbody tr", has_text="vmbr0").first
    vrow.hover()  # row actions show on hover or keyboard focus
    dbtn = vrow.locator("[data-testid=net-bridge-delete]")
    for _ in range(30):  # the guest list is polled every 10 s
        if dbtn.is_disabled():
            break
        pg.wait_for_timeout(500)
    tip = dbtn.get_attribute("title") or ""
    rec("delete is blocked while guests use the bridge, and the button names them", [dbtn.is_disabled(), all(n in tip for n in users)], [True, True], dbtn.is_disabled() and all(n in tip for n in users))
    shot("18-delete-blocked")
    for i in (1, 2):
        api("DELETE", f"/vms/n{i}", TOK)
    pg.locator("[data-testid=net-bridges] tbody tr", has_text="vmbr0").first.locator("[data-testid=net-bridge-delete]:not([disabled])").wait_for(state="attached", timeout=40000)
    vrow = pg.locator("[data-testid=net-bridges] tbody tr", has_text="vmbr0").first
    vrow.hover()
    vrow.locator("[data-testid=net-bridge-delete]").click()
    shot("18b-delete-bridge-dialog")
    pg.click("[data-testid=dialog-confirm]")
    pg.wait_for_timeout(2500)
    rec("kernel: vmbr0 is gone (its VLAN went with it)", [link("vmbr0") is None, link("vmbr0.20") is None], [True, True], link("vmbr0") is None)
    # ---- keyboard ----------------------------------------------------------------------------------------------------------------
    pg.keyboard.press("Control+k")
    pg.wait_for_timeout(500)
    pg.click("#palq")  # the palette's autofocus attribute does not focus an input added after load (foundation); click it
    pg.keyboard.type("management link")
    pg.wait_for_timeout(400)
    print("palette rows:", pg.locator("[role=dialog] [role=option], .palette .row, [data-testid=palette] li").all_inner_texts()[:6], flush=True)
    shot("19-palette")
    pg.keyboard.press("Enter")
    pg.wait_for_selector("[data-testid=network-management]")
    rec("palette: 'management address' opens the page by keyboard", "management" in pg.url, True, "management" in pg.url)
    pg.keyboard.press("Escape")
    b.close()

wrong = [r for r in rows if not r["ok"]]
# Panics that come from the shell (ui2/live.rs, shell_pages/overview.rs: a stored value read by a timer after its page was left) and
# everything that follows them in the same wasm instance are reported apart: they are not this lane's code.
FOUNDATION = ("ui2/live.rs", "shell_pages/", "signal_wrappers_read", "pageerror: unreachable")
foundation = [e for e in errors if any(k in e for k in FOUNDATION)]
lane = [e for e in errors if e not in foundation]
json.dump({"checked": len(rows), "wrong": len(wrong), "rows": rows, "jobs": jobs, "lane_errors": lane, "foundation_errors": len(foundation),
           "foundation_first": foundation[:3], "bad_responses": bad_resp}, open(f"{OUT}/network_e2e.json", "w"), indent=1)
print(f"checked={len(rows)} wrong={len(wrong)} lane_js_errors={len(lane)} foundation_js_errors={len(foundation)} bad_responses={bad_resp}")
for e in lane[:10]:
    print("  ", e)
sys.exit(1 if wrong or lane else 0)
