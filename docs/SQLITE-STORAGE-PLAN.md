# Plan: SQLite storage for reactor data (2026-12-09)

> **Status: implemented; read docs/STATE.md for what exists.** This is the
> design record. Since then the schema history of §3, §16 and the migrations
> were dropped: there is one schema, created with the database
> (`storage::db::schema::SCHEMA`), `user_version` is checked for equality and
> there are no migrations; `run_config.initial_values` and the
> `checkpoint_fallback` event are gone; the benchmark (`examples/sqlite_bench`,
> `tools/validation/sqlite-s0.sh`) was removed after the decision it served.

Decision (user, 2026-12-09): one shared SQLite database per experiment, replacing the hand-rolled checkpoint directories
and record packets (docs/STATE.md §5, §7) with SQLite, for crash-safe,
extensible, queryable experiment data. Background and measurements:
docs/STORAGE-OPTIONS.md; the flash problem: VALIDATION.md §2, REVIEW.md §5.

This changes a Phase 1 contract (docs/STATE.md); the user's decision above is
the sign-off for the direction, the concrete schema below is part of the plan
to review.

## 1. Goals and non-goals
**Goals**
* Records and controller checkpoint committed **atomically, in one
  transaction**, once per flush (60 s, D21) and at the forced points (start,
  stop, leave, shutdown; D20). One fsync per commit.
* Flash writes ≤ 100 MB/day per reactor on the device (today ≈ 700 MB/day),
  measured with `tools/validation/stats.py`.
* Data readable with standard tools (`sqlite3`, Python, R, pandas) while an
  experiment runs.
* Schema versioned and migratable (`PRAGMA user_version`), so new tables
  (e.g. spectra, calibration runs, annotations) can be added later.
* Less code: `storage/checkpoint.rs`, `storage/packets.rs` and most of
  `storage/io.rs` and `storage/tests.rs` go away (≈ 1.9k lines), replaced by
  one `storage/db.rs` of an estimated 600–800 lines plus tests.

**Non-goals (this package)**
* `state/current_experiment.json` and `state/time_confirmation.json` stay
  JSON files (supervisor, written rarely, not experiment data).
* No change to the record schema (`chibio_api::data::Record`), the clock
  correction rules (STATE.md §4, §6.3) or the CSV column format (§10).
* No migration of data written by earlier Rust builds (see §7).

## 2. Layout
**One shared database per experiment** (user decision, 2026-12-09), written
by the supervisor (experiment metadata) and by every reactor process of the
experiment (its own rows only):

```
<root>/experiments/<folder>/
  experiment.sqlite               # + experiment.sqlite-wal, -shm
  export/                         # CSV exports, unchanged
```

`experiment.json`, the device folders, `reactor.json`, `scripts/*.rhai`,
`ckpt-*/` and `data/packet-*` all go away.

Concurrency: SQLite allows one writer at a time per database. Every writer
prepares its data before `BEGIN IMMEDIATE`, so a transaction is only the
inserts (milliseconds); writers use `busy_timeout = 5000`. A process killed
inside a transaction releases its lock with its file descriptors and the
transaction is rolled back. The only way to hold the lock long is a process
frozen between `BEGIN` and `COMMIT` (SIGSTOP, or blocked in eMMC I/O, which
would block the others anyway); a commit that hits the busy timeout keeps
its buffer and retries at the next flush, like any failed commit (§4).

Writes: **one fsync per minute for the whole experiment** (user decision,
2026-12-09). Reactors commit without syncing; the supervisor makes their
commits durable once a minute (§4). No single-writer process: every reactor
keeps writing its own rows directly.

Ownership by rows, not files: a reactor writes only rows with its `dev`
(and inserts its own `devices` row at its first start, which is the join
list); the supervisor writes the `experiment` row (`ended`) and the
`devices.name` column. The single-process-per-device rule is enforced
by the reactor pid lock (`chibio_rpc::reactor_lock`, b743b99).

## 3. Schema (version 1)
Long format for sample values (user decision, 2026-12-09, after the size
measurement below). Integer keys `dev` and `var` keep rows small; every
readable name is stored once.

