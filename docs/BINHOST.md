# Prebuilt packages (binhost)

Horcrux systems install and update from signed prebuilt Gentoo packages, so nothing that is prebuilt is compiled on your machine.
The full, always-current page (which list fits which system, the signing key, every setup step) is **https://binhost.errant.solutions/**.

## Quick setup on any Gentoo machine

As root (arch and init system are detected; override with `--arch amd64|arm64` and `--init openrc|systemd`):

    curl -fsSL https://binhost.errant.solutions/ctg-binhost-setup.sh | sh -s -- --features
    emerge --ask --update --deep --newuse @world

Installed Horcrux systems already carry this configuration; a normal `emerge` update repairs older entries.

What it does: writes `/etc/portage/binrepos.conf/ctg-binhost.conf` (main address, priority 10) and `ctg-binhost-github.conf` (copy on GitHub, priority 9, used only when the main address cannot deliver), installs `/etc/portage/package.accept_keywords/ctg-binhost`, and trusts the signing key in Portage's keyring.

## Signing key

`CTG Gentoo Binhost <binhost@canutethegreat.com>`, fingerprint `F41778D81FA05031383586B7F177C8887D2509D9`, key at https://binhost.errant.solutions/ctg-binhost.asc. Portage verifies every package (`verify-signature = true`).

## Lists

| Address | CPU / init |
|---|---|
| https://binhost.errant.solutions/amd64/openrc | amd64, OpenRC |
| https://binhost.errant.solutions/amd64/systemd | amd64, systemd |
| https://binhost.errant.solutions/arm64/openrc | arm64, OpenRC |
| https://binhost.errant.solutions/arm64/systemd | arm64, systemd |
| https://binhost.errant.solutions/amd64/gnome | amd64 OpenRC, Horcrux GNOME editions (in addition to amd64/openrc) |

## If the main address is down

The same signed files are mirrored at https://github.com/CanuteTheGreat/ctg-binhost-mirror (one release per list, tag `<arch>-<init>`); Portage uses them automatically. GitHub has no IPv6: an IPv6-only machine needs NAT64/DNS64 for this fallback (the main address works over IPv6).
