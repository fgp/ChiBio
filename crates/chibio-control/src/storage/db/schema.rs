//! The schema of `experiment.sqlite` (docs/SQLITE-STORAGE-PLAN.md §3).
//!
//! Version history (`PRAGMA user_version`):
//! * 1 — initial schema.
//! * 2 — `experiment.notes` (B7, free text, at most [`MAX_NOTES_BYTES`]) and
//!   the index `records_t_exp (dev, t_exp)` for range queries (B4).
//! * 3 — `checkpoints` is one row per device, overwritten in place, with the
//!   deflate-compressed JSON of the whole checkpoint in one BLOB column
//!   (SQLITE-STORAGE-PLAN.md §16; the old table had the newest two
//!   checkpoints per device as three JSON text columns).
//!
//! A migration from version `n` to `n + 1` is `MIGRATIONS[n - 1]`; the
//! supervisor applies them when it opens an experiment. Reactors refuse a
//! version they do not know (newer than [`SCHEMA_VERSION`]).

use rusqlite::Connection;

use chibio_store_read::checkpoint::{
    checkpoint_json, compress_checkpoint_json, legacy_checkpoint_rows, parse_legacy_checkpoint,
};
use chibio_store_read::{Result, json_err};

// Defined with the readers (`chibio-store-read`).
pub use chibio_store_read::{APPLICATION_ID, SCHEMA_VERSION};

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

-- Controller checkpoints (schema 1; replaced by one row per device in
-- version 3, see `checkpoints_v3`): the newest two per device are kept.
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

/// One migration step.
pub enum Migration {
    Sql(&'static str),
    /// Needs code (here: compressing the checkpoints).
    Rust(fn(&Connection) -> Result<()>),
}

impl Migration {
    /// Applies the step; the caller wraps it in a transaction.
    pub fn apply(&self, conn: &Connection) -> Result<()> {
        match self {
            Migration::Sql(sql) => Ok(conn.execute_batch(sql)?),
            Migration::Rust(f) => f(conn),
        }
    }
}

/// Migrations: `MIGRATIONS[n - 1]` takes version `n` to `n + 1`.
pub const MIGRATIONS: &[Migration] = &[
    // 1 -> 2
    Migration::Sql(
        r#"
ALTER TABLE experiment ADD COLUMN notes TEXT NOT NULL DEFAULT '';
CREATE INDEX records_t_exp ON records(dev, t_exp);
"#,
    ),
    // 2 -> 3
    Migration::Rust(checkpoints_v3),
];

/// Schema 3 `checkpoints`: one row per device, `INSERT … ON CONFLICT(dev) DO
/// UPDATE` overwrites it in place; `data` is the zlib-compressed JSON of the
/// checkpoint (`chibio_store_read::checkpoint`).
const CHECKPOINTS_V3: &str = r#"
CREATE TABLE checkpoints_v3 (
  dev INTEGER PRIMARY KEY REFERENCES devices,
  written_at INTEGER NOT NULL,
  last_record_seq INTEGER NOT NULL,
  data BLOB NOT NULL
) STRICT;
"#;

/// 2 -> 3: converts the newest checkpoint of each device (the newest that
/// parses; if none does, the newest one's texts as they are, so that a
/// resume reports it as it did before) and drops the old table.
fn checkpoints_v3(conn: &Connection) -> Result<()> {
    conn.execute_batch(CHECKPOINTS_V3)?;
    let devs: Vec<i64> = conn
        .prepare("SELECT DISTINCT dev FROM checkpoints ORDER BY dev")?
        .query_map([], |r| r.get(0))?
        .collect::<std::result::Result<_, _>>()?;
    for dev in devs {
        let rows = legacy_checkpoint_rows(conn, dev)?;
        let mut chosen = None;
        for row in &rows {
            if let Ok(data) = parse_legacy_checkpoint(&row.3, &row.4, &row.5) {
                chosen = Some((row, checkpoint_json(&data)?));
                break;
            }
        }
        let (row, json) = match (chosen, rows.first()) {
            (Some(c), _) => c,
            (None, Some(newest)) => {
                // Keep what is there, in the new container.
                let text = |s: &str| serde_json::from_str(s).unwrap_or_else(|_| serde_json::Value::String(s.into()));
                let v = serde_json::json!({"run": text(&newest.3), "vars": text(&newest.4), "script_state": text(&newest.5)});
                (newest, serde_json::to_vec(&v).map_err(json_err("checkpoint"))?)
            }
            (None, None) => continue,
        };
        conn.execute(
            "INSERT INTO checkpoints_v3 (dev, written_at, last_record_seq, data) VALUES (?1, ?2, ?3, ?4)",
            rusqlite::params![dev, row.1, row.2, compress_checkpoint_json(&json)?],
        )?;
    }
    conn.execute_batch("DROP TABLE checkpoints; ALTER TABLE checkpoints_v3 RENAME TO checkpoints;")?;
    Ok(())
}
