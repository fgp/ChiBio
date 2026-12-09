# Chi.Bio OS — State and data specification (WP 1.2)

On-disk layout, the experiment database (records, checkpoints, run
configuration), the record schema, resume, clock corrections and the CSV
export. The serde types are in `chibio_api::data`, `chibio_api::time` and
`chibio_api::vars`; the database is implemented in
`chibio_control::storage::db` (writers) and `chibio-store-read` (readers,
§14; design and measurements:
[SQLITE-STORAGE-PLAN.md](SQLITE-STORAGE-PLAN.md)). Plan: REFACTORING.md
§5.4.5, §5.4.7, §5.4.8, §5.4.11, §5.5.

Experiment data lives in one SQLite database per experiment. The two
supervisor files in `state/` are UTF-8 JSON with `"schema": 1`
(`data::SCHEMA_VERSION`); readers reject unknown versions. Wall times are
epoch milliseconds (`EpochMs`, JSON integer / SQL INTEGER); experiment times
are seconds (JSON float / SQL REAL).

---

## 1. Layout

The data root `<root>` is `/root/chibio` in production (D7). Every binary
takes `--data-dir` (env `CHIBIO_DATA_DIR`); tests and development runs use
`/root/chibio/dev/<branch>/` or a temp dir.

```
<root>/
  state/
    current_experiment.json             # pointer; absent = no current experiment
    time_confirmation.json              # supervisor (§13)
  experiments/
    2026-12-08T15-30-00_glucose-pulse/  # <created UTC>_<sanitised name>[-n]
      experiment.sqlite                 # the experiment database (§3)
      experiment.sqlite-wal, -shm       # SQLite WAL and shared memory (while open)
      export/                           # CSV exports (written on request)
```

A folder without `experiment.sqlite` (written by an earlier build) is not
an experiment for this version: it is skipped when listing.

* **Folder names** (`data::experiment_folder_name`): creation time as
  `YYYY-MM-DDTHH-MM-SS` in UTC, `_`, the name reduced by
  `data::sanitise_experiment_name` (runs of characters outside
  `[A-Za-z0-9._-]` → one `-`, trim `-`/`.`, ≤ 64 chars, empty →
  `experiment`). On collision append `-2`, `-3`, …
* Devices are identified by the raw `DeviceId` only — never by readable
  names. The slot is never stored as state; only in records.

## 2. Writes and durability

**JSON files** (`current_experiment.json`, `time_confirmation.json`, CSV
exports): write `<name>.tmp` in the same directory, `fsync` it, `rename` to
`<name>`, `fsync` the directory. The supervisor deletes leftover `*.tmp` in
`state/` and in experiment folders at start-up.

**The database** (WAL mode, `synchronous = NORMAL`, automatic WAL
checkpoints off, `busy_timeout` 5 s, `foreign_keys` on):
* Every write is one short transaction (`BEGIN IMMEDIATE`); everything is
  prepared before `BEGIN`, so the write lock is held for milliseconds. A
  process killed inside a transaction leaves nothing of it.
* Commits are not fsynced. The **supervisor's durability tick**
  (`wal_checkpoint(PASSIVE)`, every 15 min: `StorageConfig.wal_checkpoint_interval_s`,
  supervisor `--wal-checkpoint-interval`; user, 2026-12-09, to cut flash
  writes) makes every process's commits durable; a power cut loses at most
  the commits since the last tick (≤ 15 min of records and controller
  checkpoints). A reactor checkpoints the WAL itself after its forced
  commits (start, stop, leave, shutdown) and at the same 15-min interval, in
  case the supervisor's tick is missing. The WAL holds about 15 min of
  commits between ticks: ≈ 3.4 MB for four reactors at the standard data
  rate (SQLITE-STORAGE-PLAN.md §16), far below the 64 MB alert of §13. At the end of an experiment and at the supervisor's shutdown, a
  `wal_checkpoint(TRUNCATE)` empties the WAL; a busy result (a reader or
  writer in the way) is retried (3 attempts, each waiting up to the busy
  timeout) and then tolerated: the passive checkpoint has made the commits
  durable, the WAL is truncated at the next end or start.
