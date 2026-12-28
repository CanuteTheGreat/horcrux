#!/usr/bin/env python3
"""Domains page (/domains): list with label chips (colour AND text), vault without network, unverified and
update-pending marks, create form, label change; phone width (no horizontal scroll, 44 px targets) and dark mode
(text/background contrast >= 4.5:1 for the chip and the meta text).

The API is mocked in the browser (Playwright routes): the page is tested against every state a node can be in
without needing qemu-img or a VM on the runner. The real server's answers are covered by domains_e2e.sh."""
import json
import os
import re
import sys

from playwright.sync_api import sync_playwright

from e2e_timing import expect

BASE = os.environ.get("BASE_URL", "https://localhost:8006")


def dom(i, name, cls, trust, colour, on, text, zone, state="stopped", verified=True, pending=False, bridge="x", disposable=False):
    return {"id": f"dom{i:010d}", "name": name, "class": cls, "label": {"trust": trust, "text": text}, "zone": zone,
            "template": "deb", "template_version": 1, "disposable": disposable, "vm_id": f"dom{i:010d}", "memory_mb": 1024,
            "cpus": 2, "vsock_cid": 1000 + i, "created_at": 0, "sig": "0" * 64, "colour": colour, "on_colour": on,
            "verified": verified, "state": state, "bridge": None if zone == "none" else f"hxz-{zone}",
            "template_current": 2 if pending else 1, "update_pending": pending}


DOMAINS = [
    dom(1, "work", "work", "blue", "#1565c0", "#ffffff", "WORK", "work", state="running", pending=True),
    dom(2, "vault", "vault", "black", "#212121", "#ffffff", "VAULT", "none"),
    dom(3, "scratch", "disposable", "orange", "#e65100", "#ffffff", "DISPOSABLE", "untrust", disposable=True),
    dom(4, "tampered", "personal", "red", "#c62828", "#ffffff", "UNVERIFIED LABEL", "personal", verified=False),
]
TEMPLATES = [{"name": "deb", "backend": "qcow2", "current": 1, "versions": [{"n": 1, "created_at": 0, "size_bytes": 1}]}]


def lum(rgb):
    f = lambda x: (x / 255 / 12.92) if x / 255 <= 0.03928 else ((x / 255 + 0.055) / 1.055) ** 2.4
    return 0.2126 * f(rgb[0]) + 0.7152 * f(rgb[1]) + 0.0722 * f(rgb[2])


def contrast(a, b):
    hi, lo = sorted((lum(a), lum(b)), reverse=True)
    return (hi + 0.05) / (lo + 0.05)


def rgb_of(css):
    m = re.findall(r"[\d.]+", css)
    return tuple(float(x) for x in m[:3])


