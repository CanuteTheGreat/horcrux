"""Run against a release dist. Hold API replies until the SPA has unmounted the page."""
import asyncio
import os
import re
from pathlib import Path
from urllib.parse import urlsplit

from playwright.async_api import async_playwright

UI = Path("horcrux-api/horcrux-ui")
DIST = Path(os.getenv("UI_DIST", UI / "dist"))
APP = (UI / "src/lib.rs").read_text()
ME = dict(user=dict(id="1", username="admin", role="admin", realm="local", enabled=True),
          is_admin=True, permissions={})
FEATURES = sorted({f for group in re.findall(r'feature="([^"]+)"', APP) for f in group.split("|")})


def routes(version):
    if version == 1:
        paths = ["/security/events"] + re.findall(r'<Route\s+path="([^"]+)"', APP)
    else:
        paths = [p for file in sorted((UI / "crates/v2/src/ui2/pages").glob("*/mod.rs"))
                 for p in re.findall(r'Route::(?:new|bare)\(\s*"([^"]+)"', file.read_text())]
    return list(dict.fromkeys(re.sub(r'[:*][^/]+', '101', p) for p in paths if p != "/*any"))


async def sweep(browser, version):
    page = await browser.new_page()
    errors, requests = [], []
    ids_requested = asyncio.Event()
    gate = asyncio.Event()
    gate.set()

    async def respond(route):
        path = urlsplit(route.request.url).path
        if path in ("/ui-map/map.js", "/ui-map/map.css"):
            await route.fulfill(path=Path("ui-kit/map") / Path(path).name)
        elif path == "/ui-kit/kit.css":
            await route.fulfill(path=Path("ui-kit/kit.css"))
        elif path == "/api/auth/me":
            await route.fulfill(json=ME)
        elif path == "/api/features":
            await route.fulfill(json=dict(features=FEATURES, all=FEATURES))
        elif path.startswith("/api/"):
            requests.append(path)
            if path == "/api/security/ids":
                ids_requested.set()
            await gate.wait()
            await route.fulfill(json=[])
        else:
            file = DIST / path.lstrip("/")
            await route.fulfill(path=file if file.is_file() else DIST / "index.html")

    await page.route("**/*", respond)
    page.on("pageerror", lambda e: errors.append(str(e)))
    page.on("console", lambda msg: errors.append(msg.text) if "panicked at" in msg.text else None)
    await page.add_init_script("localStorage.horcrux_auth_token='fixture'; window.sameDocument=true")
    home = "/security/settings" if version == 1 else "/ui2/empty"
    await page.goto(f"https://fixture.invalid{home}?ui={version}")
    await page.wait_for_selector("main", state="attached")
    await page.evaluate("window.sameDocument = 42")

    async def go(path):
        await page.evaluate("""path => {
            const a = document.createElement('a')
            a.href = path
            document.body.append(a)
            a.click()
            a.remove()
        }""", path)
        expected = "/nas/protection" if path == "/nas/scheduler" else path
        try:
            await page.wait_for_function("p => location.pathname === p", arg=expected, timeout=5000)
        except Exception as exc:
            raise AssertionError((version, path, page.url, errors)) from exc
        await page.wait_for_timeout(60)
        assert await page.evaluate("window.sameDocument === 42"), f"full reload at {path}"

    delayed = 0
    for path in routes(version):
        if urlsplit(page.url).path == path:
            await go("/" if path != "/" else home)
        requests.clear()
        ids_requested.clear()
        gate.clear()
        await go(path)
        if path == "/security/events" and version == 1:
            await asyncio.wait_for(ids_requested.wait(), timeout=5)
        delayed += bool(requests)
        await go(home if path != home else "/")
        assert urlsplit(page.url).path != path, f"did not leave {path}"
        gate.set()
        await page.wait_for_timeout(80)
        if errors:
            raise AssertionError((version, path, errors))
    print(f"v{version}: {len(routes(version))} routes, {delayed} with delayed requests, zero panics")
    assert delayed > len(routes(version)) // 2, "too few routes issued API requests"
    await page.close()


async def main():
    async with async_playwright() as pw:
        browser = await pw.chromium.launch(args=["--no-sandbox"])
        for version in (1, 2):
            await sweep(browser, version)
        await browser.close()


if __name__ == "__main__":
    asyncio.run(main())
