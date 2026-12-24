#!/usr/bin/env python3
"""Login page layout, in real browsers (Firefox + Chromium).

Owner finding (docs/qa/owner-findings.md #41): the login page opened on a
viewport-tall black block holding only the brand line; the logo and the
form were below the fold (he had to scroll), boxed in a black slab on a
different page background. Cause: the navbar's logged-out modifier reused
the `.login-page` class (min-height 100vh, black), and the page sat inside
the app's content column with the footer under it.

For 1366x768, 1920x1080 and 360x800 (phone), light and dark:
1. The whole login card (crest + form + version) is inside the first
   viewport, with no vertical and no horizontal scroll.
2. No app chrome while logged out: navbar and footer are not shown, so
   no navigation to pages that need a session.
3. One background: the page corners show the login page, whose colour is
   the body's (theme token), not a different slab.
4. No layout shift: the form does not move once the crest image loads
   (Chromium also sums layout-shift entries: CLS < 0.02).
5. Accessible form: labelled fields, username focused on load, a visible
   focus ring, Enter submits, a failed sign-in shows its error inline
   (still no scroll), and the build version is shown.
Then Enter with the right password signs in.

Screenshots (device scale 2) go to $SHOTS (default /tmp/login-shots).
"""
import os
import sys

from playwright.sync_api import sync_playwright
from e2e_timing import expect  # scales every time limit by this host's measured speed (e2e_timing.py)

BASE = os.environ.get("BASE_URL", "https://localhost:8006")
SHOTS = os.environ.get("SHOTS", "/tmp/login-shots")
PASSWORD = os.environ.get("ADMIN_PASSWORD", "admin")
VIEWPORTS = [("desktop", 1366, 768), ("wide", 1920, 1080), ("phone", 360, 800)]

failures = []


def check(cond, msg):
    if not cond:
        failures.append(msg)
        print(f"FAIL {msg}")


CLS_OBSERVER = """
window.__hxCls = 0;
try {
  new PerformanceObserver(l => { for (const e of l.getEntries()) if (!e.hadRecentInput) window.__hxCls += e.value; })
    .observe({type: 'layout-shift', buffered: true});
} catch (e) { window.__hxCls = null; }
"""

GEOMETRY = """() => {
  const card = document.querySelector('.login-card').getBoundingClientRect();
  const page = document.querySelector('.login-page');
  const corners = [[2, 2], [innerWidth - 3, 2], [2, innerHeight - 3], [innerWidth - 3, innerHeight - 3]]
    .map(([x, y]) => { const el = document.elementFromPoint(x, y); return el ? (el.closest('.login-page') ? 'login-page' : el.tagName + '.' + el.className) : 'none'; });
  const vis = el => el && getComputedStyle(el).display !== 'none' && el.getBoundingClientRect().height > 0;
  return {
    card: {top: card.top, bottom: card.bottom, left: card.left, right: card.right},
    innerW: innerWidth, innerH: innerHeight,
    scrollH: document.documentElement.scrollHeight, scrollW: document.documentElement.scrollWidth,
    corners,
    pageBg: getComputedStyle(page).backgroundColor,
    bodyBg: getComputedStyle(document.body).backgroundColor,
    navShown: vis(document.querySelector('nav.navbar')),
    footerShown: vis(document.querySelector('footer.footer')),
    logo: document.querySelector('.login-logo').complete && document.querySelector('.login-logo').naturalWidth > 0,
  };
}"""


