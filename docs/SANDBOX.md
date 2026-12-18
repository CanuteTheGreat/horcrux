# Horcrux Sandbox

Sandbox launches a disposable Linux desktop from an administrator's golden VM. On the Virtual Machines page, select **Sandbox** to launch the default desktop directly in the Horcrux Console. **Sandbox options** lets you select a preset and override individual settings. Closing the console, powering off the guest, stopping it through the Sandbox API or CLI, or reaching its time limit discards the guest. A manager restart also discards any sessions it finds still running.

## Prepare a Gentoo node

Enable the QEMU backend and Horcrux Console. QEMU needs its D-Bus display module and a supported host video encoder. Enable QEMU's virtfs support if you offer a host folder. The node needs `iproute2`, `nftables`, and IPv4 forwarding for internet-only sessions. Configure IPv4 forwarding through the node's usual sysctl configuration under OpenRC or systemd. Both init systems use the existing `horcrux-api guests stop` and `guests boot` integration. A separate Sandbox service is unnecessary.

Internet-only networking creates a network namespace and veth per launch, with outbound IPv4 NAT. Its nft rules reject traffic to node-local addresses, directly attached IPv4 LAN prefixes, RFC 1918, link-local and other non-public ranges. Add site-routed LAN prefixes, virtual management IPs, or routed cluster networks to `blocked_ipv4`. Set `link_pool` to an unused IPv4 /16 network address and `dns` to a reachable public IPv4 resolver. If a node firewall has a default-drop forward policy, allow outbound IPv4 and established replies for the sandbox veth interfaces (`hxs*`); the sandbox's drop rules run independently of that allow rule. The guest gets DHCP on its private SLIRP segment.

## Build and designate the golden VM

1. On a disposable build machine with QEMU, `qemu-img`, curl and `virt-customize` (libguestfs), provide the Horcrux guest tools Debian package from `ci/build-guest-tools-pkgs.sh` or the Linux tools CD. Build the image:

   ```bash
   tools/sandbox/build-debian-xfce.sh horcrux-guest-tools.deb sandbox-debian.qcow2
   ```

   The recipe verifies the Debian cloud image against its SHA-512 manifest and installs XFCE, LightDM, NetworkManager, the QEMU guest agent and Horcrux guest tools. XFCE automatically signs in to the local `sandbox` user. You can select a different Debian cloud image with `HX_SANDBOX_DEBIAN_URL` and `HX_SANDBOX_DEBIAN_IMAGE`.

2. Create an x86-64 QEMU VM in Horcrux with i440FX and SeaBIOS, a single local qcow2 disk, **no network cards**, a video card, display protocol **none**, and the QEMU guest agent enabled. Set VM Generation ID to `auto` (API `hardware.adv.vmgenid`) for warm launches. Import the built qcow2 from the node's image library using the normal **Import disk** action. Choose a default memory size and CPU count appropriate for the desktop. For example, start with 1 GiB and two vCPUs.

3. Start the VM. Once the desktop is ready, save it with `POST /api/vms/<base-id>/save-state` or the normal **Save state** action. This stops the VM and stores the memory image under the existing guest-power policy, including its encryption requirements. Use a clean desktop without credentials, active sessions or externally attached devices.

4. Set `base` to the stopped VM's ID with `PUT /api/sandbox/settings`. A designated base is read-only through VM management and is skipped by guest-power autostart. Stop active sandboxes and clear the designation before refreshing the base or its saved state.

Every launch gets a qcow2 overlay and fresh VM Generation ID if configured. The node can read the same golden save state for multiple launches, while each guest writes into its own overlay. A missing or stale saved state, a base without a generation ID, or launch overrides that change the memory, CPU topology or shared-folder device cause a cold boot. `start_ms` records elapsed time from launch processing to QEMU and console availability. A cold guest still has to complete its OS boot. `resumed` identifies launches that loaded RAM.

## Launch options and presets

| Option | Default | Effect |
|---|---|---|
| `memory_mb`, `cpus` | Golden VM values | Guest capacity for this launch |
| `network` | `internet-only` | `off` omits the NIC. `internet-only` filters IPv4 egress. `full` gives unfiltered IPv4 NAT when an administrator enables it. |
| `clipboard` | `false` | Bidirectional text clipboard over Horcrux guest tools |
| `share` | None | Name of one administrator-approved read-only host directory |
| `time_limit_secs` | 3600 | Discard the sandbox when the allotted time elapses |
| `startup_command` | None | Runs inside the Linux guest as root through its QEMU guest agent once the agent answers |

The default image exposes a configured share at `/mnt/sandbox`. For a custom image, mount it as guest root with `mount -t 9p -o trans=virtio,ro sandbox /mnt`. The device is read-only on the host side. Configure shares as named absolute paths so Sandbox users can select only directories the administrator has approved.

For example, send this JSON body to `PUT /api/sandbox/settings`. Read the current settings first if updating a node already in use.

```json
{
  "base": "debian-xfce",
  "presets": {
    "offline": { "network": "off", "time_limit_secs": 900 },
    "reference": { "share": "examples" }
  },
  "shares": { "examples": "/srv/sandbox/examples" },
  "max_sessions": 8,
  "max_memory_mb": 8192,
  "max_cpus": 8,
  "max_time_secs": 86400,
  "operation_timeout_secs": 120,
  "allow_full_network": false,
  "link_pool": "198.18.0.0",
  "dns": "1.1.1.1",
  "blocked_ipv4": []
}
```

Launch options override the selected preset, and the preset overrides the node defaults. Set `share` or `startup_command` to an empty string to clear an inherited value.

## API and CLI

Grant `VM.Sandbox` on `/vms` to the users who should be able to launch sandboxes. Each user can manage the sandboxes they launch. Node settings require `Sys.Modify` on `/`. Keeping a sandbox also requires `VM.Allocate` on `/vms`.

| Method and path | Purpose |
|---|---|
| `GET /api/sandbox/catalog` | Defaults, available presets and approved share names |
| `GET /api/sandbox/settings`, `PUT /api/sandbox/settings` | Read and replace node settings |
| `POST /api/sandbox` | Launch with `{"preset":"offline","options":{"cpus":2}}` or `{}` |
| `GET /api/sandbox` | List your current sandboxes |
| `GET /api/sandbox/<id>/console` | Open the launch's Horcrux Console using the browser session |
| `POST /api/sandbox/<id>/keep` | Flatten the live overlay into a persistent VM |
| `DELETE /api/sandbox/<id>` | Immediately stop and discard a sandbox |

```bash
horcrux sandbox start
horcrux sandbox start --preset offline --memory-mb 1536 --time-limit-secs 600
horcrux sandbox list
horcrux sandbox keep <id>
horcrux sandbox stop <id>
```

The CLI prints the console URL. Open it in a browser signed in to the node with the same account. The desktop is served by the node and rendered in the browser.

**Keep this sandbox** retains the VM at its current ID and flattens the disk in place. It remains running, with its current runtime devices until the next VM stop. On the next normal boot, configure any persistent networking or shares through ordinary VM hardware settings. The old sandbox expiry and automatic discard no longer apply.

## Verification

`horcrux-api/tests/sandbox_e2e.py` drives a throwaway QEMU node and opens a headless Chromium console. It reports warm and cold launch times and checks RAM resume, independent guest writes, a routed IPv4 test target and blocked LAN access, read-only share enforcement, keep, console close, guest poweroff, expiry, and startup orphan cleanup.

## Next steps

- Add a Sandbox launch entry to the native desktop client.
- Add Windows golden images.
- Report changes made during a sandbox session.
- Launch sandboxes from the phone clients.
