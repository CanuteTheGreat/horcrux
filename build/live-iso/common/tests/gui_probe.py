"""Headless GTK probe of the graphical installer (run by test_gui_layout.py under Xvfb; also usable by hand).

    xvfb-run -a -s "-screen 0 1368x912x24" python3 gui_probe.py OUTDIR WxH [SCALE] [edition]

Starts the real gui.Win in dry-run mode at the given monitor size, walks every page and writes OUTDIR/probe.json with, per page:
the window size against the screen, whether the pinned footer buttons are fully inside the window, every focusable/clickable control
that lies outside the visible window or is smaller than a touch target, and all label text (for the 'coming soon' check).
OUTDIR/NN-<page>.png are screenshots rendered by GTK itself (no screen capture). Never touches a disk or the real display.
"""
import json
import os
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
COMMON = os.path.join(HERE, "..")
sys.path.insert(0, os.path.join(COMMON, "overlay", "usr", "lib", "live-installer"))

out, size = sys.argv[1], sys.argv[2]
scale = sys.argv[3] if len(sys.argv) > 3 and sys.argv[3] != "auto" else ""
edition = sys.argv[4] if len(sys.argv) > 4 else "xfce"
live_tz = sys.argv[5] if len(sys.argv) > 5 else ""     # the live system's own zone (empty = UTC, i.e. not detectable)
W, H = (int(x) for x in size.split("x"))
os.makedirs(out, exist_ok=True)
os.environ["GDK_BACKEND"] = "x11"
os.environ["LIVEINST_SIZE"] = size
if scale:
    os.environ["LIVEINST_SCALE"] = scale
os.environ.setdefault("LIVEINST_GEOIP", "0")
os.environ.setdefault("GSK_RENDERER", "cairo")

# the ISO edition under test: a fake image root (desktop marker + os-release) so the probe is the same on any host
import tempfile  # noqa: E402
root = tempfile.mkdtemp(prefix="iso-root-")
os.makedirs(os.path.join(root, "usr/lib"))
if live_tz:
    os.makedirs(os.path.join(root, "etc"))
    open(os.path.join(root, "etc/timezone"), "w").write(live_tz + "\n")
open(os.path.join(root, "usr/lib/os-release"), "w").write(f'VARIANT_ID="{edition}"\n')
if edition != "server":
    os.makedirs(os.path.join(root, "usr/share/horcrux/desktop"))
    open(os.path.join(root, "usr/share/horcrux/desktop/installed"), "w").write("")
os.environ["LIVEINST_ISO_ROOT"] = root

import gi  # noqa: E402
gi.require_version("Gtk", "4.0")
gi.require_version("Gdk", "4.0")
gi.require_version("Gsk", "4.0")
from gi.repository import Gdk, Gio, GLib, Gtk  # noqa: E402

from liveinst import gui, system as S  # noqa: E402

prof_path = os.path.join(COMMON, "..", "project", "overlay", "etc", "live-installer", "profile.toml")
profile = S.load_profile(prof_path)
mark = os.path.join(COMMON, "..", "..", "..", "branding")
profile["logo_mark"] = next((os.path.join(mark, f) for f in sorted(os.listdir(mark)) if f.endswith(".png")), "") if os.path.isdir(mark) else ""

report = {"live_tz": live_tz, "size": [W, H], "scale": scale or "auto", "edition": edition, "pages": []}


def walk(w, fn):
    fn(w)
    c = w.get_first_child()
    while c is not None:
        walk(c, fn)
        c = c.get_next_sibling()


def bounds(w, root):
    ok, b = w.compute_bounds(root)
    return (b.get_x(), b.get_y(), b.get_width(), b.get_height()) if ok else None


SETTLE_FRAMES = 8      # consecutive frames with identical geometry = GTK has finished its layout
PROGRESS = {"n": 0}


def geometry(win):
    """window size + the box of every mapped control: what inspect() measures"""
    sig = [win.get_width(), win.get_height()]

    def v(w):
        if w.get_mapped() and isinstance(w, (Gtk.Label, Gtk.Button, Gtk.CheckButton, Gtk.Entry, Gtk.PasswordEntry, Gtk.SearchEntry,
                                             Gtk.Expander, Gtk.ListBoxRow, Gtk.ScrolledWindow)):
            bb = bounds(w, win)
            sig.append((type(w).__name__, tuple(round(x, 1) for x in bb) if bb else None))
    walk(win, v)
    return sig


def settle(win, cb, frames=None):
    """call cb once the geometry has not changed for SETTLE_FRAMES frames of the window's own frame clock.

    The old probe measured after a fixed 350/600/900 ms. On a loaded runner GTK had not finished the CSS + size allocation by then, so
    Shell/Reboot (min-height 52 px in the CSS) were measured as 50x14 px (horcrux ci.yml run 62614). Frames are counted, not seconds, so
    the wait scales with the load and needs no time limit; a layout that never settles is stopped by the no-progress watchdog below."""
    st = {"sig": None, "same": 0}

    def tick(widget, clock):
        sig = geometry(win)
        st["same"] = st["same"] + 1 if sig == st["sig"] else 0
        st["sig"] = sig
        if st["same"] < (frames or SETTLE_FRAMES):
            return GLib.SOURCE_CONTINUE
        PROGRESS["n"] += 1
        GLib.idle_add(cb)
        return GLib.SOURCE_REMOVE
    win.add_tick_callback(tick)