def check_asset_caching(pw):
    """The shell is always revalidated and every bundle file is content-hashed and immutable, so an update's
    fixes (this page's layout, 2026-11-30) reach browsers instead of a stale cached bundle."""
    import re
    req = pw.request.new_context(ignore_https_errors=True)
    for path in ("/", "/login"):
        r = req.get(f"{BASE}{path}")
        cc = r.headers.get("cache-control", "")
        check("no-cache" in cc or "no-store" in cc, f"{path}: the HTML shell must be revalidated (Cache-Control {cc!r})")
    html = req.get(f"{BASE}/login").text()
    assets = re.findall(r'(?:href|from|module_or_path:)\s*=?\s*[\'"](/[^\'"]+\.(?:js|wasm|css))[\'"]', html)
    check(len(assets) >= 3, f"shell links too few bundle files: {assets}")
    # /ui-map/* is the shared map component (served by the API, loaded on demand), not part of the trunk bundle
    for a in sorted(set(x for x in assets if not x.startswith('/ui-map/'))):
        # trunk prints the u64 file hash as unpadded hex, so a hash with leading zero nibbles is 14-15 digits (~1 build in 16 per file)
        check(re.search(r"-[0-9a-f]{12,16}[._/]", a) is not None, f"bundle file {a} has no content hash in its name")
        cc = req.get(f"{BASE}{a}").headers.get("cache-control", "")
        check("immutable" in cc and "max-age=31536000" in cc, f"bundle file {a}: Cache-Control {cc!r} is not immutable")
    req.dispose()


