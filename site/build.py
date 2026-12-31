#!/usr/bin/env python3
"""Build the static product site into site/dist from site/site.json, the repo's docs/ and branding/.

Every link is relative (or points to a different host on purpose), so the site can be served from any
host or path. To move to its own domain, serve this same output there and make the old host answer
with one 301 redirect. Needs the `markdown` package.  Usage: python3 site/build.py
"""
import html, json, os, re, shutil, sys, posixpath
import markdown
sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import gating
import give
sys.path.insert(0, os.path.join(os.path.dirname(os.path.dirname(os.path.abspath(__file__))), "positioning"))
import gen as positioning   # single source of the positioning text (positioning/positioning.json)

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(HERE)
CFG = json.load(open(os.path.join(HERE, "site.json")))
DIST = os.path.join(HERE, "dist")
# Public source = the GitHub mirror. The site never links to the owner's personal git host (site/check.py fails the
# build if any built file mentions it). ISO downloads are stable URLs on this site (/download/..., nginx 302s them to
# the GitHub release assets, see nginx.conf), so the visible links stay on the product domain.
SRC = f"https://github.com/CanuteTheGreat/{CFG['repo']}"
# Help center articles for this product (errant.solutions/help/, built from errant-solutions-web help-src/)
HELP = f"https://errant.solutions/help/{CFG['key']}/"
BLOB = SRC + "/blob/main/"
# Ways to give, all live (owner-run): the shared donation component site/give.py (identical in horcrux and patronus;
# links the product's support page on errant.solutions and GitHub Sponsors). Only link things that exist.
SUPPORT = give.support_url(CFG["key"])
# The version shown on the site is the workspace version in Cargo.toml, so the page can never show a stale hand-kept copy.
sys.path.insert(0, os.path.join(ROOT, "ci"))
import relkit  # noqa: E402  (the one reader of the workspace version)
VERSION = relkit.cargo_version(os.path.join(ROOT, "Cargo.toml"))
CFG["status"] = CFG["status"].replace("{version}", VERSION)
# tagline and lead come from the one positioning source, never from a hand-kept copy in site.json
CFG["tagline"] = positioning.P["tagline"] + " " + positioning.P["status_note"]
CFG["lead"] = "<strong>" + html.escape(positioning.P["tagline"]) + "</strong> " + html.escape(positioning.P["description"])
TREE = SRC + "/tree/main/"

def rel(frm, to):
    """relative URL from page dir `frm` ('' = root) to site path `to` (dir pages end with '/')."""
    frm_dir = frm.strip("/")
    r = posixpath.relpath(to.rstrip("/") or ".", frm_dir or ".")
    r = "./" if r == "." else r
    if to.endswith("/") and not r.endswith("/"):
        r += "/"
    return r

# ---- documents rendered from the repo -------------------------------------------------------
PAGES = {}   # source path under docs/ -> (site dir, title)
PAGES["ROADMAP.md"] = ("roadmap/", "Roadmap to 1.0")
PAGES["POSITIONING.md"] = ("security-first/", "Security first")
PAGES["QUBES-COMPARISON.md"] = ("compare/qubes-os/", "How Horcrux compares with Qubes OS")
PAGES["PROXMOX-COMPARISON.md"] = ("compare/proxmox/", "Horcrux compared with Proxmox VE")
for fn, title in CFG["docs"]:
    PAGES[fn] = ("docs/" + re.sub(r"[^a-z0-9]+", "-", fn[:-3].lower()).strip("-") + "/", title)

