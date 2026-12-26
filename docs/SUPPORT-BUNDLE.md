# Support bundle

One file with everything a maintainer needs to debug a node that cannot be reached or set up, collected by the node itself,
with secrets removed. Nobody has to type a command with quotes, or photograph a screen.

```
horcrux doctor --bundle            # writes it under /root and prints the path
horcrux doctor --bundle /mnt/usb   # or into another directory
```

The console menu offers the same ("save a support bundle"). Patronus has the same file with the same layout
(`patronus doctor --bundle`; product name in the file name).

## File

- Name: `<product>-support-<hostname>-<YYYYmmdd-HHMMSS>.tar.gz` (UTC), mode 0600, owner root, in `/root` unless a directory is given.
- One top directory with the same name minus `.tar.gz`. Plain text everywhere; JSON only in `summary.json`.

| path | content |
|---|---|
| `README.txt` | what this is, host, time, where to start |
| `MANIFEST.txt` | size and path of every file in the bundle |
| `REDACTED.txt` | what was left out or blanked, and which files were edited |
| `doctor.txt` | the `doctor` output: PASS / FAIL / WARN per check, with the exact fix |
| `version.txt` | the build: `/etc/horcrux-release` (HORCRUX_VERSION, _CHANNEL, _COMMIT, _BUILD_EPOCH, _BUILD_TIME, _PACKAGE) and the output of `horcrux version` |
| `summary.json` | `{product, host, created_utc, ok, build:{...the release file keys...}, results:[{id, status, what, fix[], repairable}]}` |
| `config/<absolute path>` | the relevant configuration, same path as on the node (management record, dhcpcd.conf, conf.d/net, networkd and NetworkManager files, resolv.conf, web listener settings, first-boot state) |
| `net/ip-link.txt`, `ip-addr.txt`, `ip-route.txt`, `ip-neigh.txt`, `listening.txt` | `ip -d link`, `ip addr`, `ip route show table all`, `ip neigh`, `ss -ltnp` |
| `net/ethtool-<nic>.txt` | `ethtool <nic>` for every NIC (link, speed, duplex) |
| `services/<name>.txt` | service status (`rc-service <name> status` or `systemctl status <name>`) for horcrux-api, horcrux-netguard, horcrux-firstboot, dhcpcd |
| `logs/` | the last lines of the API log and of the system log (`journal.txt` on systemd) |
| `system/` | kernel network messages, disk free |

## What is never in it

- Values of lines that look like secrets (password, token, key, psk, auth, credential, private) are replaced with `<removed>`;
  the file names that held such a line are listed in `REDACTED.txt`.
- Never copied: private keys, TLS key files, the user database, the Horcrux database, `/etc/shadow`.

## For tools

`doctor.txt` and `summary.json` are stable: scripts read `summary.json` (`ok` is false when any check is FAIL). Adding files is
allowed; renaming or removing one above is a format change and needs a note here.