def run(browser, scheme, width, state):
    ctx = browser.new_context(ignore_https_errors=True, color_scheme=scheme, viewport={"width": width, "height": 800},
                              has_touch=width < 600)
    page = ctx.new_page()
    errors = []
    page.on("pageerror", lambda e: errors.append(str(e)))
    ok = lambda r, body: r.fulfill(status=200, content_type="application/json", body=json.dumps(body))

    def domains(route):
        if route.request.method == "POST":
            state["posts"].append(json.loads(route.request.post_data or "{}"))
            return ok(route, DOMAINS[0])
        ok(route, DOMAINS)

    page.route("**/api/domains", domains)
    page.route("**/api/domains/templates", lambda r: ok(r, TEMPLATES))
    page.route(re.compile(r".*/api/domains/dom\d+/label$"), lambda r: (state["labels"].append(json.loads(r.request.post_data or "{}")), ok(r, DOMAINS[0])))
    page.goto(f"{BASE}/login")
    page.locator("input[type=text], input:not([type])").first.fill("admin")
    page.locator("input[type=password]").fill(os.environ.get("ADMIN_PASSWORD", "admin"))
    page.locator("button[type=submit]").click()
    page.wait_for_url(f"{BASE}/")
    page.goto(f"{BASE}/domains")
    expect(page.locator("li.dom-card[data-domain=work]")).to_be_visible(timeout=30000)
    assert "Domains" in page.title(), page.title()

    # the label is colour AND text: the text and the colour name are written out in every chip
    for name, text, colour in (("work", "WORK", "blue"), ("vault", "VAULT", "black"), ("scratch", "DISPOSABLE", "orange")):
        chip = page.locator(f"li.dom-card[data-domain={name}] .dom-chip")
        assert text in chip.inner_text() and colour in chip.inner_text(), (name, chip.inner_text())
    work = page.locator("li.dom-card[data-domain=work]")
    assert "template update applies at next start" in work.inner_text()
    assert work.locator(".dom-start").is_disabled() and not work.locator(".dom-stop").is_disabled()
    vault = page.locator("li.dom-card[data-domain=vault]")
    assert "no network device" in vault.inner_text()
    assert "UNVERIFIED" in page.locator("li.dom-card[data-domain=tampered]").inner_text()
    assert page.locator("li.dom-card[data-domain=work] a.dom-open").get_attribute("href") == "/api/console/dom0000000001/hxc"

    # contrast of the chip (its own colours) and of the meta text, in this scheme
    chip = page.locator("li.dom-card[data-domain=work] .dom-chip")
    c = chip.evaluate("e => { const s = getComputedStyle(e); return [s.color, s.backgroundColor]; }")
    assert contrast(rgb_of(c[0]), rgb_of(c[1])) >= 4.5, ("chip", scheme, c)
    m = page.locator("li.dom-card[data-domain=work] .dom-meta").evaluate(
        "e => { const s = getComputedStyle(e); const b = getComputedStyle(e.closest('li')); return [s.color, b.backgroundColor]; }")
    assert contrast(rgb_of(m[0]), rgb_of(m[1])) >= 4.5, ("meta", scheme, m)

    if width < 600:
        sw = page.evaluate("document.documentElement.scrollWidth")
        assert sw <= width + 1, f"horizontal scroll on a phone: {sw} > {width}"
        small = page.evaluate("""() => [...document.querySelectorAll('.dom-actions button, .dom-actions a.button')]
            .filter(e => e.getBoundingClientRect().width < 44 || e.getBoundingClientRect().height < 44).length""")
        assert small == 0, f"{small} action targets under 44 px"

    # no placeholder is cut off by its field (the UX crawl fails the page otherwise); the rule itself is in the hint below the field
    cut = page.evaluate("""() => [...document.querySelectorAll('input[placeholder]')].filter(i => i.offsetParent !== null).map(i => {
        const cs = getComputedStyle(i), c = document.createElement('canvas').getContext('2d');
        c.font = cs.fontStyle + ' ' + cs.fontWeight + ' ' + cs.fontSize + ' ' + cs.fontFamily;
        const room = i.clientWidth - parseFloat(cs.paddingLeft) - parseFloat(cs.paddingRight);
        return [i.id || i.className, i.placeholder, c.measureText(i.placeholder).width, room];
    }).filter(x => x[2] > x[3])""")
    assert not cut, f"placeholders cut off by their field: {cut}"

    # create form: a vault cannot be given a zone; the request carries exactly what was chosen
    page.fill("#dom-name", "bank")
    page.select_option("#dom-class", "vault")
    assert page.locator("#dom-zone").is_disabled()
    page.select_option("#dom-template", "deb")
    page.select_option("#dom-trust", "green")
    page.fill("#dom-text", "BANK 2")
    page.click("#dom-create-btn")
    expect(page.locator("#dom-notice")).to_contain_text("created", timeout=30000)
    post = state["posts"][-1]
    assert post["name"] == "bank" and post["class"] == "vault" and post["template"] == "deb", post
    assert post["label"] == {"trust": "green", "text": "BANK 2"} and post.get("zone") is None, post

    # a disposable domain is not named by the user: the field is off, the form says why, and no name is sent
    page.select_option("#dom-class", "disposable")
    assert page.locator("#dom-name").is_disabled()
    expect(page.locator("#dom-name + .form-help")).to_contain_text("random name")
    page.select_option("#dom-template", "deb")
    page.click("#dom-create-btn")
    expect(page.locator("#dom-notice")).to_contain_text("created", timeout=30000)
    post = state["posts"][-1]
    assert post["class"] == "disposable" and not post.get("name"), post
    # the zone field states its rule before the user submits
    assert page.locator("#dom-zone").get_attribute("maxlength") == "8" and page.locator("#dom-zone").get_attribute("pattern") == "[a-z0-9]{1,8}"
    expect(page.locator("#dom-zone + .form-help")).to_contain_text("1 to 8 lower-case letters and digits")

    # label change sends colour and text
    # the page shows "created" before its list reload lands, and the reload rebuilds every card
    # (closing an opened <details>): open the form again and refill until a rebuild no longer
    # interrupts, instead of racing it.
    for attempt in range(6):
        try:
            if not work.locator("details.dom-label-edit").evaluate("d => d.open"):
                work.locator("summary", has_text="Change label").click(timeout=5000)
            work.locator(".dom-lab-trust").select_option("yellow", timeout=5000)
            work.locator(".dom-lab-text").fill("WORK 2", timeout=5000)
            page.wait_for_timeout(1500)  # let a pending reload land
            if work.locator("details.dom-label-edit").evaluate("d => d.open") and work.locator(".dom-lab-text").input_value() == "WORK 2":
                break
        except Exception:
            if attempt == 5:
                raise
    else:
        raise AssertionError("label form kept closing under list reloads")
    # a refresh (also the reload that follows every action) must not close the open form, drop the typed text or the focus.
    # Click through script so the keyboard focus stays in the field; wait for the answer of the list request, not for a clock.
    work.locator(".dom-lab-text").focus()
    with page.expect_response(lambda r: r.url.endswith("/api/domains/templates")):
        page.evaluate("document.getElementById('dom-refresh').click()")
    page.evaluate("new Promise(r => requestAnimationFrame(() => requestAnimationFrame(r)))")  # the redraw has run
    assert work.locator("details.dom-label-edit").evaluate("e => e.open"), "refresh closed the open label form"
    assert work.locator(".dom-lab-text").input_value() == "WORK 2", "refresh dropped the typed text"
    assert work.locator(".dom-lab-trust").input_value() == "yellow", "refresh reset the chosen colour"
    assert work.locator(".dom-lab-text").evaluate("e => e === document.activeElement"), "refresh took the focus out of the field"
    work.locator("button", has_text="Save label").click()
    expect(page.locator("#dom-notice")).to_contain_text("Label saved", timeout=30000)
    assert state["labels"][-1] == {"trust": "yellow", "text": "WORK 2"}, state["labels"]
    assert not errors, errors
    ctx.close()


def main():
    state = {"posts": [], "labels": []}
    with sync_playwright() as p:
        browser = p.chromium.launch()
        for scheme in ("light", "dark"):
            for width in (1280, 375, 320):
                run(browser, scheme, width, state)
        browser.close()
    print("ok - domains page: labels with text, vault without network, unverified, create, relabel; phone width; light and dark")


if __name__ == "__main__":
    try:
        main()
    except AssertionError as e:
        print(f"FAIL: {e}")
        sys.exit(1)