def run(browser, bname, scheme, label, w, h):
    tag = f"{bname}-{label}-{scheme}"
    ctx = browser.new_context(ignore_https_errors=True, color_scheme=scheme,
                              viewport={"width": w, "height": h}, device_scale_factor=2,
                              is_mobile=(label == "phone" and bname == "chromium"),
                              has_touch=(label == "phone"))
    page = ctx.new_page()
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    logins = []
    page.on("response", lambda r: logins.append(f"{r.status} {r.url.split('/api/')[-1]}") if "/auth/login" in r.url else None)
    page.on("requestfailed", lambda r: logins.append(f"FAILED {r.url.split('/api/')[-1]}: {r.failure}") if "/auth/login" in r.url else None)
    page.add_init_script(CLS_OBSERVER)
    page.goto(f"{BASE}/login")
    form = page.locator("#login-username")
    expect(form).to_be_visible(timeout=30000)
    first = page.locator(".login-card").bounding_box()
    page.wait_for_function("() => { const i = document.querySelector('.login-logo'); return i && i.complete && i.naturalWidth > 0; }",
                           timeout=15000)
    page.wait_for_timeout(400)
    g = page.evaluate(GEOMETRY)
    later = page.locator(".login-card").bounding_box()

    check(g["card"]["top"] >= 0 and g["card"]["bottom"] <= g["innerH"] + 0.5,
          f"{tag}: login card not inside the first viewport (top {g['card']['top']:.0f}, bottom {g['card']['bottom']:.0f}, viewport {g['innerH']})")
    # the owner-visible symptom, stated directly: the password field (the thing he types into) is in the first
    # viewport, not under a viewport-tall empty block (a stale or regressed bundle once put it ~100vh down)
    pw = page.locator("#login-password").bounding_box()
    check(pw is not None and pw["y"] + pw["height"] <= g["innerH"] and pw["y"] < g["innerH"],
          f"{tag}: password field not inside the first viewport (boundingRect {pw}, viewport height {g['innerH']})")
    check(pw is not None and pw["y"] < g["innerH"] / 2 + 150,
          f"{tag}: password field far below the top, an empty block above the form? (top {pw and pw['y']:.0f}, viewport {g['innerH']})")
    check(g["card"]["left"] >= 0 and g["card"]["right"] <= g["innerW"] + 0.5, f"{tag}: login card wider than the viewport")
    check(g["scrollH"] <= g["innerH"], f"{tag}: vertical scroll (scrollHeight {g['scrollH']} > {g['innerH']})")
    check(g["scrollW"] <= g["innerW"], f"{tag}: horizontal scroll (scrollWidth {g['scrollW']} > {g['innerW']})")
    check(not g["navShown"], f"{tag}: navbar shown while logged out")
    check(not g["footerShown"], f"{tag}: footer shown on the login page")
    check(all(c == "login-page" for c in g["corners"]), f"{tag}: page corners are not the login background: {g['corners']}")
    check(g["pageBg"] == g["bodyBg"], f"{tag}: login background {g['pageBg']} differs from the page background {g['bodyBg']}")
    check(g["logo"], f"{tag}: crest image did not load")
    # centred composition
    mid_x = (g["card"]["left"] + g["card"]["right"]) / 2
    check(abs(mid_x - g["innerW"] / 2) <= 2, f"{tag}: card not centred horizontally")
    top_gap, bottom_gap = g["card"]["top"], g["innerH"] - g["card"]["bottom"]
    check(abs(top_gap - bottom_gap) <= 4, f"{tag}: card not centred vertically (gaps {top_gap:.0f}/{bottom_gap:.0f})")
    # no layout shift between first visible form and the settled page
    if first and later:
        check(abs(first["y"] - later["y"]) <= 1 and abs(first["height"] - later["height"]) <= 1,
              f"{tag}: login card moved after first paint ({first['y']:.0f}->{later['y']:.0f}, h {first['height']:.0f}->{later['height']:.0f})")
    cls = page.evaluate("window.__hxCls")
    if cls is not None:
        check(cls < 0.02, f"{tag}: cumulative layout shift {cls:.3f} >= 0.02")

    # accessible form
    expect(page.get_by_label("Username")).to_be_visible()
    expect(page.get_by_label("Password")).to_be_visible()
    check(page.evaluate("document.activeElement && document.activeElement.id") == "login-username",
          f"{tag}: username field not focused on load")
    expect(page.locator("p.version")).to_have_text(__import__("re").compile(r"^Version \d+\.\d+\.\d+"))
    os.makedirs(SHOTS, exist_ok=True)
    page.screenshot(path=f"{SHOTS}/login-{tag}.png")

    page.keyboard.press("Tab")
    ring = page.evaluate("(() => { const s = getComputedStyle(document.activeElement); return [document.activeElement.id, s.outlineStyle, s.outlineWidth]; })()")
    check(ring[0] == "login-password" and ring[1] != "none" and ring[2] != "0px", f"{tag}: no visible focus ring on the password field: {ring}")

    # Enter submits; a failed sign-in is shown inline and the page still fits
    page.fill("#login-username", "agent-test-no-such-user")
    page.fill("#login-password", "wrong-password")
    page.press("#login-password", "Enter")
    err = page.locator("#login-error")
    # A failed sign-in is answered no sooner than 4 s on purpose (FAIL_FLOOR in horcrux-api auth.rs:
    # unknown user and wrong password are indistinguishable by timing), and this runs on a shared,
    # loaded CI host right after the whole browser suite - so allow it a generous budget instead of
    # failing on a slow answer. What the browser saw is in the message if it still does not show.
    try:
        expect(err).to_be_visible(timeout=60000)
    except AssertionError:
        raise AssertionError(f"{tag}: no #login-error after a failed sign-in; requests seen: {logins}; "
                             f"url {page.url}; page errors {errors}")
    g2 = page.evaluate(GEOMETRY)
    check(g2["scrollH"] <= g2["innerH"] and g2["card"]["bottom"] <= g2["innerH"] + 0.5,
          f"{tag}: with the error shown the card no longer fits (bottom {g2['card']['bottom']:.0f}, scrollHeight {g2['scrollH']}, viewport {g2['innerH']})")
    page.screenshot(path=f"{SHOTS}/login-{tag}-error.png")

    page.fill("#login-username", "admin")
    page.fill("#login-password", PASSWORD)
    page.press("#login-password", "Enter")
    page.wait_for_url(f"{BASE}/", timeout=30000)
    expect(page.locator("nav.navbar")).to_be_visible()
    check(not errors, f"{tag}: JS errors {errors}")
    ctx.close()


def main():
    with sync_playwright() as p:
        check_asset_caching(p)
        browsers = [("firefox", p.firefox), ("chromium", p.chromium)]
        only = os.environ.get("BROWSERS")
        if only:
            browsers = [b for b in browsers if b[0] in only.split(",")]
        for bname, kind in browsers:
            browser = kind.launch()
            for scheme in ("light", "dark"):
                for label, w, h in VIEWPORTS:
                    run(browser, bname, scheme, label, w, h)
            browser.close()
    if failures:
        print(f"login_layout_e2e: {len(failures)} failure(s)")
        sys.exit(1)
    print("login_layout_e2e: ok")


if __name__ == "__main__":
    main()
