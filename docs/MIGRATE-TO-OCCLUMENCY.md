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
horcrux role migrate check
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
horcrux role migrate start --label db=work --label tv=personal --keep-server grafana
```

`work`, `personal`, `vault` (no network at all) and `untrusted` are the choices. `--keep-server` leaves a guest an ordinary
server workload. In the web page you pick the label in the guest list and press **Start**.

What `start` does, in order, and each step can be stopped and resumed: take a pinned boot environment, write a record on a
dataset of its own (`rpool/horcrux-migrate`, outside the boot environment), copy the node database and `/etc/horcrux` as a restore
point, then adopt each guest **in place**. A guest is never re-created, renamed or copied: disks, MAC address, snapshots, backups,
networks, firewall rules, users, rights, backup jobs and schedules are the same rows and the same files. At the end it checks that the
counts and every guest's data rows are identical to before.

**Guests keep running. The host does not reboot. The tool never reboots anything.**

### What this version does not do yet

The strict host (hardened kernel, your network card handed to the network VM, sshd off) is not part of this version; it comes with
the network VM. This version adopts and labels your guests and leaves the host exactly as it is, so you cannot lose access. The check
shows what the hardening step would break (under its own heading) so that you can prepare, and the final line says it again. When the
network VM is in, the hand-over will be tested first and will go back by itself if you do not confirm in time; that part is **not**
built yet.

## 4. Power cut or stopped half-way

```
horcrux role migrate resume      # finishes where it stopped
horcrux role migrate rollback    # or undoes what the run did so far
```

Both are safe to run again. The record is written after each guest, so a cut resumes at the next one.

## 5. The way back

```
horcrux role migrate back
```

or the button **Go back to ordinary guests**. Every guest is an ordinary guest again: same disks, same MAC, same everything.
Changes you made to guests since (more memory, a new guest, new snapshots) are kept: only the record of the adoption (and, once the
network VM exists, a moved network card) is undone. The pinned boot environment from before stays for at least seven days.

## 6. Clusters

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

Handing the card to the network VM is the one step that can cut you off, so it is armed with a deadline (`horcrux-handover arm SECONDS`,
at least 60). If nobody runs `horcrux-handover confirm` from the NEW path before the deadline, the card goes back to the host by itself,
also after a power cut (the state is one file on the migration dataset, checked at every boot before the network starts). The boot menu
entry "no network VM" adds `horcrux.handover=off`: the card is never claimed on that boot. **Tested so far** (fake-root script
`tools/netvm/handover-test.sh`, no hardware): deadline, late confirm, power cut while arming, boot before and after the deadline, boot
menu entry, sysfs rebind. The rehearsal before the move (`horcrux-handover-test NIC [VLAN]`: a second interface with its own MAC on the same VLAN asks for DHCP and the gateway; the host's own address and routes are not touched) was tested in a network-namespace lab (`tools/netvm/handover-probe-test.sh`, run by hand in a privileged container, not yet in a workflow): works, wrong VLAN, untagged vs tagged, no DHCP, silent gateway, no link, no such card, static address. It does not rehearse DNS. **Not tested yet:** the same on a real VM with a real card, "the network VM does not start", and the migration command that arms it. The migration still does NOT move the card.
