"""The text-installer screens the qemu walk-through (qemu-test.py screens()) drives, as data.

tests/test_tui_walk_matches_installer.py (cheap ISO guard) compares this with the installer's own source (liveinst/stages.py) for the
Horcrux profile, so a new screen or a new field on a screen is caught when it lands, not by a 4 hour nightly
("tui-screen-09-hardening NOT reached" after Track/Updates were added to Services, nightly 61898).
"""
# stage ids of the screens the walk goes through, in order (the others of stages.STAGES are not part of the server text flow)
WALKED = ["keymap", "hostname", "disk", "rootpass", "netconfig", "services", "hardening", "role", "kernel", "use_flags"]
# TABs from the first field to the buttons on the forms the walk only tabs through with the defaults kept:
# one per field that can take focus (not info/label lines, not the 'Advanced options' rows) + one for the 'Show advanced options' toggle
def walked_for(profile):
    """the stage ids the walk goes through for this product profile, in order. The optional screens are the ones qemu-test.py screens() asks the SAME
    profile keys for (net_bonds_vlans, occlumency_role) or the product name (Horcrux' kernel line page): keep the two in step, the unit test
    compares this list with the installer's own stage list for BOTH products (2026-12-27: only Horcrux was compared; Patronus' bonds page was
    left out by a harness that could not read the profile and the guided arm64 install never got confirmed)."""
    ids = ["keymap", "hostname", "disk", "rootpass", "netconfig"]
    if profile.get("net_bonds_vlans"):
        ids.append("netadv")
    ids += ["services", "hardening"]
    if profile.get("occlumency_role"):
        ids.append("role")
    if profile.get("name") == "horcrux":
        ids.append("kernel")
    return ids + ["use_flags"]


TABS = {"services": 3, "hardening": 3, "role": 2, "kernel": 1}


def tabs(sid, profile):
    """TABs the walk presses on form `sid` for this product profile: the optional-services list, plus the update channel / Track / Updates
    choices only where the profile turns them on (Patronus has none of them, Horcrux has Track + Updates)"""
    if sid == "services":
        return 1 + (1 if profile.get("update_channels") and profile.get("update_channel_file") else 0) + (2 if profile.get("update_policy_file") else 0)
    return TABS[sid]


def focus_stops(fields):
    """what the installer will actually offer on a form, from its Field list (same rule as TABS above)"""
    plain = [f for f in fields if not f.advanced and f.kind not in ("info", "label")]
    return len(plain) + (1 if any(f.advanced and f.kind not in ("info", "label") for f in fields) else 0)
