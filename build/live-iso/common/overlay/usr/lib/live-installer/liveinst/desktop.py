"""Desktop profile (GNOME on Wayland + GDM, KDE Plasma + SDDM, or XFCE + LightDM) for the installer.

The desktop packages are part of the Desktop image variant (build.sh VARIANT=desktop); the installer only
creates the user and wires the services from /usr/share/horcrux/desktop/services.list, so installing needs no
network. Lines of services.list:  <service> <runlevel>   (# comments).
"""
import os
import re

from . import autologin

DIR = "/usr/share/horcrux/desktop"
MARKER = DIR + "/installed"
SERVICES = DIR + "/services.list"
GROUPS = ["wheel", "horcrux-admin", "portage", "audio", "video", "usb", "plugdev", "input", "render", "cdrom", "lp", "lpadmin",
          "libvirt", "kvm", "users", "pipewire"]
# groups every administrator account gets on a Gentoo-based install, whatever the edition, init system or installer path
# (Portage tools such as equery and eix are run by the admin without sudo); created (-r) when the image lacks one, so the
# filter on existing groups in create_user can never drop them
ADMIN_GROUPS = ("wheel", "portage")


def ensure_admin_groups(inst):
    """create the admin groups missing in the target (acct-group/portage normally provides portage)"""
    for g in ADMIN_GROUPS:
        inst.run(["groupadd", "-f"] + (["-r"] if g != "wheel" else []) + [g], chroot=True, check=False)


def admin_group(p):
    """the system group whose members are the web UI administrators (profile key web_admin_group: the product's own)"""
    return (p or {}).get("web_admin_group", "horcrux-admin")


EXTRA_GROUPS = DIR + "/extra-groups.list"


def extra_groups(root, name):
    """machine-specific groups a package ships in EXTRA_GROUPS ('user <name>' header, then one group per line); only for that user.
    Absent in every public image."""
    try:
        lines = [l.strip() for l in open(os.path.join(root, EXTRA_GROUPS.lstrip("/")))]
    except OSError:
        return []
    lines = [l for l in lines if l and not l.startswith("#")]
    if not lines or lines[0] != "user " + name:
        return []
    return [l for l in lines[1:] if re.fullmatch(r"[a-z_][a-z0-9_-]*", l)]


# services of the server image that a desktop replaces (NetworkManager owns the network, see services.list)
REPLACED = ["dhcpcd", "iwd"]


def display_manager(root="/"):
    """the image's display manager (package data /usr/share/horcrux/desktop/display-manager: lightdm on the XFCE edition, sddm on the KDE one); gdm when the image names none (GNOME)"""
    try:
        dm = open(os.path.join(root, DIR.lstrip("/"), "display-manager")).read().strip()
    except OSError:
        dm = ""
    return dm if re.fullmatch(r"[a-z][a-z0-9_-]*", dm or "") else "gdm"


def available(root="/"):
    return os.path.exists(os.path.join(root, MARKER.lstrip("/")))


def user_problem(name):
    if not re.fullmatch(r"[a-z_][a-z0-9_-]{0,30}", name or ""):
        return "User name: lower-case letters, digits, '-' and '_' (max 31)."
    if name in ("root", "admin", "daemon", "bin", "nobody"):
        return "That user name is reserved."
    return None


def parse_services(text):
    out = []
    for line in text.splitlines():
        line = line.split("#")[0].strip()
        if line:
            parts = line.split()
            out.append((parts[0], parts[1] if len(parts) > 1 else "default"))
    return out


def create_user(inst):
    """the login account: sudo (wheel) and Horcrux web admin (horcrux-admin) - the web UI signs in system users"""
    from .system import InstallError
    c, T = inst.c, inst.target
    name = c.get("user_name", "")
    prob = user_problem(name)
    if prob:
        raise InstallError("a user account is needed: " + prob)
    if not (c.get("user_hash") or c.get("user_password")):
        raise InstallError("no password for " + name)
    prof = getattr(inst, "p", {})
    pam = prof.get("web_auth") == "pam"
    ag = admin_group(prof)
    ensure_admin_groups(inst)
    if pam:
        inst.run(["groupadd", "-f", "-r", ag], chroot=True, check=False)
    have = set(l.split(":")[0] for l in open(f"{T}/etc/group")) | set(ADMIN_GROUPS)    # ensure_admin_groups created them
    wanted = [ag if g == "horcrux-admin" else g for g in GROUPS + extra_groups(T, name)]
    groups = ",".join(g for g in dict.fromkeys(wanted) if g in have)
    # the home dataset is mounted above the root BE by zfsroot.mount()/mount_rest() (they fail the install
    # otherwise): a home created in the BE's own /home would be hidden by the empty home dataset at boot
    inst.run(["useradd", "-m", "-G", groups, "-s", "/bin/bash", "-c", c.get("user_fullname", name), name], chroot=True)
    if c.get("user_hash"):
        inst.run(["chpasswd", "-e"], chroot=True, input_=f"{name}:{c['user_hash']}\n")
    else:
        inst.run(["chpasswd"], chroot=True, input_=f"{name}:{c['user_password']}\n")