```sql
PRAGMA application_id = 0x43484942;   -- 'CHIB'
PRAGMA user_version = 1;

-- Experiment metadata (replaces experiment.json); supervisor-owned.
CREATE TABLE experiment (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  folder TEXT NOT NULL, name TEXT NOT NULL,
  created INTEGER NOT NULL,           -- epoch ms
  created_clock TEXT NOT NULL,        -- ClockTrust (serde name)
  ended INTEGER                       -- NULL while running
) STRICT;

-- Devices of the experiment. The reactor inserts its own row at its first
-- start (joined_at); the supervisor owns `name` and may insert a row to name
-- a device that has not joined yet (joined_at NULL).
CREATE TABLE devices (
  dev INTEGER PRIMARY KEY,
  device_id TEXT NOT NULL UNIQUE,
  name TEXT,
  joined_at INTEGER                   -- NULL = named, not (yet) started
) STRICT;

-- Run configuration per device, written once at its first start, in the
-- same transaction as the first records (replaces reactor.json + scripts/).
CREATE TABLE run_config (
  dev INTEGER PRIMARY KEY REFERENCES devices,
  first_start INTEGER NOT NULL,
  initial_values TEXT NOT NULL        -- JSON {var: value}
) STRICT;
CREATE TABLE scripts (
  dev INTEGER NOT NULL REFERENCES devices,
  name TEXT NOT NULL, origin TEXT NOT NULL,
  sha256 TEXT NOT NULL, source TEXT NOT NULL,
  PRIMARY KEY (dev, name)
) STRICT;

-- Segments (STATE.md §4, §6.3), derived by the writer from the records in
-- the same transaction: a row per segment seen; clock_confirmed sets gap_s
-- and true_resume_wall, clock_unresolved sets unresolved. Raw timestamps in
-- `records` are never rewritten; readers apply gap_s.
CREATE TABLE segments (
  dev INTEGER NOT NULL REFERENCES devices,
  segment INTEGER NOT NULL,
  tentative INTEGER NOT NULL,         -- its records carry t_tentative
  gap_s REAL,                         -- set by clock_confirmed
  true_resume_wall INTEGER,
  unresolved INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (dev, segment)
) STRICT, WITHOUT ROWID;

-- The data stream (STATE.md §6); `seq` per device, contiguous from 1.
CREATE TABLE records (
  dev INTEGER NOT NULL REFERENCES devices,
  seq INTEGER NOT NULL,
  kind INTEGER NOT NULL,              -- 0 sample, 1 event, 2 clock_confirmed, 3 clock_unresolved
  t_wall INTEGER NOT NULL,            -- epoch ms, raw
  t_exp REAL NOT NULL,                -- raw
  t_tentative INTEGER NOT NULL,
  segment INTEGER NOT NULL,
  slot TEXT, source TEXT NOT NULL,
  event TEXT,                         -- event name (kind 1)
  data TEXT,                          -- JSON: event data (kind 1), {gap_s, true_resume_wall} (kind 2)
  PRIMARY KEY (dev, seq)
) STRICT, WITHOUT ROWID;
CREATE INDEX records_event ON records(dev, event) WHERE event IS NOT NULL;

-- Sample values, one row per value (long format).
CREATE TABLE variables (
  var INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  type TEXT NOT NULL CHECK (type IN ('bool','int','float','string')),
  UNIQUE (name, type)                 -- a name recorded with two types = two vars
) STRICT;
CREATE TABLE sample_values (
  dev INTEGER NOT NULL,
  seq INTEGER NOT NULL,
  var INTEGER NOT NULL REFERENCES variables,
  value ANY NOT NULL,                 -- INTEGER (bool 0/1, int), REAL, TEXT
  PRIMARY KEY (dev, seq, var),
  FOREIGN KEY (dev, seq) REFERENCES records
) STRICT, WITHOUT ROWID;

-- Controller checkpoints per device (replaces ckpt-*/); newest two kept.
-- (Schema 1 and 2. Schema 3 has one row per device with one compressed
-- BLOB: §16.)
CREATE TABLE checkpoints (
  dev INTEGER NOT NULL REFERENCES devices,
  seq INTEGER NOT NULL,
  written_at INTEGER NOT NULL,
  last_record_seq INTEGER NOT NULL,   -- records ≤ this were committed with it
  run TEXT NOT NULL,                  -- RunCheckpoint JSON
  vars TEXT NOT NULL,                 -- VarsFile JSON
  script_state TEXT NOT NULL,         -- {script: ScriptStateFile} JSON
  PRIMARY KEY (dev, seq)
) STRICT;

-- Sample values with the clock corrections applied; unresolved segments
-- are left out (as the CSV export does by default).
CREATE VIEW samples AS
SELECT d.device_id, coalesce(d.name, d.device_id) AS reactor, r.seq,
       r.t_wall + CASE WHEN r.t_tentative AND s.gap_s IS NOT NULL
                       THEN CAST(round(s.gap_s * 1000) AS INTEGER) ELSE 0 END AS t_wall,
       r.t_exp + CASE WHEN r.t_tentative AND s.gap_s IS NOT NULL
                      THEN s.gap_s ELSE 0 END AS t_exp,
       (r.t_tentative AND s.gap_s IS NULL) AS tentative,
       r.segment, r.slot, r.source, v.name AS variable, sv.value
FROM sample_values sv
JOIN records r ON r.dev = sv.dev AND r.seq = sv.seq
JOIN devices d ON d.dev = r.dev
JOIN variables v ON v.var = sv.var
LEFT JOIN segments s ON s.dev = r.dev AND s.segment = r.segment
WHERE coalesce(s.unresolved, 0) = 0;
```
Example: `SELECT t_exp/3600, value FROM samples WHERE reactor = 'R1' AND
variable = 'cycle.od' ORDER BY seq;`

