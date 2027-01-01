"""Update track and update policy chosen at install time (profile-driven; products without `update_policy_file` never show it).

Same two settings, names, order and wording as the installed system's Updates page and CLI (SPEC update-policy):
  Track:   stable (releases) | testing (release candidates) | daily (main)       default stable
  Updates: none | in-series | all                                               default in-series
Profile key:
  update_policy_file = "/etc/<product>/autoupdate.conf.d/10-installer.conf"   KEY=value lines the installed system imports into its
                                                                              database on first read (a hand-set value is never lost)
Answer file: [update] track = "stable", updates = "in-series"
Profile key `update_default_track = true` (Patronus): a first choice "default" is offered and preselected. The installed system then keeps
the settings as the installer's default (ORIGIN=default), and an install from a DAILY image follows Daily until a Stable release newer than
its own build exists (it says so on its Updates page); a person's explicit pick is written ORIGIN=user and never changed.
A track that has no build yet (Stable before the first release) is followed as the nearest one that has, and the installed system says so.
"""

TRACKS = [("stable", "Stable - releases"),
          ("testing", "Testing - release candidates"),
          ("daily", "Daily - main")]
UPDATES = [("in-series", "In-series - only updates inside the installed series; a newer series is shown, never installed"),
           ("all", "All - also moves to a new series"),
           ("none", "None - nothing is installed or checked automatically; security fixes will not arrive")]
DEFAULT_TRACK = "stable"
DEFAULT_CHOICE = "default"
DEFAULT_UPDATES = "in-series"


def enabled(profile):
    return bool(profile.get("update_policy_file"))


def has_default(profile):
    return enabled(profile) and bool(profile.get("update_default_track"))


def is_daily_version(ver):
    """a daily image carries `<release>_p<stamp>` (Portage's patch suffix; image builds 8 digits, published updates 12)"""
    return "_p" in (ver or "")


def tracks(profile, image_version=""):
    """the choices shown: the product's default first (when it has one), with the words for THIS image, then the three tracks"""
    if not has_default(profile):
        return list(TRACKS)
    words = "Default - Stable releases"
    if is_daily_version(image_version):
        words += f"; this image is a daily build ({image_version}), so it follows Daily until a Stable release newer than it exists"
    else:
        words += "; follows Daily only while Stable has no release"
    return [(DEFAULT_CHOICE, words)] + list(TRACKS)


def default_track(profile):
    return DEFAULT_CHOICE if has_default(profile) else DEFAULT_TRACK


def resolve_track(track, image_version=""):
    """the track to use while installing (package update): `default` is Daily on a daily image, else Stable"""
    if track == DEFAULT_CHOICE:
        return "daily" if is_daily_version(image_version) else "stable"
    return track


def from_answers(c, a, profile):
    u = a.get("update", {}) or {}
    c["update_track"] = str(u.get("track", "") or default_track(profile)).lower() if enabled(profile) else str(u.get("track", "") or "").lower()
    c["updates_policy"] = str(u.get("updates", "") or DEFAULT_UPDATES).lower() if enabled(profile) else str(u.get("updates", "") or "").lower()


def defaults(c, profile):
    c["update_track"] = default_track(profile) if enabled(profile) else ""
    c["updates_policy"] = DEFAULT_UPDATES if enabled(profile) else ""


def problems(profile, c):
    out = []
    if not enabled(profile):
        if c.get("update_track") or c.get("updates_policy"):
            out.append("this product has no update track / policy choice")
        return out
    allowed = [t for t, _ in tracks(profile)]
    if c.get("update_track") not in allowed:
        out.append(f"update track {c.get('update_track')!r}: one of {', '.join(allowed)}")
    if c.get("updates_policy") not in [u for u, _ in UPDATES]:
        out.append(f"updates {c.get('updates_policy')!r}: one of none, in-series, all")
    return out


def render(c, profile=None):
    track, origin = c["update_track"], ""
    if track == DEFAULT_CHOICE:
        # the default: the installed system decides daily or stable by its own build (see the module text); the stored track is stable.
        # Only the untouched default (Default track AND In-series) is "nobody chose"; a changed policy is a person's choice
        track = "stable"
        origin = "ORIGIN=default\n" if c.get("updates_policy") == DEFAULT_UPDATES else "ORIGIN=user\n"
    elif profile is not None and has_default(profile):
        origin = "ORIGIN=user\n"
    return ("# Written by the installer: the update setting this machine starts with. The installed system imports it into its database on\n"
            "# first use; change it afterwards on the Updates page or with `horcrux updates set` (not here).\n"
            f"TRACK={track}\nUPDATES={c['updates_policy']}\n{origin}")


def summary(c):
    return f"{c.get('update_track') or DEFAULT_TRACK}, updates {c.get('updates_policy') or DEFAULT_UPDATES}"
