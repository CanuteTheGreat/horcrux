# Moving an installed Horcrux to domains, and back (plain guide)

You already run Horcrux and have virtual machines on it. You do **not** need a new image or a reinstall. This page says what
you can do, in the order you would do it.

## 1. The update does not change your machine

Updating Horcrux the normal way (`emerge -vuUND --with-bdeps=y @world`, or the update button) only puts the new programs on the
machine. It never switches anything on. After the update your machine, your guests and your network are exactly as they were.
Whether to move to domains is **your** choice, in the web page or with one command. (The test that proves this is below.)

## 2. Ask the machine first (changes nothing)

Web page: **System > Security role > "on this page"** (`/system/role/migrate`). Console:

```
horcrux secure role migrate check
```

It answers in plain words:

* **Can this machine do it?** `GO`, `GO-WITH-WARNINGS` or `NO-GO` and, if no, the reason and what to do.
* **What will be different.** What changes, and what stays as it is.
* **What will not work the same afterwards**, one line each for PCI and GPU passthrough, USB devices, bridges and network cards,
  containers, storage and cluster membership, each with "because" and "what to do".
* **How long your guests are down**, and how much disk space is needed (with what is free).

Things it says "not possible" for, and why:

| Situation | Why |
|---|---|
| the root is not on ZFS | there is no boot environment, so there would be no safe way back. Move to a ZFS install first |
| containers on the host (Docker, Podman) | never a reason to refuse. The check lists each one by name; it stays exactly as it is and keeps running, the migration does not touch it, and the way back leaves it alone. A container is not a virtual machine and cannot become a domain. Before a later strict mode with no workloads on the host, move it into a VM or keep the server role |
| a guest with two or more network cards | a domain has exactly one |
| taking this node away would break the cluster's quorum | move guests and votes first |
| not enough free space | the restore point and the new boot environment need room |

## 3. Start (when you choose)

Every guest gets a **label**. The default is **UNTRUSTED** (red). Nothing is ever made trusted unless you say so, per guest:

```
horcrux secure role migrate start --label db=work --label tv=personal --keep-server grafana
```

`work`, `personal`, `vault` (no network at all) and `untrusted` are the choices. `--keep-server` leaves a guest an ordinary
server workload. In the web page you pick the label in the guest list and press **Start**.

What `start` does, in order, and each step can be stopped and resumed: take a pinned boot environment, write a record on a
dataset of its own (`rpool/horcrux-migrate`, outside the boot environment), copy the node database and `/etc/horcrux` as a restore
point, then adopt each guest **in place**. A guest is never re-created, renamed or copied: disks, MAC address, snapshots, backups,
networks, firewall rules, users, rights, backup jobs and schedules are the same rows and the same files. At the end it checks that the
counts and every guest's data rows are identical to before.

**Guests keep running. The host does not reboot. The tool never reboots anything.**

### Moving the network card (only when you ask for it)

`start` alone never touches your network card. To hand the card to the network VM as well, say which one and how long you give
yourself to confirm:

```
horcrux secure role migrate start --move-card 0000:00:1f.6 --confirm-within 300 [--vlan 20]
```

(The command is `horcrux secure role migrate`; the plain `horcrux vm migrate` already means "move a VM to another node".) What happens, in order:

1. **Checks first, nothing moves if one fails:** the tools and devices the network VM needs (`setpriv`, `/dev/kvm`, `/dev/vhost-vsock`, `/dev/net/tun`,
   nft, qemu), the network VM image, a working IOMMU for the card (`intel_iommu=on` or `amd_iommu=on` on the kernel line; a changed kernel
   line needs a reboot of yours, the tool never reboots), and a network device on the card.
2. **Rehearsal** (`horcrux-handover-test`): a second address with its own MAC, in a throw-away network namespace on the same VLAN as the card,
   asks for DHCP, pings the gateway and asks the DHCP-named resolver one DNS question. The host's own address and routes are not touched.
   Any "no" refuses the move, in plain words, and changes nothing.
3. **The move.** The card goes to the network VM. The host keeps an address of its own on a small "admin" network (10.99.1.2) behind the
   network VM, and the network VM forwards ssh (22) and the web page (8006) of the **same address you use today** to it. The host's
   firewall lets only ping, ssh and 8006 in from that side.
4. **Your confirmation.** You have `--confirm-within` seconds (at least 60) to run `horcrux-handover confirm` **from the new path** (ssh to
   the same address as before). Only then is the move kept (and enabled for the next boot). If you do not, **everything comes back by itself**:
   the network VM is stopped first, then the card is rebound to its normal driver, then the host's network clients are restarted.

