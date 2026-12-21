#!/usr/bin/env python3
"""UI crawl: every page reachable from the nav renders cleanly at desktop AND phone width, light AND dark.

One deterministic, no-LLM check for the classes of defect the owner kept finding by hand:

  js-error          uncaught exception / console.error / failed script (blank UI after a bad wasm build)
  blank             page body empty after load
  http-5xx          an API request answered 5xx while the page loaded
  not-found         the page itself says 404 / not found
  bad-text          'undefined', 'NaN', '[object Object]', 'missing field', 'panicked' printed to the user (also raw Rust such as `.get() ||` leaked by a `>` inside an unbraced view! attribute)
  private-text      a private URL / private host / owner machine name visible in the UI
  internal-name     build-internal vocabulary shown to users (see forbidden_names in the config)
  overflow          the page scrolls sideways (fail at every width)
  canvas-overlay    a visible positioned element covers a canvas/iframe/video (VNC console buttons over the guest)
  unlinked-summary  a stat/summary card that is not a link and has no link inside, on ANY page (dead counts)
  empty-no-action   an empty state ("No X found") with no button or link to do something about it
  same-title        one document.title shared by >= 3 routes (each page needs its own title)
  nav-broken        at 1280 and 1440px a nav item is wrapped onto two lines, clipped off the right edge, or the bar overflows
  bare-control      an input/select/textarea/button in <main> still has the browser's default look (no shared class styles it)
  bare-table        a table whose cells have no padding (no .table / .data-table / .vm-table style reaches it)
  jammed-label      a <label> sits against its control on the same row with no gap
  placeholder-only  a text field/select with a placeholder but no <label>/aria-label/title (search boxes excepted)
  truncated-placeholder  a placeholder wider than its field
  zero-red          a stat card showing 0 / none is painted red: red is only for > 0 (owner rule)

Usage:
  BASE_URL=https://host ADMIN_PASSWORD=... ux_crawl.py [--config ux-crawl.json] [--static DIR] [--report out.json]
        [--shots DIR] [--widths desktop,phone] [--schemes light,dark] [--routes /a,/b] [--max-routes N]

Exit 1 when there is a `fail` finding that is not in the baseline file (the config's "baseline" path: id -> reason/owner).
`warn` findings are printed and written to the report, never fail the run.  Baseline ids are `kind:route`.
--static DIR serves a built SPA from DIR (history fallback to index.html) instead of BASE_URL; the config's "hook" (a python file
exposing install(page)) then stubs the API (Patronus: frontend/scripts/ux_mock.py).
Needs `pip install playwright && playwright install firefox` (Firefox is the QA browser; BROWSER=chromium overrides).
"""
import argparse
import http.server
import importlib.util
import json
import os
import re
import sys
import threading
import time
from urllib.parse import urlsplit


def is_red(rgb):
    """True for a clearly red text colour ('rgb(198, 45, 18)'): the colour of a problem."""
    m = re.match(r"rgba?\((\d+),\s*(\d+),\s*(\d+)", rgb or "")
    if not m:
        return False
    r, g, b = map(int, m.groups())
    return r >= 150 and r - max(g, b) >= 70


def is_zero(text):
    """'0', '0%', 'None', '-' style values: the count of nothing."""
    return bool(re.fullmatch(r"\s*(0+(\.0+)?\s*[%a-zA-Z/]{0,4}|none|no)\s*", text or "", re.I))


def duplicate_titles(pages, min_routes=3):
    """{title: sorted routes} for titles shared by >= min_routes distinct routes (query strings ignored)."""
    titles = {}
    for pg in pages:
        titles.setdefault(pg["title"], set()).add(pg["route"].split("?")[0])
    return {t: sorted(rs) for t, rs in titles.items() if len(rs) >= min_routes}