* `create_experiment` builds the database as `experiment.sqlite.tmp` (with a
  rollback journal, fully synced), then renames it into place and syncs the
  folder: a database either exists complete or not at all.
* Opening: `application_id` must be `0x43484942` ('CHIB') and `user_version`
  supported (migrations run in the supervisor, which opens first: also for an
  ended experiment, on its first `set_experiment_notes`; read-only readers and
  reactors accept every version from 1 up to the current one and must not
  assume the newer columns); the
  supervisor runs `quick_check` when it opens the current experiment.

**Ownership by rows:** the **supervisor** writes the `experiment` row and
`devices.name` (and the JSON files and `export/`). A **reactor process**
writes only rows of its own device: its `devices` row (at its first start,
which is the join), `run_config`, `scripts`, `records`, `sample_values`,
`segments`, `checkpoints`; `variables` rows are shared and only inserted.
One process per device (`chibio_rpc::reactor_lock`).

Readers (CSV export, `records()`, the web service's history, `sqlite3`,
Python) open the database read-only and keep their transactions short: a
long-open read transaction keeps the WAL from being reset, so it grows
(DEVELOPMENT.md). The rules for the code readers are in §14.

## 3. Experiment files

### 3.1 `state/current_experiment.json` — `CurrentExperimentFile`
```json
{ "schema": 1, "folder": "2026-12-08T15-30-00_glucose-pulse", "set_at": 1796743800000 }
```
Written by `create_experiment`, deleted (then directory `fsync`) by
`end_experiment` step 4. If missing **or unreadable**, the supervisor scans
`experiments/*/experiment.sqlite` for the newest (by `created`) with
`ended IS NULL`, uses it, rewrites the pointer and logs the fallback. No
candidate → no current experiment.

### 3.2 The experiment database (`experiment.sqlite`, schema version 2)
The schema is `storage::db::schema::SCHEMA_V1` plus `MIGRATIONS` (a new
database is created as version 1 and migrated at once, so each later change
is defined once; commented SQL; tables
`STRICT`). In short:

| Table | Content | Written by |
|---|---|---|
| `experiment` | one row: `folder`, `name`, `created`, `created_clock`, `ended`, `notes` (v2) | supervisor |
| `devices` | `dev` (integer key), `device_id`, `name`, `joined_at` (`NULL` = named but never started) | reactor (join), supervisor (`name`) |
| `run_config` | per device: `first_start`, `initial_values` (JSON, always `{}` since B1) | reactor, once (at the join) |
| `scripts` | per device and script: `name`, `origin`, `sha256`, `source` | reactor, once |
| `records` | the record stream (§6): `seq`, `kind`, times, `segment`, `slot`, `source`, `event`, `data` (JSON) | reactor |
| `variables` | `var` (integer key) per (`name`, `type`) | any, insert only |
| `sample_values` | one row per value of a sample record (`dev`, `seq`, `var`, `value`) | reactor |
| `segments` | per segment: `tentative`, `gap_s`, `true_resume_wall`, `unresolved` (§6.3) | reactor |
| `checkpoints` | the controller checkpoint (§5), one row per device, overwritten in place: `dev` (primary key), `written_at`, `last_record_seq`, `data` (BLOB: zlib-compressed JSON of the whole checkpoint) | reactor |

Schema history (`PRAGMA user_version`):
* **1** — the initial schema.
* **2** — `experiment.notes TEXT NOT NULL DEFAULT ''` (free text, at most
  64 KiB of UTF-8, set by `ControlService::set_experiment_notes` while the
  experiment is current and after it ended; docs/UI-BACKEND.md B7) and the
  index `records_t_exp (dev, t_exp)` for range queries (B4).