def fix_links(body, page_dir):
    # CI plumbing is noise for readers (and not served by the public mirror's UI the way docs are): drop the link, keep the text
    def unlink(m):
        url = m.group(1)
        if re.match(r"^(?:[a-z][a-z0-9+.-]*:|#|//)", url, re.I):
            return m.group(0)
        norm = posixpath.normpath(posixpath.join("docs", url.partition("#")[0]))
        return m.group(2) if norm.startswith((".forgejo/", ".github/", ".gitea/")) else m.group(0)
    body = re.sub(r'<a href="([^"]*)">(.*?)</a>', unlink, body, flags=re.S)
    def sub(m):
        attr, url = m.group(1), m.group(2)
        if re.match(r"^(?:[a-z][a-z0-9+.-]*:|#|//)", url, re.I):
            return m.group(0)
        path, _, frag = url.partition("#")
        if not path:
            return m.group(0)
        norm = posixpath.normpath(posixpath.join("docs", path))   # repo-relative path
        frag = ("#" + frag) if frag else ""
        if norm.startswith("docs/") and norm[5:] in PAGES:
            return f'{attr}="{rel(page_dir, PAGES[norm[5:]][0])}{frag}"'
        if norm.startswith("docs/images/"):
            return f'{attr}="{rel(page_dir, "docs/images/" + norm[12:])}"'
        base = TREE if os.path.isdir(os.path.join(ROOT, norm)) else BLOB
        return f'{attr}="{base}{norm}{frag}"'
    return re.sub(r'(href|src)="([^"]*)"', sub, body)

def md_to_html(text):
    md = markdown.Markdown(extensions=["tables", "fenced_code", "toc", "sane_lists"],
                           extension_configs={"toc": {"permalink": False}})
    out = md.convert(text)
    # tables sit in a scroll box so wide ones scroll sideways on phones instead of widening the page
    return out.replace("<table>", '<div class="tw"><table>').replace("</table>", "</table></div>")

def page(page_dir, title, body, active="", desc=None):
    r = lambda to: rel(page_dir, to)
    items = [("download", (r("") .rstrip("/") + "/#download") if page_dir else "#download", "Download"),
             ("security-first", r("security-first/"), "Security first"), ("docs", r("docs/"), "Docs"), ("roadmap", r("roadmap/"), "Roadmap"),
             ("updates", r("docs/update-policy/"), "Updates"),
             ("source", SRC, "Source"),
             ("donate", (r("").rstrip("/") + "/#support") if page_dir else "#support", "Donate")]
    cur = ' aria-current="page"'
    don = ' class="nav-donate"'
    nav = "".join(f'<a href="{h}"{cur if k == active else ""}{don if k == "donate" else ""}>{t}</a>' for k, h, t in items)
    d = html.escape(desc or CFG["tagline"])
    # the start page gets a descriptive title; every other page is "<page> - <product>"
    full_title = (f"{CFG['name']} - {positioning.P['ui_tagline']}" if title == CFG["name"] else f"{title} - {CFG['name']}")
    og_img = f"https://{CFG['key']}.errant.solutions/assets/mark-512.png"
    return f"""<!doctype html>
<html lang="en"><head><meta charset="utf-8">
<meta name="viewport" content="width=device-width, initial-scale=1">
<title>{html.escape(full_title)}</title>
<meta name="description" content="{d}">
<meta property="og:title" content="{html.escape(full_title)}">
<meta property="og:description" content="{d}">
<meta property="og:type" content="website">
<meta property="og:image" content="{og_img}">
<meta property="og:image:alt" content="{CFG['name']} logo">
<meta name="twitter:card" content="summary">
<meta name="color-scheme" content="light dark">
<meta name="theme-color" content="#000000" media="(prefers-color-scheme: dark)">
<meta name="theme-color" content="#ffffff" media="(prefers-color-scheme: light)">
<link rel="icon" href="{r('assets/favicon.ico')}" sizes="any">
<link rel="apple-touch-icon" href="{r('assets/apple-touch-icon.png')}">
<link rel="stylesheet" href="{r('assets/style.css')}">
</head><body class="{CFG['key']}">
<header class="top"><div class="wrap bar">
<a class="brand" href="{r('') if page_dir else './'}"><img src="{r('assets/mark.png')}" alt="" width="32" height="32"><span>{CFG['name']}</span></a>
<nav aria-label="Main">{nav}</nav></div></header>
<div class="banner"><div class="wrap">Pre-1.0 software (version {VERSION}). {CFG['banner']}</div></div>
{body}
<footer><div class="wrap foot">
<p>{CFG['name']} is a free, GPL-3.0 project by <a href="https://errant.solutions/">Errant Solutions</a>.
Source: <a href="{SRC}">GitHub</a>.</p>
{give.footer_line(CFG["key"])}
<p class="policies"><a href="{HELP}">Help center</a> &middot; <a href="{r('docs/privacy/')}">Privacy</a> &middot; <a href="{r('docs/update-policy/')}">Updates and support policy</a> &middot; <a href="{r('licenses/THIRD-PARTY-LICENSES.txt')}">Open-source licenses</a></p></div></footer>
</body></html>
"""

