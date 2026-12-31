# Editing a running VM: pending changes and hot-plug

A running VM used to answer 409 to any CPU, memory, network or hardware edit. Now each changed field is
classified. What QEMU can take at once is applied (hot-plug), everything else is stored as a **pending** change
beside the current value and applied the next time the VM's QEMU process starts (Stop + Start, or Restart; a
reboot from inside the guest does not count). A stopped VM has no pending edits: it saves at once, as before.

## Field keys

`name`, `cpus`, `memory`, `hardware.<field>` (any top-level field of the VM's `hardware`), `hardware.adv.<field>`,
`hardware.nets.<i>` (one network card; `null` removes it, an index equal to the card count adds one),
`disks.<i>` (a new disk: index equal to the disk count, value `{size_gb, bus, cache, discard, ssd, iothread}`),
`disks.<i>.size_gb` (grow). Off/unset fields are `null` in answers.

## Modes

| mode | meaning |
|---|---|
| `live` | applied to the running QEMU now |
| `restart` | stored pending, applied at the next start |
| `blocked` | refused; `reason` says why (locked VM, shrinking a disk) |

Rules: `name`, the CD-ROM, protection, lock and hookscript are live. `cpus` up is live when the VM was started with
`hardware.adv.max_cpus` (new VMs get it), `memory` up (in steps of 128 MB) when it was started with
`hardware.adv.max_memory_mb`; shrinking is `restart`. A new network card (bridge attach) and a new VirtIO/SCSI disk are
live on i440FX, and on q35 when the VM has spare PCIe ports (`hardware.adv.hotplug_slots`, fixed at start); editing or
removing a card, IDE/SATA disks and everything else are `restart`. A disk grows live; it cannot shrink. When QEMU refuses a
live change at run time the field falls back to `pending` with QEMU's message as `reason`.

## Routes

- `POST /api/vms/:id/changes` body `{"set": {"memory": 4096, "hardware.balloon": true}, "dry_run": false}`.
  `dry_run: true` changes nothing and answers per field `{field, current, new, mode, reason, note, result: "preview"}`: this is
  what a form shows before saving. A real call answers `{dry_run, running, fields, applied, pending_restart, blocked, config}`;
  `result` is `applied`, `pending`, `unchanged` or `blocked`. A blocked field fails the whole call (409), nothing applied.
  An invalid result (max memory below memory, ...) is 422 and nothing is applied.
- `PUT /api/vms/:id/config` (old body) works for running VMs too. Only fields that differ from what the VM runs now are
  edits, so a form sent back whole never reverts a pending value. The answer is the VM plus `apply`
  (`applied`, `pending_restart`, `fields`). `?dry_run=1` previews.
- `GET /api/vms/:id/pending` -> `{running, pending: [{field, current, pending, mode, reason, since, by}], restart_required}`.
  The VM itself shows them under `hardware.adv.pending`.
- `DELETE /api/vms/:id/pending/:field` reverts one field (URL-encode the key), `DELETE /api/vms/:id/pending` all of them.
  Reverting never touches what was applied live. Both answer the new `GET .../pending` body.
- `POST /api/vms/:id/disks` on a running VM attaches a VirtIO/SCSI disk now, other buses wait (pending `disks.<n>`).

At the start the pending values are merged into the VM before QEMU is built and cleared. A value that no longer validates is
dropped (logged) rather than failing the start. Pending survives a restart of horcrux-api. Privileges: as the VM's other
configuration routes (`VM.Config`; `GET` needs `VM.Audit`).

## Real-guest proof

`horcrux-api/tests/vm_pending_e2e.sh` boots a Debian cloud-image guest on a real bridge (q35 with hot-plug slots, and i440FX),
hot-plugs memory, a CPU, a disk and a network card and checks each inside the guest, keeps a restart-only edit pending,
and checks it and the hot-plugged devices after Stop + Start.

## Command line

`horcrux vm set ID --memory 4096` (also `--cpus`, `--name`) sends `PUT /api/vms/:id/config`. For a running VM it prints,
per field, "applied now" or "saved as pending: it applies at the next start of the VM". `horcrux vm pending ID` shows
`GET .../pending`; `--revert FIELD` and `--revert-all` call the two `DELETE` routes. The web page shows the same under
"Waiting for the next start".
