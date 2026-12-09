#!/usr/bin/env python3
"""One source of truth for how Horcrux describes itself: site/positioning.json.

Generated from it (so they cannot drift):
  docs/POSITIONING.md          the full statement, the Qubes OS comparison and where each claim is true
  README.md                    the blocks between <!-- positioning:NAME:begin --> and <!-- positioning:NAME:end -->
  docs/index.html, docs/docs.html   the stub pages the GitHub Pages mirror serves (they point at the real site)
  gentoo/**/horcrux-*.ebuild   DESCRIPTION, metadata.xml longdescription (first paragraph)
  the site landing page        site/build.py imports render_site_*()
Checked (not generated): the web UI tagline strings, which must equal "ui_tagline".

  python3 site/positioning.py --write    regenerate everything
  python3 site/positioning.py --check    exit 1 and name the file when something drifted (CI)
"""
import html, json, os, re, sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
P = json.load(open(os.path.join(HERE, "positioning.json"), encoding="utf-8"))
STATUS = {"today": "Today", "goal": "Goal, not built"}
SITE = "https://horcrux.errant.solutions"


def md_cell(s):
    return s.replace("|", "\\|")


def pillars_md(heading="###"):
    out = []
    for i, p in enumerate(P["pillars"], 1):
        out.append(f"{i}. **{p['title']}** ({STATUS[p['status']]}). {p['text']}")
    return "\n".join(out)


def compare_md(h="##"):
    q = P["qubes"]
    rows = "\n".join("| " + " | ".join(md_cell(c) for c in r) + " |" for r in q["table"])
    return (f"{h} How we compare with Qubes OS\n\n{q['intro']}\n\n"
            "| Area | Qubes OS today | Horcrux today | Horcrux goal |\n|---|---|---|---|\n" + rows + "\n\n"
            f"**Where Qubes OS is ahead.** {q['ahead']}\n\n**Where Horcrux differs.** {q['differs']}\n\n"
            f"*{q['notaffil']}*\n")


def render_positioning_md():
    where = "\n".join(f"| {p['title']} | {STATUS[p['status']]} | {md_cell(p['where'])} |" for p in P["pillars"])
    return f"""<!-- Generated from site/positioning.json by site/positioning.py. Edit the JSON, then run: python3 site/positioning.py --write -->
# Horcrux: security first, and how it compares with Qubes OS

**{P['tagline']}**

{P['lead']}

## What we mean by security first

{P['goal_note']}

{pillars_md()}

{compare_md()}
## Where each claim is true

| Pillar | Status | Where to check it |
|---|---|---|
{where}

Horcrux stays a server-first operating system: the headless server image is the product and the desktop is an optional edition. See the [Proxmox VE parity review](design/proxmox-9.3-parity.md) for the server side, and the [threat model](THREAT-MODEL.md) for what is and is not protected.
"""


def readme_blocks():
    lead = f"> **{P['tagline']}**\n>\n> {P['lead']}"
    sec = (f"## Security first\n\n{P['goal_note']}\n\n{pillars_md()}\n\n"
           "How we compare with Qubes OS, what it does better today and the trademark note: "
           "[docs/POSITIONING.md](docs/POSITIONING.md). Threat model: [docs/THREAT-MODEL.md](docs/THREAT-MODEL.md).")
    return {"lead": lead, "security": sec}


def stub_html(title, body):
    return f"""<!doctype html>
<html lang="en"><head><meta charset="utf-8"><meta name="viewport" content="width=device-width, initial-scale=1">
<meta name="color-scheme" content="light dark">
<title>{html.escape(title)}</title><meta name="description" content="{html.escape(P['tagline'])}">
<style>body{{font:16px/1.55 system-ui,sans-serif;max-width:42rem;margin:2rem auto;padding:0 1rem;color:#1a1a1a;background:#fff}}
a{{color:#0b5cad}}@media (prefers-color-scheme:dark){{body{{color:#e6e6e6;background:#111}}a{{color:#7ab7ff}}}}</style></head>
<body><!-- Generated from site/positioning.json by site/positioning.py -->
<h1>{html.escape(title)}</h1>{body}</body></html>
"""


