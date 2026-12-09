//! Persistent storage layer (docs/STATE.md, docs/SQLITE-STORAGE-PLAN.md;
//! REFACTORING.md §5.4.7, §5.4.8, §5.4.11, §5.5).
//!
//! A pure library: no scripts, no runtime, no threads. The coordinator
//! decides *what* is stored and *when*; this module knows *how*.
//!
//! | Module | Content |
//! |---|---|
//! | [`db`] | the experiment database `experiment.sqlite`: `SupervisorDb`, `ReactorDb` (records + checkpoint in one transaction), `DbReader` |
//! | [`experiment`] | `ExperimentStore`: experiment folders and metadata (in the database), the current-experiment pointer (JSON), the durability tick |
//! | [`io`] | `Io`: atomic file writes (the pointer, CSV exports), with crash injection for tests |
//! | [`layout`] | `Layout`: paths under the data root |
//! | [`corrections`] | `ClockCorrections`: applying `clock_confirmed` / `clock_unresolved` |
//! | [`export`] | CSV export |
//!
//! Events produced by recovery (`checkpoint_fallback`) are *returned* as
//! structs; the coordinator turns them into records, since it owns `seq`,
//! time and segment.

pub mod corrections;
pub mod db;
pub mod experiment;
pub mod export;
pub mod io;
pub mod layout;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub use corrections::{ClockCorrections, CorrectedTime, TimeState};
pub use db::DbError;
pub use experiment::{CurrentExperiment, ExperimentStore};
pub use export::export_csv;
pub use io::Io;
pub use layout::Layout;

/// Default data root in production (D7).
pub const DEFAULT_DATA_DIR: &str = "/root/chibio";

/// Intervals (D20, D21). The defaults are the decided values (checkpoint
/// interval 15 min: user, 2026-12-09, to cut flash writes; a crash of the
/// whole controller is rare, and the records are committed every minute
/// regardless).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageConfig {
    /// Data flush interval in seconds (default 60).
    pub flush_interval_s: u64,
    /// Minimum time between (non-forced) checkpoints in seconds (default 900).
    pub checkpoint_interval_s: u64,
}

impl Default for StorageConfig {
    fn default() -> Self {
        StorageConfig { flush_interval_s: 60, checkpoint_interval_s: 900 }
    }
}

impl StorageConfig {
    pub fn flush_interval(&self) -> Duration {
        Duration::from_secs(self.flush_interval_s)
    }
    pub fn checkpoint_interval(&self) -> Duration {
        Duration::from_secs(self.checkpoint_interval_s)
    }
}

/// Errors of the storage layer.
#[derive(Debug, thiserror::Error)]
pub enum StorageError {
    #[error("{}: {source}", path.display())]
    Io { path: PathBuf, source: std::io::Error },
    #[error("{}: {source}", path.display())]
    Json { path: PathBuf, source: serde_json::Error },
    /// A crash injected by a test (`Io::crash_after`).
    #[error("injected crash (test)")]
    Injected,
    /// Bad argument or inconsistent content.
    #[error("{0}")]
    Invalid(String),
    #[error("already exists: {}", .0.display())]
    AlreadyExists(PathBuf),
    #[error("not found: {}", .0.display())]
    NotFound(PathBuf),
    /// The experiment database.
    #[error("{0}")]
    Db(DbError),
}

impl From<DbError> for StorageError {
    fn from(e: DbError) -> Self {
        match e {
            DbError::NotFound(p) => StorageError::NotFound(p),
            DbError::AlreadyExists(p) => StorageError::AlreadyExists(p),
            DbError::Invalid(m) => StorageError::Invalid(m),
            e => StorageError::Db(e),
        }
    }
}

pub type Result<T> = std::result::Result<T, StorageError>;

pub(crate) fn io_err(path: &std::path::Path) -> impl FnOnce(std::io::Error) -> StorageError + '_ {
    move |source| StorageError::Io { path: path.to_path_buf(), source }
}

/// Lowercase hex SHA-256.
pub fn sha256_hex(bytes: &[u8]) -> String {
    use sha2::Digest;
    hex::encode(sha2::Sha256::digest(bytes))
}
