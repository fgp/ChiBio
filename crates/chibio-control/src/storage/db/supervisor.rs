//! The supervisor's handle: creation, migration and integrity check,
//! experiment metadata, readable names, and the durability tick.

use std::path::{Path, PathBuf};

use chibio_api::ids::DeviceId;
use chibio_api::time::ClockTrust;
use chibio_clock::EpochMs;
use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use super::read::newest_commit_wall;
use super::{DbError, Result, json_err, open_rw, schema, wal_bytes, wal_checkpoint};

/// The `experiment` row (replaces `experiment.json`).
#[derive(Clone, Debug, PartialEq)]
pub struct ExperimentMeta {
    /// Folder name (`<created>_<sanitised name>[-n]`).
    pub folder: String,
    /// The name as the user typed it.
    pub name: String,
    pub created: EpochMs,
    pub created_clock: ClockTrust,
    pub ended: Option<EpochMs>,
    /// Free-text notes (schema 2; empty for a schema-1 database that was
    /// opened read-only).
    pub notes: String,
}

/// A `devices` row.
#[derive(Clone, Debug, PartialEq)]
pub struct DeviceInfo {
    pub device_id: DeviceId,
    /// Readable name (UI and CSV only).
    pub name: Option<String>,
    /// First start in the experiment; `None` = named but never started.
    pub joined_at: Option<EpochMs>,
}

/// Result of a WAL checkpoint (`PRAGMA wal_checkpoint`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TickReport {
    /// A blocking checkpoint mode could not complete (never for PASSIVE).
    pub busy: bool,
    /// Frames in the WAL.
    pub wal_frames: i64,
    /// Frames copied into the database (< `wal_frames` if a reader still
    /// needs older pages; the rest goes at the next tick).
    pub checkpointed: i64,
}

fn clock_str(c: ClockTrust) -> Result<String> {
    match serde_json::to_value(c).map_err(json_err("created_clock"))? {
        serde_json::Value::String(s) => Ok(s),
        v => Err(DbError::Invalid(format!("created_clock serialises as {v}"))),
    }
}

/// Reads the `experiment` row; `version` is the database's `user_version`
/// (the `notes` column exists from version 2).
pub(crate) fn read_experiment(conn: &Connection, version: i32) -> Result<ExperimentMeta> {
    let notes_col = if version >= 2 { "notes" } else { "''" };
    let row = conn
        .query_row(
            &format!("SELECT folder, name, created, created_clock, ended, {notes_col} FROM experiment WHERE id = 1"),
            [],
            |r| {
                Ok((
                    r.get::<_, String>(0)?,
                    r.get::<_, String>(1)?,
                    r.get::<_, i64>(2)?,
                    r.get::<_, String>(3)?,
                    r.get::<_, Option<i64>>(4)?,
                    r.get::<_, String>(5)?,
                ))
            },
        )
        .optional()?
        .ok_or_else(|| DbError::Invalid("the experiment row is missing".into()))?;
    let created_clock: ClockTrust =
        serde_json::from_value(serde_json::Value::String(row.3)).map_err(json_err("created_clock"))?;
    Ok(ExperimentMeta { folder: row.0, name: row.1, created: EpochMs(row.2), created_clock, ended: row.4.map(EpochMs), notes: row.5 })
}

pub(crate) fn read_devices(conn: &Connection) -> Result<Vec<DeviceInfo>> {
    let mut st = conn.prepare_cached(
        "SELECT device_id, name, joined_at FROM devices ORDER BY joined_at IS NULL, joined_at, dev",
    )?;
    let rows: Vec<(String, Option<String>, Option<i64>)> =
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?.collect::<std::result::Result<_, _>>()?;
    rows.into_iter()
        .map(|(d, name, j)| {
            Ok(DeviceInfo {
                device_id: DeviceId::new(d).map_err(|e| DbError::Invalid(format!("device_id: {e}")))?,
                name,
                joined_at: j.map(EpochMs),
            })
        })
        .collect()
}

fn fsync_dir(dir: &Path) -> Result<()> {
    std::fs::File::open(dir)
        .and_then(|f| f.sync_all())
        .map_err(|source| DbError::Io { path: dir.to_path_buf(), source })
}

/// The supervisor's read-write connection.
pub struct SupervisorDb {
    conn: Connection,
    path: PathBuf,
}

