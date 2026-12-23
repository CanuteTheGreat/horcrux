# Snapshots keep the VM's settings

A snapshot stores the VM's settings (CPUs, memory, hardware: disks, network
cards, firmware, TPM, ...) next to the disk state. Rolling back puts them back.
Pending edits (see VM-API-PENDING.md) are not saved with a snapshot.

## List

`GET /api/vms/:id/snapshots` – each snapshot has `settings_saved`:
`true` = a rollback restores the settings too; `false` = a snapshot from before
this existed: a rollback restores **disks only**.

## Roll back

`POST /api/vms/:id/snapshots/:sid/restore`

```json
{ "restore_memory": false, "restore_settings": true }
```

Both fields are optional. `restore_settings` defaults to `true` (it has an effect
only when the snapshot holds settings).

Answer (200):

```json
{
  "disks": true, "settings": true, "memory": false,
  "summary": "Rolled back disks and settings",
  "settings_note": null,
  "settings_applied": ["cpus", "memory"],
  "settings_pending_restart": []
}
```

* `summary` is plain text for the UI: `Rolled back disks only`,
  `Rolled back disks and settings`, or `Rolled back disks, settings and memory`.
* `settings_note` explains why settings stayed as they are: an old snapshot
  ("taken before settings were saved with snapshots") or `restore_settings=false`.
* On a running VM, hot-pluggable settings apply at once; the others become
  pending changes (`settings_pending_restart`) and apply at the next start.
* A stopped VM restores settings first: if that fails the answer is 409
  "Nothing was rolled back…" and no disk was touched.

## UI

The snapshot list's confirm dialog says whether the settings go back as well,
and the notice after a rollback shows `summary` and `settings_note`.
