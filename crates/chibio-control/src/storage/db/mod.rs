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
mod read;
mod supervisor;
#[cfg(test)]
mod crash_tests;
#[cfg(test)]
mod tests;
#[cfg(test)]
mod read_tests;

use std::path::{Path, PathBuf};
use std::time::Duration;

use rusqlite::{Connection, OpenFlags};

pub use convert::VType;
pub(crate) use convert::validate_record;
pub use reactor::{
    CheckpointData, CheckpointFallback, Commit, CommitReport, Loaded, LoadedCheckpoint, ReactorDb, RunConfig,
    ScriptRow,
};
pub use read::{DbReader, SegmentInfo};
pub use supervisor::{DeviceInfo, ExperimentMeta, SupervisorDb, TickReport};

/// File name of the experiment database inside the experiment folder.
pub const DB_FILE: &str = "experiment.sqlite";

/// How long a writer waits for the write lock before the commit fails with a
/// busy error (the caller keeps its data and retries at the next flush).
pub const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// Checkpoints kept per device (the newest is used, the one before is the
/// fallback).
pub const CHECKPOINTS_KEPT: u64 = 2;

/// WAL size above which the crash test checkpoints the WAL itself (the
/// coordinator uses a time interval instead).
pub const WAL_LIMIT_BYTES: u64 = 4 << 20;

/// `experiments/<folder>/experiment.sqlite`.
pub fn db_path(experiment_dir: &Path) -> PathBuf {
    experiment_dir.join(DB_FILE)
}

/// Errors of the database layer.
#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("sqlite: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("{what}: {source}")]
    Json { what: String, source: serde_json::Error },
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: std::io::Error },
    #[error("{}: not an experiment database (application_id {found:#x})", path.display())]
    NotExperimentDb { path: PathBuf, found: i32 },
    #[error("{}: schema version {found} is not supported by this build (knows 1..={})", path.display(), schema::SCHEMA_VERSION)]
    UnsupportedVersion { path: PathBuf, found: i32 },
    #[error("{}: integrity check failed: {detail}", path.display())]
    Corrupt { path: PathBuf, detail: String },
    #[error("already exists: {}", .0.display())]
    AlreadyExists(PathBuf),
    #[error("not found: {}", .0.display())]
    NotFound(PathBuf),
    /// Bad argument or inconsistent content.
    #[error("{0}")]
    Invalid(String),
    /// Checkpoints exist but none deserialises; the run must not resume.
    /// `errors` lists `(seq, reason)`, newest first.
    #[error("no valid checkpoint ({} tried)", errors.len())]
    NoValidCheckpoint { errors: Vec<(u64, String)> },
}

impl DbError {
    /// The write lock could not be taken within [`BUSY_TIMEOUT`] (or the
    /// database was locked): retry later.
    pub fn is_busy(&self) -> bool {
        matches!(
            self,
            DbError::Sqlite(rusqlite::Error::SqliteFailure(e, _))
                if matches!(e.code, rusqlite::ErrorCode::DatabaseBusy | rusqlite::ErrorCode::DatabaseLocked)
        )
    }
}

pub type Result<T> = std::result::Result<T, DbError>;

pub(crate) fn json_err(what: impl Into<String>) -> impl FnOnce(serde_json::Error) -> DbError {
    let what = what.into();
    move |source| DbError::Json { what, source }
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

/// Opens an existing database read-only.
pub(crate) fn open_ro(path: &Path) -> Result<(Connection, i32)> {
    if !path.exists() {
        return Err(DbError::NotFound(path.to_path_buf()));
    }
    let conn = Connection::open_with_flags(
        path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX | OpenFlags::SQLITE_OPEN_URI,
    )?;
    conn.busy_timeout(BUSY_TIMEOUT)?;
    let version = check_header(&conn, path)?;
    Ok((conn, version))
}

fn check_header(conn: &Connection, path: &Path) -> Result<i32> {
    let app: i32 = conn.query_row("PRAGMA application_id", [], |r| r.get(0))?;
    if app != schema::APPLICATION_ID {
        return Err(DbError::NotExperimentDb { path: path.to_path_buf(), found: app });
    }
    let version: i32 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if !(1..=schema::SCHEMA_VERSION).contains(&version) {
        return Err(DbError::UnsupportedVersion { path: path.to_path_buf(), found: version });
    }
    Ok(version)
}

/// Size of the WAL file (0 if absent).
pub(crate) fn wal_bytes(path: &Path) -> u64 {
    let mut p = path.as_os_str().to_owned();
    p.push("-wal");
    std::fs::metadata(PathBuf::from(p)).map(|m| m.len()).unwrap_or(0)
}

/// `PRAGMA wal_checkpoint(<mode>)`.
pub(crate) fn wal_checkpoint(conn: &Connection, mode: &str) -> Result<TickReport> {
    let (busy, log, ckpt): (i64, i64, i64) =
        conn.query_row(&format!("PRAGMA wal_checkpoint({mode})"), [], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
    Ok(TickReport { busy: busy != 0, wal_frames: log, checkpointed: ckpt })
}
