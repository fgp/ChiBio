# Plan: SQLite storage for reactor data (2026-12-09)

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

Writes: each reactor still commits its own batch (one fsync per reactor per
flush); sharing saves one WAL and one stream of WAL checkpoints per reactor
and the directory/inode churn. Merging all reactors into one commit would
need a single writer process and is out of scope.

Ownership by rows, not files: a reactor writes only rows with its
`device_id`; the supervisor writes the `experiment` and `devices` rows
(join list, names, `ended`). The single-process-per-device rule is enforced
by the reactor pid lock (`chibio_rpc::reactor_lock`, b743b99).

## 3. Schema (version 1)
```sql
PRAGMA application_id = 0x43484942;   -- 'CHIB'
PRAGMA user_version = 1;

-- Experiment metadata (replaces experiment.json); supervisor-owned.
CREATE TABLE experiment (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  folder TEXT NOT NULL, name TEXT NOT NULL,
  created INTEGER NOT NULL, created_clock TEXT NOT NULL,
  ended INTEGER                       -- NULL while running
) STRICT;
CREATE TABLE devices (                -- join list and readable names
  device_id TEXT PRIMARY KEY,
  name TEXT,                          -- supervisor-owned
  joined_at INTEGER NOT NULL
) STRICT;

-- Run configuration per device, written once at its first start
-- (replaces reactor.json + scripts/); reactor-owned.
CREATE TABLE run_config (device_id TEXT PRIMARY KEY REFERENCES devices,
  first_start INTEGER NOT NULL, initial_values TEXT NOT NULL) STRICT;
CREATE TABLE scripts (device_id TEXT NOT NULL REFERENCES devices,
  name TEXT NOT NULL, origin TEXT NOT NULL, sha256 TEXT NOT NULL,
  source TEXT NOT NULL, PRIMARY KEY (device_id, name)) STRICT;

-- The data stream (STATE.md §6); `seq` stays per device.
CREATE TABLE records (
  device_id TEXT NOT NULL,
  seq INTEGER NOT NULL,
  kind TEXT NOT NULL,                 -- sample | event | clock_confirmed | clock_unresolved
  t_wall INTEGER NOT NULL,            -- epoch ms
  t_exp REAL NOT NULL,
  t_tentative INTEGER NOT NULL,
  segment INTEGER NOT NULL,
  slot TEXT, source TEXT NOT NULL,
  event TEXT,                         -- event name for kind = event
  body TEXT NOT NULL,                 -- JSON: values / data / gap_s … (the rest of Record)
  PRIMARY KEY (device_id, seq)
) STRICT, WITHOUT ROWID;
CREATE INDEX records_event ON records(device_id, event) WHERE event IS NOT NULL;

-- Controller checkpoints per device (replaces ckpt-*/); the last two kept.
CREATE TABLE checkpoints (
  device_id TEXT NOT NULL,
  seq INTEGER NOT NULL,
  written_at INTEGER NOT NULL,
  last_record_seq INTEGER NOT NULL,   -- records ≤ this were committed with it
  run TEXT NOT NULL,                  -- RunCheckpoint JSON
  vars TEXT NOT NULL,                 -- VarsFile JSON
  history TEXT NOT NULL,              -- HistoryFile JSON
  script_state TEXT NOT NULL,         -- {script: ScriptStateFile} JSON
  PRIMARY KEY (device_id, seq)
) STRICT;
```

Design choices:
* **Sample values as JSON in `body`**, not one row per value: ≈ 20 values
  per sample would multiply rows, index entries and flash writes. SQLite's
  JSON functions make them queryable
  (`SELECT t_exp, body->>'$.values."cycle.od"' FROM records WHERE kind='sample'`).
  A view `samples` (joined with `devices` for the readable name) is part of
  the schema. If a hot query needs it later, a generated column + index is a
  schema migration.
* **Checkpoint as JSON blobs** of the existing `chibio_api::data` types:
  keeps the coordinator code and the serde types unchanged; SHA-256
  manifests go away (SQLite page integrity + the transaction replace them).
  Two checkpoints per device are kept so that a checkpoint that deserialises
  badly (a bug, not corruption) still has a fallback (`checkpoint_fallback`
  event stays).
* `STRICT` tables catch type mistakes at insert time.
* Schema creation and migrations run in the supervisor at
  `create_experiment` / start-up; a reactor refuses a `user_version` it does
  not know.

## 4. Write path
* Connection settings: `journal_mode=WAL`, `synchronous=FULL`,
  `foreign_keys=ON`, `busy_timeout=5000`, `wal_autocheckpoint` default
  (1000 pages).
  `page_size` 4096 vs 1024 decided by measurement on the device (P0).
* **Commit** = one `BEGIN IMMEDIATE … COMMIT`: insert the buffered records,
  insert the checkpoint row (if due or forced), delete checkpoints older than
  the two newest. The writer stays the single owner thread in the coordinator
  (the sink's `writer` slot holds the DB writer instead of `RecordWriter`).
* Flush cadence unchanged: every 60 s, at lifecycle changes, before a
  checkpoint, at shutdown. Records not yet committed at a crash are lost
  (≤ one flush interval), as today.
* `seq` after resume = `MAX(seq) WHERE device_id = ?` + 1 — no reconciliation between
  `last_flushed_seq` and packets, no `data_fallback`, no B9-style gaps.
* A failed commit (disk full, I/O error) is rolled back by SQLite; the
  buffer is kept and retried at the next flush; after N failures the run is
  paused with an alert (same policy as a failed packet write today — check
  coordinator behaviour and keep it).

## 5. Read path
* `ReactorControl::records` / `history`: indexed queries on the reactor's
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
  (≥ 200 iterations); after each kill, open + `integrity_check` + invariants:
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
| **S0** spike (device, no hardware) | rusqlite pinned + cross-built; a tiny bench binary in `/tmp` on the device runs the commit workload of 2–4 reactor writers on one database (1 commit/60 s each, compressed to e.g. 1/s) with page_size 4096 and 1024; measure bytes written via `/proc/diskstats` and busy waits | write volume per commit on eMMC known; page size chosen |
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
