#!/bin/sh
# pre-trigger: start the network + dropbear in the BACKGROUND (never delays the console prompt). rd.hx.ssh=0 on the kernel command line turns it off;
# rd.hx.debug=1 sends its log to the console.
if [ "$(getarg rd.hx.ssh=)" != "0" ]; then
    mkdir -p /run/hx
    # plain words on the machine's own screen, before the passphrase prompt: the person at a one-port machine swaps the stick for the
    # network adapter and is done (rd.hx.banner=0 hides it)
    if [ "$(getarg rd.hx.banner=)" != "0" ]; then
        [ -f /usr/share/consolefonts/hx-big.psf.gz ] && command -v setfont > /dev/null 2>&1 && setfont /usr/share/consolefonts/hx-big.psf.gz -C /dev/tty1 2> /dev/null
        # the screen (tty1) and every console= of the command line (a serial console in the lab)
        outs="/dev/tty1"
        for c in $(getargs console=); do
            c=${c%%,*}; [ "$c" = tty0 ] && continue     # tty0 = the screen = tty1
            case " $outs " in *" /dev/$c "*) ;; *) [ -c "/dev/$c" ] && outs="$outs /dev/$c" ;; esac
        done
        banner() {
            echo
            echo "  WAITING TO BE UNLOCKED OVER THE NETWORK"
            echo
            echo "  1. Remove the install stick (if it is still in)."
            echo "  2. Plug in the network adapter."
            echo
            echo "  Nothing to type. (The disk passphrase also works below.)"
            echo
        }
        for o in $outs; do banner > "$o" 2>/dev/null; done
    fi
    if [ "$(getarg rd.hx.debug=)" = "1" ]; then
        ( /sbin/hx-net-up > /dev/console 2>&1 & )
    else
        ( /sbin/hx-net-up >> /run/hx/net.log 2>&1 & )
    fi
fi