def pages_html():
    idx = (f"<p><strong>{html.escape(P['tagline'])}</strong></p><p>{html.escape(P['lead'])}</p>"
           f"<p>Website and downloads: <a href=\"{SITE}/\">{SITE.split('//')[1]}</a>. "
           f"Documentation: <a href=\"{SITE}/docs/\">docs</a>. "
           f"How we compare with Qubes OS: <a href=\"{SITE}/docs/positioning/\">comparison</a>. "
           f"Source: <a href=\"https://github.com/CanuteTheGreat/horcrux\">GitHub</a>.</p>"
           "<p>Pre-1.0 software. Not for production use.</p>")
    docs = (f"<p>The documentation is at <a href=\"{SITE}/docs/\">{SITE.split('//')[1]}/docs/</a> and in the "
            "<a href=\"https://github.com/CanuteTheGreat/horcrux/tree/main/docs\">docs folder</a> of the repository.</p>")
    return {"docs/index.html": stub_html("Horcrux", idx), "docs/docs.html": stub_html("Horcrux documentation", docs)}


def sub_block(text, name, new):
    b, e = f"<!-- positioning:{name}:begin -->", f"<!-- positioning:{name}:end -->"
    if b not in text:
        sys.exit(f"README.md: marker {b} missing")
    return re.sub(re.escape(b) + r".*?" + re.escape(e), lambda m: f"{b}\n{new}\n{e}", text, flags=re.S)


def ebuilds():
    out = []
    for base in ("gentoo/app-emulation/horcrux", "deploy/gentoo"):
        d = os.path.join(ROOT, base)
        out += [os.path.join(d, f) for f in sorted(os.listdir(d)) if f.endswith(".ebuild")]
    return out


def lead_paragraph():
    return re.sub(r"\s+", " ", P["lead"])


def wrap(s, w=78, ind="\t\t"):
    import textwrap
    return "\n".join(ind + l for l in textwrap.wrap(s, w))


def generated():
    """{relative path: new full text} for every generated or partly generated file."""
    out = {"docs/POSITIONING.md": render_positioning_md()}
    out.update(pages_html())
    t = open(os.path.join(ROOT, "README.md"), encoding="utf-8").read()
    for k, v in readme_blocks().items():
        t = sub_block(t, k, v)
    out["README.md"] = t
    for f in ebuilds():
        t = open(f, encoding="utf-8").read()
        t = re.sub(r'(?m)^DESCRIPTION=".*"$', 'DESCRIPTION="' + P["short"].replace('"', "'") + '"', t)
        out[os.path.relpath(f, ROOT)] = t
    for m in ("gentoo/app-emulation/horcrux/metadata.xml", "deploy/gentoo/metadata.xml"):
        t = open(os.path.join(ROOT, m), encoding="utf-8").read()
        t2 = re.sub(r'(<longdescription lang="en">\n).*?(\n\n\t\tVirtualization Features:)',
                    lambda mo: mo.group(1) + wrap(html.escape(lead_paragraph(), quote=False)) + mo.group(2), t, flags=re.S, count=1)
        out[m] = t2
    return out


UI_FILES = ["horcrux-api/horcrux-ui/src/lib.rs", "horcrux-api/horcrux-ui/src/pages/login.rs"]


def ui_problems():
    bad = []
    for f in UI_FILES:
        t = open(os.path.join(ROOT, f), encoding="utf-8").read()
        if f'"{P["ui_tagline"]}"' not in t or "Gentoo Virtualization Platform" in t:
            bad.append(f)
    return bad


# ---- site (site/build.py) ---------------------------------------------------------------------
def render_site_landing():
    """HTML for the landing page: the security-first section and the Qubes OS summary (links to the full page)."""
    pl = "".join(f"<li><strong>{html.escape(p['title'])}</strong> <span class=\"muted\">({STATUS[p['status']]})</span>. {html.escape(p['text'])}</li>"
                 for p in P["pillars"])
    return (f"<section class=\"wrap\" id=\"security\"><h2>Security first</h2><p>{html.escape(P['goal_note'])}</p><ol>{pl}</ol>"
            "<p>The full statement, what each claim rests on, and how we compare with Qubes OS: "
            "<a href=\"docs/positioning/\">Security first and Qubes OS</a>.</p></section>")


if __name__ == "__main__":
    mode = sys.argv[1] if len(sys.argv) > 1 else "--check"
    gen = generated()
    bad = [f for f, t in gen.items() if not os.path.exists(os.path.join(ROOT, f)) or open(os.path.join(ROOT, f), encoding="utf-8").read() != t]
    if mode == "--write":
        for f in bad:
            open(os.path.join(ROOT, f), "w", encoding="utf-8").write(gen[f])
            print("wrote", f)
        for f in ui_problems():
            print(f"NOT generated, edit by hand: {f} must use the tagline \"{P['ui_tagline']}\"")
    else:
        bad += ui_problems()
        for f in bad:
            print("positioning drift:", f)
        if bad:
            print("run: python3 site/positioning.py --write (UI strings are edited by hand)")
            sys.exit(1)
        print("positioning: in sync")
