"""One place for the time limits of the browser e2e scripts.

Every wait in these scripts is written for an idle host (`timeout=30000`). On a starved host (a shared runner
with load 20 on 8 cores, a guest sharing its CPU with a game) the same page needs several times longer, and a
fixed limit then fails a test that would have passed a minute later. The limits are therefore multiplied by ONE
factor, measured from the speed of this host right now:

    factor = clamp(time of a fixed CPU job here / time of the same job on an idle reference host, 1, MAX)

`E2E_TIME_SCALE=<n>` overrides the measurement (1 = never stretch). Nothing is waited for longer on a fast host:
an assertion that holds returns at once; only the give-up time grows.

Use:
    from e2e_timing import expect, scaled_secs, scale_page      # instead of playwright's expect
    expect(locator).to_have_text("x", timeout=30000)             # 30 s on an idle host, 30 s x factor on a slow one
    scale_page(page)                                             # default action/navigation timeouts, wait_for_url, ...
    wait_for(fn, "what", timeout=scaled_secs(60))                # python-side polling loops
"""
import hashlib
import os
import time

from playwright.sync_api import expect as _expect

MAX_SCALE = 4.0
# Seconds the calibration job (below) takes on an idle runner-class core (measured 2026-12-23 on rw-man-06, 8 cores,
# load < 1). A host that takes twice as long gets twice the time.
REFERENCE_SECONDS = 0.50

_factor = None


def _calibration_job():
    t0 = time.perf_counter()
    h = b"horcrux"
    for _ in range(1250000):
        h = hashlib.sha256(h).digest()
    return time.perf_counter() - t0


def measure():
    """Median of three runs of the calibration job against the reference; also looks at the 1-minute load per CPU."""
    runs = sorted(_calibration_job() for _ in range(3))
    f = runs[1] / REFERENCE_SECONDS
    try:
        load = os.getloadavg()[0] / max(os.cpu_count() or 1, 1)
        # the job above is one thread: on a host with more runnable tasks than CPUs it already shows, the load
        # term only stops a short lucky burst from hiding a host that is busy for minutes
        f = max(f, 1.0 + max(0.0, load - 1.0) * 0.5)
    except OSError:
        pass
    return f


def factor():
    global _factor
    if _factor is None:
        env = os.environ.get("E2E_TIME_SCALE")
        if env:
            _factor = max(float(env), 0.1)
        else:
            _factor = min(max(measure(), 1.0), MAX_SCALE)
        try:
            load = f"{os.getloadavg()[0]:.1f} on {os.cpu_count()} CPUs"
        except OSError:
            load = "unknown"
        print(f"E2E-TIME-SCALE factor={_factor:.2f} (reference {REFERENCE_SECONDS}s, max {MAX_SCALE}; load {load})", flush=True)
    return _factor


def remeasure():
    """Look at the host again (a long script sees its neighbours come and go); printed when it changes a lot."""
    global _factor
    old = _factor
    _factor = None
    new = factor()
    if old is not None and abs(new - old) < 0.5:
        _factor = old
    return _factor


def scaled_ms(ms):
    return int(ms * factor())


def scaled_secs(s):
    return s * factor()


class _Scaled:
    """Wraps playwright's expect(...) result: every `timeout=` (and the 5 s default) is multiplied."""

    def __init__(self, inner):
        self._inner = inner

    @property
    def not_(self):
        return _Scaled(self._inner.not_)

    def __getattr__(self, name):
        attr = getattr(self._inner, name)
        if not callable(attr):
            return attr

        def call(*a, **kw):
            kw["timeout"] = scaled_ms(kw.get("timeout") or 5000)
            return attr(*a, **kw)

        return call


def expect(actual, *a, **kw):
    return _Scaled(_expect(actual, *a, **kw))


_SCALED_PAGE_METHODS = ("wait_for_url", "wait_for_selector", "wait_for_load_state", "wait_for_function",
                        "wait_for_event")


def scale_page(page):
    """Default action/navigation timeouts of a page and the explicit `timeout=` of its wait_* helpers."""
    if getattr(page, "_hx_scaled", False):
        return page
    page._hx_scaled = True
    page.set_default_timeout(scaled_ms(30000))
    page.set_default_navigation_timeout(scaled_ms(30000))
    for name in _SCALED_PAGE_METHODS:
        orig = getattr(page, name)

        def wrapper(*a, _orig=orig, **kw):
            if "timeout" in kw and kw["timeout"]:
                kw["timeout"] = scaled_ms(kw["timeout"])
            return _orig(*a, **kw)

        setattr(page, name, wrapper)
    return page


def install():
    """Scale every page of every script that imports this module, so a script needs no other change than its import:
    new contexts get scaled default timeouts, new pages get scaled wait_* helpers."""
    from playwright.sync_api import Browser, BrowserContext

    if getattr(Browser, "_hx_scaled", False):
        return
    Browser._hx_scaled = True
    orig_ctx = Browser.new_context
    orig_page = BrowserContext.new_page

    def new_context(self, *a, **kw):
        ctx = orig_ctx(self, *a, **kw)
        ctx.set_default_timeout(scaled_ms(30000))
        ctx.set_default_navigation_timeout(scaled_ms(30000))
        ctx.on("page", scale_page)
        return ctx

    def new_page(self, *a, **kw):
        return scale_page(orig_page(self, *a, **kw))

    Browser.new_context = new_context
    BrowserContext.new_page = new_page


install()