def measure(win, fn, cb, tries=0, prev=None, frames=None):
    """settle, run fn() (inspect/scenario) and hand its report to cb.

    A report with controls that are too small, outside the screen or a page that needs a scroll bar is NOT taken at face value the first time:
    GTK can hold an identical geometry for a number of frames while the theme/CSS or an animation is still arriving on a slow host
    (horcrux ci.yml run 65404: 'Back' measured 50x14 px on a loaded runner, 62614 the same for Shell/Reboot; nothing in the train touched the
    installer). The page is settled again with twice as many identical frames and measured again. Only a result that is BAD AND IDENTICAL
    (same geometry, same list of problems) in two settled measurements in a row is reported, so a button that really is too small still fails,
    after one more look. Frames, not seconds: no time limit, a layout that never settles is stopped by the no-progress watchdog."""
    frames = frames or SETTLE_FRAMES

    def after():
        r = fn()
        bad = (r.get("small") or []) + (r.get("problems") or []) + ([r["wide"]] if r.get("needs_hscroll") else [])
        sig = geometry(win)
        if bad and tries < 5 and (prev is None or prev != (sig, bad)):
            r.setdefault("remeasured", 0)
            print(f"measure: {r.get('id')} looks wrong ({len(bad)} finding(s), try {tries + 1}), settling again with {frames * 2} frames: {bad[:2]}", file=sys.stderr, flush=True)
            return measure(win, fn, cb, tries + 1, (sig, bad), frames * 2)
        r["remeasured"] = tries
        return cb(r)
    settle(win, after, frames)


def pixel(tex, x, y):
    d = Gdk.TextureDownloader.new(tex)
    d.set_format(Gdk.MemoryFormat.R8G8B8A8)
    data, stride = d.download_bytes()
    raw = data.get_data()
    x, y = max(0, min(int(x), tex.get_width() - 1)), max(0, min(int(y), tex.get_height() - 1))
    o = y * stride + x * 4
    return [raw[o], raw[o + 1], raw[o + 2]]


LAST = {}


def shot(win, path):
    p = Gtk.WidgetPaintable.new(win)
    sn = Gtk.Snapshot()
    p.snapshot(sn, win.get_width(), win.get_height())
    node = sn.to_node()
    if node is None:
        return False
    tex = win.get_native().get_renderer().render_texture(node, None)
    tex.save_to_png(path)
    LAST["tex"] = tex
    return True


def clipped_by_scroll(w, win):
    """True when w sits inside a ScrolledWindow and is only reachable by scrolling (allowed), False when it is simply cut off"""
    p = w.get_parent()
    while p is not None:
        if isinstance(p, Gtk.ScrolledWindow):
            return True
        p = p.get_parent()
    return False


def inspect(win, idx):
    pg = win.pages[idx]
    r = {"id": pg.id, "win": [win.get_width(), win.get_height()], "texts": [], "problems": [], "small": []}
    r["fits_screen"] = win.get_width() <= W and win.get_height() <= H
    mw = win.measure(Gtk.Orientation.HORIZONTAL, -1)[0]
    mh = win.measure(Gtk.Orientation.VERTICAL, -1)[0]
    r["min_size"] = [mw, mh]
    vw = win.body_sc.get_width()
    r["page_min_w"] = pg.widget.measure(Gtk.Orientation.HORIZONTAL, -1)[0]
    r["viewport_w"] = vw
    r["needs_hscroll"] = r["page_min_w"] > vw + 1
    r["wide"] = []
    if r["needs_hscroll"]:
        def wd(w):
            m = w.measure(Gtk.Orientation.HORIZONTAL, -1)[0]
            if m > vw and w.get_mapped():
                r["wide"].append(f"{type(w).__name__}({','.join(w.get_css_classes())}) {m}")
        walk(pg.widget, wd)
        r["wide"] = r["wide"][-6:]
    for name in ("next_btn", "back_btn", "abort_btn", "reboot_btn", "shell_btn"):
        b = getattr(win, name)
        if b.get_visible():
            bb = bounds(b, win)
            r[name] = list(bb) if bb else None
            r[name + "_inside"] = bool(bb and bb[0] >= -0.5 and bb[1] >= -0.5 and bb[0] + bb[2] <= W + 0.5 and bb[1] + bb[3] <= H + 0.5
                                       and b.get_mapped())
    seen = []

    def visit(w):
        if isinstance(w, (Gtk.Label,)) and w.get_mapped():
            t = w.get_text()
            if t:
                r["texts"].append(t)
        if isinstance(w, (Gtk.Button, Gtk.CheckButton, Gtk.Entry, Gtk.PasswordEntry, Gtk.SearchEntry, Gtk.Expander, Gtk.ListBoxRow)) and w.get_mapped():
            bb = bounds(w, win)
            if not bb:
                return
            label = w.get_label() if hasattr(w, "get_label") and w.get_label() else type(w).__name__
            outside = bb[0] < -0.5 or bb[1] < -0.5 or bb[0] + bb[2] > W + 0.5 or bb[1] + bb[3] > H + 0.5
            if outside and not clipped_by_scroll(w, win):
                r["problems"].append(f"control '{label}' lies outside the {W}x{H} screen at {[round(v) for v in bb]}")
            need = max(36, 42 * win.scale)             # touch target: ~7 mm on a 150 dpi tablet panel
            if bb[3] < need - 1 or bb[2] < need - 1:
                r["small"].append(f"'{label}' is {round(bb[2])}x{round(bb[3])} px (< {round(need)})")
    walk(win, visit)
    r["shot"] = f"{idx + 1:02d}-{pg.id}.png"
    shot(win, os.path.join(out, r["shot"]))
    nb = r.get("next_btn")
    if nb and LAST.get("tex") is not None and win.next_btn.get_visible():
        # the RENDERED pixels: a coloured Next button must really be drawn inside the screenshot (corner of the button, away from its text)
        r["next_pixel"] = pixel(LAST["tex"], nb[0] + 8, nb[1] + 8)
    return r