The way back also happens by itself when: the network VM does not start (it gives up early when it crashes three times), the path through
it does not answer, the machine loses power or is reset in the middle of the move (the next boot gives the card back before the network
starts), or you pick the boot menu entry **"handover off"** (`horcrux.handover=off`: the card is never claimed on that boot).
`horcrux-handover status` says what the state is; `horcrux secure role migrate back` also gives the card back.

## 4. Power cut or stopped half-way

```
horcrux secure role migrate resume      # finishes where it stopped
horcrux secure role migrate rollback    # or undoes what the run did so far
```

Both are safe to run again. The record is written after each guest, so a cut resumes at the next one.

## 5. The way back

```
horcrux secure role migrate back
```

or the button **Go back to ordinary guests**. Every guest is an ordinary guest again: same disks, same MAC, same everything.
Changes you made to guests since (more memory, a new guest, new snapshots) are kept: only the record of the adoption (and, once the
network VM exists, a moved network card) is undone. The pinned boot environment from before stays for at least seven days.

## 6. Clusters

Run `horcrux role migrate check` on each node just before draining it. The local manager must see enough online peer votes for a strict majority without this node. If a peer is down in a three-node cluster with equal votes, or live membership cannot be verified, the check refuses. Restore the missing peer or manager and check again.

One node after the other. Guests that need a server node move away first (the check says which). A cluster with some nodes migrated
and some not works meanwhile; a guest with a passed-through device cannot move to or from a migrated node. The rolling procedure
across a real multi-node cluster is **not tested yet**; only the single-node path is.

## What is proven, and what is not

* Unit and engine tests (`crates/horcrux-convert/tests/migrate_*.rs`): a real sqlite file shaped like the node database; the power is
  cut at **every effect** of the migration and of the way back; after each cut `resume` finishes, and separately `rollback` gives back
  the original exactly.
* `tools/vmtest/scenarios/migrate_old_install.py` (workflow `migrate-old-installs.yml`): a **published old image** is installed in a
  nested VM, guests with data are created through its own API, the normal update is run, the machine is checked, migrated and moved
  back, the QEMU process is killed (power cut) at every stage, before and after its effect, and the data of every guest is compared by
  hash before and after. See `docs/OCCLUMENCY.md` for the honest list of legs that have and have not run.

## The way back for the network card (safety net)

Measured in nested VMs on an installed Horcrux (Gentoo, ZFS root, UEFI) with an emulated Intel e1000e card under an emulated IOMMU.
"Seconds without access" is read from a log made by a second VM that logs in over the LAN to the machine's address every half second
(`tools/vmtest/scenarios/migrate_move_card.py`, workflow `occlumency-move-card.yml`; the probe log decides, not the tool's own report).
Nobody touches the machine after the move starts, except the owner's own confirm in the "good" case.

| case | OpenRC | systemd | what happened |
|---|---|---|---|
| good (owner confirms through the network VM) | 29.9 s | not run | the move stays; the brief gap is the card changing hands |
| network VM does not start | 26.0 s | not run | the card is back at once, nothing left behind |
| wrong VLAN | 0.0 s | not run | the rehearsal refuses, nothing moved |
| DHCP dies in the middle of the move | 201.8 s | not run | back by itself once the network VM cannot get an address |
| power cut (QEMU killed) in the middle of the real move | 45.2 s | 30.1 s | the next boot gives the card back |
| owner does not confirm (60 s window) | 40.4 s | 117.6 s | back at the deadline |
| confirmed, then a reboot | 73.2 s | not run | the move is still there, the owner gets in through the network VM again |
| confirmed, then the boot menu entry "handover off" | 98.1 s | not run | the card is back on the host, state `reverted` |

Things the lab found and that are fixed in this version: giving the card back while the network VM still held it hung (the network VM is
stopped first now); a state change right before a power cut was lost on ZFS (the state file and its directory are synced now); the check
at boot was only enabled after the owner confirmed (it is enabled before the move starts now); on systemd, restarting the network clients from
inside the boot job hung the boot (they are restarted without waiting now); the installed image has no `setpriv` (the check refuses the move
with that reason; the package now needs `util-linux[caps]`); a bare `: >` does not clear a sysfs `driver_override` (the card stayed driverless).

**Not tested:** a real card (an emulated one resets cleanly; real cards may not), real switches and VLAN trunks, AMD IOMMU, DNS through
the new path after the move (it is rehearsed before, the path check afterwards pings the gateway), systemd cases other than the two above (the systemd power-cut run was made before the give-back also restarted dhcpcd),
and the boot menu entry on a machine with another boot loader than the packaged GRUB set-up. `horcrux-be` has to be updated (new revision)
for the menu entry to exist on an installed machine.