HERE = os.path.dirname(os.path.abspath(__file__))
VIEWPORTS = {"desktop": (1280, 800), "wide": (1440, 900), "phone": (390, 844)}
NAV_WIDTHS = ("desktop", "wide")  # nav must fit on one line at both

# Runs in the page: facts the rules need.  Kept as one evaluate so a page costs one round trip.
FACTS_JS = r"""() => {
  const vis = el => { const cs = getComputedStyle(el); if (cs.display === 'none' || cs.visibility === 'hidden' || +cs.opacity === 0) return false;
                      const r = el.getBoundingClientRect(); return r.width > 0 && r.height > 0; };
  const text = document.body ? document.body.innerText : '';
  // Text that comes from the system, not from our code (package descriptions: libubsan1 is really
  // "UBSan -- undefined behaviour sanitizer"): marked data-foreign-text, skipped by the bad-text rule only.
  const foreign = [...document.querySelectorAll('[data-foreign-text]')];
  const prevDisplay = foreign.map(e => e.style.display);
  foreign.forEach(e => { e.style.display = 'none'; });
  const ownText = document.body ? document.body.innerText : '';
  foreign.forEach((e, i) => { e.style.display = prevDisplay[i]; });
  // canvas / iframe / video overlays
  const overlays = [];
  for (const c of document.querySelectorAll('canvas, iframe, video')) {
    if (!vis(c)) continue;
    const cr = c.getBoundingClientRect();
    for (const el of document.querySelectorAll('body *')) {
      if (el === c || el.contains(c) || c.contains(el) || !vis(el)) continue;
      const cs = getComputedStyle(el);
      if (!['fixed', 'absolute', 'sticky'].includes(cs.position)) continue;
      const r = el.getBoundingClientRect();
      if (r.left < cr.right - 1 && r.right > cr.left + 1 && r.top < cr.bottom - 1 && r.bottom > cr.top + 1)
        overlays.push(c.tagName + ' covered by ' + el.tagName + '#' + el.id + '.' + String(el.className).slice(0, 40));
    }
  }
  // summary cards that are not links
  const unlinked = [];
  for (const el of document.querySelectorAll('.stat-card, [class*="summary-card"], [class*="kpi"]')) {
    if (!vis(el)) continue;
    if (el.closest('a[href]') || el.querySelector('a[href]') || el.getAttribute('role') === 'link' || el.hasAttribute('onclick')) continue;
    unlinked.push((el.id || el.className || el.tagName) + ': ' + (el.innerText || '').replace(/\s+/g, ' ').trim().slice(0, 50));
  }
  // stat cards showing nothing in the colour of a problem
  const zeroRed = [];
  for (const el of document.querySelectorAll('.stat-card, [class*="summary-card"]')) {
    if (!vis(el)) continue;
    const v = el.querySelector('.stat-value, [class*="value"]') || el;
    zeroRed.push([getComputedStyle(v).color, (v.innerText || '').trim().slice(0, 12), (el.innerText || '').replace(/\s+/g, ' ').trim().slice(0, 40)]);
  }
  // nav: every item on one row, one line each, inside the viewport (only when the bar is not the phone drawer)
  const navProblems = [];
  const nav = document.querySelector('nav.navbar');
  const menu = nav && nav.querySelector('.navbar-menu');
  if (menu && vis(menu)) {
    const items = [...menu.querySelectorAll(':scope > .navbar-item, :scope > .navbar-dropdown > .navbar-item')].filter(vis);
    // rows by vertical centre: an inline trigger and a flex-item link differ in top by their padding, not in row
    const mids = items.map(i => { const b = i.getBoundingClientRect(); return (b.top + b.bottom) / 2; });
    const rows = { size: mids.length && Math.max(...mids) - Math.min(...mids) > 12 ? 2 : 1 };
    if (rows.size > 1) navProblems.push('menu items sit on 2 rows');
    for (const i of items) {
      const r = i.getBoundingClientRect(), lh = parseFloat(getComputedStyle(i).lineHeight) || 24;
      const pad = parseFloat(getComputedStyle(i).paddingTop) + parseFloat(getComputedStyle(i).paddingBottom);
      if (r.height > lh + pad + 4) navProblems.push("'" + i.innerText.trim() + "' wraps onto " + Math.round((r.height - pad) / lh) + ' lines');
      if (r.right > window.innerWidth + 0.5) navProblems.push("'" + i.innerText.trim() + "' is clipped off the right edge");
    }
    const tg = nav.querySelector('.tagline');
    if (tg && vis(tg) && tg.getBoundingClientRect().height > 2 * (parseFloat(getComputedStyle(tg).lineHeight) || 20)) navProblems.push('tagline wraps');
    if (nav.scrollWidth > nav.clientWidth + 1) navProblems.push('nav bar overflows by ' + (nav.scrollWidth - nav.clientWidth) + 'px');
    // nothing in the bar overlaps anything else (the menu once ran under the username / Log out at 1280)
    const parts = [...nav.querySelectorAll('.navbar-brand, .navbar-user, .navbar-menu > .navbar-item, .navbar-menu > .navbar-dropdown > .navbar-item')].filter(vis);
    for (let x = 0; x < parts.length; x++) for (let y = x + 1; y < parts.length; y++) {
      if (parts[x].contains(parts[y]) || parts[y].contains(parts[x])) continue;
      const a = parts[x].getBoundingClientRect(), b = parts[y].getBoundingClientRect();
      if (Math.min(a.right, b.right) - Math.max(a.left, b.left) > 1 && Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) > 1)
        navProblems.push("'" + parts[x].innerText.trim().split('\n')[0] + "' overlaps '" + parts[y].innerText.trim().split('\n')[0] + "'");
    }
  }
  // empty states with no way forward
  const empty = [];
  const emptyRe = /^(no|there are no|nothing|none)\b[^.]{0,60}\b(found|yet|configured|available|defined|to show|to display|here)\b/i;
  for (const el of document.querySelectorAll('td, p, div, span, li')) {
    if (el.children.length > 3 || !vis(el)) continue;
    const t = (el.innerText || '').trim();
    if (t.length > 120 || !emptyRe.test(t)) continue;
    const scope = el.closest('table, section, .card, .panel, main, .content') || document.body;
    const action = [...scope.querySelectorAll('button, a[href], input[type=submit]')].filter(vis).filter(b => !b.closest('nav, aside, header, .sidebar'));
    if (!action.length) empty.push(t.slice(0, 70));
  }

  // form controls / tables / label rows that fell back to the browser's default look (no shared UI class styles them)
  const desc = el => el.tagName.toLowerCase() + (el.type && el.tagName === 'INPUT' ? '[' + el.type + ']' : '') + (el.id ? '#' + el.id : '') + (el.className && typeof el.className === 'string' ? '.' + el.className.trim().split(/\s+/)[0] : '') + ' "' + ((el.innerText || el.value || el.getAttribute('placeholder') || '').trim().slice(0, 28)) + '"';
  const bareControls = [], bareTables = [], jammedLabels = [], placeholderOnly = [], truncPlaceholder = [];
  const fieldTypes = ['checkbox', 'radio', 'hidden', 'file', 'range', 'color', 'submit', 'button', 'image', 'reset'];
  const mainEl = document.querySelector('main') || document.body;
  const cv = document.createElement('canvas').getContext('2d');
  for (const el of mainEl.querySelectorAll('input, select, textarea, button')) {
    if (!vis(el) || el.closest('nav, .navbar, .modal-close') || (el.tagName === 'INPUT' && fieldTypes.includes(el.type) && !['submit', 'button'].includes(el.type))) continue;
    const cs = getComputedStyle(el);
    const defaultBorder = ['outset', 'inset', 'groove', 'ridge'].includes(cs.borderTopStyle) && parseFloat(cs.borderTopWidth) >= 1;
    const tinyPad = parseFloat(cs.paddingLeft) < 4 && parseFloat(cs.paddingTop) < 3;
    const isField = el.tagName !== 'BUTTON' && !(el.tagName === 'INPUT' && ['submit', 'button'].includes(el.type));
    if (defaultBorder || (isField && tinyPad)) bareControls.push(desc(el));
    if (isField) {
      const named = (el.labels && el.labels.length) || el.getAttribute('aria-label') || el.getAttribute('aria-labelledby') || el.title || el.closest('label');
      const ph = el.getAttribute('placeholder') || '';
      if (!named && !/^search/i.test(ph) && el.type !== 'search') placeholderOnly.push(desc(el));
      if (ph && el.clientWidth > 0) {
        cv.font = cs.fontSize + ' ' + cs.fontFamily;
        const room = el.clientWidth - parseFloat(cs.paddingLeft) - parseFloat(cs.paddingRight);
        // a textarea shows a multi-line placeholder one line per row: measure the widest line
        const phw = Math.max(...ph.split('\n').map(l => cv.measureText(l).width));
        if (phw > room + 1) truncPlaceholder.push(desc(el) + ' placeholder "' + ph.slice(0, 40) + '"');
      }
    }
  }
  for (const t of mainEl.querySelectorAll('table')) {
    if (!vis(t)) continue;
    const cell = [...t.querySelectorAll('th, td')].find(vis);
    if (cell && parseFloat(getComputedStyle(cell).paddingLeft) < 4) bareTables.push('table' + (t.id ? '#' + t.id : '') + (t.className ? '.' + String(t.className).trim().split(/\s+/)[0] : ''));
  }
  for (const l of mainEl.querySelectorAll('label')) {
    if (!vis(l) || l.closest('nav, .navbar')) continue;
    const nx = l.nextElementSibling;
    const c = l.control || (nx && nx.matches('input, select, textarea') ? nx : null);
    if (!c || !vis(c) || l.contains(c)) continue;
    const a = l.getBoundingClientRect(), b = c.getBoundingClientRect();
    const sameRow = Math.min(a.bottom, b.bottom) - Math.max(a.top, b.top) > 4;
    if (sameRow && b.left >= a.right - 1 && b.left - a.right < 4) jammedLabels.push('"' + l.innerText.trim().slice(0, 30) + '" touches ' + desc(c));
  }
  // the shared stylesheet hides body overflow, so scrollWidth stays at the viewport: measure elements that stick out instead
  const wideEls = [];
  for (const e of document.querySelectorAll('main *')) {
    if (!vis(e)) continue;
    const r = e.getBoundingClientRect();
    if (r.right <= window.innerWidth + 1 || r.width === 0) continue;
    let p = e.parentElement, inScroller = false;
    while (p && p !== document.body) { if (/(auto|scroll|hidden)/.test(getComputedStyle(p).overflowX)) { inScroller = true; break; } p = p.parentElement; }
    if (!inScroller && getComputedStyle(e).position !== 'fixed') wideEls.push(desc(e) + ' ends at ' + Math.round(r.right) + 'px of ' + window.innerWidth);
  }
  const root = document.documentElement;
  return { wideEls: wideEls.slice(0, 3),
    bareControls: bareControls.slice(0, 4), bareTables: bareTables.slice(0, 3), jammedLabels: jammedLabels.slice(0, 4), placeholderOnly: placeholderOnly.slice(0, 4), truncPlaceholder: truncPlaceholder.slice(0, 4),
    textLen: text.trim().length, text: text.slice(0, 60000), ownText: ownText.slice(0, 60000), title: document.title,
    overflowX: root.scrollWidth - root.clientWidth, overlays: overlays.slice(0, 4), unlinked: unlinked.slice(0, 6), zeroRed, navProblems, empty: empty.slice(0, 3),
    h1: ((document.querySelector('main h1, h1, main h2, h2') || {}).innerText || '').trim().slice(0, 60),
  };
}"""