* **3** — `checkpoints` is one row per device, overwritten in place, with
  the compressed checkpoint in one BLOB column (§5; was: the newest two
  checkpoints per device as `seq`, `run`, `vars`, `script_state` text
  columns). The migration converts the newest checkpoint per device that
  parses (if none parses, the newest one's texts are kept in the new
  container and a resume refuses it, as before). `chibio-store-read` reads
  versions 1, 2 and 3. The data inside the blob is not versioned by
  `user_version` but by its own `schema` fields.

View for analysis: `samples` (one row per sample value with readable names
and the clock corrections applied; unresolved segments left out).

The experiment metadata (`ExperimentFile` in the API) is read from
`experiment` and `devices`: `devices` lists the joined devices (non-null
`joined_at`) in join order, `reactor_names` every named device. `created`
is trusted time: `create_experiment` requires `Synced`/`UserConfirmed`, or a
`confirm_time` that it applies first.

### 3.3 Run configuration
Written once, at the join of the device to the experiment, in the
same transaction as the first records and the first checkpoint: the scripts
(`name`, `origin` = `inline` or `library:<path>`, `sha256` lowercase hex,
`source`), `first_start` (the join time) and `initial_values` (obsolete,
`{}`). Activations in the same experiment reuse the snapshots; library
edits are ignored (D18). The
database refuses a second run configuration for a device, and a script row
whose hash does not match its source.

## 4. Experiment time and segments

* **`t_exp`** (seconds) is the elapsed time of the reactor run since its
  first start, including stopped periods and downtime when known. In a
  running process it is `t_exp = base_exp + (mono_now − mono_base)`.
* **Segments.** `segment` starts at 0 at the first start. Every later start
  (after stop) or resume (after a process/HAL/device restart) opens segment
  `n + 1`. Segments only matter for clock corrections.
* At a **start or resume** with checkpoint values `elapsed_s` and
  `last_commit_wall`, and the supervisor's trust state:
  * trusted and `wall_now ≥ last_commit_wall`: `gap = wall_now −
    last_commit_wall`, `base_exp = elapsed_s + gap`, segment not tentative;
  * otherwise (Unconfirmed, or wall clock before `last_commit_wall`): `gap =
    0`, `base_exp = elapsed_s`, **segment tentative** (`t_tentative = true`
    on all its records). If the previous segment was still tentative, it
    becomes unresolved (§6.3).
* Within one process, a stop → start needs no gap computation (monotonic
  time continues), but still opens a new segment.
* Timers (§5 of SCRIPTING.md) are kept in `t_exp`, so `ev.dt` includes the
  gap when it is known and assumes 0 when not.

## 5. Checkpoints

### 5.1 Contents (a `checkpoints` row)

One row per device (`dev` is the primary key), overwritten in place by the
reactor's commit.

| Column | Type | Content |
|---|---|---|
| `dev` | | the device |
| `written_at` | epoch ms | wall time of the commit |
| `last_record_seq` | | the last record committed with it: every record up to it is in the database |
| `data` | BLOB | the zlib (deflate) compression of the JSON object `{"run", "vars", "script_state"}` (`CheckpointData`; `chibio_store_read::checkpoint`), described next |

The parts of the JSON object:

