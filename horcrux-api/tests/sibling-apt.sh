# Sourced by the e2e scripts that start sibling test containers.
#
# hx_sibling_apt_prep CONTAINER...
#   Leaves only the distribution's own archive in the container's APT sources
#   and makes every later `apt-get update` / `apt-get install` retry transient
#   mirror errors.
#
# Why: the catthehacker runner image ships third-party repositories (a
# Launchpad git PPA, Microsoft, git-lfs) that the tests never install from.
# When one of them answers 404/503 (the git PPA does both for new Ubuntu
# releases), `apt-get update` exits 100 and the whole e2e step fails before it
# tests anything, although the distro archive was fine.
hx_sibling_apt_prep() {
    local c helper=""
    # The build-cache hub serves one apt helper for every repo (Ubuntu sources -> its failover proxy, else a mirror
    # that answers). Fetched once here (bare ubuntu images have no curl) and run inside each container; fail-open.
    if [ -z "${RW_APT_OFF:-}" ]; then
        helper=$(mktemp)
        # executable: HTTPS with the hub's pinned key only (owner variables via the workflow env), else not run
        { [ -n "${RW_CACHE_PIN:-}" ] && [ -n "${RW_CACHE_HUB_HTTPS:-}" ] \
            && curl -fsS -m 10 -k --pinnedpubkey "$RW_CACHE_PIN" "https://$RW_CACHE_HUB_HTTPS/ci/apt-mirror.sh" -o "$helper" 2>/dev/null; } \
            || { rm -f "$helper"; helper=""; }
    fi
    for c in "$@"; do
        docker exec -i "$c" sh -c '
            set -e
            if [ -d /etc/apt/sources.list.d ]; then
                find /etc/apt/sources.list.d -type f \
                    ! -name ubuntu.sources ! -name debian.sources -delete
            fi
            if [ -d /etc/apt/apt.conf.d ]; then
                printf "Acquire::Retries \"5\";\nAcquire::http::Timeout \"60\";\n" \
                    > /etc/apt/apt.conf.d/80hx-ci-retries
            fi
            # `apt-get update` exits 100 while the build-cache mirror is mid-sync ("File has unexpected size ...
            # Mirror sync in progress?"; Acquire::Retries does not cover it). Retry just `update`, a few times.
            if [ -x /usr/bin/apt-get ] && [ ! -e /usr/local/bin/apt-get ]; then
                cat > /usr/local/bin/apt-get <<'"'"'W'"'"'
#!/bin/sh
case " $* " in
  *" update "*)
    for i in 1 2 3 4 5; do /usr/bin/apt-get "$@" && exit 0; rc=$?; echo "apt-get update failed (try $i); retrying" >&2; sleep $((i * 15)); done
    exit $rc ;;
esac
exec /usr/bin/apt-get "$@"
W
                chmod 755 /usr/local/bin/apt-get
            fi
        ' || { echo "hx_sibling_apt_prep: could not prepare $c" >&2; return 1; }
        if [ -n "$helper" ] && docker cp "$helper" "$c:/tmp/rw-apt-mirror.sh" 2>/dev/null; then
            docker exec -e RW_CACHE_HUB="${RW_CACHE_HUB:-10.1.10.103:8088}" "$c" sh /tmp/rw-apt-mirror.sh || true
        fi
        # /dev of a privileged container is a snapshot: loop nodes the kernel creates later (losetup -f) have no node here. The arm64
        # runner hosts mount 11 snaps on loop0-10, so a sibling saw only loop11/12 and the parallel shards took them ("FAIL loop device",
        # run 66552, s2 and s3). Pre-create the nodes (harmless where /dev is not writable or the container is not privileged).
        docker exec "$c" sh -c 'for i in $(seq 0 63); do [ -e /dev/loop$i ] || mknod -m 660 /dev/loop$i b 7 $i; done' >/dev/null 2>&1 || true
    done
    [ -z "$helper" ] || rm -f "$helper"
}
