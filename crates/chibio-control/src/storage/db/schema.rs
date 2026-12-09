//! The schema of `experiment.sqlite` (docs/SQLITE-STORAGE-PLAN.md §3).
//!
//! Version history (`PRAGMA user_version`):
//! * 1 — initial schema.
//! * 2 — `experiment.notes` (B7, free text, at most [`MAX_NOTES_BYTES`]) and
//!   the index `records_t_exp (dev, t_exp)` for range queries (B4).
//!
//! A migration from version `n` to `n + 1` is `MIGRATIONS[n - 1]`; the
//! supervisor applies them when it opens an experiment. Reactors refuse a
//! version they do not know (newer than [`SCHEMA_VERSION`]).

/// `PRAGMA application_id` of an experiment database: `'CHIB'`.
pub const APPLICATION_ID: i32 = 0x4348_4942;

/// The schema version this build writes and reads.
pub const SCHEMA_VERSION: i32 = 2;

/// Limit of `experiment.notes` in bytes (UTF-8).
pub const MAX_NOTES_BYTES: usize = 64 * 1024;

/// Page size of new databases. Set before the first table is created; S0
/// measured the flash writes of 4096 vs 1024 (SQLITE-STORAGE-PLAN.md §12).
pub const PAGE_SIZE: u32 = 4096;

/// Creates schema version 1 in an empty database (inside a transaction). A
/// new database then gets [`MIGRATIONS`] applied, so there is one definition
/// of each later change.
pub const SCHEMA_V1: &str = r#"
-- Experiment metadata (replaces experiment.json); supervisor-owned.
CREATE TABLE experiment (
  id INTEGER PRIMARY KEY CHECK (id = 1),
  folder TEXT NOT NULL,
  name TEXT NOT NULL,
  created INTEGER NOT NULL,
  created_clock TEXT NOT NULL,
  ended INTEGER
) STRICT;

-- Devices. The reactor inserts its own row at its first start (joined_at);
-- the supervisor owns `name` and may insert a row to name a device that has
-- not joined (joined_at NULL).
CREATE TABLE devices (
  dev INTEGER PRIMARY KEY,
  device_id TEXT NOT NULL UNIQUE,
  name TEXT,
  joined_at INTEGER
) STRICT;

-- Run configuration, written once at the first start of the device.
CREATE TABLE run_config (
  dev INTEGER PRIMARY KEY REFERENCES devices,
  first_start INTEGER NOT NULL,
  initial_values TEXT NOT NULL
) STRICT;

CREATE TABLE scripts (
  dev INTEGER NOT NULL REFERENCES devices,
  name TEXT NOT NULL,
  origin TEXT NOT NULL,
  sha256 TEXT NOT NULL,
  source TEXT NOT NULL,
  PRIMARY KEY (dev, name)
) STRICT;

-- Segments, derived from the records by the writer in the same transaction.
CREATE TABLE segments (
  dev INTEGER NOT NULL REFERENCES devices,
  segment INTEGER NOT NULL,
  tentative INTEGER NOT NULL,
  gap_s REAL,
  true_resume_wall INTEGER,
  unresolved INTEGER NOT NULL DEFAULT 0,
  PRIMARY KEY (dev, segment)
) STRICT, WITHOUT ROWID;

-- The data stream; kind: 0 sample, 1 event, 2 clock_confirmed, 3 clock_unresolved.
CREATE TABLE records (
  dev INTEGER NOT NULL REFERENCES devices,
  seq INTEGER NOT NULL,
  kind INTEGER NOT NULL CHECK (kind BETWEEN 0 AND 3),
  t_wall INTEGER NOT NULL,
  t_exp REAL NOT NULL,
  t_tentative INTEGER NOT NULL,
  segment INTEGER NOT NULL,
  slot TEXT,
  source TEXT NOT NULL,
  event TEXT,
  data TEXT,
  PRIMARY KEY (dev, seq)
) STRICT, WITHOUT ROWID;
CREATE INDEX records_event ON records(dev, event) WHERE event IS NOT NULL;

CREATE TABLE variables (
  var INTEGER PRIMARY KEY,
  name TEXT NOT NULL,
  type TEXT NOT NULL CHECK (type IN ('bool', 'int', 'float', 'string')),
  UNIQUE (name, type)
) STRICT;

CREATE TABLE sample_values (
  dev INTEGER NOT NULL,
  seq INTEGER NOT NULL,
  var INTEGER NOT NULL REFERENCES variables,
  value ANY NOT NULL,
  PRIMARY KEY (dev, seq, var),
  FOREIGN KEY (dev, seq) REFERENCES records
) STRICT, WITHOUT ROWID;

-- Controller checkpoints; the newest two per device are kept.
CREATE TABLE checkpoints (
  dev INTEGER NOT NULL REFERENCES devices,
  seq INTEGER NOT NULL,
  written_at INTEGER NOT NULL,
  last_record_seq INTEGER NOT NULL,
  run TEXT NOT NULL,
  vars TEXT NOT NULL,
  script_state TEXT NOT NULL,
  PRIMARY KEY (dev, seq)
) STRICT;

-- Sample values with the clock corrections applied; unresolved (and never
-- confirmed) segments are left out, as the CSV export does by default.
CREATE VIEW samples AS
SELECT d.device_id AS device_id,
       coalesce(d.name, d.device_id) AS reactor,
       r.seq AS seq,
       r.t_wall + CASE WHEN r.t_tentative AND s.gap_s IS NOT NULL
                       THEN CAST(round(s.gap_s * 1000) AS INTEGER) ELSE 0 END AS t_wall,
       r.t_exp + CASE WHEN r.t_tentative AND s.gap_s IS NOT NULL
                      THEN s.gap_s ELSE 0 END AS t_exp,
       (r.t_tentative AND s.gap_s IS NULL) AS tentative,
       r.segment AS segment,
       r.slot AS slot,
       r.source AS source,
       v.name AS variable,
       sv.value AS value
FROM sample_values sv
JOIN records r ON r.dev = sv.dev AND r.seq = sv.seq
JOIN devices d ON d.dev = r.dev
JOIN variables v ON v.var = sv.var
LEFT JOIN segments s ON s.dev = r.dev AND s.segment = r.segment
WHERE NOT (coalesce(s.unresolved, 0) AND s.gap_s IS NULL);
"#;

/// Migrations: `MIGRATIONS[n - 1]` takes version `n` to `n + 1`.
pub const MIGRATIONS: &[&str] = &[
    // 1 -> 2
    r#"
ALTER TABLE experiment ADD COLUMN notes TEXT NOT NULL DEFAULT '';
CREATE INDEX records_t_exp ON records(dev, t_exp);
"#,
];
