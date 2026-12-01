#!/bin/sh
# FORCED COMMAND of the initramfs sshd (authorized_keys `command=`). Reads the disk passphrase (tty: no echo; pipe: one line) and supplies it to
# whatever prompt is pending at the console, then ends that prompt so the boot continues:
#   1. horcrux-unlock  (/sbin/hx-unlock): opens the LUKS2 swap and stages the pool key for the ZFS key load (the existing one-passphrase flow)
#   2. stock ZFS root prompt (`zfs load-key <encryptionroot>`)
#   3. stock LUKS root prompt (`cryptroot-ask <dev> <name>`)
# A wrong passphrase changes nothing (exit 1); the console prompt keeps working in every case.
PATH=/usr/sbin:/usr/bin:/sbin:/bin
tty_in=0
[ -t 0 ] && tty_in=1
if [ "$tty_in" = 1 ]; then
    printf 'Disk passphrase: ' >&2
    stty -echo 2> /dev/null
    IFS= read -r pp
    stty echo 2> /dev/null
    printf '\n' >&2
else
    IFS= read -r pp
fi
[ -n "$pp" ] || { echo "hx-ssh-unlock: no passphrase given" >&2; exit 2; }

# pid of a process whose command line contains $1 (not this script)
find_proc() {
    for d in /proc/[0-9]*; do
        p=${d#/proc/}
        [ "$p" = "$$" ] && continue
        c=$({ tr '\0' ' ' < "$d/cmdline"; } 2> /dev/null)
        case "$c" in *"$1"*) echo "$p $c"; return 0 ;; esac
    done
    return 1
}
# end a pending prompt: the process and its children
kill_tree() {
    for d in /proc/[0-9]*; do
        pp_=$(sed -n 's/^PPid:[[:space:]]*//p' "$d/status" 2> /dev/null)
        [ "$pp_" = "$1" ] && kill_tree "${d#/proc/}"
    done
    kill "$1" 2> /dev/null
}

deadline=$(( $(cut -d. -f1 /proc/uptime) + 120 ))
while [ "$(cut -d. -f1 /proc/uptime)" -lt "$deadline" ]; do
    # 1. the horcrux-unlock prompt (swap + pool share one passphrase)
    if line=$(find_proc "hx-unlock"); then
        pid=${line%% *}
        uuid=${line##*hx-unlock }
        uuid=${uuid%% *}
        if printf '%s\n' "$pp" | /lib/hx-try "/dev/disk/by-uuid/$uuid"; then
            kill_tree "$pid"
            echo "hx-ssh-unlock: unlocked (swap + pool key staged); boot continues" >&2
            exit 0
        fi
        echo "hx-ssh-unlock: wrong passphrase" >&2
        exit 1
    fi
    # 3. stock LUKS root prompt
    if line=$(find_proc "cryptroot-ask"); then
        pid=${line%% *}
        set -- ${line#* }
        dev=; name=; seen=0
        for a in "$@"; do
            case "$seen" in
                1) dev=$a; seen=2 ;;
                2) name=$a; seen=3 ;;
            esac
            case "$a" in *cryptroot-ask) seen=1 ;; esac
        done
        if [ -n "$dev" ] && [ -n "$name" ]; then
            if printf '%s' "$pp" | cryptsetup open --type luks --allow-discards --key-file=- "$dev" "$name" > /dev/null 2>&1; then
                kill_tree "$pid"
                echo "hx-ssh-unlock: unlocked $name; boot continues" >&2
                exit 0
            fi
            echo "hx-ssh-unlock: wrong passphrase" >&2
            exit 1
        fi
    fi
    # 2. stock ZFS root prompt
    if line=$(find_proc "zfs load-key"); then
        pid=${line%% *}
        er=${line##*load-key }
        er=${er%% *}
        er=$(printf %s "$er" | tr -d "'")
        if printf '%s' "$pp" | zfs load-key "$er" > /dev/null 2>&1; then
            kill_tree "$pid"
            echo "hx-ssh-unlock: unlocked $er; boot continues" >&2
            exit 0
        fi
        echo "hx-ssh-unlock: wrong passphrase" >&2
        exit 1
    fi
    sleep 1
done
echo "hx-ssh-unlock: nothing is waiting for a passphrase (the machine may already be unlocked or still starting)" >&2
exit 3
