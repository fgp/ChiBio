//! SQLite storage of an experiment (docs/SQLITE-STORAGE-PLAN.md).
//!
//! One shared database `experiments/<folder>/experiment.sqlite` per
//! experiment ([`db_path`]):
//!
//! | Handle | Process | Writes |
//! |---|---|---|
//! | [`SupervisorDb`] | supervisor | creates the file; the `experiment` row, `devices.name`; the durability tick |
//! | [`ReactorDb`] | one reactor process per device | its own rows: device registration, run config, scripts, records, segments, checkpoints |
//! | [`DbReader`] | anyone | nothing (read-only connection) |
//!
//! # Durability
//! Every read-write connection uses `journal_mode=WAL`, `synchronous=NORMAL`
//! and `wal_autocheckpoint=0`: a commit appends to the WAL without an fsync.
//! It is atomic and survives the crash of any process, but not a power loss.
//! [`SupervisorDb::tick`] (once a minute) runs
//! `PRAGMA wal_checkpoint(PASSIVE)`, which fsyncs the WAL, copies the
//! committed pages into the database file and fsyncs it: the experiment's one
//! durability sync. A reactor calls [`ReactorDb::checkpoint_wal`] itself after
//! its forced commits and every few minutes (the coordinator's `SELF_TICK`),
//! in case the supervisor's tick is missing. The WAL file's size is no signal
//! for that: it never shrinks after a reset (only TRUNCATE shrinks it).
//!
//! # Transactions
//! A writer prepares everything (JSON, validation) before `BEGIN IMMEDIATE`,
//! so the write lock is held for the inserts only (milliseconds). Other
//! writers wait up to [`BUSY_TIMEOUT`]. A failed commit is rolled back and
//! leaves the handle's in-memory state as before: the caller keeps its
//! buffer and retries the same [`Commit`] later.

pub mod schema;

mod convert;
mod reactor;
mod supervisor;
#[cfg(test)]
mod crash_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod read_tests;
#[cfg(test)]
mod history_tests;

use std::path::{Path, PathBuf};

use rusqlite::{Connection, OpenFlags};

pub(crate) use convert::validate_record;
// The read side lives in `chibio-store-read` (docs/UI-BACKEND.md B4).
pub use chibio_store_read::{
    BUSY_TIMEOUT, DbError, DbReader, DeviceInfo, ExperimentMeta, Result, RunConfig, ScriptRow, SegmentInfo, VType,
    json_err,
};
pub use reactor::{CheckpointData, CheckpointFallback, Commit, CommitReport, Loaded, LoadedCheckpoint, ReactorDb};
pub use supervisor::{SupervisorDb, TRUNCATE_ATTEMPTS, TRUNCATE_PAUSE, TickReport};
use chibio_store_read::{check_header, wal_bytes};

/// File name of the experiment database inside the experiment folder.
pub const DB_FILE: &str = "experiment.sqlite";

/// Checkpoints kept per device (the newest is used, the one before is the
/// fallback).
pub const CHECKPOINTS_KEPT: u64 = 2;

/// Live WAL size ([`TickReport::wal_live_bytes`]) above which the supervisor's
/// durability tick raises an alert: something (a reader that never ended its
/// transaction) keeps the WAL from being reset.
pub const WAL_ALERT_BYTES: u64 = 64 << 20;

/// WAL size above which the crash test checkpoints the WAL itself (the
/// coordinator uses a time interval instead).
pub const WAL_LIMIT_BYTES: u64 = 4 << 20;

/// `experiments/<folder>/experiment.sqlite`.
pub fn db_path(experiment_dir: &Path) -> PathBuf {
    experiment_dir.join(DB_FILE)
}

/// Opens an existing database read-write (never creates it) and sets the
/// connection pragmas. Checks `application_id` and that the version is at
/// most [`schema::SCHEMA_VERSION`]; returns the version.
pub(crate) fn open_rw(path: &Path) -> Result<(Connection, i32)> {
    if !path.exists() {
        return Err(DbError::NotFound(path.to_path_buf()));
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI,
    )?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    let version = check_header(&conn, path)?;
    let mode: String = conn.query_row("PRAGMA journal_mode = WAL", [], |r| r.get(0))?;
    if !mode.eq_ignore_ascii_case("wal") {
        return Err(DbError::Invalid(format!("{}: cannot switch to WAL (journal_mode {mode})", path.display())));
    }
    conn.pragma_update(None, "synchronous", "NORMAL")?;
    conn.pragma_update(None, "wal_autocheckpoint", 0)?;
    conn.pragma_update(None, "foreign_keys", "ON")?;
    Ok((conn, version))
}

/// `PRAGMA wal_checkpoint(<mode>)`.
pub(crate) fn wal_checkpoint(conn: &Connection, mode: &str) -> Result<TickReport> {
    let (busy, log, ckpt): (i64, i64, i64) =
        conn.query_row(&format!("PRAGMA wal_checkpoint({mode})"), [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(TickReport { busy: busy != 0, wal_frames: log, checkpointed: ckpt })
}