LINKS_JS = r"""() => [...document.querySelectorAll('a[href]')].map(a => [a.getAttribute('href'), (a.innerText || '').trim().slice(0, 40), !!a.closest('nav, aside, .sidebar')])"""


def load_config(path):
    cfg = json.load(open(path))
    cfg.setdefault("login_path", "/login")
    cfg.setdefault("max_routes", 120)
    cfg.setdefault("forbidden_names", [])
    cfg.setdefault("private_fail", [])
    cfg.setdefault("private_warn", [])
    return cfg


def slug(route):
    return re.sub(r"[^a-zA-Z0-9]+", "-", route).strip("-") or "home"


def norm_route(href, base):
    """Same-origin app route (path + query) or None."""
    if not href or href.startswith(("#", "javascript:", "mailto:", "tel:")):
        return None
    u = urlsplit(href)
    if u.scheme and u.netloc and u.netloc != urlsplit(base).netloc:
        return None
    path = u.path or "/"
    if path.startswith(("/api/", "/novnc", "/static/", "/ws")) or re.search(r"\.(png|jpg|svg|ico|css|js|wasm|pem|json|zip|iso|vv|txt|log)$", path):
        return None
    return path + (("?" + u.query) if u.query else "")


def login(page, base, cfg):
    page.goto(base + cfg["login_path"], wait_until="load")
    page.locator(cfg["pass_sel"]).first.wait_for(timeout=30000)
    page.locator(cfg["user_sel"]).first.fill(cfg.get("username", "admin"))
    page.locator(cfg["pass_sel"]).first.fill(os.environ.get(cfg.get("password_env", "ADMIN_PASSWORD"), cfg.get("password", "admin")))
    page.locator(cfg["submit_sel"]).first.click()
    page.wait_for_function("() => !location.pathname.startsWith('/login')", timeout=30000)