impl SupervisorDb {
    /// Creates the database with the current schema and the experiment row.
    /// Atomic: built as `<path>.tmp` (rollback journal, `synchronous=FULL`),
    /// renamed into place, then switched to WAL. Fails if `path` exists; the
    /// parent directory must exist.
    pub fn create(path: &Path, meta: &ExperimentMeta) -> Result<SupervisorDb> {
        if path.exists() {
            return Err(DbError::AlreadyExists(path.to_path_buf()));
        }
        let mut tmp = path.as_os_str().to_owned();
        tmp.push(".tmp");
        let tmp = PathBuf::from(tmp);
        for suffix in ["", "-journal"] {
            let mut p = tmp.as_os_str().to_owned();
            p.push(suffix);
            let _ = std::fs::remove_file(PathBuf::from(p));
        }
        {
            let mut conn = Connection::open(&tmp)?;
            conn.pragma_update(None, "page_size", schema::PAGE_SIZE)?;
            conn.pragma_update(None, "synchronous", "FULL")?;
            let tx = conn.transaction()?;
            tx.execute_batch(schema::SCHEMA_V1)?;
            for m in schema::MIGRATIONS {
                tx.execute_batch(m)?;
            }
            tx.execute(
                "INSERT INTO experiment (id, folder, name, created, created_clock, ended) VALUES (1, ?1, ?2, ?3, ?4, ?5)",
                params![meta.folder, meta.name, meta.created.0, clock_str(meta.created_clock)?, meta.ended.map(|e| e.0)],
            )?;
            tx.pragma_update(None, "application_id", schema::APPLICATION_ID)?;
            tx.pragma_update(None, "user_version", schema::SCHEMA_VERSION)?;
            tx.commit()?;
            conn.close().map_err(|(_, e)| e)?;
        }
        std::fs::rename(&tmp, path).map_err(|source| DbError::Io { path: path.to_path_buf(), source })?;
        if let Some(dir) = path.parent() {
            fsync_dir(dir)?;
        }
        SupervisorDb::open(path)
    }

    /// Opens an existing database: migrates it to [`schema::SCHEMA_VERSION`]
    /// and runs `PRAGMA quick_check` (a failure means no reactor may resume
    /// from it; the file is left as it is).
    pub fn open(path: &Path) -> Result<SupervisorDb> {
        let (mut conn, version) = open_rw(path)?;
        if version < schema::SCHEMA_VERSION {
            let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
            for m in &schema::MIGRATIONS[(version - 1) as usize..] {
                tx.execute_batch(m)?;
            }
            tx.pragma_update(None, "user_version", schema::SCHEMA_VERSION)?;
            tx.commit()?;
        }
        let problems: Vec<String> = {
            let mut st = conn.prepare("PRAGMA quick_check")?;
            st.query_map([], |r| r.get(0))?.collect::<std::result::Result<_, _>>()?
        };
        if problems != ["ok"] {
            return Err(DbError::Corrupt { path: path.to_path_buf(), detail: problems.join("; ") });
        }
        Ok(SupervisorDb { conn, path: path.to_path_buf() })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn experiment(&self) -> Result<ExperimentMeta> {
        read_experiment(&self.conn, schema::SCHEMA_VERSION)
    }

    /// Sets the experiment's free-text notes (replacing them; at most
    /// [`schema::MAX_NOTES_BYTES`] bytes). Allowed after the experiment
    /// ended.
    pub fn set_notes(&self, notes: &str) -> Result<()> {
        if notes.len() > schema::MAX_NOTES_BYTES {
            return Err(DbError::Invalid(format!(
                "the notes are {} bytes; the limit is {}",
                notes.len(),
                schema::MAX_NOTES_BYTES
            )));
        }
        self.conn.execute("UPDATE experiment SET notes = ?1 WHERE id = 1", [notes])?;
        Ok(())
    }

    /// Devices, joined ones first in join order, then named-only ones.
    pub fn devices(&self) -> Result<Vec<DeviceInfo>> {
        read_devices(&self.conn)
    }

    /// Sets or clears a readable name. A device that has not joined gets a
    /// row with `joined_at` NULL.
    pub fn set_name(&self, device: &DeviceId, name: Option<&str>) -> Result<()> {
        self.conn.execute(
            "INSERT INTO devices (device_id, name, joined_at) VALUES (?1, ?2, NULL)
             ON CONFLICT (device_id) DO UPDATE SET name = excluded.name",
            params![device.as_str(), name],
        )?;
        Ok(())
    }

    /// Marks the experiment ended (idempotent: an earlier end time is kept)
    /// and makes it durable at once.
    pub fn end(&self, at: EpochMs) -> Result<ExperimentMeta> {
        self.conn.execute("UPDATE experiment SET ended = coalesce(ended, ?1) WHERE id = 1", [at.0])?;
        self.tick()?;
        self.experiment()
    }

    /// The durability tick: `PRAGMA wal_checkpoint(PASSIVE)` — fsync of the
    /// WAL, copy into the database, fsync of the database. Never waits for
    /// writers or readers.
    pub fn tick(&self) -> Result<TickReport> {
        wal_checkpoint(&self.conn, "PASSIVE")
    }

    /// At a clean shutdown: checkpoint and truncate the WAL to zero bytes
    /// (waits up to the busy timeout for writers; falls back to PASSIVE's
    /// result if they do not finish).
    pub fn shutdown_tick(&self) -> Result<TickReport> {
        match wal_checkpoint(&self.conn, "TRUNCATE") {
            Ok(r) if !r.busy => Ok(r),
            _ => self.tick(),
        }
    }

    pub fn wal_bytes(&self) -> u64 {
        wal_bytes(&self.path)
    }

    /// Newest `last_commit_wall` over every device's checkpoints (clock
    /// trust check, REFACTORING.md §5.5).
    pub fn newest_commit_wall(&self) -> Result<Option<EpochMs>> {
        newest_commit_wall(&self.conn)
    }

    /// The connection, for ad-hoc queries (export, tests).
    pub fn connection(&self) -> &Connection {
        &self.conn
    }
}
