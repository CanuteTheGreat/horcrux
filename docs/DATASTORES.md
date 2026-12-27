# Named backup directories

Run these commands as root on the Horcrux node. Choose a new path under
an existing directory controlled by the administrator. For mounted storage,
check that the filesystem is mounted before creating the store.

```sh
horcrux datastore create weekly /srv/backups/weekly --compression dedup --comment 'Local weekly copies'
horcrux datastore backup weekly guest1 --protected
```

Creation makes a private directory and registers its name in
`/etc/horcrux/datastores`. Names accept up to 64 ASCII letters, digits,
underscores and hyphens. Keep the hidden `.horcrux-store` file with
the data. Backups check this marker to detect a missing or replaced
filesystem before submitting the job to the local manager.

The default is deduplication. Other compression choices are `zstd`,
`gzip` and `none`. Backup mode defaults to `snapshot`. Use `--mode stop`
or `--mode suspend` when appropriate. The normal CLI login or API key and
backup privileges are required. The manager records the absolute directory
in its backup catalog. Store names are local to this CLI on this node.

## Manage a datastore

```sh
horcrux datastore list
horcrux datastore show weekly
horcrux datastore edit weekly --compression zstd --comment 'Weekly archives'
horcrux datastore remove weekly
```

List and show report whether the directory's identity marker matches.
Edit changes settings for subsequent backups. It does not rewrite existing
archives. Removal unregisters the name even when storage is offline. It leaves
the directory, marker, chunks, archives and manager catalog intact. Keep the
absolute path for recovery. Creation requires a new directory, so it cannot
adopt a previously removed store.