WRITTEN_HTML = []

def write(path, content):
    if path.endswith(".html") and path != "404.html":
        WRITTEN_HTML.append(path)
    full = os.path.join(DIST, path)
    os.makedirs(os.path.dirname(full), exist_ok=True)
    open(full, "w", encoding="utf-8").write(content)

AUDIT = json.load(open(os.path.join(ROOT, "docs", "design", "proxmox-audit-2026-12-22.json"), encoding="utf-8"))

def audit_fill(text):
    """Fill the Proxmox comparison page from the audit file (the only source of its numbers)."""
    a, s = AUDIT, AUDIT["status"]
    rows = "".join(f"| {g} | {v['total']} | {v.get('works', 0)} | {v.get('partial', 0)} | {v.get('broken', 0)} | {v.get('missing', 0)} |\n"
                   for g, v in a["groups"].items())
    table = ("## By area\n\n| Area | Functions | Works | Partial | Broken | Missing |\n|---|---|---|---|---|---|\n" + rows +
             f"| **All** | **{a['total']}** | **{s['works']}** | **{s['partial']}** | **{s['broken']}** | **{s['missing']}** |\n\n"
             "Not applicable rows are counted in the totals but not shown as a column.\n")
    vals = dict(audit_source=a["source"] + ".", audit_build=a["horcrux_build"], audit_date=a["audited"], total=a["total"],
                works=s["works"], partial=s["partial"], broken=s["broken"], missing=s["missing"], na=s["not-applicable"],
                w5=a["weight5"]["total"], w5w=a["weight5"]["works"], w4=a["weight4"]["total"], w4w=a["weight4"]["works"])
    return text.replace("<!-- AUDIT-TABLE -->", table).format(**vals)

def doc_page(src_name, active):
    text = open(os.path.join(ROOT, "docs", src_name), encoding="utf-8").read()
    if src_name == "PROXMOX-COMPARISON.md":
        text = audit_fill(text)
    d, title = PAGES[src_name]
    body = fix_links(md_to_html(text), d)
    edit = f'<p class="edit"><a href="{BLOB}docs/{src_name}">View or edit this page in the repository</a></p>'
    write(d + "index.html", page(d, title, f'<main class="wrap doc">{body}{edit}</main>', active))

def signing_fpr():
    """Fingerprint of keys/release-signing.asc (gpg --show-keys), spaced like gpg prints it; fails the build without gpg."""
    import subprocess
    out = subprocess.run(["gpg", "--batch", "--with-colons", "--show-keys", os.path.join(ROOT, "keys", "release-signing.asc")],
                         capture_output=True, text=True, check=True).stdout
    fpr = next(l.split(":")[9] for l in out.splitlines() if l.startswith("fpr:"))
    return " ".join(fpr[i:i + 4] for i in range(0, 20, 4)) + "  " + " ".join(fpr[i:i + 4] for i in range(20, 40, 4))


def security_txt(host):
    import datetime
    exp = (datetime.datetime.now(datetime.timezone.utc) + datetime.timedelta(days=330)).strftime("%Y-%m-%dT00:00:00Z")
    return (f"Contact: mailto:security@support.errant.solutions\nExpires: {exp}\nEncryption: https://{host}/signing-key.asc\n"
            f"Preferred-Languages: en\nCanonical: https://{host}/.well-known/security.txt\nPolicy: https://{host}/security/\n")