def apply(inst):
    from .system import InstallError
    c, T = inst.c, inst.target
    if not available(T):
        raise InstallError("this image has no desktop environment: use the Horcrux Desktop image")
    name = c.get("user_name", "")
    prob = user_problem(name)
    if prob:
        raise InstallError("desktop profile needs a user account: " + prob)
    if not (c.get("user_hash") or c.get("user_password")):
        raise InstallError("desktop profile needs a password for " + name)
    create_user(inst)
    from . import initsys
    for s in REPLACED:
        initsys.disable(inst, s, "default")
    if os.path.exists(T + SERVICES):
        for svc, lvl in parse_services(open(T + SERVICES).read()):
            if initsys.installed(inst, svc):
                initsys.enable(inst, svc, lvl)
            else:
                inst.log(f"desktop: service {svc} not in the image, skipped")
    # OpenRC's display-manager service reads this (xdm is only a compat alias); gdm is the GNOME display manager, lightdm the XFCE one, sddm the KDE one
    dm = display_manager(T)
    inst.write("/etc/conf.d/display-manager", f'DISPLAYMANAGER="{dm}"\n')
    inst.write("/etc/conf.d/xdm", f'DISPLAYMANAGER="{dm}"\n')
    # wired + Wi-Fi by NetworkManager with the wpa_supplicant backend from now on (net-misc/horcrux-nm-wifi ships the authoritative 20-horcrux-wifi.conf;
    # iwd's roam aborts into full disconnects on real APs). wpa_supplicant is D-Bus activated by NetworkManager: no service to enable. iwd stays installed
    # as an opt-in but is disabled above (REPLACED). Wi-Fi profiles are NetworkManager keyfiles, which it autoconnects natively.
    inst.write("/etc/NetworkManager/conf.d/10-horcrux.conf", "[device]\nwifi.backend=wpa_supplicant\n")
    # profiles joined on the live system (nmtui, GNOME) must exist in the target as keyfiles without the live interface-name pin
    from . import system as _system
    for p in _system.carry_wifi_to_wpa_supplicant(T, sources=("/etc/NetworkManager/system-connections",)):
        inst.log(f"desktop: Wi-Fi profile carried over: {os.path.basename(p)}")
    # no autologin by default: the greeter asks for the login password after the disk unlock. Only an explicit choice enables it (with a warning).
    if dm == "gdm":
        inst.write("/etc/gdm/custom.conf", "[daemon]\nWaylandEnable=true\n")
    for f in autologin.scrub(T):
        inst.log(f"autologin: removed the setting in {f}")
    if c.get("user_autologin") is True:
        if dm == "lightdm":
            autologin.enable_lightdm(inst, name)
        elif dm == "sddm":
            autologin.enable_sddm(inst, name)
        else:
            autologin.enable_gdm(inst, name)
    # the edition defaults package (GNOME: AppIndicator tray icons enabled system-wide; XFCE; KDE: SDDM + wallet PAM) belongs to @world of every install of that edition, so later `emerge -uDN @world` keeps it
    # (also net-misc/horcrux-chrony-nm, the NetworkManager hook that gives chrony its sources when Wi-Fi comes up: a dependency of the defaults
    # package, listed explicitly so a depclean or a world edit can never drop it)
    w = f"{T}/var/lib/portage/world"
    for cat, pkg in (("gnome-extra", "horcrux-gnome-defaults"), ("app-misc", "horcrux-xfce-defaults"), ("app-misc", "horcrux-kde-defaults"), ("net-misc", "horcrux-chrony-nm")):
        pk = f"{T}/var/db/pkg/{cat}"
        if os.path.isdir(pk) and any(d.startswith(pkg + "-") for d in os.listdir(pk)):
            if f"{cat}/{pkg}" not in (open(w).read().split() if os.path.exists(w) else []):
                inst.write("/var/lib/portage/world", f"{cat}/{pkg}\n", append=True)
    inst.log(f"desktop profile: user {name}, display manager {dm}" + (" (GNOME on Wayland)" if dm == "gdm" else " (KDE Plasma on Wayland, X11 session as fallback)" if dm == "sddm" else ""))
