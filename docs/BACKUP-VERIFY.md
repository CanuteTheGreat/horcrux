# Backups are checked by themselves

## What happens
- **Nightly rolling verify (on by default, also after an update).** Inside a window (default 02:00-05:00 local time) the backups with the oldest
  `verified_at` (never verified first) are verified with the same code as the Verify button (archive SHA-256, unpack, every payload against the
  manifest, `qemu-img check`; for the dedup store every chunk is re-hashed). Per storage a byte budget per night (default 200 GB of payload) decides
  when no NEW verify starts. A verify that has started is never cut off: there is no time limit, the window only decides when a new one may start.
- **Gentle.** The verify runs on a thread of its own in the idle IO class (`ioprio_set` IDLE, nice 19, inherited by its helper threads and by
  `qemu-img`). It does not start while a backup or restore of the same storage runs. After a restart of the service it goes on: the order is
  "oldest verified_at", tonight's byte budget and the last run are in the database. A backup verified less than 20 hours ago is not picked again.
  Limits: a backup that starts while a verify runs is not held back (the verify is in the idle class); on ZFS hosts a verify does not take the
  shared job lock.
- **After a backup job**, a cheap check of the new backup: tar archives must still have the size of the read-back that produced the recorded SHA-256;
  for a dedup backup every chunk must exist, start with the gzip magic, and its gzip trailer (raw length) must match the index (this finds short,
  empty and cut-off chunks for two small reads each; a flipped bit inside a chunk is found by the nightly verify). A backup that fails is marked
  `failed`, the alarm is raised and the JOB is red.
- **The alarm.** A failed verify (either kind) sends one alert through the alert path that job failures use (all notification channels),
  critical: "Backup X of G cannot be restored: <reason>. Make a new backup of G now: `horcrux backup create G` ...". Once per bad backup;
  no repeat unless `repeat_alarm_days` is set. When a newer backup of the guest passes a check, or the bad backup is removed, a closing
  message ("good again") is sent and the alarm is closed.
- **Retention** never deletes the newest GOOD backup of a guest (verified `ok`; when none was verified, the newest that did not fail), whatever the
  keep-* counts say. A failed or never-verified backup is not "good" while a verified one exists.
- **Settings** are in the database (not in a config file) and the same in the web page (Backups > Verify) and the command line:
  `horcrux backup verify-schedule [--enable|--disable] [--window HH:MM-HH:MM] [--budget-gb N] [--after-job-check true|false] [--repeat-alarm-days N]
  [--storage S [--storage-enable|--storage-disable] [--storage-budget-gb N] [--storage-reset]]`, `horcrux backup verify-status`.
- **Status:** `GET /api/backups/verify-status`, `GET|PUT /api/backups/verify-schedule`; Prometheus gauges `horcrux_backup_oldest_verified_age_seconds`,
  `horcrux_backup_verify_failed`, `horcrux_backup_never_verified`, `horcrux_backup_verify_last_run_timestamp_seconds`.

## Offsite copies (S3-compatible targets)
A backup job can copy every backup to an S3-compatible bucket (`copy_to`); see the user manual, "Offsite copies". Archives (none, lzo, gzip,
zstd) and space-saving (dedup) backups (only the missing chunks) are copied in the background after the local backup, resumable, with an optional bandwidth limit; `meta.json` is written last, so a half copy is
never listed. What exists: target test, copy, restore from a target on any node (checksum checked), client-side encryption with a recovery key, retention per target
with object-lock/protection status, and **the nightly check covers the copies**: once per night and target, inside the same window, a cheap check of every
backup at the target (meta.json opens, archive object has the right size, every chunk of a dedup backup is there) and a sampled download with hash
(`verify_sample_mb` per target, default 256). One alarm per damaged copy through the same alert path; the copy is queued again while the local backup exists;
the alarm closes when the next check finds it good. Manual: `horcrux backup target verify ID`, `POST /api/backup-targets/:id/verify`. A second Horcrux node keeps copies in **pull mode** (`backup pull`): the pulled backups are ordinary backups on that node and the local scheduled verify covers them. Not built: pushing to another node. A pool of type `s3` still cannot be a local backup target (`resolve_storage` refuses it); use an offsite target instead.
