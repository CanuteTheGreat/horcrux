# Horcrux Console reviewer demo node (Play and App Store review)

Google Play (and later App Review) need a public node they can sign in to: `https://hx-demo.errant.solutions`.
Since 2026-12-18 it lives at home (it used to be an LXD container on ollivanders, which is not a permanent home).

## Why not a Cloudflare Tunnel

A Cloudflare Tunnel carries HTTP(S) only. The console media path needs the node's relay over **TURN over TLS on the
HTTPS port** (raw TLS with ALPN `stun.turn`, `crates/horcrux-turn`), which a tunnel (TLS terminated at Cloudflare's edge)
cannot carry; `cloudflared access tcp` would need a client-side helper the reviewer does not have. UDP is not an option
either (reviewers' networks, no tunnel for UDP). So exactly one TCP port, 443, is forwarded from the house router to an
isolated VM.

## Layout

```
internet --443--> the house router (Patronus) DNAT 443 -> <vm-ip>:8006
                         |  new connections FROM <vm-ip> are dropped (forward and input); replies are not
                  the home hypervisor bridge `lan`: nft table bridge hxdemo_isolation (MAC <vm-mac>)
                         |  the VM may send frames ONLY to the router's MAC (+ ARP for <router-ip>);
                         |  nothing but the router can reach the VM at L2
                  VM hxdemo (Debian 13, 2 vCPU, 2 GiB; horcrux-api release build of main, unit hxqa-node.service)
                         |  iptables default-deny: input 8006 only, no new outbound; sshd disabled (admin = guest agent)
                  Horcrux VM `hx-demo` (Tiny Core Linux live ISO, no NIC, no disk) = what the reviewer sees
```

* DNS: `hx-demo.errant.solutions` CNAME `the owner's DDNS name` (not proxied), which the router keeps current by DDNS.
* TLS: a real Let's Encrypt certificate (DNS-01 through the Cloudflare API, so no port 80), uploaded with
  `POST /api/tls/certificate/upload`. The VM has no outbound access, so the cert is issued and renewed from the agent host
  (podman `certbot/dns-cloudflare`) and pushed through the guest agent. Renewal: `the maintainers private state`
  (user timer `hxdemo-cert-renew.timer`, weekly; renews when < 30 days are left).
* Accounts: `admin` (never shown to reviewers) and `reviewer` (role `DemoConsole`: VM.Audit, VM.Console,
  VM.Console.Input, VM.Console.Clipboard on `/vms/hx-demo` only). Passwords are in `the maintainers private state`
  (unchanged by the move: the Play "App access" text stays valid).
* Keep-up: `hx-demo-keepup.timer` in the VM starts `hx-demo` again if it stopped (a live ISO: a restart is a full reset).
* `/` serves a one-page notice (`HORCRUX_UI_DIR=/opt/horcrux/review-landing`) so the address answers 200.
* Router rows (Patronus config store, HA-synced): NAT `hxdemo-https`; firewall `hxdemo-no-forward`, `hxdemo-no-input`
  (priority 50, before "LAN may reach any destination"). Rollback: `patronus config revisions` / `rollback`.
* Gateway MAC: the bridge rule names the router's LAN MAC. If HA step 2 changes it (VIP), update
  `/etc/ctg-hostplat/hxdemo-isolation.nft` on the home hypervisor (loaded by `/etc/local.d/hxdemo-isolation.start`).

## Proof (state 2026-12-18)

Verified: from the internet (ollivanders as vantage point) `https://hx-demo.errant.solutions/` answers 200 with a valid
Let's Encrypt chain; no other home port answers; from the VM neither the LAN, the router nor the internet is reachable
(curl to a LAN host, the router and 1.1.1.1 all fail); from the LAN the VM answers only through the router.
The Play universal APK vc6 on the real phone (`hx_console_android_e2e.py`, `HXA_RELEASE=1`) logs in, trusts the
certificate and lists the VM, but the console session then ends at once on the node (session started/ended within 2 ms,
repeated by the app's reconnect loop): **the media path is NOT proven yet** (7 checks fail: view-only, stream, keys, tap,
gamepad). Not yet isolated: node-side debug logs of that session, or an app/node mismatch (node = main of 2026-12-18).

## Updating the node

Build `horcrux-api` (release) on an rw-man host, push it into the VM in chunks through the guest agent
(`azkctl vm-exec hxdemo --stdin -- sh -c 'base64 -d >> FILE'`), replace `/usr/local/bin/horcrux-api`, restart
`hxqa-node`. Keep the node on a build that contains TURN over TLS (2026-12-04) and the Console features of the app version
under review.