Design choices:
* **Long format for sample values.** Measured on the host (2 devices × 1440
  samples, random floats, page_size 4096, after VACUUM), bytes per sample:

  | values/sample | JSON object per record | long format |
  |---|---|---|
  | 10 | 414 | 232 |
  | 25 | 1030 | 525 |
  | 50 | 4612 (overflow pages) | 1014 |
  | 100 | 4612 | 1988 |

  ≈ 20 B per value, half of JSON (names repeated, floats as ≈ 17 characters
  of text; records above ≈ 1 KB spill into overflow pages). Integers and
  bools are varints (0 and 1 take no bytes). ≈ 0.75 MB/day/reactor at 25
  values per minute. Flash *writes* are page-granular (WAL frames), so the
  row size matters much less for wear than page size and sync frequency
  (S0). Not done, kept as later migrations if size becomes a problem:
  storing only changed values (readers would have to carry values
  forward), packed value blobs (not readable with plain SQL), page
  compression (extra C dependency).
* **Variables keyed by (name, type)** so values read back with their type
  (`Value::Bool` vs `Value::Int`); `Record` round-trips exactly. Non-finite
  floats are rejected before buffering (SQLite turns NaN into NULL).
* **Segments as a derived table** so the `samples` view can apply the
  corrections in SQL; the `clock_confirmed` / `clock_unresolved` records stay
  in `records` (the `Record` API and the Rust `ClockCorrections` are
  unchanged).
* **No stored UI history** (user decision, 2026-12-09). `history.json` was
  ≈ 52 KB compact JSON per checkpoint in the soak (189 points × 8 values),
  rewritten every minute: ≈ 150 MB/day/reactor on its own in SQLite. It is
  derived from the sample records, so the reactor rebuilds it in memory at
  resume by replaying the run's samples through the existing downsampler
  (STATE.md §8 unchanged; S2 measures the replay time of a long run on the
  device). Alternative for later, needs sign-off since it changes §8: compute
  `ReactorControl::history` per request from the database (≈ 200 evenly
  spaced samples).
* **Checkpoint as JSON** of the existing `chibio_api::data` types: keeps the
  coordinator code and the serde types unchanged; SHA-256 manifests go away
  (SQLite page checksums in the WAL + the transaction replace them). Two
  checkpoints per device are kept so that one that deserialises badly (a
  bug, not corruption) still has a fallback (`checkpoint_fallback` stays;
  superseded by §16: one row per device, no fallback).
* `STRICT` tables catch type mistakes at insert time; `foreign_keys = ON`.
* Schema creation and migrations run in the supervisor at
  `create_experiment` / start-up; a reactor refuses an `application_id` or
  `user_version` it does not know.

## 4. Write path
* **Reactor connections:** `journal_mode=WAL`, `synchronous=NORMAL`,
  `wal_autocheckpoint=0`, `foreign_keys=ON`, `busy_timeout=5000`.
  In WAL mode with `NORMAL` a commit appends the transaction to the WAL and
  does **not** fsync; it is atomic and survives a crash of any process (the
  data is in the page cache).
