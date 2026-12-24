"""Update track and update policy chosen at install time (profile-driven; products without `update_policy_file` never show it).

Same two settings, names, order and wording as the installed system's Updates page and CLI (SPEC update-policy):
  Track:   stable (releases) | testing (release candidates) | daily (main)       default stable
  Updates: none | in-series | all                                               default in-series
Profile key:
  update_policy_file = "/etc/<product>/autoupdate.conf.d/10-installer.conf"   KEY=value lines the installed system imports into its
                                                                              database on first read (a hand-set value is never lost)
Answer file: [update] track = "stable", updates = "in-series"
A track that has no build yet (Stable before the first release) is followed as the nearest one that has, and the installed system says so.
"""

TRACKS = [("stable", "Stable - releases"),
          ("testing", "Testing - release candidates"),
          ("daily", "Daily - main")]
UPDATES = [("in-series", "In-series - only updates inside the installed series; a newer series is shown, never installed"),
           ("all", "All - also moves to a new series"),
           ("none", "None - nothing is installed or checked automatically; security fixes will not arrive")]
DEFAULT_TRACK = "stable"
DEFAULT_UPDATES = "in-series"


def enabled(profile):
    return bool(profile.get("update_policy_file"))


def from_answers(c, a, profile):
    u = a.get("update", {}) or {}
    c["update_track"] = str(u.get("track", "") or DEFAULT_TRACK).lower() if enabled(profile) else str(u.get("track", "") or "").lower()
    c["updates_policy"] = str(u.get("updates", "") or DEFAULT_UPDATES).lower() if enabled(profile) else str(u.get("updates", "") or "").lower()


def defaults(c, profile):
    c["update_track"] = DEFAULT_TRACK if enabled(profile) else ""
    c["updates_policy"] = DEFAULT_UPDATES if enabled(profile) else ""


def problems(profile, c):
    out = []
    if not enabled(profile):
        if c.get("update_track") or c.get("updates_policy"):
            out.append("this product has no update track / policy choice")
        return out
    if c.get("update_track") not in [t for t, _ in TRACKS]:
        out.append(f"update track {c.get('update_track')!r}: one of {', '.join(t for t, _ in TRACKS)}")
    if c.get("updates_policy") not in [u for u, _ in UPDATES]:
        out.append(f"updates {c.get('updates_policy')!r}: one of none, in-series, all")
    return out


def render(c):
    return ("# Written by the installer: the update setting this machine starts with. The installed system imports it into its database on\n"
            "# first use; change it afterwards on the Updates page or with `horcrux updates set` (not here).\n"
            f"TRACK={c['update_track']}\nUPDATES={c['updates_policy']}\n")


def summary(c):
    return f"{c.get('update_track') or DEFAULT_TRACK}, updates {c.get('updates_policy') or DEFAULT_UPDATES}"