def main():
    if os.path.isdir(DIST):
        shutil.rmtree(DIST)
    os.makedirs(DIST)
    A = os.path.join(DIST, "assets"); os.makedirs(A)
    br = os.path.join(ROOT, "branding")
    k = CFG["key"]
    for src, dst in [(f"{k}-mark-64.png", "mark.png"), (f"{k}-mark-180.png", "apple-touch-icon.png"),
                     ("favicon.ico", "favicon.ico"), (f"{k}-full-half.png", "logo.png"),
                     (f"{k}-mark-512.png", "mark-512.png")]:
        shutil.copy(os.path.join(br, src), os.path.join(A, dst))
    open(os.path.join(A, "style.css"), "w", encoding="utf-8").write(
        open(os.path.join(HERE, "style.css"), encoding="utf-8").read() + open(os.path.join(HERE, "give.css"), encoding="utf-8").read())
    shutil.copytree(os.path.join(ROOT, "docs", "images"), os.path.join(DIST, "docs", "images"))
    # license inventory of the third-party crates (ci/third-party-licenses.py), linked from every footer
    os.makedirs(os.path.join(DIST, "licenses"))
    shutil.copy(os.path.join(ROOT, "THIRD-PARTY-LICENSES.txt"), os.path.join(DIST, "licenses", "THIRD-PARTY-LICENSES.txt"))

    for name in PAGES:
        if os.path.exists(os.path.join(ROOT, "docs", name)):
            doc_page(name, "roadmap" if name == "ROADMAP.md" else "security-first" if name in ("POSITIONING.md", "QUBES-COMPARISON.md") else "updates" if name == "UPDATE-POLICY.md" else "docs")
        else:
            print("missing doc", name, file=sys.stderr); sys.exit(1)

    # docs index
    rows = "".join(f'<li><a href="{rel("docs/", PAGES[fn][0])}">{html.escape(t)}</a><span>{html.escape(desc)}</span></li>'
                   for fn, t, desc in CFG["docs_index"])
    idx = (f'<main class="wrap doc"><h1>Documentation</h1><p>Rendered from the <code>docs/</code> folder of the repository, '
           f'rebuilt on every change. The folder holds more files than are listed here: '
           f'<a href="{TREE}docs/">browse them all</a>. Some of them are older notes and may be out of date; the roadmap checklist is the source of truth for status.</p>'
           f'<ul class="doclist">{rows}</ul></main>')
    write("docs/index.html", page("docs/", "Documentation", idx, "docs"))

    # landing
    sh = "".join(f'<figure><img src="{rel("", "docs/images/" + p)}" alt="{html.escape(a)}" loading="lazy"><figcaption>{html.escape(a)}</figcaption></figure>'
                 for p, a in CFG["shots"])
    DLD = rel("", "download/")
    SIGNING_FPR_SPACED = signing_fpr()
    # every name the page can link, for the download-link probe when the API refuses (site/gating.py)
    _cand = []
    for _a, _f in CFG["isos"]:
        for _i in (_f, gating.systemd_name(_f)):
            _cand += [_i, _i + ".sha256", _i + ".asc", _i[:-4] + ".cdx.json", gating.evidence_name(_i)]
    assets = gating.release_assets(CFG["repo"], candidates=_cand)
    infos = gating.image_info(CFG["repo"])
    _REL = f"https://github.com/CanuteTheGreat/{CFG['repo']}/releases/tag/daily"
    import datetime as _dt
    NOW = _dt.datetime.now(_dt.timezone.utc)
    ASOF = NOW.strftime("%Y-%m-%d %H:%M UTC")
    def cell(iso, label, listed):
        if not listed and assets is None:
            # the release could not be read at all (no API answer, no download-link answer, no last known list): never "coming soon", the page says so
            return f'<td class="v"><span class="muted">availability not checked at this build; see <a href="{_REL}">the release page</a></span></td>'
        if not listed:
            msg = "no tested build published" if label == "OpenRC" else "systemd build: coming soon"
            return f'<td class="v"><span class="muted">{msg}</span></td>'
        ev = gating.evidence_name(iso)
        evl = f' &middot; <a href="{DLD}{ev}">evidence</a>' if assets is None or ev in assets else ""
        # signature + SBOM links only once the build that carries them is published (older dailies have neither)
        sig = f' &middot; <a href="{DLD}{iso}.asc">signature</a>' if assets is not None and iso + ".asc" in assets else ""
        sb = iso[:-4] + ".cdx.json"
        sbom = f' &middot; <a href="{DLD}{sb}">SBOM</a>' if assets is not None and sb in assets else ""
        built = gating.build_note_html(infos.get(iso), NOW, f"https://github.com/CanuteTheGreat/{CFG['repo']}", ASOF)
        return (f'<td class="v"><a class="btn sm" href="{DLD}{iso}" title="{iso}">{label} ISO</a> {built}'
                f'<span class="aux"><a href="{DLD}{iso}.sha256">sha256</a>{sig}{sbom}{evl}</span>'
                f'<span class="fn">{iso}</span></td>')
    dl_rows = ""
    for a, f in CFG["isos"]:
        tw = gating.systemd_name(f)
        if f in CFG.get("openrc_only", []):
            # an edition built on OpenRC only: there is no systemd twin to wait for
            dl_rows += (f'<tr><td>{html.escape(a.replace(" \u00b7 OpenRC", ""))}</td>' + cell(f, "OpenRC", gating.openrc_listed(f, assets))
                        + '<td class="v"><span class="muted">OpenRC only</span></td></tr>')
            print(f"download {tw}: none (OpenRC-only edition)")
            continue
        shown = gating.systemd_listed(f, assets)
        dl_rows += (f'<tr><td>{html.escape(a.replace(" \u00b7 OpenRC", ""))}</td>' + cell(f, "OpenRC", gating.openrc_listed(f, assets))
                    + cell(tw, "systemd", shown) + '</tr>')
        print(f"download {tw}: {'listed' if shown else 'not checked (release unreadable)' if assets is None else 'hidden (not published)'}")
    # Horcrux Console desktop app: its own rolling release (console-daily, ci/publish-console.sh); a package is
    # listed only once it is published with its checksum and signature
    _ccand = ["SHA256SUMS-console-daily", "SHA256SUMS-console-daily.asc"] + [f"horcrux-console-daily-{p_}{x}" for p_ in
              ("windows-x64.msi", "macos.pkg", "macos.dmg", "amd64.deb", "arm64.deb", "x86_64.rpm", "aarch64.rpm", "linux-x86_64.tar.gz", "linux-aarch64.tar.gz")
              for x in ("", ".sha256", ".asc")]
    cassets = gating.release_assets(CFG["repo"], tag="console-daily", candidates=_ccand)
    def cdl(pkg, label):
        n = f"horcrux-console-daily-{pkg}"
        if cassets is None:
            return '<span class="muted">availability not checked at this build</span>'
        if not cassets or not {n, n + ".sha256", n + ".asc"} <= cassets:
            return '<span class="muted">not published yet</span>'
        return (f'<a class="btn sm" href="{DLD}{n}" title="{n}">{label}</a> <span class="aux"><a href="{DLD}{n}.sha256">sha256</a> '
                f'&middot; <a href="{DLD}{n}.asc">signature</a></span><span class="fn">{n}</span>')
    CONSOLE_PKGS = [
        ("Windows 10/11 (x64)", [("windows-x64.msi", "MSI installer")]),
        ("macOS 11+ (Apple silicon and Intel)", [("macos.pkg", "Installer (.pkg)"), ("macos.dmg", "Disk image (.dmg)")]),
        ("Debian 12+, Ubuntu 22.04+", [("amd64.deb", ".deb x86_64"), ("arm64.deb", ".deb arm64")]),
        ("Fedora 36+, RHEL 10+", [("x86_64.rpm", ".rpm x86_64"), ("aarch64.rpm", ".rpm aarch64")]),
        ("Any Linux (glibc 2.35+), portable", [("linux-x86_64.tar.gz", "tar.gz x86_64"), ("linux-aarch64.tar.gz", "tar.gz aarch64")]),
    ]
    sums = (f'; <a href="{DLD}SHA256SUMS-console-daily">SHA256SUMS-console-daily</a> (<a href="{DLD}SHA256SUMS-console-daily.asc">signature</a>) lists them all'
            if cassets and {"SHA256SUMS-console-daily", "SHA256SUMS-console-daily.asc"} <= cassets else "")
    con_rows = "".join(f'<tr><td>{html.escape(os_)}</td><td class="v">' + "<br>".join(cdl(p_, l_) for p_, l_ in pk) + "</td></tr>"
                       for os_, pk in CONSOLE_PKGS)
    for _, pk in CONSOLE_PKGS:
        for p_, _l in pk:
            print(f"console {p_}: {'listed' if cassets and 'horcrux-console-daily-' + p_ in cassets else 'not published'}")
    feats = "".join(f"<li>{html.escape(x)}</li>" for x in CFG["works"])
    gaps = "".join(f"<li>{html.escape(x)}</li>" for x in CFG["gaps"])
    land = f"""<main>
<section class="hero"><div class="wrap herogrid">
<div><h1>{CFG['name']}</h1><p class="lead">{CFG['lead']}</p>
<p class="cta"><a class="btn" href="#download">Get a daily build</a> <a class="btn ghost" href="{rel('', 'roadmap/')}">Roadmap to 1.0</a> <a class="btn ghost" href="{rel('', 'docs/')}">Docs</a></p></div>
<img class="logo" src="{rel('', 'assets/logo.png')}" alt="{CFG['name']} logo" width="{CFG['logo_w']}" height="{CFG['logo_h']}"></div></section>
{give.strip(CFG["name"], CFG["key"])}
<section class="wrap" id="security-first"><h2>Security first</h2><p>{html.escape(positioning.P["description"])}</p>{positioning.pillars_html()}<p><strong>Today</strong> is what exists and is tested. <strong>Goal</strong> is the roadmap and is not built yet. Read <a href="{rel('', 'compare/qubes-os/')}">how Horcrux compares with Qubes OS</a>, including where Qubes OS is ahead, and the <a href="{rel('', 'docs/threat-model/')}">threat model</a>, which lists the open gaps.</p></section>
<section class="wrap"><h2>What it is</h2>{CFG['what_html']}</section>
<section class="wrap"><h2>Status: pre-1.0</h2><p>{CFG['status']}</p>
<div class="two"><div><h3>What CI proves today</h3><ul>{feats}</ul></div><div><h3>What is not done</h3><ul>{gaps}</ul></div></div>
<p>The measurable exit criteria for 1.0, and how far each one is, are on the <a href="{rel('', 'roadmap/')}">roadmap checklist</a>.</p></section>
<section class="wrap" id="download"><h2>Download</h2>
<p>The images are test builds of the <code>main</code> branch. A new image is built once a week, together with the weekly release, and only when something in the image itself changed (the installer, the kernel, the boot loader, the base set); the build is published only after QEMU boot, install, reboot and web probe tests passed. Under each image: the date it was built and the commit it was built from, both read from the published image's own SBOM file, and its age. <strong>The image date is not the age of your software:</strong> when you install with a network connection, the installer updates the new system to the newest packages of the update track you choose (binary packages from our signed binhost, nothing is compiled), and the last screen says what version was installed. Without a network the install still works and keeps the image's packages, and says so. They are not releases: use test hardware or a VM. There is no stable release yet. Secure Boot works on x86_64 and on aarch64 with a one-time key enrollment (<a href="{rel('', 'docs/secure-boot/')}">how</a>). Both are tested on every image build in a virtual machine with Secure Boot firmware; neither has been tried on real hardware.</p>
<p><strong>OpenRC or systemd:</strong> the same edition built on either init system. The installed system uses the init of the image you download; the installer does not switch it. Pick systemd if you want upstream GNOME session and systemd tooling, OpenRC for the classic Gentoo init.</p>
<div class="tw"><table class="dl"><thead><tr><th>Image: desktop &middot; architecture</th><th>OpenRC</th><th>systemd</th></tr></thead><tbody>{dl_rows}</tbody></table></div>
<p>{CFG['dl_note']} Verify with <code>sha256sum -c</code>, write to a USB stick with <code>dd</code> (see the <a href="{rel('', 'docs/iso-install/')}">install guide</a>), or boot it in a VM. The test evidence (serial logs and screenshots) is attached to every build.</p>
<h3 id="verify">Verify your download</h3>
<p>Every image, its <code>.sha256</code>, its SBOM (CycloneDX JSON listing every installed Gentoo package and Rust crate) and the test evidence has a detached OpenPGP signature (<code>.asc</code>) made with the Errant Solutions release key. Get the <a href="{rel('', 'signing-key.asc')}">release signing key</a> and check its fingerprint:</p>
<pre><code>{SIGNING_FPR_SPACED}</code></pre>
<pre><code>curl -fsSLO https://{CFG['key']}.errant.solutions/signing-key.asc
gpg --import signing-key.asc
gpg --verify {CFG['key']}-server-openrc-daily-x86_64.iso.asc {CFG['key']}-server-openrc-daily-x86_64.iso
sha256sum -c {CFG['key']}-server-openrc-daily-x86_64.iso.sha256</code></pre>
<p><code>gpg</code> must say <em>Good signature from "Errant Solutions Release Signing"</em> with the fingerprint above. A bad signature means the file was changed or damaged: do not use it. How to report a security problem: <a href="{rel('', 'security/')}">security policy</a>.</p>
<h3>How the image names work</h3>
<p>Every image is named <code>&lt;product&gt;-&lt;desktop or server&gt;-&lt;init&gt;-&lt;channel&gt;-&lt;arch&gt;.iso</code>, for example <code>{CFG['key']}-server-openrc-daily-x86_64.iso</code>.
<strong>Desktop or server</strong> is the graphical environment the image installs: <code>server</code> means no desktop. An image with a desktop gets its environment in the name, for example <code>gnome-light</code> (GNOME on Wayland, small app set), <code>xfce</code> or <code>kde</code> (KDE Plasma with SDDM).
<strong>Init</strong> is the init system: <code>openrc</code> or <code>systemd</code>. Both are offered for each edition and architecture except the XFCE edition, which is OpenRC only; a systemd image appears in the table above once its build has passed the same QEMU tests (until then the table says so).
<strong>Channel</strong> is <code>daily</code> (the rolling test build) or a release tag. <strong>Arch</strong> is <code>x86_64</code> or <code>aarch64</code>.
Older download names (for example <code>{CFG['key']}-daily-x86_64.iso</code>) still work: they redirect (HTTP 301) to the new name.</p></section>
<section class="wrap" id="console"><h2>Horcrux Console desktop app</h2>
<p>Open the consoles of your VMs in a native window: low latency, raw mouse capture, gamepads, high refresh. In the web UI, a VM's console page has <em>Open in the desktop app</em>; the app asks for your password (nothing secret is in the link). On phones and tablets the console works in the browser (touch, keyboard bar, zoom, gamepad); native Android and iOS apps are in testing.</p>
<div class="tw"><table class="dl"><thead><tr><th>System</th><th>Download (daily build of <code>main</code>)</th></tr></thead><tbody>{con_rows}</tbody></table></div>
<p><strong>Install:</strong> Windows: run the MSI (Start menu entry and link handler; uninstall in Settings &gt; Apps). Windows SmartScreen may warn that the publisher is unknown (the installer is not Authenticode-signed): check the OpenPGP signature, then <em>More info &gt; Run anyway</em>.
macOS: open the .pkg, or drag the app from the .dmg to Applications. The app is not notarized by Apple yet, so the first start is blocked: open <em>System Settings &gt; Privacy &amp; Security</em> and click <em>Open Anyway</em> once.
Debian/Ubuntu: <code>sudo apt install ./horcrux-console-daily-amd64.deb</code>. Fedora: <code>sudo dnf install ./horcrux-console-daily-x86_64.rpm</code> (H.264 is decoded with Cisco's OpenH264 or RPM Fusion's FFmpeg).
Gentoo and Horcrux: <code>emerge app-emulation/horcrux-console-bin</code> from the Horcrux overlay. Other Linux: unpack the tarball and run <code>./install.sh</code> (your home directory, no root) or <code>./bin/horcrux-console</code> in place.
Check that the video decoder works with <code>horcrux-console --self-test</code>.</p>
<p>Every package has a <code>.sha256</code> and an OpenPGP signature (<code>.asc</code>) by the release key (see <a href="#verify">Verify your download</a>){sums}. Each build is installed and started on clean systems before it is published (Debian 12/13, Ubuntu 22.04/24.04, Fedora 42/43, Windows Server 2022 and a fresh Windows 11 VM connected to a real node, a fresh macOS VM).</p></section>
<section class="wrap"><h2>The installer</h2><p>The default boot entry starts a graphical installer; a text wizard (VGA screen or serial console) and an unattended install from an answer file run the same steps. All three are tested in QEMU on every daily build. These are real captures of the text wizard from the CI test.</p><div class="shots">{sh}</div></section>
{give.section(CFG["name"], CFG["key"], SRC)}
<section class="wrap" id="plans"><h2>Paid support: with 1.0</h2>
<p>Paid support plans for {CFG['name']} come with the stable 1.0 release, not before. There is nothing to buy for support today: {CFG['name']} is pre-1.0 (daily test builds), free and fully functional, the same for everyone.</p>
<p>Until then, help is by the public ways that exist: the <a href="{SUPPORT}#plans">support page</a> (email, tickets, help articles) and the <a href="{SRC}/issues">issue tracker</a>. There is no waitlist and no form.</p>
<p>A paid stable update channel is planned after 1.0. Nothing is for sale today, and the free channel stays complete.</p></section>
</main>"""
    write("index.html", page("", CFG["name"], land, "", CFG["tagline"]))
    nf = page("", "Not found", '<main class="wrap doc"><h1>Page not found</h1><p><a href="/">Back to the start page</a>.</p></main>')
    # a 404 can be served from any depth, so its asset links are host-root paths
    nf = re.sub(r'(href|src)="(assets/[^"]*)"', r'\1="/\2"', nf)
    write("404.html", nf)
    write("security/index.html", page("security/", "Security", '<main class="wrap doc">' + md_to_html(open(os.path.join(ROOT, "SECURITY.md"), encoding="utf-8").read()) + '</main>', ""))
    host = f"{CFG['key']}.errant.solutions"
    urls = sorted({"/" + (pp[:-len("index.html")] if pp.endswith("index.html") else pp) for pp in WRITTEN_HTML})
    write("sitemap.xml", '<?xml version="1.0" encoding="UTF-8"?>\n<urlset xmlns="http://www.sitemaps.org/schemas/sitemap/0.9">\n'
          + "".join(f"  <url><loc>https://{host}{u}</loc></url>\n" for u in urls) + "</urlset>\n")
    # release signing key + RFC 9116 security.txt (contact = the Errant Solutions security address, same as errant.solutions)
    shutil.copy(os.path.join(ROOT, "keys", "release-signing.asc"), os.path.join(DIST, "signing-key.asc"))
    write(".well-known/security.txt", security_txt(host))
    write("robots.txt", f"User-agent: *\nAllow: /\n\nSitemap: https://{host}/sitemap.xml\n")
    # IndexNow (Bing, Yandex, Seznam, Naver) proof-of-ownership key file; .forgejo/scripts/indexnow.sh submits after each deploy
    write("5bd2340b776c5d0b43933a1f02f4281e.txt", "5bd2340b776c5d0b43933a1f02f4281e")
    # the list of release assets this build used, published with the site: the next build keeps it when GitHub cannot be read (site/gating.py)
    write(gating.SNAPSHOT_FILE, gating.snapshot_text(CFG["repo"]))
    print("asset list source:", gating.SOURCE or "none")
    print("built", DIST)

main()