* **Reactor commit** (every 60 s, at lifecycle changes, at shutdown): one
  `BEGIN IMMEDIATE … COMMIT` with the buffered records, the checkpoint row
  (if dirty; §16: an in-place upsert of the device's one row). The writer stays the single owner thread in the coordinator (the
  sink's `writer` slot holds the DB writer instead of `RecordWriter`).
* **Durability tick (supervisor):** once per minute (every 15 min since §16),
  `PRAGMA wal_checkpoint(PASSIVE)` on its connection (`synchronous=NORMAL`):
  SQLite fsyncs the WAL, copies the committed frames into the database and
  fsyncs the database. This is the experiment's one sync per minute. Also
  run after `create_experiment`/`end_experiment` and at clean shutdown.
  The forced commits of a reactor (start, stop, leave, shutdown) ask the
  supervisor for an immediate tick (`ControlService` call, best effort) so
  they are durable within seconds.
* **Fallback when the supervisor is down:** a reactor whose WAL exceeds a
  size limit (e.g. 4 MB) or whose last tick is older than 5 min runs the
  checkpoint itself. The WAL never grows without bound.
* **Power loss:** at most the commits since the last tick are lost (≤ 1 min,
  the same window as today's flush interval), for all reactors at once.
  Consistency is kept: WAL frames are checksummed and only whole
  transactions are replayed, so a reactor's records and its checkpoint are
  kept or lost together; `synchronous=NORMAL` in WAL mode does not risk
  corruption, only the last unsynced transactions.
* **Unknown, measured in S0:** without fsync the kernel still writes dirty
  pages back on its own (ext4 commits its journal every 5 s when metadata
  changed; dirty data after `dirty_expire_centisecs`, 30 s). Whether this
  writeback adds significant flash writes compared with one fsync per minute
  is the main question for S0. If it does, options are `lazytime`-style
  mount options (needs the user's permission, outside `/root/chibio`) or the
  single-writer design (reactors send their batches over RPC to the
  supervisor, which commits once per minute).
* `seq` after resume = `MAX(seq) WHERE dev = ?` + 1 — no reconciliation
  between `last_flushed_seq` and packets, no `data_fallback`, no B9-style
  gaps.
* A failed commit (busy timeout, disk full, I/O error) is rolled back by
  SQLite; the buffer is kept and retried at the next flush; after N failures
  the run is paused with an alert (same policy as a failed packet write
  today — check coordinator behaviour and keep it).

## 5. Read path
* `ReactorControl::history`: the in-memory history, rebuilt at resume from
  the samples (§3).
* `ReactorControl::records`: indexed queries on the reactor's
  read-only connection (today `records` re-reads every packet per call).
* CSV export: one query per device, corrections applied in Rust as now
  (`ClockCorrections` is kept).
* Supervisor clock-trust check (`trust.rs`): newest
  `json_extract(run,'$.last_commit_wall')` over `checkpoints` of the current
  experiment; at start-up over every experiment database.
* Listing experiments reads the `experiment` row of each
  `experiments/*/experiment.sqlite`.

## 6. Recovery
* The supervisor runs `PRAGMA quick_check` when it opens the current
  experiment at start-up (before any reactor starts); failure → the
  experiment is not resumed by any reactor, the file is kept, alert. Same
  outcome as "no valid checkpoint" today (STATE.md §5.4 step 4), now for the
  whole experiment — the price of sharing one file.
* Newest checkpoint that does not deserialise → fall back to the previous one,
  `checkpoint_fallback` event; neither → do not resume.
* No checkpoint but records and run_config (crash before the first
  checkpoint): last record is the time base, as today (STATE.md §12).

## 7. Existing data
The production device still runs the legacy Python stack; data written by
earlier Rust builds exists only from tests and the soak run. **No migration:**
the new code ignores (does not delete) experiment folders without
`experiment.sqlite`; the supervisor lists them as "old format". A `chibioctl import-v0`
converter can be added later if wanted.

## 8. Dependencies and build
* `rusqlite` with `bundled` (SQLite compiled in; no system library on the
  device), version pinned to the newest that builds with MSRV 1.85 (0.40.2
  in the research; re-check), plus `features = ["serde_json"]` if useful.
* Cross-build with `cargo zigbuild` for armv7 musl was verified by the
  research (+1.19 MB binary per process linking it: chibio-reactor,
  chibio-supervisor, chibioctl).
* SQLite compile options: `SQLITE_DEFAULT_WAL_SYNCHRONOUS` not needed (set
  per connection); consider `SQLITE_DQS=0`, `SQLITE_OMIT_DEPRECATED`.

## 9. Testing
* **Unit (host):** schema creation and migration hook; commit/read
  round-trips; checkpoint retention; corrupt/undeserialisable checkpoint
  fallback; `seq` continuity across reopen; read-only readers concurrent with
  a writer.
* **Crash tests (host):** several child processes run the writer loop on one
  database (records + checkpoints at a high rate, plus a supervisor-style
  metadata writer); the parent SIGKILLs them at random times
  (50 by default; SQLite's own atomicity is not what is tested, but our
  commit boundary, resume counters and multi-process pragma setup); after each kill, open + `integrity_check` + invariants:
  contiguous `seq`, newest checkpoint's `last_record_seq` ≤ `MAX(seq)`,
  every committed record present. Replaces the `Io` crash-injection tests.
* **Power-loss behaviour** is SQLite's (WAL + FULL); not re-tested on host.
  On the device: optional pull-the-plug test during the water run
  (VALIDATION.md pending list), with the user present.
* **Coordinator tests:** the existing resume/lifecycle/standard tests run
  unchanged against the new backend (they use the storage API, adapt the
  setup helpers).
* **Device (P4):** 24 h soak on both reactors with the standard scripts at
  the safe settings of the deploy skill; measure flash writes/day, RSS, CPU;
  kill -9 / adoption test; export and `sqlite3` inspection of a running
  experiment.

## 10. Work packages
| WP | Content | Done when |
|---|---|---|
| **S0** spike (device, no hardware) | rusqlite pinned + cross-built; a bench binary in `/tmp` on the device: 2–4 reactor writers (`synchronous=NORMAL`, no autocheckpoint) committing every 60 s plus one durability tick per minute, run in real time for ≥ 1 h (background writeback depends on real time, so no time compression); compare with `synchronous=FULL` per commit; page_size 4096 vs 1024; bytes written from `/proc/diskstats`, busy waits | flash writes/day of the tick design known; design confirmed or switched to the single writer |
| **S1** `storage::db` | schema, open/migrate, reactor writer (commit records + checkpoint), supervisor writer (experiment/devices), readers, retention, recovery; unit + crash tests incl. several writer processes killed at random | host tests pass, clippy clean |
| **S2** coordinator switch | sink/coordinator use the DB writer; `records`/`history` RPCs on SQL; run_config/scripts snapshot in DB; remove packets/checkpoint/io crash layer | `cargo test -p chibio-control` passes (all resume/lifecycle tests) |
| **S3** supervisor + chibioctl | create/end/names/join list in the DB (replaces experiment.json), trust check, export via SQL, "old format" listing | supervisor tests + full_stack pass |
| **S4** docs | STATE.md §1–§3, §5, §7, §9, §10 rewritten; SCRIPTING/RPC references checked; DEVELOPMENT.md (inspecting data with sqlite3) | docs reviewed |
| **S5** device validation | soak + measurements as §9; VALIDATION.md updated | ≤ 100 MB/day/reactor, no errors in 24 h |

Order: S0 can start now (it touches nothing in the repo's crates). S1–S3
start after the concurrency-fix branches are merged into `rust` (the
coordinator branch edits `storage/` and `sink.rs`). S1 and S3's reader side
can run in parallel once the `storage::db` API is fixed; S2 depends on S1.

## 11. Open points to decide during S1
* Whether `records` also stores the full `Record` JSON (simpler, ≈ 30 %
  more bytes) or only the non-column fields (current plan).
* Whether manual (non-experiment) measurements get a DB at all (today:
  no state outside an experiment; keep that).
* Retention of the WAL after a clean shutdown (`PRAGMA wal_checkpoint(TRUNCATE)`
  at shutdown keeps the folder tidy; costs one extra write).

## 12. S1: `storage::db` (implemented)
Module `crates/chibio-control/src/storage/db/` (the old
storage modules were removed in S2, §13):

| Item | Content |
|---|---|
| `schema` | `SCHEMA_V1`, `APPLICATION_ID` ('CHIB'), `SCHEMA_VERSION` (1), `PAGE_SIZE` (4096), `MIGRATIONS` (empty) |
| `SupervisorDb` | `create` (built as `.tmp` in rollback mode with `synchronous=FULL`, renamed into place, dir fsync, then WAL), `open` (migrations + `quick_check` → `DbError::Corrupt`), `experiment`, `devices`, `set_name`, `end` (+ tick), `tick` (`wal_checkpoint(PASSIVE)`), `shutdown_tick` (TRUNCATE, falls back to PASSIVE), `newest_commit_wall` |
| `ReactorDb` | `open` (never creates; refuses unknown `application_id`/version), `load` (one snapshot: run config, newest deserialisable checkpoint + `CheckpointFallback`s or `NoValidCheckpoint`, `last_seq`, segments), `commit(&Commit { now, run_config, records, checkpoint })`, `records`, `segments`, `wal_bytes`, `checkpoint_wal` |
| `DbReader` | read-only: `experiment`, `devices`, `records`, `tail`, `last_seq`, `segments`, `run_config`, `newest_commit_wall` |

* **One commit = one `BEGIN IMMEDIATE` transaction:** device registration
  (the join list: `INSERT … ON CONFLICT` keeps a name set earlier by the
  supervisor), run config + scripts (once), records + sample values +
  derived segment rows, checkpoint (+ deletion beyond the newest two).
  Validation (contiguous `seq`, finite floats, script hashes) and JSON
  serialisation happen before `BEGIN`. On any error the handle's in-memory
  state (next `seq`, checkpoint number, variable-id cache) is unchanged and
  the same `Commit` can be retried; `DbError::is_busy` tells a lock timeout.
* The checkpoint's `last_record_seq` is the last `seq` of its commit, set
  by the writer.
* Connections: `busy_timeout` 5 s; read-write ones `journal_mode=WAL`,
  `synchronous=NORMAL`, `wal_autocheckpoint=0`, `foreign_keys=ON`.
* Tests (`cargo test -p chibio-control --lib storage::db`): 11 unit tests
  (round trip of every record kind and value type, resume counters, invalid
  input refused before writing, retention and checkpoint fallback, names and
  join list, segments and the `samples` view, busy and in-transaction
  failures, tick/end/truncate, readers during writes) and the crash test
  `crash_tests::several_writers_killed_at_random`: three reactor writers and
  a supervisor (ticks, names, truncating ticks) as separate processes on
  one database, killed with SIGKILL at random (50 kills by default, ≈ 15 s;
  `CHIBIO_DB_CRASH_ITERS` for longer runs); after every kill `integrity_check` and the
  invariants (contiguous `seq`, every acknowledged commit present with
  exactly its content, checkpoint consistent with its commit, ≤ 2
  checkpoints, joined ⇔ run config); at the end a supervisor `open`.
  Host run with 1000 kills (2026-12-09): 258 750 records, all invariants
  held after every kill, 270 s. **On the device** (2026-12-09, armv7 debug
  build, `deploy`-style test binary in the branch's dev folder, no
  hardware): all 13 `storage::db` tests pass in 8.6 s (crash test with 20
  kills), the crash test alone with the default 50 kills in 11.8 s.
* **Found while testing: long read transactions grow the WAL.** A
  checkpoint cannot reset the WAL while a reader still uses an older
  snapshot; with a slow reader (a multi-second `integrity_check` on a large
  file) and a high write rate the WAL grew to 73 MB. At the real rate (one
  commit per minute and reactor) this is harmless, but readers (export, UI
  `records`, a user's `sqlite3` session) must not keep transactions open;
  S3's export reads per device in short transactions, and DEVELOPMENT.md
  (S4) should tell users to open the file read-only and not leave a
  transaction open.

## 13. S2–S4: the switch (implemented)
* **Removed:** `storage/checkpoint.rs`, `storage/packets.rs`, the reactor
  snapshot functions of `ExperimentStore` (`reactor.json`, `scripts/`), the
  device-folder layout; `experiment.json` is gone (metadata in the
  database). `storage/io.rs` stays for the pointer and the CSV files.
  `ExperimentStore::create_experiment` lost its `devices` argument (a device
  joins by its own first commit).
* **Coordinator:** a run holds the `ReactorDb` in the sink's writer slot.
  `persist` builds the checkpoint and commits it with the pending records
  (and, at the first start, the run configuration) through
  `DataSink::commit`; the first start is rolled back (scripts stopped,
  buffered records discarded) if that commit fails. Joining an existing run
  loads the scripts from `scripts`, restores calibration from the
  checkpoint, and rebuilds history and tail from the records in pages of
  5000. A record the database refuses becomes `record_dropped`.
* **Durability (deviation from §4):** no RPC to the supervisor for forced
  commits. After a forced commit (start, stop, leave, shutdown, resume) the
  reactor runs `wal_checkpoint(PASSIVE)` itself; it also does so every
  5 min (`SELF_TICK`) as the fallback for a missing supervisor tick. A WAL
  size threshold does not work as the signal: the WAL file never shrinks
  after a reset (only TRUNCATE shrinks it), so its size says nothing about
  unsynced frames. Cost: one fsync per reactor every 5 min plus one per
  lifecycle change.
* **Supervisor:** at start-up the current experiment's database is opened
  (migrations, `quick_check`) and ticked; the durability tick runs in the
  clock-trust loop every 60 s; the clock-trust check uses
  `newest_commit_wall` from the databases; `ExperimentStore::close`
  (TRUNCATE) at shutdown after the reactors stopped; the cached device list
  is re-read from the database when a reactor reports `joined`.
* **Tests:** the storage tests now cover experiments, the pointer (crash
  injection), corrections (records and the `segments` table agree) and the
  CSV export on the database; the coordinator tests read records and
  checkpoints with SQL (`checkpoint_fallback_is_recorded` damages a
  checkpoint row; the device-ID-mismatch test was dropped: rows are keyed
  by device).
* **Open:**
  * A failed commit alerts and is retried at the next flush; the run is
    not paused after repeated failures (§4 suggested it).
  * A `quick_check` failure at supervisor start-up is logged; reactors still
    try to open the database (and fail on real corruption).
  * `chibio-api` still has the file-format types of the old layout
    (`Packet`, `CheckpointManifest`, `HistoryFile`, `ReactorFile`,
    `events::DATA_FALLBACK`, packet/checkpoint name helpers), unused now;
    `record_dropped` has no constant there. Removing/adding them changes a
    Phase 1 contract and needs sign-off.

## 14. S0 result (device, 2026-12-09; stopped early by the user)
`examples/sqlite_bench.rs` + `tools/validation/sqlite-s0.sh` on the device,
eMMC writes from `/sys/block/mmcblk1/stat`, only `chibio-web` running
besides. Two runs before the user stopped the series (the remaining
variants would not change the decision enough to justify hours of device
time):

| Run | Duration | Written | Rate |
|---|---|---|---|
| idle (OS only) | 30 min | 0.94 MB | 44.7 MB/day device-wide |
| tick design, page 4096, 4 writers (1 commit/min each, 4 samples × 12 values, checkpoint each commit) | 35 min | 19.1 MB, ≈ 37 write I/Os/min | steady 0.55 MB/min ≈ 795 MB/day ⇒ **≈ 190 MB/day per reactor** (idle subtracted) |

* About 4× less than the packet storage (≈ 700 MB/day per reactor), but
  above the 100 MB/day goal.
* The data itself grows by a few KB per minute; the volume comes from page
  granularity: each commit touches ≈ 8–10 pages (records, sample_values,
  segments and checkpoints B-trees, freed checkpoint pages), each written
  to the WAL and again to the database by the tick, 4 KiB each.
* Not measured: `synchronous=FULL` per commit, page size 1024, 2 writers.
* **Page size stays 4096** (user, 2026-12-09): the page cache, ext4 and
  the block layer write in 4 KiB units, and the eMMC programs flash pages
  of 4 KiB or more, so smaller SQLite pages would mostly still cost whole
  4 KiB writes.
* **Checkpoint interval 15 min** (user, 2026-12-09; was 60 s): a crash of
  the whole controller is rare, and the records are still committed every
  minute. Most commits then carry records only. The S5 soak measures the
  real stack.
* **`STRICT` tables stay** (user, 2026-12-09). Our binaries bundle SQLite
  3.54 (`rusqlite` `bundled`); external readers need SQLite ≥ 3.37, which
  rules out Debian 10's Python (3.27) on the device for now. An upgrade of
  the device's SQLite (or OS) is possible later.

## 15. S5 result (device, 2026-12-09; short soak, ended early by the user)
Details in VALIDATION.md §6b. Both reactors, standard scripts at 35 °C,
checkpoint every 15 min: **≈ 174 MB/day per reactor** (4× less than the
packet storage, above the 100 MB/day goal); kill -9 resume, export while
running, clean stop with an empty WAL all fine.

The 15-min checkpoints changed little against S0 (≈ 190 with a checkpoint
per commit): the volume is per commit, not per byte. Each reactor commit
changes the WAL's size and mtime, so ext4 flushes it within its 5 s journal
interval, with a journal commit, whether we fsync or not; the tick adds its
own syncs. Levers, not decided (user: later): commit records less often
(e.g. every 5 min; a crash loses up to that much), one writer per
experiment (the supervisor commits all reactors' records together), or
ext4 mount options (`commit=`, `lazytime`; outside `/root/chibio`, needs
permission).

## 16. Checkpoint in every commit, one row per device, WAL checkpoint every 15 min (schema 3)
Decided by the user, 2026-12-09, after §14/§15 (the volume is per commit and
per page, not per byte). Spec: STATE.md §2, §5.

**Decisions**
1. **One checkpoint row per device, overwritten in place.** `checkpoints`
   has `dev` (primary key), `written_at`, `last_record_seq` and one BLOB
   `data`: the zlib (deflate) compression of the JSON of the whole
   `CheckpointData` (run, vars and script state in one object). Written with
   `INSERT … ON CONFLICT (dev) DO UPDATE`. `CHECKPOINTS_KEPT` and the
   fallback to an older checkpoint are gone: inside a transaction the row is
   all or nothing; an undecodable blob is a clear error
   (`DbError::BadCheckpoint`) and the run does not resume. Compression:
   `flate2` with the pure-Rust `miniz_oxide` backend (no C dependency;
   `deploy/build.sh` for armv7 musl builds). The migration 2 → 3 converts the
   newest checkpoint per device; `chibio-store-read` reads schemas 1, 2 and 3.
2. **The controller checkpoint is in every reactor commit** (when dirty). The
   records flush is every 60 s; `checkpoint_interval_s` is gone.
3. **WAL checkpoint (`PASSIVE`) every 15 min** instead of every minute
   (`StorageConfig.wal_checkpoint_interval_s`, supervisor
   `--wal-checkpoint-interval`); the reactor's own fallback follows the same
   interval. `TRUNCATE` at the end of an experiment and at shutdown is
   unchanged, as is the 64 MB WAL alert.
4. **Tooling:** `chibioctl checkpoint <device>` prints the decoded
   checkpoint JSON (the database shows only a blob now). The CSV export does
   not read checkpoints; the clock-trust scan (`newest_commit_wall`) decodes
   them in `chibio-store-read`.

**Measurement** (host, `cargo run --release --example sqlite_bench -- pages`;
the `pages` subcommand reads the WAL file: frames = pages written to the
WAL, 4096 + 24 bytes each; a WAL checkpoint writes each distinct page of the
WAL once to the database file). Four reactors, 6 h of simulated time (the
first hour not counted), the standard script's data rate (20 records and 165
sample values per reactor per minute, one event every 10 min), a checkpoint
of 3.2 KB JSON / 1.3 KB compressed, the real schema and indexes:

| | frames per reactor commit | frames in the WAL per WAL checkpoint | distinct pages written to the database per WAL checkpoint | pages per reactor-hour (WAL + database) |
|---|---|---|---|---|
| **Before:** checkpoint in every 15th commit (insert + delete of text rows), WAL checkpoint every minute | 12.27 without, 18.20 with a checkpoint (mean 12.66) | 50.7 (1 min) | 43.8 (1 min) | **1417** (760 + 658) |
| old layout, WAL checkpoint every 15 min | same | 759.8 (15 min) | 126.0 (15 min) | 886 (760 + 126) |
| new layout, no checkpoint at all, WAL checkpoint every 15 min | 12.26 | 735.5 | 117.0 | 853 (736 + 117) |
| **After:** checkpoint in every commit (blob upsert), WAL checkpoint every 15 min | **13.26** (+1 page: the checkpoint's) | 795.5 (15 min) | 119.0 (15 min) | **915** (796 + 119) |

(The real `ReactorDb::commit` gives exactly the same numbers as the raw-SQL
replay: 13.26 / 795.5 / 119.0.) Where the 13.26 frames go (per commit):
`sample_values` 5.1, `records` 4.0, `records_t_exp` 2.5, `checkpoints` 1.0,
page 1 (`sqlite_schema`: file size and change counter) 0.9. In the old layout
a commit with a checkpoint cost 18.2 frames (the new row, the deleted one,
the freelist and its index), and the four reactors interleave their appends
in the same B-trees, so each commit splits and fills its own leaf pages.

Reading the table:
* The checkpoint now costs **one page per commit** (+8 %, +29 pages per
  reactor-hour against no checkpoint), because the compressed row fits in
  one page and an overwrite dirties only that page.
* Writing the database file every 15 min instead of every minute collapses
  repeated writes of the same pages: 119 pages per 15 min for four reactors
  against 15 × 43.8 = 657. That is where the saving is: **915 against 1417
  pages per reactor-hour, 35 % less**, of which the WAL itself is now 87 %
  (the WAL frames are the same per commit and cannot be collapsed).
* The WAL after 15 min is 795 frames ≈ 3.3 MB for four reactors, 5 % of the
  64 MB alert; the supervisor's alert measures the live part after the
  checkpoint, which is back to 0.
* Costs: a power cut now loses up to 15 min of records and checkpoints
  (was ≈ 1 min); a crash of a process still loses at most one flush (≤ 1 min)
  because commits are in the WAL regardless. After a power cut the resume
  rolls back to the last tick, and records and controller state stay
  consistent with each other.
* This is page counts at the SQLite level; the device's eMMC and ext4
  journal add their own per-sync and per-commit overhead (§15). The S5-style
  soak on the device (not run for this change) is what gives MB/day.

