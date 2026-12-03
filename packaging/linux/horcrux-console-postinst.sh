#!/bin/sh
# Refresh the desktop menu and the horcrux-console:// link handler cache and
# the icon cache after install/removal (deb postinst/postrm, rpm %post/%postun).
# Best effort: a minimal system without these tools still gets a working
# program; the next desktop login picks the entry up.
command -v update-desktop-database >/dev/null 2>&1 && update-desktop-database -q /usr/share/applications || true
command -v gtk-update-icon-cache >/dev/null 2>&1 && gtk-update-icon-cache -q -t -f /usr/share/icons/hicolor || true
exit 0
