# Metrics history

Host and guest graphs read stored history that survives a restart of
horcrux-api.

## Store

`<data dir>/metrics-history.db`: its own SQLite file (WAL, incremental
vacuum), separate from the main database. A file that cannot be opened is
moved aside (`.corrupt-<ts>`) and replaced.

Each series is kept in fixed blob chunks in three tiers:

| tier | resolution | values   | retention (default) |
|------|------------|----------|---------------------|
| 0    | 1 minute   | avg      | 48 hours            |
| 1    | 5 minutes  | avg, max | 14 days             |
| 2    | 1 hour     | avg, max | 90 days             |

Samples of one minute are averaged. A guest with no metric (stopped) writes
nothing, so the series has a gap. The tier-1 `max` is the highest minute
average.

Bounds: `HORCRUX_METRICS_HISTORY_DAYS` (5-minute tier, never below 7) and
`HORCRUX_METRICS_HISTORY_MAX_MB` (default 128). Pruning runs on start and
hourly; series with no data left (deleted guests) disappear with their last
chunk. When db + wal exceed the cap, the oldest chunks of the biggest series
are dropped until the file is under 90 % of the cap.

Writes: collectors call `record` (a mutex-guarded map, no I/O); a task writes
all completed minutes in one transaction per minute. Reads never wait for
that task (queued minutes are overlaid on tier-0 reads).

## Series keys

- Host: `node.cpu.usage` (%), `node.mem.guests|programs|cache|free` (MiB),
  `node.net.rx|tx` and `node.disk.read|write` (bytes/s, physical NICs and whole
  physical disks).
- VM: `vm.<id>.{cpu.usage,mem.usage,net.rx,net.tx,disk.read,disk.write}`.
- Container: `container.<id>.{...same six...}` (cgroup v2 counters).

## Routes (unix seconds everywhere)

- `GET /api/monitoring/history/:metric?from&to&step&agg` -> `[{timestamp,value}]`.
  Without `step`/`agg` and with `from` omitted or within 24 h this is the
  in-memory copy as before; otherwise the store is read with `step` (seconds,
  automatic about 720 points when absent) and `agg` (`avg` default, `max`).
- `GET /api/monitoring/history` -> `{history_days, max_days, persistent,
  series:[{key,first,last}]}`.
- `GET /api/monitoring/history-multi?keys=a,b&from&to&step&agg` ->
  `{key: [[ts,value],...]}` (at most 64 keys, default range 24 h).

On start the in-memory history is seeded from the last 24 hours of the store.
