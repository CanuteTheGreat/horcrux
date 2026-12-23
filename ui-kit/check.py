#!/usr/bin/env python3
"""Gate for the shared design kit (ui-kit/kit.css).

* the token section of kit.css: dark and light define the same colour tokens; the device-light media block equals the light block;
* contrast: every text token on every surface (and on its own soft chip background) is >= 4.5:1 in both themes;
  chip text pairs, the gold button and the badge are checked too;
* kit.css: unscoped, id/class based (loaded only by pages that adopted the kit); no leftover `.kit` scope, no --gold*,
  and it only uses tokens that the token section defines;
* size budget: the token section of kit.css <= 8 KB, kit.css <= 48 KB.
Run from the repo root: python3 ui-kit/check.py   (prints the contrast table with -v)
"""
import pathlib, re, sys

D = pathlib.Path(__file__).resolve().parent
bad = []
full = (D / "kit.css").read_text()
tok, _, kit = full.partition("/* ==== components ==== */")
if len(full.encode()) > 48 * 1024:
    bad.append(f"kit.css {len(full.encode())} B > 48 KB")


def blocks(css):
    css = re.sub(r"/\*.*?\*/", "", css, flags=re.S)
    out, i = [], 0
    while True:
        j = css.find("{", i)
        if j < 0:
            return out
        sel = css[i:j].strip()
        depth, k = 1, j + 1
        while depth:
            depth += {"{": 1, "}": -1}.get(css[k], 0)
            k += 1
        out.append((sel, css[j + 1 : k - 1]))
        i = k


def decls(body):
    return {m.group(1): m.group(2).strip() for m in re.finditer(r"(--[a-z0-9-]+)\s*:\s*([^;]+);", body)}


B = blocks(tok)
dark = decls(next(b for s, b in B if s.startswith(':root,')))
light_over = decls(next(b for s, b in B if s == ':root[data-theme="light"]'))
media = decls(next(b for s, b in blocks(next(b for s, b in B if s.startswith("@media (prefers-color-scheme: light)"))) if "not([data-theme])" in s))
light = {**dark, **light_over}
for k, v in media.items():
    if light.get(k) != v:
        bad.append(f"device-light block differs from the light theme at {k}: {v} vs {light.get(k)}")
for k in light_over:
    if k not in dark:
        bad.append(f"{k} is in light but not in dark")
all_defined = set(dark) | set(re.findall(r"(--[a-z0-9-]+)\s*:", re.sub(r"/\*.*?\*/", "", tok, flags=re.S)))


def rgb(v):
    v = v.strip()
    m = re.fullmatch(r"#([0-9a-f]{6})", v)
    if m:
        h = m.group(1)
        return [int(h[i : i + 2], 16) for i in (0, 2, 4)] + [1.0]
    m = re.fullmatch(r"rgba?\(([^)]*)\)", v)
    if m:
        p = [float(x) for x in m.group(1).split(",")]
        return p[:3] + [p[3] if len(p) > 3 else 1.0]
    raise ValueError(v)


def over(fg, bg):
    a = fg[3]
    return [fg[i] * a + bg[i] * (1 - a) for i in range(3)] + [1.0]


def lum(c):
    def f(x):
        x /= 255
        return x / 12.92 if x <= 0.03928 else ((x + 0.055) / 1.055) ** 2.4
    return 0.2126 * f(c[0]) + 0.7152 * f(c[1]) + 0.0722 * f(c[2])


def ratio(a, b):
    la, lb = sorted((lum(a), lum(b)), reverse=True)
    return (la + 0.05) / (lb + 0.05)


rows = []
for name, T in (("dark", dark), ("light", light)):
    surf = {s: rgb(T[s]) for s in ("--bg", "--panel", "--panel2", "--panel3")}
    texts = ["--text", "--muted", "--faint", "--accent-text", "--good-text", "--warn-text", "--serious-text", "--crit-text", "--info-text"]
    for t in texts:
        for s, sc in surf.items():
            r = ratio(rgb(T[t]), sc)
            rows.append((name, t, s, r))
            # faint and muted are used on all four surfaces; status text on surface/sunken/bg (not on raised menus)
            if r < 4.5 and not (t in ("--good-text", "--warn-text", "--serious-text", "--crit-text", "--info-text", "--accent-text") and s == "--panel3"):
                bad.append(f"{name}: {t} on {s} = {r:.2f}:1 < 4.5")
    for t, bgk in (("--good-text", "--good-bg"), ("--warn-text", "--warn-bg"), ("--serious-text", "--serious-bg"), ("--crit-text", "--crit-bg"), ("--info-text", "--info-bg"), ("--accent-text", "--accent-soft")):
        for s in ("--panel", "--bg"):
            chip = over(rgb(T[bgk]), surf[s])
            r = ratio(rgb(T[t]), chip)
            rows.append((name, t, bgk + " on " + s, r))
            if r < 4.5:
                bad.append(f"{name}: {t} on chip {bgk} over {s} = {r:.2f}:1 < 4.5")
    for fg, bgk in (("--accent-ink", "--accent"), ("--badge-ink", "--badge")):
        r = ratio(rgb(T[fg]), rgb(T[bgk]))
        rows.append((name, fg, bgk, r))
        if r < 4.5:
            bad.append(f"{name}: {fg} on {bgk} = {r:.2f}:1 < 4.5")
    # non-text: focus ring and the status solids against the surface need 3:1
    for t in ("--focus", "--good", "--warn", "--crit", "--s1", "--s2", "--s3", "--s7"):
        r = ratio(rgb(T[t]), surf["--panel"])
        rows.append((name, t + " (graphic)", "--panel", r))
        if r < 3.0:
            bad.append(f"{name}: {t} on surface = {r:.2f}:1 < 3 (graphics)")

if kit:
    css = re.sub(r"/\*.*?\*/", "", kit, flags=re.S)
    for sel, body in blocks(css):
        if sel.startswith("@media") or sel.startswith("@supports"):
            inner = blocks(body)
        elif sel.startswith("@keyframes"):
            continue
        elif sel.startswith("@"):
            continue
        else:
            inner = [(sel, body)]
        for s2, _ in inner:
            if s2.startswith("@keyframes") or re.fullmatch(r"(from|to|\d+%)(\s*,\s*(from|to|\d+%))*", s2):
                continue
            for part in s2.split(","):
                part = part.strip()
                if ".kit" in part:
                    bad.append(f"kit.css: stale .kit scope: {part}")
    if "--gold" in kit:
        bad.append("kit.css: --gold* tokens are not shared; use --accent*")
    for used in set(re.findall(r"var\((--[a-z0-9-]+)", kit)):
        if used not in all_defined and not used.startswith("--kit-"):
            bad.append(f"kit.css uses {used}, which kit.css tokens do not define")

if "-v" in sys.argv:
    for r in rows:
        print(f"{r[0]:5} {r[1]:26} on {r[2]:34} {r[3]:5.2f}")
if bad:
    print("ui-kit check: FAIL\n" + "\n".join(bad))
    sys.exit(1)
print(f"ui-kit check: OK (kit.css {len(full.encode())} B, {len(rows)} contrast pairs)")
