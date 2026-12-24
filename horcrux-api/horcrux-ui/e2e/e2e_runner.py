"""Independent sections with one honest retry, shared by the long browser e2e scripts.

A long script that fails at minute 25 costs the whole job and leaves every later check unrun. The scripts are split
into sections that each bring their own browser session, login and test data; this module runs them:

  * a section that fails is run ONCE more, alone, from a clean start; the log says so (SECTION-RETRY)
  * a section that passes only on that second try is FLAKY: printed (SECTION-FLAKY, `::warning::`), counted in
    E2E-SUMMARY, appended to $E2E_FLAKY_FILE (the CI job prints that file at the end). It is never hidden.
  * a PRODUCT error (an uncaught JS exception, a wasm panic, a 404 resource) is never retried: it fails the section
    at once. A retry must not turn a real bug into a green run.
  * the remaining sections still run, so one run reports everything that is broken, not only the first slip.
"""
import os
import sys
import time
import traceback

from e2e_timing import factor, remeasure

FLAKY = []    # (script, section, first error)
FAILED = []   # (script, section, [errors])
RAN = []


def run_section(script, name, body, snapshot=lambda: None, product_errors=lambda snap: "", before=lambda: None):
    """body(): runs the section (opens and closes its own browser session).
    before(): reset of the section's test data, run before every attempt.
    snapshot() / product_errors(snapshot): text of product errors seen during the attempt ('' = none)."""
    errors = []
    RAN.append((script, name))
    for attempt in (1, 2):
        before()
        snap = snapshot()
        t0 = time.time()
        print(f"SECTION-START {name} attempt={attempt} scale={factor():.2f}", flush=True)
        try:
            body()
            product = product_errors(snap)
            if product:
                print(f"SECTION-FAIL {name}: product error, not retried: {product}", flush=True)
                FAILED.append((script, name, errors + [product]))
                return False
            print(f"SECTION-OK {name} {time.time() - t0:.1f}s attempt={attempt}", flush=True)
            if attempt == 2:
                FLAKY.append((script, name, errors[0]))
                print(f"SECTION-FLAKY {name}: needed a second try; first error: {errors[0]}", flush=True)
            return True
        except Exception as e:  # noqa: BLE001 - AssertionError, playwright Error/TimeoutError, API errors
            errors.append(f"{type(e).__name__}: {' '.join(str(e).split())[:600]}")
            print(f"SECTION-FAIL {name} attempt={attempt} after {time.time() - t0:.1f}s:", flush=True)
            traceback.print_exc()
            sys.stdout.flush()
            product = product_errors(snap)
            if product:
                print(f"SECTION-FAIL {name}: product error, not retried: {product}", flush=True)
                FAILED.append((script, name, errors + [product]))
                return False
            if attempt == 1:
                print(f"SECTION-RETRY {name}: running this section again alone, once, from a clean start", flush=True)
                remeasure()
    FAILED.append((script, name, errors))
    return False


def finish(script):
    """Print the summary, list the flaky sections, fail when any section failed. Call once, last."""
    mine = [n for s, n in RAN if s == script]
    failed = [f for f in FAILED if f[0] == script]
    flaky = [f for f in FLAKY if f[0] == script]
    print(f"E2E-SUMMARY script={script} sections={len(mine)} passed={len(mine) - len(failed)} "
          f"flaky={len(flaky)} failed={len(failed)}", flush=True)
    flaky_file = os.environ.get("E2E_FLAKY_FILE")
    for _, name, first in flaky:
        line = f"{script} section {name} needed a second try: {first}"
        print(f"::warning::FLAKY {line}", flush=True)
        if flaky_file:
            with open(flaky_file, "a") as f:
                f.write(line + "\n")
    if failed:
        for _, name, errs in failed:
            print(f"E2E-FAILED {name}: {errs[-1]}", flush=True)
        raise SystemExit(f"{script}: {len(failed)} section(s) failed: {[f[1] for f in failed]}")
    return flaky
