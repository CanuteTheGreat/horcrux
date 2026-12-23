# Tasks: every state-changing action

Every action that changes something is a task on the node's Tasks page
(`GET /api/tasks`): power actions, clone, snapshot, rollback, backup, restore,
settings edits (also of a running VM), ISO download / upload / delete, storage pools,
networks (bridges, VLANs, bonds, management, SDN) and host operations.

## Fields (`GET /api/tasks`, `GET /api/tasks/:upid`)

| field | meaning |
|---|---|
| `upid`, `task_type`, `target`, `node` | what, to what, where (`vm-config`, `iso-download`, `vm-clone`, ...) |
| `user` | who started it |
| `status` | `running`, `ok`, `error`, `stopped`, `interrupted` |
| `start_time`, `end_time` | unix seconds (absolute) |
| `started_at`, `finished_at` | the same as ISO 8601 with an explicit offset (`2026-12-22T21:52:34Z`) |
| `duration_secs` | start to end (to now while running) |
| `progress` | 0-100 when the task knows (a download); absent otherwise; 100 when it ended ok |
| `result` | one line: what came of it (`downloaded win11.iso (5.4 GB)`, `applied now: memory; after the next start: cpus`, `failed: ...`) |

Times are absolute. The UI shows them in the browser's own time zone and clock style (12 or 24 hour),
never as UTC, and keeps that for every date it shows (`utils::format_unix_secs`).

## Log

`GET /api/tasks/:upid/log?from=N` returns `{lines, total, running}` from line N on
(`start=N` is the same). While `running` is true, ask again with `from=total`
for the new lines: a live log. Downloads log a line every 5 %.

## Long-running work

* `POST /api/storage/isos/download` answers 202 with the file and `task` (the UPID):
  progress, log and result are on that task. A failed download is an `error` task with the reason.
* Inline actions (clone, power, settings, ...) are tasks that are `running` while the request runs.
* A preview of a settings edit (`PUT .../config?dry_run=1`, `POST .../changes` with
  `"dry_run": true`) changes nothing and is not a task.
* Power actions keep their own handlers; they are only recorded here.