def scenario(win, name):
    """first screen under a special condition: record fit + Next visibility + screenshot"""
    r = inspect(win, 0)
    r["scenario"] = name
    r["shot"] = f"s-{name}.png"
    shot(win, os.path.join(out, r["shot"]))
    # a modal card (picker) must lie fully inside the window
    cards = []
    walk(win, lambda w: cards.append(w) if "modal" in w.get_css_classes() else None)
    for c in cards:
        bb = bounds(c, win)
        if bb and (bb[0] < -0.5 or bb[1] < -0.5 or bb[0] + bb[2] > W + 0.5 or bb[1] + bb[3] > H + 0.5):
            r["problems"].append(f"modal card lies outside the screen at {[round(v) for v in bb]}")
    return r


def run_all(app):
    win = app.win
    if os.environ.get("PROBE_FORCE_SMALL"):
        # negative control (test_a_really_small_button_still_fails): every button really is tiny, the probe must still say so after its second look
        tiny = Gtk.CssProvider()
        tiny.load_from_string("button { min-height: 10px; min-width: 10px; padding: 0; }")
        Gtk.StyleContext.add_provider_for_display(Gdk.Display.get_default(), tiny, Gtk.STYLE_PROVIDER_PRIORITY_USER)
    n = len(win.pages)
    report["scenarios"] = []
    steps = []
    for i in range(n):
        steps.append(("show", i))
    steps += [("osk",), ("picker",), ("picker-close",), ("large",), ("hc",)]
    state = {"k": 0}

    def step():
        k = state["k"]
        if k >= len(steps):
            json.dump(report, open(os.path.join(out, "probe.json"), "w"), indent=1)
            app.quit()
            return False
        st = steps[k]
        state["k"] += 1
        try:
            if st[0] == "show":
                win.show_page(st[1])
                measure(win, lambda i=st[1]: inspect(win, i), lambda r: (report["pages"].append(r), GLib.idle_add(step), False)[2])
                return False
            if st[0] == "osk":
                win.show_page(0)
                win.kb_btn.set_active(True)
                nm = "osk"
            elif st[0] == "picker":
                f = next(f for f in win.pages[0].fields if f.key == "timezone")
                win.picker("Time zone", f.options, f.value, lambda v: None)
                nm = "picker"
            elif st[0] == "picker-close":
                from gi.repository import Gdk as _G  # noqa
                grp = [w for w in [win.root.get_last_child()] if w is not None]
                win.root.remove_overlay(win.root.get_last_child()) if win.root.get_last_child() is not win.root.get_first_child() else None
                win.kb_btn.set_active(False)
                state["k"] += 0
                return True
            elif st[0] == "large":
                win.show_page(0)
                win.set_a11y(large=True)
                nm = "large"
            else:
                win.set_a11y(large=False)
                win.set_a11y(hc=True)
                nm = "hc"
        except Exception as e:  # noqa
            import traceback
            traceback.print_exc()
            report.setdefault("errors", []).append(repr(e))
            return True
        measure(win, lambda nm=nm: scenario(win, nm), lambda r: (report["scenarios"].append(r), GLib.idle_add(step), False)[2])
        return False

    settle(win, lambda: (GLib.idle_add(step), False)[1])


app = gui.App(profile, True)
app.set_flags(app.get_flags() | Gio.ApplicationFlags.NON_UNIQUE)      # several probes at once must not hand over to one another
app.connect_after("activate", lambda a: run_all(a))


def _stall_guard(last=[-1]):
    # no fixed run time: only "nothing settled for a whole minute" (a layout that never stops changing, a hung GTK) ends the probe
    if PROGRESS["n"] == last[0]:
        print("probe stalled: no page settled for 60 s", file=sys.stderr)
        os._exit(3)
    last[0] = PROGRESS["n"]
    return True


GLib.timeout_add_seconds(60, _stall_guard)
app.run([])
