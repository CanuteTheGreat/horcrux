# owned by sys-apps/horcrux-motd: show the installed-host login message once per interactive login shell (console, ssh). Never on the live medium.
case $- in *i*) if [ -z "$HORCRUX_MOTD_SHOWN" ] && [ -x /usr/libexec/horcrux-motd ] && [ ! -e /etc/horcrux-no-motd ] && ! grep -q 'rd.live.image' /proc/cmdline 2>/dev/null; then
	HORCRUX_MOTD_SHOWN=1; export HORCRUX_MOTD_SHOWN
	/usr/libexec/horcrux-motd
fi ;; esac
