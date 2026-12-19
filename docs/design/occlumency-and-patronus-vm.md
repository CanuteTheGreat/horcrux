# Occlumency (secure host role) and Patronus VM: design study

Status: design study, 2026-12-08. Proposes only; nothing is renamed or built by this document. Working names (Occlumency,
Patronus VM, and the naming in section 10) can be changed by the owner.
Decision recorded (owner, 2026-12-08): Occlumency is **not** a separate product or OS. It is a **core feature of Horcrux**: a host
role chosen at install time (or by conversion later), opt-in per host. Server, HCI and cluster users who do not enable it pay
nothing in memory, boot time or complexity. Same codebase, same installer, same updates by normal `emerge` (no new image needed
to update; images are for fresh installs only). The secure desktop GUI is an **edition** layered on top of the role.

Contents: 1 threat model and TCB, 2 host layout, 3 driver/service VMs, 4 domains, 5 secure GUI, 6 policy engine and Tor gateway,
7 Patronus VM, 8 hardware, 9 milestones and risks, 10 naming, 11 role conversion, 12 one conversion framework, 13 sources.

## 0. Summary

```
                 Horcrux (one codebase, one installer, one update path: emerge + ZFS boot environments)
 +----------------------------------------------------------------------------------------------+
 | role: server (default)   role: hci/cluster          role: occlumency (opt-in)                |
 | host runs manager, UI,   host + ceph/HA              hardened host, NO network/login/apps     |
 | network, shells          (today)                     driver VMs + domain VMs + policy engine  |
 +----------------------------------------------------------------------------------------------+
        edition (optional, on top of any role): desktop (GNOME/XFCE)  |  occlumency-desktop (secure GUI)
 Patronus Full  = router OS, bare metal or any VM          Patronus Embedded = AP/small-router tier, untouched
 Patronus VM    = Patronus Full as the network VM on an Occlumency host (+ split service VMs, segments, mgmt VM)
```

Recommendation in one paragraph: build the **role** first (hardened host, domains from templates, a net service VM with VFIO,
a policy engine), headless and manageable by the existing Horcrux UI/API from a *management domain*. Ship the GUI as a
three-step edition: kiosk compositor showing Horcrux Console windows with trust-coloured frames first, GUI VM with GPU
passthrough where hardware allows second, virtio-gpu cross-domain Wayland last. Build one conversion engine
(`<product> convert <target>`) before the role, because every later step (role, Patronus VM, other-OS-to-Horcrux) is an adapter
on it. First milestone: **M0+M1** (section 9): shared preflight + dry-run report, then the role package with the host
hardening profile, proven in nested-KVM CI. No GUI work before that.

## 1. Threat model and an honest TCB statement

**What Occlumency defends against.** (a) A compromised application or browser in one domain reaching another domain's data;
(b) a compromised network-facing component (Wi-Fi driver, DHCP client, router stack) reaching the host or domains; (c) a
malicious USB device or DMA-capable peripheral; (d) a malicious guest image/template; (e) offline theft (disk encryption +
measured boot); (f) cluster: untrusted workloads on shared nodes. **Out of scope:** a malicious firmware/CPU/SoC, physical
attacks on a running unlocked machine, hardware side channels between domains on the same cores (mitigated, not eliminated, see
below), and anything the owner's policy explicitly allows (clipboard, file copy).

**TCB, what we can and cannot claim.** In any hypervisor-based design the TCB is everything whose compromise breaks isolation.

| | Qubes (Xen) | Occlumency (KVM) |
|---|---|---|
| Isolating layer | Xen hypervisor: small (order of 10^5 lines of C; figure approximate, see sources) | Linux kernel + KVM: the kernel is ~10^7 lines, **but** the code reachable from a guest is a subset; KVM itself is ~10^5 lines. The rest is in the TCB because it runs at the same privilege as KVM |
| Privileged "dom0"/host | dom0 is a full Linux with GUI, still trusted | Host is Linux, **no GUI, no network, no login, no apps** in the strict role. Smaller than a Qubes dom0 in practice, but the same kernel that is the hypervisor |
| Device model | QEMU in stub domains (deprivileged) | QEMU as an unprivileged process under seccomp/cgroups/SELinux-or-AppArmor-class confinement; optional Rust VMMs (cloud-hypervisor, crosvm) for the service VMs |
| Driver isolation | driver domains with IOMMU | the same with VFIO + IOMMU (one IOMMU group per VM; ACS limits apply) |
| Maturity of the model | 10+ years of use, reviewed | The primitives are mature (Chrome OS crostini/crosvm, AWS Nitro/Firecracker use KVM), but **this assembled system is new and unreviewed** |

Claims we can make: the host exposes no network service and no login path in the strict role; every device that talks to the
outside world sits behind an IOMMU in a service VM; the host kernel config is minimal and hardened; boot is measured and the
root filesystem is rolled back atomically on failure; domain VMs share nothing except what the policy engine allows.

