# Occlumency policy between domains (milestone M2, policy lane)

One declarative file decides what a domain may reach. **Everything not named is denied.** The file is compiled to
nftables rules on the host-side domain bridges and to an allow-list for the services between domains (copy text, send a
file, open a link). Opt-in: on a host without domains nothing is created, loaded or changed (`horcrux policy status`
says "no domains: nothing is enforced").

Design: [section 6 of the design](design/occlumency-and-patronus-vm.md) (without the Tor gateway). Honest status of the whole
role: [QUBES-COMPARISON.md](QUBES-COMPARISON.md).

## The file: `/etc/horcrux/occlumency/policy.toml`

```toml
version = 1
[defaults]
audit = "all"          # all | denied
ipv6  = "off"          # off (default: no IPv6 frame leaves a domain) | eui64

[[rule]]               # network: the domain may reach the network VM on these services
from  = "work"
to    = "net"
allow = ["dns", "https"]        # dns http https ssh ntp icmp tcp:PORT udp:PORT

[[rule]]               # services between domains: allow | deny | ask (default deny)
from = "work"
to = "personal"
clipboard = "ask"
file = "deny"
url = "allow"
```

`from` / `to` are a domain name, `label:<red|orange|yellow|green|blue|black>`, `*` (never the network VM, and never the
vault as a target) or `net` (target of network services only). A more specific rule beats a general one; two rules that
disagree at the same specificity are refused. A file is refused as a whole, with line numbers, for: unknown keys, an unknown
domain, an unknown service, a rule that gives a vault anything inbound (it has no network and accepts no service), a rule that makes
the network VM start connections, a duplicate or contradicting rule, a file over 256 KiB or over 2000 rules.

## Commands (local, root on the host; no manager needed)

```
horcrux policy status [--json]            domains, active version and sha256
horcrux policy check FILE                 validate against the current domains
horcrux policy preview FILE               what changes (+ allows more, - allows less); nothing is applied
horcrux policy apply FILE [--confirm-loosening] [--expect-sha256 SHA]
horcrux policy undo [--confirm-loosening] back to the previous version (the undo is itself a version)
horcrux policy reapply                    active policy again, for the current domains (boot, domain created/removed)
horcrux policy explain FROM TO            what is allowed and by which rule line
horcrux policy audit [-n N] [--verify]    the decision log; --verify checks the hash chain
horcrux policy remove                     delete the enforcement table (the files stay)
```

**Apply is atomic and a wrong file changes nothing.** Order: parse, compile against today's domains, preview, `nft -c`
(kernel dry run), one `nft -f` transaction (`table bridge hx_policy` is deleted and recreated in a single netlink
transaction), then the file and history are written. If any step fails the old rules and the old file stay (if saving fails after nft
accepted, the old ruleset is put back). A change that *loosens* anything involving a `red` (untrusted) domain is refused
unless `--confirm-loosening` is given on the host console (design: console or second factor; the web/API variant arrives with
the API slice).

## What is enforced, per domain port (the QEMU tap), in `table bridge hx_policy`

| Attack from a domain | Rule |
|---|---|
| spoofed source MAC | frames whose source MAC is not the one the HOST assigned are dropped before the bridge learns them |
| spoofed IP | IPv4 source must be the host-assigned address when one is known (otherwise only the MAC is enforced and `status` says so) |
| ARP spoofing | ARP sender MAC must be the port's MAC, sender IP the pinned IP |
| VLAN hopping | only ARP, IPv4 (and IPv6 when enabled) ethertypes pass; 802.1Q, 802.1ad, QinQ, MPLS, STP, LLDP, PPPoE are dropped |
| IPv6 (default off) | every IPv6 frame is dropped. With `ipv6 = "eui64"`: source must be the EUI-64 link-local of the host MAC, neighbour advertisements only for that address, router advertisements and redirects dropped, ND needs hop limit 255 |
| link-local, multicast, broadcast | frames between two domain ports are dropped by default (including link-local and multicast); a domain's broadcast and multicast frames are rate limited and reach the network VM port only for ARP, DHCP and (IPv6 mode) ND |
| rogue DHCP server | UDP source port 67 from a domain is dropped |
| flood | per port 20000 frames/s (burst 5000); broadcast/multicast 500/s |
| talking to the host | the bridge `input` and `output` hooks drop everything between a domain port and the host |

Between ports the last rule of `forward` drops everything not named by the policy (counted, one counter per rule; per-packet
logging is deliberately not done: it would let a guest fill the disk). Replies to allowed flows pass by connection tracking
(`ct state established,related`); the kernel must have `nf_conntrack_bridge`.

## Services between domains (copy, file, link)

The only channel is guest -> HOST over vsock, one port per service (4100 copy, 4101 file, 4102 url). The host knows the caller from the
peer CID the kernel reports (a guest cannot choose it), looks the decision up (allow, deny or ask), and on `ask` the **host**
draws the prompt from its own records of both domains (id and trust label), never from text the guest sent. The payload preview
is shown in its own marked box with control characters replaced. There is no path from one guest to another: delivery is done by the host.