def settle(page):
    try:
        page.wait_for_function("() => document.body && document.body.innerText.trim().length > 20", timeout=15000)
    except Exception:  # noqa: BLE001  (blank pages are reported by the rule, not by the wait)
        pass
    page.wait_for_timeout(900)


# Firefox NS_BINDING_ABORTED / Chromium net::ERR_ABORTED: the navigation was superseded (a pending client-side
# navigation of the previous page or a load race on a busy runner). One such race must not end the whole crawl
# with a traceback and drop every later route: retry, and only a route that keeps aborting becomes a finding.
NAV_ABORTED = ("NS_BINDING_ABORTED", "net::ERR_ABORTED", "NS_ERROR_ABORT")


def goto(page, url, tries=3):
    """Navigate; returns None on success, or the abort message when every try was superseded."""
    last = None
    for i in range(tries):
        try:
            page.goto(url, wait_until="load")
            return None
        except Exception as e:  # noqa: BLE001  (only navigation aborts are retried; anything else is raised)
            if not any(k in str(e) for k in NAV_ABORTED):
                raise
            last = str(e).splitlines()[0][:200]
            page.wait_for_timeout(1500 * (i + 1))
    return last


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--config", default=os.path.join(HERE, "ux-crawl.json"))
    ap.add_argument("--report")
    ap.add_argument("--shots")
    ap.add_argument("--widths", default="desktop,wide,phone")  # wide (1440) only re-checks the first routes: the nav is the same everywhere
    ap.add_argument("--schemes", default="light,dark")
    ap.add_argument("--routes", help="comma separated routes instead of discovering them from the nav")
    ap.add_argument("--max-routes", type=int)
    ap.add_argument("--static")
    ap.add_argument("--base", default=os.environ.get("BASE_URL", "https://localhost"))
    a = ap.parse_args()
    cfg = load_config(a.config)
    base = a.base.rstrip("/")
    hook = None
    if a.static:
        root = os.path.abspath(a.static)

        class H(http.server.SimpleHTTPRequestHandler):
            def __init__(s, *x, **k):
                super().__init__(*x, directory=root, **k)

            def log_message(s, *x):
                pass

            def do_GET(s):
                if "." not in os.path.basename(s.path.split("?")[0]):
                    s.path = "/index.html"
                return super().do_GET()

        srv = http.server.ThreadingHTTPServer(("127.0.0.1", 0), H)
        threading.Thread(target=srv.serve_forever, daemon=True).start()
        base = f"http://127.0.0.1:{srv.server_address[1]}"
    if cfg.get("hook"):
        sp = importlib.util.spec_from_file_location("ux_hook", os.path.join(os.path.dirname(os.path.abspath(a.config)), cfg["hook"]))
        hook = importlib.util.module_from_spec(sp)
        sp.loader.exec_module(hook)
    baseline = {}
    bpath = cfg.get("baseline")
    if bpath and os.path.exists(os.path.join(os.path.dirname(os.path.abspath(a.config)), bpath)):
        baseline = json.load(open(os.path.join(os.path.dirname(os.path.abspath(a.config)), bpath)))
    forbidden = [re.compile(p, re.I) for p in cfg["forbidden_names"]]
    pfail = [re.compile(p, re.I) for p in cfg["private_fail"]]
    pwarn = [re.compile(p, re.I) for p in cfg["private_warn"]]
    bad_text = re.compile(r"\bundefined\b|\bNaN\b|\[object Object\]|missing field|panicked at|Traceback \(most|RUST_BACKTRACE|\{\{|\}\}|\{\w+(\.\w+)+\([^)]*\)\}|\.(clone|len|to_string|to_uppercase)\(\)|\.get\(\)\s*(\|\||&&|[<>!=]=)"
                          # raw protocol / backend errors: "HTTP 422: ...", a JSON error object
                          r"|\bHTTP [45]\d\d\b|\{\s*\"(status|error|message|timestamp)\"\s*:", re.I)
    # A bare "404" is a number too (a 404 GB disk, 404 MiB free on the runner), so only the
    # error-shaped forms count: "HTTP 404", "404 Not Found", "Error 404", a lone "404" line.
    notfound = re.compile(
        r"\bhttp 404\b|\b404\s*[-:\u2013\u2014]?\s*not found|\berror:?\s*404\b|^\s*404\s*$|page not found|route not found|^not found$",
        re.I | re.M,
    )
    findings, pages = [], []
    seen = set()

    def add(kind, sev, route, vp, scheme, detail):
        key = (kind, route, vp, scheme, detail)
        if key in seen:
            return
        seen.add(key)
        findings.append({"id": f"{kind}:{route.split('?')[0]}", "kind": kind, "sev": sev, "route": route, "viewport": vp, "scheme": scheme, "detail": detail})

    from playwright.sync_api import sync_playwright  # imported late so the pure helpers are unit-testable without it

    widths = [w for w in a.widths.split(",") if w]
    schemes = [s for s in a.schemes.split(",") if s]
    t0 = time.time()
    with sync_playwright() as p:
        browser_type = getattr(p, os.environ.get("BROWSER", "firefox"))
        routes = None
        for si, scheme in enumerate(schemes):
            for wi, vp in enumerate(widths):
                errs, bad_api = [], []

                def start_browser():
                    # Firefox's content process can retain memory after context close.
                    # Recycle the process itself, not just its page/context.
                    browser = browser_type.launch()
                    ctx = browser.new_context(ignore_https_errors=True, viewport={"width": VIEWPORTS[vp][0], "height": VIEWPORTS[vp][1]}, color_scheme=scheme)
                    page = ctx.new_page()
                    if hook:
                        hook.install(page)
                    page.on("pageerror", lambda e: errs.append(f"pageerror: {str(e)[:200]}"))
                    page.on("console", lambda m: m.type == "error" and "favicon" not in m.text and "interrupted while the page was loading" not in m.text and errs.append(f"console.error: {m.text[:200]}"))
                    page.on("response", lambda r: r.status >= 500 and bad_api.append(f"{r.status} {urlsplit(r.url).path}"))
                    login(page, base, cfg)
                    return browser, ctx, page

                browser, ctx, page = start_browser()
                if routes is None:  # discover once, from the first logged-in page (nav) and then from each page's own links
                    if a.routes:
                        routes = [r for r in a.routes.split(",") if r]
                    else:
                        settle(page)
                        routes = []
                        for href, _t, in_nav in page.evaluate(LINKS_JS):
                            r = norm_route(href, base)
                            if r and r not in routes:
                                routes.append(r)
                queue, done = list(routes), set()
                limit = 4 if vp == "wide" else (a.max_routes or cfg["max_routes"])
                while queue and len(done) < limit:
                    route = queue.pop(0)
                    if route in done:
                        continue
                    if done and len(done) % 5 == 0:
                        ctx.close()
                        browser.close()
                        browser, ctx, page = start_browser()
                    done.add(route)
                    errs.clear()
                    bad_api.clear()
                    aborted = goto(page, base + route)
                    if aborted:
                        add("nav-aborted", "fail", route, vp, scheme, f"navigation kept aborting: {aborted}")
                        continue
                    settle(page)
                    f = page.evaluate(FACTS_JS)
                    if f["textLen"] < 20:
                        # A wasm app that has not mounted yet on a loaded runner (run 15328: /auth/realms once
                        # blank in 488 loads) is not a blank page: reload once and look again. A page that is
                        # still empty after the reload is reported unchanged by the blank rule below.
                        page.wait_for_timeout(3000)
                        if goto(page, base + route) is None:
                            settle(page)
                        f = page.evaluate(FACTS_JS)
                    pages.append({"route": route, "viewport": vp, "scheme": scheme, "title": f["title"], "h1": f["h1"], "textLen": f["textLen"]})
                    for e in errs[:3]:
                        add("js-error", "fail", route, vp, scheme, e)
                    for e in bad_api[:3]:
                        add("http-5xx", "fail", route, vp, scheme, e)
                    if f["textLen"] < 20:
                        add("blank", "fail", route, vp, scheme, "page body empty")
                    if notfound.search(f["text"][:2000]):
                        add("not-found", "fail", route, vp, scheme, "page says 404/not found")
                    m = bad_text.search(f["ownText"])
                    if m:
                        add("bad-text", "fail", route, vp, scheme, f"'{m.group(0)}' shown to the user")
                    for rx in pfail:
                        m = rx.search(f["text"])
                        if m:
                            add("private-text", "fail", route, vp, scheme, f"private '{m.group(0)}' visible")
                    for rx in pwarn:
                        m = rx.search(f["text"])
                        if m:
                            add("private-text", "warn", route, vp, scheme, f"owner machine name '{m.group(0)}' visible")
                    for rx in forbidden:
                        m = rx.search(f["text"])
                        if m:
                            add("internal-name", "fail", route, vp, scheme, f"internal name '{m.group(0)}' visible")
                    for w in f.get("wideEls", []):
                        add("overflow-element", "warn", route, vp, scheme, w)
                    if f["overflowX"] > 1:
                        add("overflow", "fail", route, vp, scheme, f"scrolls sideways by {f['overflowX']}px")
                    for o in f["overlays"]:
                        add("canvas-overlay", "fail", route, vp, scheme, o)
                    for u in f["unlinked"]:
                        add("unlinked-summary", "fail", route, vp, scheme, u)
                    for e in f["empty"]:
                        add("empty-no-action", "fail", route, vp, scheme, e)
                    for d in f["bareControls"]:
                        add("bare-control", "fail", route, vp, scheme, f"{d} has no shared UI styling (browser default look)")
                    for d in f["bareTables"]:
                        add("bare-table", "fail", route, vp, scheme, f"{d} has unstyled cells (use .table / .data-table / .vm-table)")
                    for d in f["jammedLabels"]:
                        add("jammed-label", "fail", route, vp, scheme, f"label {d} with no gap")
                    for d in f["placeholderOnly"]:
                        add("placeholder-only", "fail", route, vp, scheme, f"{d} has no label (placeholder is not a label)")
                    for d in f["truncPlaceholder"]:
                        add("truncated-placeholder", "fail", route, vp, scheme, f"{d} is cut off by the field width")
                    for color, val, label in f["zeroRed"]:
                        if is_zero(val) and is_red(color):
                            add("zero-red", "fail", route, vp, scheme, f"'{label}' shows {val} in red {color}")
                    if vp in NAV_WIDTHS:
                        for n in f["navProblems"]:
                            add("nav-broken", "fail", route, vp, scheme, n)
                    # follow the page's own links (one level, same origin): cards/rows that point somewhere are pages too
                    for href, _t, in_nav in page.evaluate(LINKS_JS):
                        r = norm_route(href, base)
                        if r and r not in done and r not in queue and len(queue) + len(done) < limit:
                            queue.append(r)
                    if a.shots:
                        d = os.path.join(a.shots, f"{scheme}-{vp}")
                        os.makedirs(d, exist_ok=True)
                        try:
                            page.screenshot(path=os.path.join(d, slug(route) + ".png"), full_page=True, timeout=20000)
                        except Exception as e:  # noqa: BLE001
                            add("screenshot", "warn", route, vp, scheme, str(e)[:120])
                if si == 0 and wi == 0:
                    # An address no page lives at must say so and offer a way on, not render blank.
                    page.goto(base + "/__no_such_page__", wait_until="load")
                    settle(page)
                    f = page.evaluate(FACTS_JS)
                    if f["textLen"] < 20 or "/__no_such_page__" not in f["text"]:
                        add("dead-end-404", "fail", "/__no_such_page__", vp, scheme, "an unknown address shows an empty page with no way on")
                ctx.close()
                browser.close()
    for t, rs in duplicate_titles(pages).items():
        add("same-title", "fail", "*", "all", "all", f"document.title '{t}' on {len(rs)} routes: {', '.join(rs[:4])}")

    new_fail = [x for x in findings if x["sev"] == "fail" and x["id"] not in baseline]
    known = sorted({x["id"] for x in findings if x["sev"] == "fail" and x["id"] in baseline})
    stale = sorted(k for k in set(baseline) - {x["id"] for x in findings} if not k.startswith("_"))
    report = {"base": base, "routes": len(routes or []), "pages_checked": len(pages), "seconds": int(time.time() - t0),
              "new_fail": len({x["id"] for x in new_fail}), "baseline_hit": known, "baseline_stale": stale, "findings": findings}
    if a.report:
        json.dump(report, open(a.report, "w"), indent=1)
    by = {}
    for x in findings:
        by.setdefault((x["sev"], x["id"]), []).append(x)
    for (sev, fid), xs in sorted(by.items(), key=lambda kv: (kv[0][0] != "fail", kv[0][1])):
        tag = "KNOWN" if fid in baseline else sev.upper()
        x = xs[0]
        print(f"{tag:5} {fid}  [{x['viewport']}/{x['scheme']}{' +%d more' % (len(xs) - 1) if len(xs) > 1 else ''}] {x['detail']}")
    if stale:
        print(f"note: baseline entries no longer reproduce (remove them): {', '.join(stale)}")
    print(f"ux_crawl: {len(pages)} page loads over {len(routes or [])} routes in {report['seconds']}s; "
          f"{report['new_fail']} new fail, {len(known)} known, {sum(1 for x in findings if x['sev'] == 'warn')} warn")
    sys.exit(1 if new_fail else 0)


if __name__ == "__main__":
    main()
