# Occlumency policy between domains (milestone M2, policy lane)

One declarative file decides what a domain may reach. **Everything not named is denied.** The file is compiled to
nftables rules on the host-side domain bridges and to an allow-list for the services between domains (copy text, send a
file, open a link). Opt-in: on a host without domains nothing is created, loaded or changed (`horcrux secure policy status`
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
horcrux secure policy status [--json]            domains, active version and sha256
horcrux secure policy check FILE                 validate against the current domains
horcrux secure policy preview FILE               what changes (+ allows more, - allows less); nothing is applied
horcrux secure policy apply FILE [--confirm-loosening] [--expect-sha256 SHA]
horcrux secure policy undo [--confirm-loosening] back to the previous version (the undo is itself a version)
horcrux secure policy reapply                    active policy again, for the current domains (boot, domain created/removed)
horcrux secure policy explain FROM TO            what is allowed and by which rule line
horcrux secure policy audit [-n N] [--verify]    the decision log; --verify checks the hash chain
horcrux secure policy remove                     delete the enforcement table (the files stay)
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

## Devices and the microphone: `[[usb]]` and `[[mic]]` (default deny)

Two more kinds of rule in the same file, decided by the same engine, with the same three answers (`allow`, `deny`, `ask`). **No rule means deny.**
The `ask` question is drawn by the host (never by the USB VM or a domain), like the clipboard and file questions.

```toml
[[usb]]                       # may a USB device be handed to this domain?
domain   = "work"             # a domain, label:<color> or *   (never desktop, net or a vault)
class    = "storage"          # optional: storage | video | other
device   = "0781:5567"        # optional: vendor:product, or vendor:product:serial (4 lowercase hex digits each)
decision = "ask"              # allow | deny | ask

[[mic]]                       # may this domain RECORD from the microphone? (playback is not governed here)
domain   = "work"
decision = "ask"
```

* **The most specific rule wins:** a rule naming the device (`vendor:product:serial` beats `vendor:product`) beats a rule naming a class, which beats a rule for
  any device; at the same device and class a domain beats a `label:` beats `*`. The same rule twice is refused.
* **Input never goes this way.** Keyboards, mice and every other input device reach the host only through the existing input rule. A usb rule cannot name
  the classes `keyboard`, `pointer`, `hub` or `audio` (the file is refused, with the line), and a device that is not a plain storage/video/other device, or that also shows an
  input interface (a keyboard hidden in a stick), is denied whatever the file says.
* A vault (`black`) and the network VM accept no device and never record; a rule that names them is refused. `*` skips them.
* A permission belongs to one identity (vendor, product, serial and the list of interfaces). `horcrux_policy::devices::identity_of` builds the string the supervisor keeps next
  to a grant; a device that shows something else later is cut off and asked again.
* Preview and apply treat a new `allow` or `ask` as a loosening; one that involves a `red` domain needs `--confirm-loosening`, like the other rules.
* A state file written by an older version has no device rules and therefore denies everything.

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
  Loosening a red domain answers 409: only `horcrux secure policy apply --confirm-loosening` on the host console confirms it.
* **Web page** "Domain policy" (System menu): the file with preview, apply and undo, the requests waiting for the user (drawn from the host's records: both domain ids and trust colours, plus the colour **as text**), and the audit table.
* **Web page "Domain rules"** (System menu, `/system/domain-rules`): the same policy the way an owner asks it, "what may WORK do?". Pick a domain; for the network and for every other domain it shows one plain sentence per rule ("WORK may open TCP port 8081 on PERSONAL, and only that." / "WORK may send copied text to PERSONAL only after you answer a question on this host." / "WORK may not pass a link to PERSONAL."). The sentences are built from the host's own answers (`/api/occlumency/policy/explain`), not from a copy of the policy text, and the page changes nothing (the policy is edited on "Domain policy"). The page says the rules are not loaded when they are not.
* **Broker**: `horcrux-api` listens on vsock ports 4100, 4101, 4102 only when the role is on; the peer CID and the allow-list are checked at `accept()`. Without a vsock kernel the listener logs one line and the services stay unavailable.
* **Delivery** reuses the console's guest tools port (see "Connected to the domains" below for what it needs and what is delivered).
* **Boot units**: `gentoo/sys-apps/horcrux-occlumency-policy` ships an OpenRC script and a systemd unit; both run `horcrux secure policy reapply`, which does nothing on a host without the role or without domains. Stopping them keeps the rules (stop must never open the bridges). The systemd unit has `CapabilityBoundingSet=CAP_NET_ADMIN` and a read-only system apart from its own state and log directories (`PRIVILEGES.md`).
* **Fail closed for a new port**: a port on an `hxz-*` bridge that is not in the compiled port list is dropped on the way in and on the way out, so a domain started a moment ago has no network until the next refresh (5 s) puts it in the list.
* **Domain list**: there is exactly one, and it belongs to the domains component (see below). The former `/run/horcrux/occlumency/domains.json` is gone; a file of that name is ignored.

## Connected to the domains (milestone M2, connect lane)

**One domain list.** `horcrux-api` builds the list for the policy from the domains component's signed records every time it is
needed (a policy call, a domain start, the 5 s watchdog and every create/rename/delete/relabel event). A domain's name is its
policy id; its port is its one tap on its zone bridge; its vsock CID is the signed one. A record that does not verify is left
out (its port stays dropped). `horcrux secure policy` on the console asks the running manager over its root-only admin socket for the
same list; when the manager is not running there are no domains, so nothing is allowed between ports (fail closed). The domain
name `net` is refused, because it is the policy's name for the network VM.

**A domain never starts before its rules are active.** `Service::start` asks the rules gate first. The gate loads the active policy
for the domains of right now (one `nft -f` transaction, serialised by a lock file shared with the CLI) and **reads the kernel back**
(`table bridge hx_policy` carries a stamp chain `gen_<sha256 of the compiled rules>`, plus a check that the table still has drop
rules: a flushed table is not accepted). Only then is the start ticket granted. If the rules cannot be loaded or read back the start
answers 409 and no QEMU process exists. A domain with a network card whose VM config does not match its record (one NIC on its zone
bridge) is refused too. On a host with the Occlumency role (or any host with an active policy) the gate is required; an unreadable role file counts as required.

**A domain never runs on without its rules.** A watchdog (domain events plus a 5 s timer) puts the active policy on the current domain list and reads
the kernel back. A table that was deleted or flushed is put back (nothing is stopped). When the rules cannot be loaded at API start, or twice in a row,
every running domain is stopped and an audit line `rules-lost` is written.
A single rule that is edited, deleted or added in place (CAP_NET_ADMIN, `nft delete rule ...`) is found too: after every load the engine records
what `nft list table bridge hx_policy` shows (packet and byte counters removed) next to the stamp, and every watchdog round compares the kernel's
table with that record. A difference loads the rules again and writes a `kernel-edited` line. This is a comparison with what **we loaded**, not a
proof that the loaded rules are right (the hostile tests do that), and it sees only a changed table: a rule in another table of the kernel (for example one
with a lower priority number that accepts first) is not ours to compare. The window is one watchdog round (at most 5 s); frames pass by the edited rule until then.
A change made with `horcrux secure policy apply` or `undo` on the console is in the broker's decision at once: before each decision the broker reads the active
policy's version (one small file) and compiles the new file when it differs.

**A vsock device only where the policy needs it.** The start ticket carries the domain's CID only when the compiled vsock allow-list
has an entry for it (the domain is the sender of at least one allow or ask service). Then QEMU gets
`-device vhost-vsock-pci,guest-cid=<CID>` and the isolation layer adds `/dev/vhost-vsock` to that QEMU's access list. All other domains have no vsock device at all.
The broker believes a peer CID only for a domain that **was started with** the device and whose QEMU is running. Needs `/dev/vhost-vsock` (kernel module `vhost_vsock`, loaded on demand); without it
such a domain is not started (409 with the reason) rather than started without its channel.

**What the guest tools receive** (the Console must be enabled for the VM, which is what creates the guest-tools port; the guest tools must run in the guest;
the port takes one client at a time, so an open Console session of that VM holds it: the host retries for 30 s and then reports a failure, nothing is lost silently):

| Service | Target receives | Notes |
|---|---|---|
| copy | the text arrives as the clipboard of the target's session | one clipboard message (up to 1 MiB) |
| file | the file is stored as `<home of the session user>/Incoming/<source domain>/<name>` | the guest tools create the folder (mode 0700, never through a link, refused if it exists but is not private to the user) and the file (mode 0600, never over an existing file, a new name `name (1)` if taken). The sha256 sent by the sender is checked by the host; names go through the same safe-name rules as every upload. Needs guest tools that know the `incoming` capability. |
| link | the guest tools hand the link to the user's browser (`xdg-open` by default, `url_opener` in the guest config) **after** the question | Linux guest tools only, `http` and `https`, no user@host, no quotes or shell characters, started without a shell as the session user. Older tools (or Windows tools) without the capability get the link **as clipboard text**; the audit line says so. |

The sender is only told "accepted" or "denied"/"not delivered"; it is never told what the owner chose.

`horcrux-guest-agent send copy|file|url TO ...` (in the guest, over AF_VSOCK to CID 2) is the sender side. It decides nothing.

**Compromised QEMU process.** QEMU runs as an unprivileged uid (300000+), with seccomp (`-sandbox on,obsolete=deny,elevateprivileges=deny,spawn=deny,resourcecontrol=deny`),
no capabilities, and a per-path access list derived from its command line. What the real-guest test measured it can and cannot reach is in the evidence file of
the run (`occ-connect-evidence.json`, key `compromised_qemu_can_reach`). Known, and not fixed here:

* It can open `/dev/vhost-vsock` (it needs it) and `/dev/kvm`. With the device it can claim **any free CID**. The broker therefore refuses a CID whose
  domain is not running with a device; a squatted CID of a stopped domain means that domain **fails to start** until the squatter dies (denial of service, no impersonation).
* Seccomp does not block `socket()`. A compromised QEMU can open network connections from the host's network namespace; QEMU is **not** confined to a network namespace of its own.
  This is a real gap (an attacker who owns QEMU is on the host's networks, but not root, and cannot read the label key, the database or the policy, see the evidence file).
* The broker holds a request's bytes in memory (up to 64 MiB for a file) and the guest-tools port is held by Console sessions. The connection cap is **4 per domain** (all ports together) and 16 per port; the decision on sender, target and kind is taken from the header line **before** the payload is read, so a refused request costs no buffer and no waiting. A request that is allowed or asked is still read in full (up to 64 MiB, 60 s) before it is decided again on the whole.
* A delivery waits for the target's guest tools port (up to 30 s while a Console window holds it) **without holding a thread**; the cap on connections is what bounds how many wait at once. The delivery socket is derived from the VM's own config and a fixed name, never read from `display.json`.

**Second look.** A fresh reviewer (a separate agent that got only the code and the design, not these notes) found the issues listed in `docs/OCCLUMENCY-REVIEW.md`; each is marked fixed or open there.

## The audit log

`/var/log/horcrux/occlumency-policy.audit.jsonl`: one JSON object per decision (apply, undo, refusal, each service decision,
each prompt and its answer, each refused vsock connection). Each line carries the sha256 of the previous line.
* **Anchor.** The head of the log (sequence number and hash of the last line) is also kept in `<log>.anchor`, signed with HMAC-SHA256 under a random key in `<log>.key` (both mode 0600).
  `horcrux secure policy audit --verify` reports an edited or removed line, **dropped last lines, a missing log file, a replaced log, a missing or edited anchor** and lines that cannot be read.
  The next append writes an `audit-integrity` line into the log itself when it finds such a difference, so the finding is part of the record.
* **Rate limit before writing.** Refusals (malformed requests, unknown peers, rate-limited requests, refused connections) are written once per 10 s per CID and kind, with a count;
  a request is counted against the 30 per minute **before** its header is parsed. A guest cannot make the host write at the rate it sends.
* **Size limit and rotation.** At 8 MiB the log moves to `.1` (older ones up, 6 rotated files kept); the next line continues the sequence and the chain, and `verify` walks all kept files as one chain.
  The anchor remembers the oldest line that must be kept, so deleting an old file by hand is noticed while retention is not.
* **Fail closed.** A change of the policy, a prompt and a click that cannot be written down are not made, asked or delivered. All refusal lines together are limited to 20 per 10 s (one summary line says how many were left out).
* A torn last line (crash while writing) is kept as evidence, explained by the next append, and counted in `unreadable_lines`.
* An old log (from before the anchor) is adopted on the first append (`anchor-start` line); its earlier lines are chained, not anchored.
That makes tampering by anyone **without the key** detectable. Root on the host can read the key and rewrite the log, the anchor and the key together; that is accepted on purpose,
because root also controls the rules the log is about. Network drops are counters in nft, not log lines.

## What the tests prove, and what they do not

* `cargo test -p horcrux-policy`: parser, compiler, diff, store (apply, undo, refusal keeps the old policy, stale file, red confirmation), broker (ask flow, policy re-check, rate and pending caps), audit chain.
* `crates/horcrux-policy/tests/occ_hostile.rs` (CI: privileged sibling, `HX_POLICY_REQUIRE_NETNS=1`): a real Linux bridge with veth pairs in network namespaces stands in for the
  tap devices; the policy is installed by the product's own `Store` and `nft`; frames are crafted on raw sockets. It checks default deny, every row of the table above,
  real TCP through the allowed rule and its reply path, a refused file leaving the kernel ruleset byte-identical, undo, and removal. A mutation (disabling the MAC rule) makes it fail.
* `cargo test -p horcrux-api --lib occlumency_policy` (ask flow over the wire protocol): a header and payload through a stream pair into the broker; ask answers "pending" to the sender, the host record supplies the labels, an allow delivers once, deny/garbage/unknown CID deliver nothing, the audit chain verifies. **The stream is an in-process pair, not AF_VSOCK**, and the delivery is a recording stand-in, not a guest.
* `crates/horcrux-policy/tests/units_e2e.sh` (CI: privileged siblings): the shipped OpenRC script run by a real OpenRC and the systemd unit run by a real systemd as PID 1 (Debian containers; the OpenRC `localmount` dependency is a no-op stand-in there): no table without the role, `table bridge hx_policy` with it, stop keeps the rules, `systemd-analyze verify` is clean. These are containers on a CI host, not a booted Horcrux host.
* Fuzz targets `policy_parse`, `policy_vsock_request`, `policy_audit_diff` (`fuzz/`, run by the fuzz workflow).
* `horcrux-api/tests/occlumency_connect_e2e.sh` (CI: `occlumency-connect.yml`, label `kvm-x86_64`, needs `/dev/kvm` and `/dev/vhost-vsock`; `HX_REQUIRE_VSOCK=1`): the policy connected to the domains with
  **real QEMU guests** (Debian 13 with Firefox, Xvfb, xclip and the real musl guest agent) in a privileged sibling container with real bridges `hxz-work` and `hxz-untrust`, real `nft` and real AF_VSOCK:
  * one domain list: create, relabel and delete a domain changes the rules within seconds; a hand-written `domains.json` and a rule naming a deleted domain change nothing / are refused; the CLI shows the manager's list;
  * no start without rules: with `nft` failing the start answers 409 and no QEMU process exists; the rules are in the kernel before QEMU's pid file is written; a deleted or flushed table is put back without stopping anything; with the table gone and `nft` failing every running domain is stopped and `rules-lost` is audited;
  * a hostile guest from the **inside** of a real guest: spoofed MAC, 802.1Q and QinQ frames, STP, ARP poisoning, rogue DHCP, IPv6 RA/NS, a 200 000-frame flood, access to the host's bridge address (with static neighbour entries so the frames really are sent to the host), ICMP to the host, the untrusted zone against the work zone (with the host as its router and `ip_forward=1`), and guest-to-guest vsock, with a positive control (the allowed `tcp:8081` flow works, `8082` and the reverse direction do not). The untrusted domain has no vsock device at all (checked in the guest's `/sys/bus/virtio` and on QEMU's command line);
  * a compromised QEMU, acted out with the QEMU's uid, no capabilities and the same seccomp mode (not by exploiting QEMU): what it can open and what it cannot (key, database, other disks, admin socket, audit log, policy file, nft). The result is in `occ-connect-evidence.json`;
  * the ask flow over **real AF_VSOCK**: `horcrux-guest-agent send copy|file|url` in the guest, a pending question drawn by the host, allow delivers (the text is the target's clipboard, read with `xclip -o`), deny delivers nothing; a file lands in `~/Incoming/<source>/` with the same sha256 and mode 0600; a link opens in a real Firefox in the target (the request is seen by a local web server with Firefox's User-Agent, and a Firefox window exists), a denied link is not opened;
  * the audit chain verifies after all of it.
* `crates/horcrux-policy/tests/units_e2e.sh`: as before, now without a domain file: on an Occlumency host without the manager the unit loads the default-deny table for no domains.
* **Not proven:** real hardware (this is **nested KVM** in a CI container, not real hardware: no real NIC offload, no real vhost-net on a physical NIC, no IOMMU); Windows guests (the link opens only in Linux guest tools; the Windows tools do not have the `open_url` capability and get the clipboard fallback, which no test here exercises); a guest without a session user (no Incoming folder, no clipboard: the host reports a failure); the Tor/net VM path (netvm lane); that nothing can leave a compromised QEMU's network position (it is not confined, see above); independent review beyond the one in `OCCLUMENCY-REVIEW.md` (a second pair of eyes, not an audit); any claim about a kernel other than the one of the CI host (the hardened kernel needs `CONFIG_NF_CONNTRACK_BRIDGE` and `CONFIG_VHOST_VSOCK`).
* **Known limit of the rules, seen in this test:** ARP between two domain ports is dropped like all other broadcast, so an allowed domain-to-domain network flow (`allow = ["tcp:8081"]`) needs static neighbour entries in the two guests (`ip neigh replace ... nud permanent`). The policy file has no way yet to let ARP through for exactly the allowed pair.