Requests are hostile input: a JSON header line (4 KiB cap) then exactly `size` bytes. Limits: text 1 MiB, file 64 MiB, URL 2048
ASCII characters http/https without `user@`; file names refuse `/`, `\`, `..`, control and bidi-override characters, Windows device names, leading `-`;
the sha256 must match the bytes; 30 requests a minute per domain; at most 4 unanswered prompts per domain; a prompt expires after 120 s;
**an answer is checked against the policy again**, so a policy tightened while a prompt is open wins over a click.

## API, web page, boot units (slice 2)

* **API** (`/api/occlumency/policy/...`, area `occlumency`: read for GET, `SysModify` for changes): `status`, `preview`, `apply`, `undo`, `history`, `explain`, `audit`, `asks`, `asks/:id` (answer `allow` or `deny`).
  On a host that did not choose the Occlumency role every route answers **424 `role-not-occlumency`** and nothing is started. A refused file answers 422 with the diagnostics and the old policy stays active.
  Loosening a red domain answers 409: only `horcrux policy apply --confirm-loosening` on the host console confirms it.
* **Web page** "Domain policy" (System menu): the file with preview, apply and undo, the requests waiting for the user (drawn from the host's records: both domain ids and trust colours, plus the colour **as text**), and the audit table.
* **Broker**: `horcrux-api` listens on vsock ports 4100, 4101, 4102 only when the role is on; the peer CID and the allow-list are checked at `accept()`. Without a vsock kernel the listener logs one line and the services stay unavailable.
* **Delivery** reuses the console's guest tools port (`Msg::Clipboard`, `Msg::FileOpen`/`FileData`). **A link is delivered as clipboard text, it is not opened in the target**: guest-proto has no "open URL" message yet.
* **Boot units**: `gentoo/sys-apps/horcrux-occlumency-policy` ships an OpenRC script and a systemd unit; both run `horcrux policy reapply`, which does nothing on a host without the role or without domains. Stopping them keeps the rules (stop must never open the bridges). The systemd unit has `CapabilityBoundingSet=CAP_NET_ADMIN` and a read-only system apart from its own state and log directories (`PRIVILEGES.md`).
* **Fail closed for a new port**: a port on an `hxz-*` bridge that is not in the compiled port list is dropped on the way in and on the way out, so a domain started a moment ago has no network until the next refresh (5 s) puts it in the list.
* **Domain list**: read from `/run/horcrux/occlumency/domains.json` (and `netvm.json`). The adapter from the domains lane's records is not on `main` yet; until it is, the file is the interface and nothing writes it by itself.

## The audit log

`/var/log/horcrux/occlumency-policy.audit.jsonl`: one JSON object per decision (apply, undo, refusal, each service decision,
each prompt and its answer, each refused vsock connection). Each line carries the sha256 of the previous line; `horcrux policy audit --verify`
finds an edited or removed line. That makes tampering **detectable**, not impossible: root on the host can rewrite the whole file.
Network drops are counters in nft, not log lines.

## What the tests prove, and what they do not

* `cargo test -p horcrux-policy`: parser, compiler, diff, store (apply, undo, refusal keeps the old policy, stale file, red confirmation), broker (ask flow, policy re-check, rate and pending caps), audit chain.
* `crates/horcrux-policy/tests/occ_hostile.rs` (CI: privileged sibling, `HX_POLICY_REQUIRE_NETNS=1`): a real Linux bridge with veth pairs in network namespaces stands in for the
  tap devices; the policy is installed by the product's own `Store` and `nft`; frames are crafted on raw sockets. It checks default deny, every row of the table above,
  real TCP through the allowed rule and its reply path, a refused file leaving the kernel ruleset byte-identical, undo, and removal. A mutation (disabling the MAC rule) makes it fail.
* `cargo test -p horcrux-api --lib occlumency_policy` (ask flow over the wire protocol): a header and payload through a stream pair into the broker; ask answers "pending" to the sender, the host record supplies the labels, an allow delivers once, deny/garbage/unknown CID deliver nothing, the audit chain verifies. **The stream is an in-process pair, not AF_VSOCK**, and the delivery is a recording stand-in, not a guest.
* `crates/horcrux-policy/tests/units_e2e.sh` (CI: privileged siblings): the shipped OpenRC script run by a real OpenRC and the systemd unit run by a real systemd as PID 1 (Debian containers; the OpenRC `localmount` dependency is a no-op stand-in there): no table without the role, `table bridge hx_policy` with it, stop keeps the rules, `systemd-analyze verify` is clean. These are containers on a CI host, not a booted Horcrux host.
* Fuzz targets `policy_parse`, `policy_vsock_request`, `policy_audit_diff` (`fuzz/`, run by the fuzz workflow).
* **Not proven:** real QEMU/virtio guests (the host sees a guest's frames as raw frames on the tap, which is what the test sends, but a real guest, vhost-net
  and TAP offload quirks were not in the loop); real hardware (nested KVM is not real hardware either); that the vsock transport cannot forward between two
  guests on a given kernel (the broker only accepts connections to the host, but whether the kernel would route guest-to-guest vsock is not something this lane tests yet); the real vsock path with a real guest (the domains lane attaches no vsock device to QEMU yet: `vsock_device: no`); the guest tools actually receiving a delivery; the hardened kernel needs `CONFIG_NF_CONNTRACK_BRIDGE` for replies on bridged traffic (the test host's kernel had it);
  the net VM itself (netvm lane); independent review (none).