Claims we **cannot** make: "as small a TCB as Xen" (it is not: the host kernel is the hypervisor); "VM escape is impossible"
(QEMU/KVM escapes happen: they are the reason for confinement, small device models and fast updates); "side-channel proof"
(SMT is disabled or domains are core-scheduled in the strict profile, which costs throughput); "independently reviewed" (the
existing Horcrux threat model, docs/THREAT-MODEL.md, says its own review is still open; this feature adds to it, it does not
close it). Verdict: **Qubes-class isolation goals with a larger, better-understood-by-us TCB, and an honest statement of that
in the UI ("isolation: KVM, host kernel in TCB")**. Honest unknowns: exact line counts per configuration (measure with
`cloc` over the built kernel's object list in CI and publish the number instead of quoting papers); how much of the host
kernel a QEMU guest can reach on our config (measure with syscall/ioctl surface tracing, M2).

## 2. Host layout (the strict `occlumency` role)

```
 firmware: UEFI Secure Boot (own keys, SECURE-BOOT.md) -> TPM2 measured: firmware, shim/grub, kernel, initramfs, cmdline
 +- host (OpenRC or systemd, ZFS root, boot environments) ---------------------------------------------+
 |  kernel: hardened minimal config   sshd: OFF (break-glass = local console + TPM-gated recovery key)  |
 |  horcrux-agent (node daemon: VM lifecycle, VFIO binding, policy loader, update, BE tools)           |
 |  NO: NetworkManager, DHCP client, web UI, shells on the network, browsers, display manager          |
 |  host NICs: none configured; every NIC is bound to vfio-pci and belongs to a service VM             |
 +--------------------------------------------------------------------------------------------------+
   control path: vsock (host<->VM) and a local unix socket; the management domain talks to the agent API over vsock
```

- **Defaults that differ from a normal Horcrux host (documented in one table in docs/OCCLUMENCY.md):** no host IP address or
  login on any interface; the web UI/API (8006) is served *inside the management domain* and reaches the agent only over
  vsock; no auto-login, root locked; sshd disabled (a role option `break_glass=ssh-over-vsock` exists, off); no desktop session
  on the host; `modules_disabled` after boot (set by an OpenRC/systemd unit once VFIO and service VMs are up); lockdown
  `integrity` (`confidentiality` where the hardware supports it); disk encryption **with TPM2 unlock plus passphrase fallback**
  (the owner's rule "no automatic unlock" applies to his machines: on those the role uses passphrase only and measured boot
  provides *attestation*, not auto-unlock).
- **Hardened kernel config** as a fragment (`sys-kernel/horcrux-occlumency-kconfig`, applied with `USE=dist-kernel` like the
  rest of Horcrux): IOMMU on and strict (`iommu.strict=1`, `intel_iommu=on`/`amd_iommu=force_isolation`, `iommu.passthrough=0`);
  `VFIO`, `KVM`, `VHOST_VSOCK`, `VIRTIO` builtin; no `NETFILTER` beyond what the policy engine needs; USB host stack
  **modular and unused on the host** (USB controllers go to the USB service VM); no `/dev/mem`, no kexec, no hibernation image
  on the host, `STRICT_DEVMEM`, `HARDENED_USERCOPY`, `INIT_ON_ALLOC`, `SLAB_FREELIST_HARDENED`, `RANDOMIZE_KSTACK_OFFSET`, `LOCK_DOWN_KERNEL`;
  `mitigations=auto,nosmt` in the strict profile (SMT off is a measured cost, section 7). Only drivers for host-owned
  hardware (disk controller, console, TPM) are built; everything else is deliberately absent. This is the main TCB lever
  we control.
- **Updates, normal emerge, rollback by ZFS boot environment.** Unchanged mechanics (docs/design/boot-environments.md,
  `horcrux-be`): the Portage hook takes a `pre-upgrade-*` snapshot, the new kernel is tried once with automatic fallback to
  the known-good kernel, `horcrux-be rollback` boots the previous BE. Because the host has no network, updates come from
  the **binhost via the net service VM's update proxy**: a `horcrux-update` vsock helper in the net VM fetches signed
  binpkgs into a host-side spool that the host verifies against the Errant release key before `emerge --usepkgonly`
  (signature verification stays on the host; the net VM is untrusted transport). The host never opens a socket to the internet.
  `emerge -avuUND --with-bdeps=y @world` still works as the update command, run from the management domain through the agent
  API or on the local console. Measured boot changes on a kernel update: PCR policy is re-sealed by the same hook
  (`horcrux-be sync` already runs at that moment); a failed unseal falls back to the passphrase, never to an unlocked boot.
- **Everything is a Portage package** (owner rule). New packages: `sys-apps/horcrux-occlumency` (role meta: units, sysctl,
  modprobe/vfio rules, policy defaults), `sys-kernel/horcrux-occlumency-kconfig`, `app-emulation/horcrux-domains`
  (template/domain tooling) and, for the edition, `app-emulation/horcrux-occlumency-gui`. Role selection is a Portage set
  `@horcrux-occlumency` plus a profile flag `USE=occlumency` on `horcrux-bin`: with the flag off nothing of this is installed or loaded.

## 3. Driver and service VMs (net, USB, audio, storage)

A service VM owns one PCI function (or IOMMU group) via `vfio-pci` and exposes a *service*, not a device, to other VMs.

```
   [NIC 0000:ad:00.0] --vfio--> [net VM] --virtio-net/vsock-bridge--> [domain VMs via policy engine]
   [USB ctrl]         --vfio--> [usb VM] --usbip-over-vsock, device-class filter--> [domains, per-device prompt]
   [audio codec/HDA]  --vfio--> [audio VM] --virtio-snd/pipewire-vsock--> [domains, one stream per domain]
   [NVMe #2 / HBA]    --vfio--> [storage VM] (optional; the boot disk stays host-owned: ZFS root is the TCB)
```

- **Reuse of existing code:** `crates/horcrux-vm/src/gpu.rs` already implements device scan, IOMMU check, IOMMU-group listing,
  `bind_to_vfio`/`unbind_from_vfio` and QEMU argument generation; `horcrux-api/src/api/passthrough.rs` exposes it. A service VM is
  a normal Horcrux VM with a `service` flag, a fixed device list and a restart policy. The VM manager, guest start policy
  (boot order / on-boot, `guest_state/engine.rs`), HA loop (`ha_loop.rs`), backup and clustering all apply unchanged. New work:
  (1) *claim at boot*: devices listed in the role's `devices.toml` are bound to vfio-pci from the initramfs, before any host
  driver loads (hence no host network driver ever runs); (2) *ordering*: service VMs start before domains (a dependency edge in
  the start policy, which today orders by boot order only); (3) *fail-closed*: if the net VM is down, domains have no uplink
  and nothing falls back to the host.
- **IOMMU groups:** the preflight (section 11) refuses to isolate a device whose IOMMU group contains a device the host needs
  (typical on laptops: Wi-Fi + Ethernet behind one bridge). Without ACS override support the answer is "not isolatable" and
  the report says which role would have to stay on the host. ACS-override patches are **not** shipped (they break the isolation claim).
- **The existing model proves it:** azkaban already runs `kingscross-alpha` with a WAN-side Wi-Fi card `0000:ad:00.0` passed
  through to the VM (docs in patronus/docs/HA-HOUSE-ROUTER.md), i.e. the network-VM pattern with a Horcrux host, not yet with a
  host that has no network of its own.
- **Service VM images:** minimal Gentoo images (Horcrux's own `horcrux-server` stage, no desktop), or Alpine-class for tiny
  roles; all built by the existing image CI and rolled by BE-like VM snapshots (ZFS clone, replace, rollback) rather than in-place package updates.

## 4. Per-domain VMs: work / personal / vault / disposable

A **domain** = a VM (or Incus container for low-risk, explicitly labelled lower isolation) cloned from a **template**,
plus a trust label, a policy, a network attachment and a persistent data volume.

- **Template** = a read-only ZFS dataset/zvol (`rpool/templates/<name>`) built from a Horcrux image recipe; updating a
  template creates a new snapshot; domains run from `clone` of the snapshot (`rpool/domains/<name>/root`, copy-on-write, so a
  domain's system disk is disposable) and keep user data in `rpool/domains/<name>/home` (encrypted child dataset, own key).
- **Standard domains:** `work`, `personal`, `vault` (no network at all, holds keys/passwords, accessed only by a narrow
  vsock service: sign/unlock requests, never files), `untrusted` (default for web, own IP segment), `disposable` (clone of
  a template with no persistent volume, destroyed at close: `zfs destroy` of the clone; fast because it is a clone).
- **Lifecycle & reuse:** create/clone/start/stop is existing VM manager API; the new pieces are the template store, the
  trust label, and `horcrux domain new --template X --label work`. Cluster: templates replicate with the existing ZFS
  replication/storage features; domains are placed on nodes by existing scheduling.
- **Trust labels** drive policy defaults and the GUI frame colour: `red` untrusted, `orange`, `yellow`, `green`, `blue`
  work, `black` vault. Labels are metadata in the agent database, signed with the node key; the GUI cannot invent one.
- **Existing guests become domains** by *adoption* (section 11): the VM keeps its disk, MACs, IPs and auth; only the label
  and attachment are added. Windows and gaming VMs stay allowed as domains (GPU passthrough domains are marked
  "owns the GPU" and exclude the secure-GUI path on single-GPU machines).

## 5. Secure GUI integration (edition `occlumency-desktop`)

The GUI is where isolation is easiest to lose. Options:

| Option | How | + | - | Verdict |
|---|---|---|---|---|
| A. Horcrux Console (existing RDP/WebRTC, `horcrux-viewer`) from a minimal host-side kiosk compositor | host runs one compositor (the installer already uses `cage`) that shows only viewer windows, one per domain, with trust frames drawn by the compositor | reuses the whole Console stack (clipboard, file transfer, audio, multi-monitor, USB per CONSOLE-DESKTOP.md); no passthrough needed, works on iGPU-only laptops; works remotely too | host GPU driver + compositor + viewer in the TCB (violates "no apps on host" in a bounded way); remote-desktop latency | **first** |
| B. GUI VM owns the GPU (VFIO); compositor and viewers run there | host has no display stack at all | closest to Qubes' GUI domain idea; host stays headless | needs a passthrough-able GPU and a second output for the host console (laptops with one iGPU: unknown/difficult, Intel iGPU passthrough on 12th/13th gen is not a standard supported path); GUI VM is in TCB for display only | **second**, where hardware allows (a dGPU laptop, desktops) |
| C. virtio-gpu + Wayland cross-domain (crosvm-style `cross-domain` context, Wayland proxy; Spectrum OS direction) | per-window sharing of guest surfaces; compositor draws borders | native look, per-window trust colours, low latency, no remote protocol | not production in QEMU today; mostly crosvm; needs a crosvm-class VMM next to QEMU; large new code; Spectrum itself is still pre-release | **third**, track upstream; prototype behind a flag only |
| D. Qubes-style X11/Wayland window forwarding by custom agent | per-window agent in each guest | proven design | big security-critical code we would write and own; Qubes's own GUI daemon took years to harden | no |

Recommendation: A then B then C. Rules common to all: **the compositor draws the frame**, never the guest, colour from the
signed label, plus the domain name in the title bar; **clipboard** is one global buffer *per copy*, two-key action (copy in
source domain, a deliberate paste action in the target); the policy engine decides which pairs may exchange it, default deny
except `*` -> `vault` never; **file transfer** is explicit, via a copy dialog in the compositor (not drag/drop between
guests), size-capped, results land in a quarantine dir inside the target, no auto-open; audio: one stream per domain, mute on
unfocus for `red`; screenshots/screen recording off by default; keyboard input goes only to the focused domain, and there is a
compositor-reserved key (secure attention) that guests cannot synthesize.

**Smallest first milestone for the GUI:** option A, headless-first: `horcrux domain open <name>` launches one Console viewer in
the kiosk compositor with a coloured frame; clipboard and file transfer **disabled**; one `work` and one `untrusted` domain;
proven in QEMU with a scripted screenshot check of the frame colour (existing `vmtest` + hx-console e2e workflows). That is ~12
days on top of the role (section 9).

## 6. Policy engine and Tor gateway

**Engine.** One declarative file per host (`/etc/horcrux/occlumency/policy.toml`, also in the cluster-synced declarative config,
docs/design/declarative-config.md) compiled to enforcement points the engine does not trust each other for:

```
 [rules]   from=work  to=net     allow=[dns, https]   via=firewall-vm      # network
           from=*     to=vault   allow=[]                                   # nothing in
           from=work  to=personal clipboard=ask file=deny                    # GUI/vsock
           from=*     to=usb      device_class=[hid:ask, storage:ask->work]  # usb prompts
 compile ->  nftables bridge/inet rules on the host-side bridges (default-deny between domain bridges, T10 of THREAT-MODEL fixed)
          ->  vsock CID/port allow-list in the agent (a domain can only connect to the services policy lists)
          ->  compositor clipboard/file rules, USB VM device filter
 audit:   every allow/deny that crossed a boundary is logged to a host-local append-only log (rpool/var/log); `horcrux policy explain <from> <to>`
```

Default is deny between domains. A policy change is an API action with RBAC (existing) and takes effect without a reboot;
a *loosening* of a rule between a `red` domain and anything above it needs the host console or a second factor (WebAuthn,
existing). The dry-run mode used by conversion simulates the rules against existing guests' traffic (nft counters) before enforcing.

**Whonix-style Tor gateway (option).** A `tor-gw` service VM (Gentoo `net-vpn/tor`, no other network access except through the
net VM) holds the uplink for a `tor` segment; workstation domains on that segment have **no route except to the gateway**,
the gateway is the only thing that can reach the net VM, DNS goes through Tor, IPv6 off, stream isolation by domain. Failure
mode is fail-closed (no Tor, no network), which is the Whonix property. Optional per-domain (`net=tor`). Honest limits:
browser fingerprinting and application-level leaks are the domain's problem; the gateway only protects IP-level routing.
Effort: ~6 days once service VMs and policy exist.

## 7. Patronus VM

**Definition.** Patronus Full, running as the *network VM* of an Occlumency host: the WAN NIC (or a WAN VLAN NIC) is passed
through by VFIO, the LAN side is virtio on host bridges, and Patronus is split into small VMs/containers:

```
 internet -- [WAN NIC] --vfio--> +----------------- Occlumency host (no network of its own) -----------------+
                                 | fw-vm     (Patronus Full: firewall/NAT/routing, WAN NIC)                  |
                                 | dns-vm    (resolver, DHCP, DDNS: KEA/dnsmasq today in the same box)       |
                                 | vpn-vm    (WireGuard/IPsec/OpenVPN, road warriors)                        |
                                 | mgmt-vm   (Patronus web UI + Horcrux UI/API; the ONLY way to administer)  |
                                 | segments: lan | iot | guest | lab  = host bridges, default-deny between  |
                                 +----------------------------------------------------------------------------+
```

- **Split services:** Patronus today is one Rust workspace in one OS. The split reuses its existing building blocks: HA config
  sync pushes sections (firewall, DHCP, DNS, VPN) between members (docs/HA-MAINTENANCE.md), which is also the mechanism that can
  feed `dns-vm`, `vpn-vm` from `fw-vm`; each VM runs the same Patronus image with only its section active, exactly like the
  `ha.standby=passive` mechanism holds services. So the first Patronus VM release needs **no code split**, only role-specific
  config presets; true service separation (different images per VM) is phase 2. Existing precedent: `dns-alpha/bravo` on
  azkaban already runs DNS as separate guests.
- **Isolated segments:** IoT/guest/lab are host bridges with no host IP, policy engine rules and Patronus segmentation
  (docs/segmentation.md, SPR-style approved design) on the fw-vm; a compromised IoT domain cannot reach the host or mgmt-vm
  because the host owns no address on that bridge.
- **Management VM:** the only thing with the UI; reaches the agent over vsock; its compromise gives management of VMs
  (like a dom0 UI in Qubes), so it is a `blue` domain with MFA and no internet browsing.
- **HA with passthrough: live migration is impossible** (a VFIO device cannot be moved between hosts; QEMU refuses; see
  docs/MIGRATION.md and GPU_PASSTHROUGH.md "Migration, save state and HA"). HA therefore means **active/standby pair on two
  hosts, cold-restart-based**: kingscross-style alpha (active) and bravo (passive, config in sync, `ha.standby=passive`), VRRP
  VIP on the LAN, shared WAN MAC/DUID with only the master's WAN up (HA-HOUSE-ROUTER.md). Failover time = VRRP takeover +
  WAN link-up/DHCP renew (seconds to tens of seconds, measure with the existing `ha-failover` workflow and
  HA-FAILOVER-MEASURED.md), **not** the sub-second of live migration. Per-host loss is covered by the second host; per-VM loss
  by the guest-restart policy on the same host (fast, local). With a managed switch/WAN VLAN (owner's idea, not a purchase to
  push), the WAN NIC no longer has to be passed through at all and the WAN source can float; that removes the passthrough
  constraint for HA. Until then: HA = two hosts, each with a local WAN NIC or a WAN VLAN.
- **Performance cost.** Expected: negligible for passthrough NIC forwarding (the VM drives the hardware, IOMMU adds small
  translation cost; Linux routing line-rate at 1-2.5 Gb is routine, 10 Gb needs vCPU pinning and hugepages); the eBPF/XDP fast
  path inside the guest works on a passed-through NIC (it is a real device) but **not** on a virtio NIC (generic XDP only).
  Segment traffic over virtio/vhost costs CPU; SMT-off costs throughput (the strict profile; measure, do not guess). All numbers
  to be measured in M5 with `iperf3`/`pktgen` on the lab hardware: **unknown until then**; the plan states the test, not a figure.
- **What stays on bare metal (Patronus Full):** high-rate routers (10 Gb+ with many rules), machines with no IOMMU or no ACS
  isolation of the WAN NIC, anything that must boot and route with a tiny RAM budget, and any box where the owner wants the
  router to be its own failure domain. **Patronus Embedded** (GL-AX1800, Slate) never moves: no KVM there.
- **kingscross/azkaban today:** azkaban is a normal Horcrux host with network, kingscross-alpha/bravo are VMs on it, WAN card
  passed through. That is *half* of Patronus VM (the network VM). The missing half is the host side (no host network, mgmt
  VM, segments as bridges). Conversion path in section 11.5.

## 8. Hardware requirements and the owner's machines

Required for the strict role: x86-64 with VT-x + **VT-d/AMD-Vi** enabled and **interrupt remapping**; a **TPM 2.0** for
measured boot and attestation (optional: role degrades to passphrase-only without it and says so); UEFI; enough IOMMU
groups to isolate NIC/USB (ACS on root ports; `lspci` + `iommu_group` check in preflight); ECC not required; 16 GB RAM
recommended (host ~1 GB, net VM 512 MB-1 GB, each domain 2-4 GB). Thunderbolt/USB4 ports need kernel DMA protection (IOMMU on, device authorization default-deny).

| Machine | Fit | Notes (from what is known; not probed in this study; the preflight tool is the authority) |
|---|---|---|
| gringotts (ThinkBook 21KH, i5-1335U) | **first target** | Raptor Lake mobile: VT-d, fTPM (PTT). Single Iris Xe iGPU: GUI path A only. Built-in Ethernet and Wi-Fi likely isolatable; IOMMU-group layout unknown until preflight. Thermal throttling (88-102 C noted for the lab laptops) limits SMT-off tests. |
| hogshead (T2 MacBook) | **partial / poor** | VT-d exists but the T2 chip is a proprietary path (keyboard, audio, Wi-Fi/BT through T2 drivers; see T2-MACS.md); the T2 is not a TPM, so no measured boot; Apple firmware blobs. Run as `occlumency-lite` (isolation without attestation) at best; likely better to leave as a normal host. |
| daily-driver dGPU laptop (hybrid RTX-class) | **later, owner-approved only** | dGPU gives GUI path B and the existing gaming-VM passthrough. Preflight is read-only through the agent account; **conversion only with the owner's explicit approval and a reboot he approves**; nothing visible on his screen. |
| the Mac laptop | **excluded** | Not a KVM + IOMMU target in this design. |
| azkaban (server) | **Patronus VM candidate** | Already a Horcrux host with passthrough; conversion path in 11.5. |

## 9. Milestones, effort (working days, one engineer) and risks

| # | Milestone | Days |
|---|---|---|
| M0 | Shared conversion framework: preflight library, state file, dry-run report, rollback contract (section 12), no mutating adapters | 8 |
| M1 | Occlumency role (headless): packages, hardening kconfig, vfio claim-at-boot, role option in installer + `horcrux role` CLI, UI "Security role" card, BE integration, nested-KVM CI | 12 |
| M2 | Domains: templates, ZFS clones, trust labels, net service VM, update proxy, policy engine v1 (nft + vsock) | 15 |
| M3 | Convert adapter `horcrux -> occlumency` incl. adoption of guests, reverse conversion, cluster rolling | 12 |
| M4 | GUI step A (kiosk compositor + Console viewer, frames, clipboard/file policy) | 12 |
| M5 | Patronus VM: presets (fw/dns/vpn/mgmt), segments, kingscross/azkaban conversion adapter, perf measurement, HA pair test | 15 |
| M6 | other-OS -> Horcrux adapters (Gentoo in place; Debian/Ubuntu/Proxmox via import path) | 16 |
| M7 | Measured boot/attestation, TPM sealing re-seal hook, USB + audio VMs | 14 |
| M8 | Tor gateway option | 6 |
| M9 | GUI step B (GUI VM with GPU passthrough) | 15 |
| M10 | GUI step C (virtio-gpu cross-domain prototype, flagged) | 20+ |
| CI/test | QEMU/nested-KVM conversion matrix, upgrade-from-old-image runs (continuous across M1-M7) | 12 |
Total about 135-160 days. Order by value: M0, M1, M2, M3, M4, M5, then the rest.

**Status (2026-12-18).** M0 is built: `crates/horcrux-convert` ([CONVERT-FRAMEWORK.md](../CONVERT-FRAMEWORK.md)), no mutating adapter except the M1 fresh-install one. M1 is built, with these
scope notes against the table above: the role applies to **fresh installs only** (`horcrux role apply --fresh-install`; in-place conversion is M3); the hardening
kconfig is a dist-kernel fragment that is compared against the running kernel, not yet built and booted in CI; `USE=occlumency` on `horcrux-bin` was not added (the role
is the `@horcrux-occlumency` set plus `/etc/horcrux/role.toml`, because `horcrux-bin` is owned by the release bot); the UI page is read-only; the nested-KVM gate proves the
claim script under an emulated IOMMU and the preflight on real guest sysfs, not real VFIO DMA, board IOMMU groups or the TPM. Details: [OCCLUMENCY.md](../OCCLUMENCY.md).

**Top risks.** (1) **IOMMU groups and firmware** on laptops make the strict claim unachievable on some machines; mitigated
by the preflight go/no-go and by saying "not isolatable" instead of weakening it. (2) **Scope and false assurance**: the host
kernel is the hypervisor, so overselling the TCB would be dishonest; mitigated by section 1 wording in UI/docs and published
measured numbers. (3) **Conversion safety**: converting a machine that is also someone's router, NAS or daily driver can cut
its own network; mitigated by BE snapshot, armed timed rollback, staged steps, no auto-reboot. (4) GUI complexity (clipboard,
GPU) and Wayland cross-domain maturity; mitigated by shipping A first. (5) Nested-KVM CI cannot test real VFIO; real-hardware lab lane required for M2/M5.

## 10. Naming proposal, and how Occlumency appears

The four things, with exact names following `<product>-<variant>-<init>-<channel>-<arch>`:

| Name | What | Image (ISO) | Package / set | CI workflow | Repo / docs |
|---|---|---|---|---|---|
| **Occlumency** (core feature of Horcrux, not a product) | host role; edition `occlumency-desktop` | no separate headless image: the role is chosen in the stock `horcrux-server-<init>-<channel>-<arch>.iso`; the edition image is `horcrux-occlumency-<init>-<channel>-<arch>.iso` (variant slot = edition, like `xfce`, `gnome-light`) | `sys-apps/horcrux-occlumency`, `sys-kernel/horcrux-occlumency-kconfig`, `app-emulation/horcrux-domains`, `app-emulation/horcrux-occlumency-gui`; set `@horcrux-occlumency`; USE `occlumency` | `live-iso-occlumency-{openrc,systemd}-x86_64.yml`, `occlumency-vmtest.yml`, `convert-matrix.yml` | horcrux repo: `docs/OCCLUMENCY.md`, `docs/design/occlumency-and-patronus-vm.md`; crate `crates/horcrux-occlumency`, shared `crates/horcrux-convert` |
| **Patronus Embedded** | current embedded/AP tier (GL-AX1800, GL-AR750S), unchanged | `patronus-embedded-<board>-<init>-<channel>-<arch>` e.g. `patronus-embedded-gl-ax1800-openrc-daily-aarch64` (sysupgrade/factory files) | existing packages; no new | existing `embedded-*.yml` (rename later only if wanted) | patronus repo `docs/embedded-routers.md` |
| **Patronus Full** | current full-tier OS, bare metal or any VM | `patronus-full-<init>-<channel>-<arch>.iso` (today `patronus-server-...`; `server` = headless variant, `full` replaces it once the rename lands; the DE slot stays free for a future desktop) | `net-firewall/patronus`, `-installer`, `-motd` unchanged | existing `live-iso-server-*.yml` -> `live-iso-full-*.yml` | `docs/ISO-INSTALL.md` |
| **Patronus VM** | Patronus Full as the network VM on an Occlumency host | `patronus-vm-<init>-<channel>-<arch>.qcow2` (a *guest image* for Horcrux, not an installer ISO) + presets `patronus-vm-{fw,dns,vpn,mgmt}`; the host is a plain Horcrux with role occlumency | `net-firewall/patronus-vm-presets`, `net-firewall/patronus-vm-host` (host-side bridges/policy defaults) | `patronus-vm-image.yml`, `patronus-vm-e2e.yml` (nested KVM + HA pair) | patronus repo `docs/PATRONUS-VM.md` (+ horcrux `docs/OCCLUMENCY.md` cross-link) |

Notes: the variant slot for Patronus images keeps the existing meaning (what the machine *is*); `embedded` and `vm` are new
slot values, `full` renames `server`. `<board>` is added **inside** the variant for Embedded (`embedded-gl-ax1800`) because the
same product has many boards. Repo layout: no new repos. Horcrux owns Occlumency, the conversion engine and the host side;
Patronus owns Patronus VM images and presets; the design doc stays in horcrux (`docs/design/`) with a stub link in patronus
`docs/design/`.

**Occlumency in Horcrux UI/CLI/docs (a feature, not a product):** installer page "Host role: Server (default) / Secure host
(Occlumency)" with the table of what changes; web UI: `Datacenter > Node > Security role` card (state, preflight result, domains,
policy, "Convert..." wizard using the dry-run report), sidebar group "Domains" only when the role is on; CLI `horcrux role
{show,preflight,convert,rollback}`, `horcrux domain ...`, `horcrux policy ...`; docs: a section in USER_MANUAL/INSTALLATION,
`docs/OCCLUMENCY.md`, a row in `docs/ROLES.md` (package role table); site: a feature block on the Horcrux page, not its own
site. No Occlumency logo or ISO name is shown to server users.

**Every place the current wording would change (study only, nothing renamed now):**
- patronus: `net-firewall/patronus-motd` text "Patronus full tier"/"Patronus embedded tier" (login banner, `/etc/issue`) and its
  tests `ci/embedded-common/tests/motd-test.sh`, `gentoo/live-iso/project/tests/test_patronus_motd.py`,
  `tools/vmtest/scenarios/installed_firstrun.py`, `ci/embedded-aarch64/ax1800/qemu-gate.sh`, `ci/embedded-mips/slate/qemu-gate.py`
  (they assert the strings); `ci/embedded-*/assemble.sh` PAM comment lines; `docs/THREAT-MODEL.md` ("standard tier", "embedded
  tier", T11, T22, T35, B9), `docs/ISO-INSTALL.md` (Embedded tier section), `docs/embedded-routers.md`, `docs/router-tier-ui.md`
  (title "Router tier"), `docs/design/init-parity.md`, `SECURITY.md` L48, `CI-TRIGGERS.md`, workflow names
  (`embedded-aarch64.yml` name "Embedded tier aarch64", `embedded-router-guards.yml`, `kernel-track.yml` comments, `rust-ci.yml`
  "full tier of a branch push" is a CI notion and must NOT be renamed), `ci/changelog.py` category "Router tier (embedded
  images)", `ci/embedded-openwrt/{README.md,kernel-track.sh,publish-pins.py}`, `live-iso-*.yml` image names `patronus-server-*`,
  `zfs-kernel-lag.py` ("standard/full tiers"), `site/site.json`, dashboards/Rustinion labels that show tier names, release notes and the
  parity matrix `~/.ctg/state/patronus-parity-matrix.md`.
- horcrux: `docs/ROLES.md` (add row), `docs/ISO-BUILDS.md`/workflow list (new variant), `docs/THREAT-MODEL.md` (T9/T10 get
  an "Occlumency" column), `docs/INSTALLATION.md`, `docs/ISO-INSTALL.md`, `site/site.json`, `README.md` feature list, installer
  `liveinst` role page, `FEATURES.md`/`COMPARISON.md`.
- memory notes `project-horcrux.md`, `project-patronus.md` (the "embedded tier" and image-name wording) and the owner-facing skills.
Rule when it lands: keep the old strings for one release as aliases in the banner (`Patronus Full (full tier)`), and change
the asserting tests in the same commit.

## 11. In-place conversion: Horcrux -> Occlumency role (and back)

One command per product, same engine as section 12: `horcrux role convert occlumency [--dry-run|--apply|--resume]`,
`horcrux role rollback`, `horcrux role convert server` (reverse). Driven by the normal update path: the tool is a package
(`horcrux-convert`) shipped by emerge; the role content is the `@horcrux-occlumency` set pulled in by the convert (`emerge
--usepkgonly` from the binhost). No new image.

### 11.1 Preflight (read-only, runs anywhere, machine-readable JSON + text)
Checks, each `ok|warn|block` with a reason: CPU virtualization + VT-d/AMD-Vi **enabled** and interrupt remapping (from
`dmesg`/`/sys/class/iommu`); TPM 2.0 present, PCR banks, event log; UEFI vs BIOS, Secure Boot state/own keys, shim/grub path;
kernel config (`/proc/config.gz`/dist-kernel) against the role fragment (what is missing, can the dist-kernel rebuild with
it); disk layout (ZFS root? boot environments present? `/boot` space for a second kernel?), encryption state; **isolatable
devices**: for every NIC/USB/audio/NVMe, its IOMMU group and co-members (blocked if shared with a host-needed function);
conflicts: guests with host-only dependencies (macvtap on a NIC the host will give away, `hostdev` already bound), containers
that bind host services (Incus/Podman publishing on host ports), storage (Ceph/NFS clients using a NIC that moves), network
config (host IP on the NIC to be claimed; the *management path used by this very session* is detected and marked
**self-cut risk**), cluster membership and quorum margin, available RAM for service VMs, firmware (BIOS settings that must change: reported, never changed).

### 11.2 Dry-run report with go/no-go
Prints: verdict (`GO`, `GO-WITH-WARNINGS`, `NO-GO` + the blocking items), the **exact change list** (packages added/removed,
files written/removed, kernel fragment, devices claimed by which service VM, guests adopted as which domain, the network
the host will lose, services stopped, reboots needed), expected downtime per guest, and the rollback ("boot environment
`pre-convert-<ts>`"). The report is saved in the state dir and the apply refuses if the machine changed since (hash of inputs).

### 11.3 Staged conversion (each stage idempotent, resumable, logged)
1. **Snapshot**: ZFS boot environment `pre-convert-<ts>` (pinned: `horcrux:pin=yes`), plus a snapshot of guest datasets and a
   copy of `/etc/horcrux`; arm the timed rollback (below). 2. **Stage packages**: emerge the role set into a *new* BE
   (`horcrux-be create convert-<ts>`), never into the running root. 3. **Host hardening** in the new BE (kconfig, sysctl,
   modprobe, vfio claim list, modules lock unit, sshd off *only after* step 6). 4. **Create service VMs** (net first) from
   the role images, **not started**. 5. **Adopt guests** as domains (label chosen by the owner or `untrusted` by default;
   disk, MAC, IP, cloud-init/auth, TPM state kept; they keep their bridge until cut-over). 6. **Cut-over at the reboot**:
   host network/login/apps removed in the new BE; the next boot claims devices, starts the net VM then domains; the host IP
   moves into the management domain (same address, same certs, same login realm so the UI is where it was).
7. **Verify** (guests up, net VM uplink, management reachable, policy engine loaded) and mark the conversion `done`; otherwise rollback.
- **Reboots:** the tool **never reboots**. It stops at `AWAITING-REBOOT`, prints the host and the reason, and records it;
  the reboot is a per-host approval by the owner, then `horcrux role convert --resume` continues after boot.
- **Armed rollback:** before the cut-over a timer (`at`-style OpenRC/systemd-neutral supervisor) re-selects the previous BE as the
  next boot entry if `verify` has not been marked `ok` within a configured window, using GRUB `next_entry`/`fallback` (the
  trial-boot mechanism of boot-environments.md). The cut-over boot is itself a trial boot of the new BE.
- **Full rollback:** `horcrux role rollback` (or the automatic fallback) activates `pre-convert-<ts>`, restores guest dataset
  snapshots *only if* the owner asks (data written during the converted period is kept by default: guest data datasets are
  outside the BE and are not rolled back, per boot-environments.md), re-enables host network config; the state records `rolled-back`.
- **State:** `/var/lib/horcrux/convert/<id>/state.json` (+ report, logs, stage markers, BE names, device claims); the
  node database has a `role` field and `role_history`. The state directory sits on a shared (non-BE) dataset.

### 11.4 Clusters
One node at a time: refuse if removing the node would drop quorum below the margin (`QUORUM-VOTES.md`) or break HA groups;
migrate or HA-relocate its guests first (existing node maintenance, docs/NODE-MAINTENANCE.md), convert, rejoin, then the next
node. A converted node is a **different failure class**: guests with VFIO devices cannot migrate in or out (live migration
off for them); regular guests still do (virtio, shared storage). Mixed clusters are allowed (role is per node and shown in
the node list). The cluster management API address of a converted node moves to the management domain; corosync/cluster
traffic uses a dedicated cluster VNIC in the net VM or a host-owned NIC explicitly listed as `host-owned` (a documented
exception, stated in the dry-run). Cluster payoff: untrusted workloads (CI runners, tenant VMs, disposable build domains)
run in domains with policy-enforced isolation next to HA workloads; policy and templates replicate through the declarative config.

### 11.5 What cannot convert (and why)
Machines with no IOMMU/VT-d or interrupt remapping (isolation claim impossible); NICs/USB controllers in IOMMU groups shared
with host-needed devices (no ACS override); hosts whose **only** network path is the NIC the session itself uses *and* no
out-of-band console exists (the tool refuses without an armed rollback and local/IPMI access); non-ZFS roots (no BE, no safe
rollback: convert to ZFS first, or refuse; XFS installs may pass only with `--no-rollback` which is not offered in unattended mode); Ceph OSD hosts whose data NIC would move; hosts running the only copy
of a router/DNS/DHCP service for the site (convert the Patronus VM or move it first); Apple T2/Surface hardware without a TPM (role `occlumency-lite`, no attestation, flagged); systems with guests that need
host-only devices (e.g. USB passthrough to a host-attached device that sits in the host's USB controller group, resolved by moving the controller to the USB VM).
**Reverse** (`horcrux role convert server`): stop domains' policy enforcement, unbind devices from vfio-pci back to host drivers, restore host network config from the
saved state (or the `pre-convert` BE), re-enable sshd, un-adopt domains to plain guests (same disks/MACs). Reverse uses the same snapshot-first + armed-rollback + no-auto-reboot contract.

### 11.6 Patronus VM hosts and kingscross/azkaban
`patronus convert vm` (adapter on the same engine, section 12) has two cases. **(a) Patronus Full bare metal -> Patronus VM:** needs a second box or a staged window: the engine builds
the host, creates `fw-vm` from the **config export** of the old router, flips cables/WAN NIC passthrough in one armed window
(timed rollback re-selects the old BE and bare-metal Patronus), because an in-place bare-metal-to-VM change cuts the WAN by definition. **(b) azkaban-style (Horcrux host + router VMs, WAN card already passed
through):** the conversion is the *Horcrux -> Occlumency* convert plus a Patronus preset: kingscross-alpha/bravo adopted as
`fw-vm`s (labels `blue`, `service`), dns-alpha/bravo as `dns-vm`s, a `mgmt-vm` created, bridges `lan/wan` kept with the same
names and addresses so VRRP/VIP, DHCP leases (shared WAN MAC/DUID) and DNS are unchanged. Order: convert **bravo's host first** (passive
standby), verify sync and failover, then alpha's (with a maintenance hand-off, HA-MAINTENANCE.md), never both at once. azkaban
also hosts the owner's other guests: they are adopted, **no conversion happens without the owner's reboot approval and a
reboot window**; this study does not touch azkaban.

### 11.7 Test plan (QEMU / nested KVM, CI)
A matrix workflow `convert-matrix.yml` on the rw-man fleet (builds) and the nested-KVM-capable runners: (1) stock
`horcrux-server` image -> `convert occlumency` -> boot -> assert: no listening host sockets, vfio-bound virtual NIC (QEMU
`intel-iommu` + virtio devices bound to vfio inside the L1 guest), net VM routes, adopted guest keeps IP/MAC/auth;
(2) rollback at every stage (kill the process after each stage marker; assert resume or rollback gives the original BE);
(3) failure injection: verify fails -> automatic fallback boot; (4) reverse conversion returns to a passing server test suite;
(5) old-image upgrade path (image from last release -> `emerge @world` -> convert); (6) 3-node cluster, rolling conversion keeps quorum and HA workloads up;
(7) preflight golden outputs on synthetic hosts (no IOMMU, shared groups, non-ZFS). Real VFIO and TPM behaviour cannot be fully
tested nested: a lab-hardware lane (gringotts, via the lab scheduler) covers it once.

## 12. One conversion framework

`<product> convert <target>` is one engine (crate `crates/horcrux-convert`, also used by Patronus through a Cargo dependency;
the repos already share code), per-target **adapters**, and a shared contract:

```
 horcrux  convert occlumency | server | horcrux-from-gentoo | horcrux-from-debian | horcrux-from-proxmox
 patronus convert vm | full           (Patronus VM <-> Patronus Full); embedded: no convert (below)
 phases:  preflight -> plan(dry-run, saved) -> snapshot(BE) -> stage(emerge into new BE) -> apply -> awaiting-reboot -> verify -> done | rollback
 adapter interface: preflight() plan() snapshot() stage() apply(stage_n) verify() rollback(stage_n) describe_changes()
 state: /var/lib/<product>/convert/<id>/state.json (schema_version, from, to, host, inputs_hash, stages[{name,status,ts}], be_names, claims, reboot_needed)
 rollback contract: every stage has an inverse or sits inside a BE; a failed/aborted run always has `rollback` available until `done`; nothing deletes the old BE for 7 days
```

Shared preflight library (`horcrux-convert::preflight`): checks listed in 11.1 as small functions returning `{id, status, evidence, fix_hint}`;
adapters pick which they need; the same list drives the UI wizard and the CI golden tests.

**Other OS -> Horcrux (no reinstall):**
- **Gentoo (OpenRC or systemd), first target:** add `canutethegreat-overlay` and the Horcrux binhost (existing `horcrux-repo-config`
  package), snapshot (ZFS BE if ZFS, otherwise LVM/btrfs snapshot, otherwise refuse), switch profile to the Horcrux profile (keeps the
  init), `emerge --usepkgonly @horcrux-core` (+ `@world` resolved with the usual `-uUND --with-bdeps=y`), enable the firstboot and
  BE hooks, write the answer/profile (`horcrux-profile plan/apply` already does generations with a BE snapshot per apply), and
  adopt existing libvirt/QEMU guests. Conflicts reported: custom USE, masks, package.mask against Horcrux pins, kernel config
  missing ZFS/KVM. No image involved; the same binpkgs as fresh installs. systemd and OpenRC both supported (parity rule).
- **Debian/Ubuntu/Proxmox:** an in-place OS swap is not safe (different libc/package manager); the supported path is
  **migration, not conversion**: install Horcrux on the machine (or a second one) from the stock ISO with the machine profile
  (owner-device-os-conversion skill: stock ISO + `profile.toml`, no per-machine ISO, backup gate, passphrase handling) and move
  guests with the existing Proxmox import (`docs/PROXMOX-IMPORT.md`, "Adopt in place (same ZFS pool, no copy)") or OVF import.
  The engine's role here is **preflight + plan + backup gate + guided checklist + verify**; the destructive reinstall step stays
  a human/agent-run installer step (needs reboot approval and the owner at the BIOS menu where applicable).
- **Horcrux -> Occlumency:** section 11. **Patronus Full -> Patronus VM** and back: 11.6; the reverse restores the saved config export onto bare metal.
- **Patronus Embedded:** **no in-place role change and no convert command.** Embedded devices are flashed with sysupgrade-style signed images (OpenWrt-class flash layout, no KVM, no ZFS BE; rollback is the second
  flash slot/`patronus-flash` recovery steps, which must exist before any flash per the owner's rule). The embedded line keeps `emerge` updates where feasible (owner rule), but not role changes. A Full <-> Embedded change is a reinstall.

## 13. Sources and honest unknowns

Not re-fetched in this session (sandbox without verified web access): cited from knowledge of the primary documents; treat figures as approximate and re-check the URLs before quoting externally.
- Qubes OS architecture: https://www.qubes-os.org/doc/architecture/ ; Qubes architecture spec (Rutkowska, Wojtczuk, 2010): https://invisiblethingslab.com/resources/2010/Software%20compartmentalization%20vs.%20physical%20separation.pdf ; GUI virtualization: https://www.qubes-os.org/doc/gui/ ; Qubes security goals / Xen TCB discussion: https://www.qubes-os.org/doc/security-design-goals/
- Spectrum OS (KVM/cloud-hypervisor, Wayland-based, NixOS-based): https://spectrum-os.org/design.html and https://spectrum-os.org/ ; status: pre-release.
- crosvm and the virtio-gpu cross-domain context: https://crosvm.dev/book/ and https://chromium.googlesource.com/crosvm/crosvm (cross-domain Wayland proxy, `virtio-gpu` contexts, "Sommelier" in ChromeOS).
- Xen vs KVM attack surface: Xen security advisories https://xenbits.xen.org/xsa/ and Linux KVM CVE record via https://www.kernel.org/ ; "Xen hypervisor ~10^5 LoC" is reported in Qubes documentation and papers (e.g. Chen, Noble, "Hypervisor TCB sizes"; Steinberg and Kauer, "NOVA: a microhypervisor-based secure virtualization architecture", 2010) ; **we do not claim a number: M2 publishes our measured count**.
- QEMU hardening: https://www.qemu.org/docs/master/system/security.html ; VFIO: https://docs.kernel.org/driver-api/vfio.html ; Intel VT-d / IOMMU groups: https://docs.kernel.org/userspace-api/iommu.html .
- Whonix design: https://www.whonix.org/wiki/Design . TPM measured boot (UEFI event log, PCR use): https://uapi-group.org/specifications/specs/linux_tpm_pcr_registry/ .
- Local evidence used: horcrux `docs/design/boot-environments.md`, `docs/GPU_PASSTHROUGH.md`, `crates/horcrux-vm/src/gpu.rs`, `docs/THREAT-MODEL.md`, `docs/ROLES.md`, `docs/PROXMOX-IMPORT.md`, `docs/MIGRATION.md`; patronus `docs/HA-HOUSE-ROUTER.md`, `docs/HA-MAINTENANCE.md`, `docs/THREAT-MODEL.md`, `docs/segmentation.md`.
- **Unknown, to be measured:** real TCB line counts for our kernel config; IOMMU grouping and ACS on gringotts and the dGPU laptop; iGPU passthrough feasibility on Raptor Lake; passthrough-NIC forwarding cost and SMT-off cost; nested-KVM fidelity for VFIO.