| Key | Type | Content |
|---|---|---|
| `run` | `RunCheckpoint` | the **active set** (`active`: names of the active scripts), `last_runs` (per script and handler: the last run's `t_exp`, for `ev.first`), `elapsed_s` and `last_commit_wall` (taken at the same instant), `last_commit_trusted`, `segment`, `segment_tentative`, `unresolved_segments`, `last_flushed_seq` (= `last_record_seq`), script timers (including queued named events: `TimerState.event`, SCRIPTING.md §3.6), script health (`failed` persists), resources owned by `manual` |
| `vars` | `VarsFile` | every `persist` variable (the `persist` and exported values with `persist: true`): desired raw outputs, calibration (`od.*`), exported and option values |
| `script_state` | `{script: ScriptStateFile}` | the committed `persist` and `state` maps of each script |

The standard run's checkpoint is about 3 KB of JSON and 1.3 KB compressed, so
the row fits in one page: overwriting it dirties one page. Because the
database does not show it in clear text any more, **`chibioctl checkpoint
<device> [--experiment F] [--data-dir D]`** prints a device's decoded
checkpoint as JSON (read-only, no supervisor needed; the device is an ID, or a slot or name
when the supervisor is up).

The UI history is not stored: it is rebuilt from the sample records (§8).

### 5.2 Write
A checkpoint is committed **together with the pending records**, in one
transaction (records → `sample_values` → `segments` → checkpoint), by
`INSERT … ON CONFLICT (dev) DO UPDATE`: the device's one row is overwritten
in place, nothing is inserted and deleted. The row is all or nothing inside
the transaction, so there is no second checkpoint to fall back to and none is
needed: the only way it can be unreadable is a bug in the writer (§5.4).
Records and controller state are always consistent: every flush carries a
checkpoint when the state is dirty.

The snapshot is taken under the store lock and from the scripts' committed
states (never from a handler's working copy), so it is consistent.

### 5.3 When
* **Dirty marking:** any completed handler run, any variable write through
  the API, any lifecycle or ownership change, calibration.
* **In every commit while dirty:** the records are committed every
  `flush_interval` (60 s, §7) and that commit carries the checkpoint when the
  state is dirty (user, 2026-12-09: one commit instead of two, one page for
  the checkpoint instead of a fresh row and a deleted one; there is no
  separate checkpoint interval). The first checkpoint after a start or resume
  is written at once.
* **Consequence:** after a crash of the reactor process the run resumes from
  the last commit (≤ 1 min old); after a power cut from the last durability
  tick (≤ 15 min old, §2): script `state`, timers and desired outputs roll
  back to it, so a script may repeat what it did in those minutes (e.g. a
  dilution step), but the records and the checkpoint always agree. A clean
  shutdown or restart loses nothing (forced checkpoint).
* **Immediately** (D20), regardless of the limit: run start, run stop,
  `leave_experiment`, clean shutdown (SIGTERM). These are made durable at
  once (§2).
* Not while `Idle` outside an experiment (manual-only reactors write no
  state).

### 5.4 Load (process start, or `join_experiment` of a known run)
In one read transaction: the device's `devices` row, `run_config` and
`scripts`, its checkpoint row, `max(seq)` of its records and its `segments`.
1. Decompress and parse the blob (the `schema` fields must be known). The
   `resume` event carries `checkpoint_seq` = the checkpoint's
   `last_record_seq` and `fallback: false` (kept for the event's shape).
2. The row exists but does not decode (not zlib, not the expected JSON,
   unknown schema): do not resume, `Idle {error: "the checkpoint cannot be
   decoded (…)"}`; the database is left untouched (`DbError::BadCheckpoint`).
   There is no fallback to an older checkpoint (versions 1 and 2 had one;
   the `checkpoint_fallback` event is no longer written, but old databases
   may contain it).
3. No `run_config`: a fresh reactor in this experiment.

Changing `RunCheckpoint`, `VarsFile` or `ScriptStateFile` needs `serde`
defaults for new fields: a checkpoint written by the previous build must
still decode at the first resume after an upgrade.

## 6. Records

### 6.1 Schema — `Record`
```json
{ "seq": 18342, "kind": "sample", "values": {"cycle.od": 0.512, "temp.ir": 37.02},
  "source": "cycle", "slot": "M0", "t_wall": 1765180800123, "t_exp": 86400.12,
  "t_tentative": false, "segment": 3 }
{ "seq": 18343, "kind": "event", "event": "script_failed", "data": {"script": "light", "error": "…"},
  "source": "runtime", "slot": "M0", "t_wall": …, "t_exp": …, "t_tentative": false, "segment": 3 }
{ "seq": 18400, "kind": "clock_confirmed", "gap_s": 5321.4, "true_resume_wall": 1765185000000,
  "source": "user", "slot": "M0", "t_wall": …, "t_exp": …, "t_tentative": false, "segment": 3 }
{ "seq": 18401, "kind": "clock_unresolved", "source": "runtime", "slot": "M0", …, "segment": 2 }
```
* `seq`: per device and experiment, from 1, strictly increasing, no gaps in
  what is written (the database refuses a non-contiguous commit). The next
  `seq` after a resume is the device's `max(seq) + 1`.
* Stored in `records` + `sample_values` (§3.2); the API type is the JSON
  shown here. A record the database can never store (a non-finite `t_exp`,
  `gap_s` or float value) is replaced by a `record_dropped` event
  (`{error}`) with the same `seq`.
* `slot`: the current slot when produced (`null` if absent).
* `source`: script name, `runtime`, `manual`, `hal` (HAL-originated events),
  or for `clock_confirmed` the time source (`ntp`/`user`).

### 6.2 When records are produced
* **Samples:** after every completed handler run, one `sample` with
  `source` = the script, containing every `record`-flagged variable
  (exported, raw and sensor). A script's `record(#{k: v})` adds a sample with
  keys `<script>.<k>`. Manual measurements during a run add a `manual`
  sample. No samples while no run is active.
* **Events** (`data::events`):

| `event` | `source` | `data` |
|---|---|---|
| `joined` | runtime | `{scripts: {name: sha256}}` |
| `script_activated` | runtime | `{script, by: "user"}` |
| `script_deactivated` | runtime | `{script, by: "user" \| "self" \| "failure" \| "experiment_end", released}` |
| `resume` | runtime | `{checkpoint_seq, data_seq, gap_s \| null, fallback}` (`fallback` is always false since schema 3) |
| `checkpoint_fallback` | runtime | `{bad_seq, used_seq, error}` (schemas 1 and 2 only: no longer written) |
| `record_dropped` | runtime | `{error}` (replaces a record the database refuses) |
| `script_error` | script | `{handler, error, consecutive}` |
| `script_failed` | runtime | `{script, error}` |
| `state_field_dropped` | runtime | `{script, field}` |
| `ownership_changed` | runtime | `{resource, from, to}` (owner strings) |
| `device_unavailable` | runtime | `{state, reason}` |
| `device_ready` | runtime | `{slot, boot_epoch}` |
| `slot_changed` | runtime | `{from, to}` |
| `outputs_reapplied` | runtime | `{boot_epoch}` |
| `heater_locked` / `heater_unlocked` | hal | the `HeaterLock` / `{}` |
| `variable_set` | manual | `{name, value, old}` (API writes) |
| `clock_discrepancy` | runtime | `{delta_s}` |
| `script_log` | script | `{level, message}` (warn/error only) |

### 6.3 Clock corrections (§5.5)
* While a segment is tentative, its records carry `t_tentative: true`, with
  `t_wall`/`t_exp` computed on the zero-gap assumption. **Timestamps are never
  rewritten.**
* When the supervisor reports the clock trusted (NTP sync, or
  `confirm_time`), each reactor process with a tentative current segment `s`
  computes `true_resume_wall = trusted_now − (mono_now − mono_at_resume)`,
  `G = true_resume_wall − last_commit_wall_before_resume` (seconds, may be
  negative), shifts `base_exp` by `G`, appends `clock_confirmed {gap_s: G,
  true_resume_wall}` with `segment = s` and `source = ntp|user`, and marks the
  segment non-tentative. Records written afterwards have `t_tentative:
  false`.
* Earlier tentative segments (several restarts before confirmation) get one
  `clock_unresolved` record each (with their `segment`), written when the
  next tentative segment opens.
* **Readers** (exporter, UI history, analysis): for a record with
  `t_tentative: true` in segment `s`, add `gap_s` of the `clock_confirmed`
  record of segment `s` to `t_wall` (× 1000) and `t_exp`; if the segment is
  unresolved (or not yet confirmed), keep the values and flag them.
* If NTP corrects the clock after a user confirmation, the supervisor logs
  a `clock_discrepancy` event via the reactors; no data is rewritten.

## 7. Records on disk

Records are buffered in memory and committed every `flush_interval` (60 s,
D21), with the checkpoint when it is dirty (§5.3), at the join, at the end of the experiment, at a resume
and on clean shutdown. (Activations and deactivations do not force
one: the active set reaches the next periodic commit.) A commit that fails (e.g. busy timeout) is
rolled back, the batch stays in the buffer and is retried at the next
commit: nothing is lost unless the process dies meanwhile. Records buffered
but not committed at a crash are lost (≤ one flush interval); commits since
the last durability tick are lost on a power cut (≤ 15 min, §2).

`records()` (the RPC) serves the newest records from memory and older ones
from the database.

## 8. UI history (`ReactorControl::history`, in memory)
* One `HistoryPoint` per sample record (numeric values only), including
  `t_exp`, `t_wall`, `t_tentative`, `segment`.
* When the history reaches 200 points it is downsampled as in the legacy
  `downsample`: keep the last 10 points as they are and resample the rest
  to `round(len / 2) − 1` points at evenly spaced `t_exp` (nearest point).
* Known clock corrections are applied in place.
* Not persisted: when a run is reopened, it is rebuilt from the device's
  sample records (read in pages), with the corrections of the `segments`
  table.

## 9. Resume (reactor process start-up)
1. The supervisor passes the current experiment (`join_experiment`), or none.
2. Load the run configuration and the checkpoint (§5.4); load the
   snapshotted scripts; restore calibration and raw configuration values;
   rebuild the history and the recent-record tail from the records.
3. Wait in `WaitingForReactor` until the HAL reports the device Ready (any
   slot). Never wait for the clock.
4. A device that has joined the experiment (it has a run configuration)
   always resumes: open a new segment (§4), write a `resume` event,
   re-apply the desired outputs (acquire leases first), and start the
   scripts of the checkpoint's active set (docs/SCRIPTING.md §8: ownership
   claimed and timers scheduled, the activation check does not run again;
   `persist` and `state` restored). Without a checkpoint nothing is active.
   A device that has not joined goes `Idle`.

## 10. CSV export (`ControlService::export_csv`, `chibioctl export`)
* Read from the database in one read transaction per export.
* `<experiment>/export/notes.txt` holds the experiment's notes (UTF-8, empty if
  there are none), written atomically with every export, so they travel with
  the data.
* One file per joined device: `<experiment>/export/<label>.csv`, where `<label>` is
  the readable name sanitised like folder names, or the device ID; written
  atomically. A second run overwrites it.
* Rows: one per `sample` record, in `seq` order, with corrections applied.
* Columns, in order: `reactor` (readable name or device ID), `device_id`,
  `seq`, `time_utc` (ISO 8601 with milliseconds and `Z`), `t_wall_ms`,
  `t_exp_s`, `t_exp_h`, `segment`, `tentative` (`1` if the timestamp is
  still uncorrected, else `0`), `slot`, `source`, then one column per value
  key found in any sample, sorted by name. Missing values are empty cells.
* Rows of unresolved segments are skipped unless `include_unresolved`
  (then `tentative = 1`).
* `,` separator, `.` decimal point, `\n` line ends, RFC 4180 quoting.
* No compatibility with the legacy CSV format (D12).

---

## 11. Notes from the storage implementation (WP 3.2a, `chibio-control::storage`; updated for the database)

Decisions where the text above left room:

* A `current_experiment.json` that names an experiment that is already
  `ended` is the trace of an interrupted `end_experiment` (§3.1): the pointer
  is deleted and there is **no** current experiment (no fallback scan).
* Values in `sample_values` keep their type: variables are keyed by
  (`name`, `type`), so a bool stays a bool (stored as 0/1) and an int an
  int.
* CSV: if two devices of an experiment sanitise to the same file label, the
  later ones get `-<device id>` appended; a device without data gets a
  header-only file; requesting a device outside the experiment is an error.

## 12. Notes from the coordinator (WP 3.2b, `chibio-control::coordinator`)

Decisions where the text above left room (module docs of `coordinator` have
the details):

* **The join needs a trusted clock** (`ClockUnconfirmed` otherwise). The
  zero-gap rule cannot express "t_wall wrong but t_exp right" for a run that
  has no earlier commit, and a user is present (as for `create_experiment`).
  Later starts and resumes never wait for the clock.
* **Order of the join:** load and validate the scripts, open the stream,
  write the `joined` record, start the host (every script inactive), *then*
  commit the run configuration, the records and the first checkpoint in one
  transaction. A join that fails leaves nothing behind (the buffered records
  are discarded), so the configuration can still be fixed. Activation and
  deactivation write `script_activated` / `script_deactivated` records and
  mark the state dirty: the active set goes into the next checkpoint on the
  normal interval (no extra checkpoint).
* **Real gap only if** the clock is trusted, the checkpoint's segment was not
  tentative and `wall ≥ last_commit_wall`. Otherwise zero gap, tentative
  segment anchored at the checkpoint's `last_commit_wall`; while tentative,
  `t_wall = last_commit_wall + (mono − mono_at_resume)` (so `gap_s` corrects
  `t_wall` and `t_exp` alike). A previous tentative segment becomes
  `clock_unresolved` when the next tentative one opens.
* **Segments open only at resumes.** Deactivating and activating scripts
  within one process does not open one; `t_exp` runs through.
* **Pause (device Faulted/Absent, HAL down) does not open a segment**; time is
  continuous in the process. `device_unavailable` / `device_ready` mark it.
* **No checkpoint, but a run configuration and records** (cannot be written
  by this version, since the first start commits all three together): the
  last record is the time base; the run does not resume (the lifecycle is
  unknown) but can be started.
* **Samples** are written after every *successful* handler run (a failed run
  has rolled back its `state`); manual measurements during an active run add
  a `manual` sample (`manual.od`, `manual.od_raw`, `manual.fp_*`,
  `manual.<band>`, `temp.*`).
* **Clean shutdown** keeps the active set in its final checkpoint (the
  resume starts the same scripts without running their checks), and stores the desired outputs and `manual`
  ownership from *before* the scripts stopped, so the resume re-applies them.
* **Joined, waiting for the device** (resume pending): calibration and raw
  configuration values (`od.*`, `pump*.period`, …) are restored at join and
  written into the next checkpoint; everything else is carried over from the
  loaded checkpoint.
* The readable name is re-read from the database every 30 s.

## 13. Notes from the supervisor (WP 4.2, `chibio-supervisor`)

* **`state/time_confirmation.json`** (supervisor-owned, new):
  `{"boot_id": "<kernel boot ID>", "confirmed_at": <epoch ms>}`, written
  atomically by `confirm_time`. A supervisor restarted within the same boot
  starts `UserConfirmed` again (the system clock it set is still valid); a
  different boot ID is ignored.
* **Start-up order:** leftover `*.tmp` in `state/` and experiment folders are
  deleted, the current experiment is resolved (a missing or corrupt pointer
  is rebuilt by the scan of §3.1) **before** any reactor process starts, so
  the reactors' own `join_current` reads a valid pointer.
* **Joined devices** are the database's `devices` rows with `joined_at`
  (written by the reactor's first commit). The supervisor's cached copy is
  re-read when a reactor reports `joined`, at start-up, at `end_experiment`
  and at `export_csv`.
* **Durability tick:** the supervisor runs `wal_checkpoint(PASSIVE)` on the
  current experiment every `--wal-checkpoint-interval` (900 s; and logs an error when the live WAL, frames
  in use after the checkpoint, exceeds 64 MB: a reader holds it up; once, and
  again after a recovery), opens (and `quick_check`s) it at start-up,
  and truncates the WAL at `end_experiment` and at its shutdown (after the
  reactors stopped).
* **`end_experiment`** fails (the experiment stays current) if a reachable
  reactor's `leave_experiment` fails; an unreachable one (process down) is
  skipped. Then: complete `devices`, mark `ended`, delete the pointer.
* **Clock trust** (§5.5 of REFACTORING.md): the "wall clock earlier than the
  newest `last_commit_wall`" check reads the newest checkpoint of every
  device (all experiments at start-up, the current one every 60 s; the
  checkpoints are decoded for it, `chibio_store_read::checkpoint`) and only blocks the transition *to* `Synced`; once trusted, the state
  stays trusted for the life of the process. `confirm_time` while trusted
  changes nothing (it returns the status). The `clock_discrepancy` after a
  user confirmation is logged by the supervisor; no `clock_discrepancy`
  record is written into the reactors' data streams (no RPC carries it).

## 14. Readers: `chibio-store-read` and the reader rules (docs/UI-BACKEND.md B4)

The read code of the CSV export and of the reactor's record queries lives in
the small crate `crates/chibio-store-read` (dependencies: `chibio-api`,
`chibio-clock`, `rusqlite`), so that `chibio-web` can open experiment
databases without linking the control runtime. `chibio-control::storage::db`
re-exports it (`DbReader`, `DbError`, `SegmentInfo`, ...) and
`chibio-control` writes through its own handles (`SupervisorDb`,
`ReactorDb`). The crate has: `DbReader` (experiment row, devices, records
with filter and direction, segments, run configuration, the decoded
checkpoint of a device: `checkpoint()`), the checkpoint codec (`CheckpointData`,
`encode_checkpoint`, `decode_checkpoint`; zlib via `flate2` with the pure-Rust
`miniz_oxide` backend, no C dependency), `ClockCorrections`
(§6.3), and `history_range`.

**`history_range(db_path, device, names, from_t_exp, to_t_exp, max_points)`**
cuts `[from_t_exp, to_t_exp]` (corrected experiment seconds) into
`max_points` equal buckets (1–10 000) and returns for each requested
variable, per non-empty bucket, `min`, `max`, `mean`, the sample count `n`,
the mean corrected `t_exp`, and the flags `tentative` (some sample's time is
still uncorrected) and `unresolved` (its segment is marked
`clock_unresolved`); samples of unresolved segments are included, flagged.
Numeric values only (float, int, bool as 0/1). The result also carries
`db_last_seq` (the highest `seq` of the device in the database) for joining
with the live stream. The path is `ExperimentInfo.db_path` (supervisor).
A `device` argument selects whose `t_exp` axis is meant: each device has its
own.

**Reader rules** (every long read must follow them; the reactor and the
writers never wait for a reader, but a careless reader keeps the WAL from
being reset and it grows until the disk is full):
* **Chunked and materialised.** A long read runs as a sequence of short
  statements (`history_range`: 2000 records per chunk, keyset paging on
  `(t_exp, seq)` through the index `records_t_exp`). Each statement is
  executed to completion and its rows collected before the next starts; no
  transaction stays open between statements, and nothing (no HTTP response)
  is ever streamed from an open cursor.
* **A time limit per statement** (5 s by default, `ReadLimits`): a watchdog
  interrupts the statement and the call fails with `DbError::Timeout`.
  Busy waits are 2 s.
* **`user_version` is checked at open**: the application ID must match and a
  newer schema is refused cleanly (`DbError::UnsupportedVersion`); every older
  version back to 1 is read (columns of newer versions are not assumed; the
  `checkpoints` table is read in its schema-1/2 form, as text columns, or
  its schema-3 form, as a compressed blob, according to `user_version`).
  A reader that wants a checkpoint uses `DbReader::checkpoint`; raw SQL on
  `checkpoints.data` sees compressed bytes (use `chibioctl checkpoint`).
* **Write access to the experiment folder** is needed even for a read-only
  connection: a WAL database needs its `-shm` file (and for an ended
  experiment the `-wal`/`-shm` files do not exist and are created).
  Everything runs as root on the device.
* **The database lags the reactor by up to 60 s** (flush interval, §7):
  a chart joins the range with the live `records` stream by `seq`
  (`db_last_seq`).
* **Time is corrected time.** `from_t_exp`, `to_t_exp` and the returned
  `t_exp` are corrected by the `segments` table's gaps (§6.3); the raw range
  to scan is widened by the largest gap and filtered exactly.
* The supervisor's durability tick alerts when the live WAL exceeds 64 MB
  (§13), the sign that some reader does not follow these rules.
