# Management network guard (`horcrux doctor`)

Getting a fresh node onto the network has a second line of defence. Package `sys-apps/horcrux-netguard` (a dependency of
`sys-apps/horcrux-core`, so a normal `emerge -uDN @world` brings it to an installed node; fresh images have it) runs at **every
boot** on OpenRC and systemd and checks the layout in `/etc/horcrux/management-network.json` (written by the installer and the
console menu):

| check | PASS means | typical failure |
|---|---|---|
| `nics` | every NIC of the record exists under its recorded name | a NIC came back as another name after a kernel, firmware or hardware change |
| `link` | the address interface is up and has a cable link | cable in the wrong port, bond member down |
| `address` | static: the recorded address is on the interface; DHCP: a real lease | no address, a 169.254 self-assigned address only (no DHCP server) |
| `route` | a default route exists (static: the recorded gateway) and the gateway answers | missing route, wrong gateway |
| `dns` | a name server is in resolv.conf and answers | empty resolv.conf |
| `webui` | horcrux-api answers on the management address | not running, listening on a dead address |

Bonds and VLANs are covered: the NICs of the record are the physical ones, the address interface may be `bond0` or `bond0.42`.

## Repair, once per boot

1. a self-assigned 169.254 address is removed and `noipv4ll` is put in the global part of `/etc/dhcpcd.conf` (an option after an
   `interface` block is ignored by dhcpcd);
2. NICs are put back under their recorded names by their **MAC address** (pinned at the first healthy boot in
   `/var/lib/horcrux/netguard/identity.json`, plus a udev rule `70-horcrux-mgmt-names.rules` so the name survives the next
   boot); a record whose NIC does not exist at all adopts the one free wired NIC that has a link;
3. the record is applied again (the console menu tool, else plain iproute2);
4. horcrux-api is restarted when it is not running or listens on an address the node does not have (the listen address is set
   back to all addresses);
5. last resort: the **last known good** configuration (saved at the last healthy boot or confirmed change) comes back.

What is still wrong goes to the console, to `/etc/issue.d/50-horcrux-netguard.issue` (shown at the next login prompt) and to the
system log (priority err, tag `horcrux-netguard`, visible in Node > System Log), in plain words with the exact fix. The guard
keeps watching: when the problem goes away (a DHCP server shows up) the notice is cleared.

## `horcrux doctor`

```
horcrux doctor                 # PASS / FAIL / WARN per check, with FIX lines
horcrux doctor --repair        # run the repair above now
horcrux doctor --bundle        # support bundle under /root (docs/SUPPORT-BUNDLE.md)
horcrux doctor --json          # for scripts
```

Runs on the node itself, needs no login and works with the API down. Output and every suggested command contain no quote
characters, so they can be typed on a bare console. Exit status 0 = healthy, 1 = a check failed.

## Rollback timer for network changes

A change applied from the web UI or API with `apply_now` is applied behind a timer (`horcrux-netguard try-apply`): the working
files are remembered, and a guard puts them back unless the node proves itself reachable with the new settings (address, route,
gateway, web UI) or, with `"confirm": "manual"`, an operator keeps it with `POST /api/network/management/confirm` or
`horcrux-netguard confirm` within `rollback_secs` (default 120). A reboot with an unanswered change rolls it back too.
`POST /api/network/management/rollback` undoes it at once. `GET /api/network/management` shows a waiting change as `pending_confirm`.

## First boot

`horcrux-firstboot` is idempotent and resumable: every step (machine hooks, tree sync, eix cache) leaves an atomic stamp in
`/var/lib/horcrux/firstboot-steps`, the done marker is written whole and last, and `/var/lib/horcrux/firstboot-state` says what
was running. A power cut anywhere leaves a node that finishes at the next boot without repeating finished work; an Incus init
cut after the pool is completed. With no route after three minutes the first-boot job asks `horcrux doctor --repair` once.
