//! Persistent storage layer (WP 3.2a; docs/STATE.md, REFACTORING.md §5.4.7,
//! §5.4.8, §5.4.11, §5.5).
//!
//! A pure library: no scripts, no runtime, no threads. The coordinator
//! (WP 3.2b) decides *what* is stored and *when*; this module knows *how* to
//! put it on disk so that a crash at any instant leaves a usable state.
//!
//! | Module | Content |
//! |---|---|
//! | [`io`] | `Io`: every filesystem step goes through it (fsync/rename/delete), with crash injection for tests |
//! | [`layout`] | `Layout`: paths under the data root |
//! | [`experiment`] | `ExperimentStore`: experiment folders, `experiment.json`, the current-experiment pointer, reactor snapshots |
//! | [`checkpoint`] | `CheckpointWriter`, `CheckpointLoader` |
//! | [`packets`] | `RecordWriter`, `RecordReader`, recovery |
//! | [`corrections`] | `ClockCorrections`: applying `clock_confirmed` / `clock_unresolved` |
//! | [`export`] | CSV export |
//!
//! # Threading and ownership
//! Writers (`CheckpointWriter`, `RecordWriter`) are plain `&mut self` structs;
//! the owner (one writer thread per reactor process) serialises access. Readers
//! (`RecordReader`, `export`) are read-only and safe to run concurrently with
//! the writer, also from another process: they never delete or rename
//! anything. Cleanup of leftovers (`*.tmp`, stale versions) happens in
//! `RecordWriter::open` / `CheckpointLoader::load` / `ExperimentStore::cleanup_*`,
//! which run at process start-up while nobody else writes.
//!
//! # Decisions (the spec left them open)
//! * Files are compact JSON, except the small metadata files, which are
//!   pretty-printed.
//! * Packet files exceed the limit only by a single oversized flush
//!   (STATE.md 7.2 step 3); the size estimate of the "fits" branch includes a
//!   small slack for the header, so such a version never exceeds it.
//! * Events produced by recovery (`checkpoint_fallback`, `data_fallback`) are
//!   *returned* as structs; the coordinator turns them into records, since it
//!   owns `seq`, time and segment.

pub mod checkpoint;
pub mod corrections;
pub mod db;
pub mod experiment;
pub mod export;
pub mod io;
pub mod layout;
pub mod packets;
#[cfg(test)]
mod tests;

use std::path::PathBuf;
use std::time::Duration;

use serde::{Deserialize, Serialize};

pub use checkpoint::{
    CheckpointFallback, CheckpointLoader, CheckpointPayload, CheckpointWriter, LoadOutcome, LoadedCheckpoint,
    WriteOutcome,
};
pub use corrections::{ClockCorrections, CorrectedTime, TimeState, clock_confirmed_draft, clock_unresolved_draft};
pub use experiment::{CurrentExperiment, ExperimentStore, ScriptSource};
pub use export::export_csv;
pub use io::Io;
pub use layout::Layout;
pub use packets::{DataFallback, OpenReport, PacketProblem, ReadResult, RecordDraft, RecordReader, RecordWriter};

/// Default data root in production (D7).
pub const DEFAULT_DATA_DIR: &str = "/root/chibio";

/// Limits and intervals (D20, D21). The defaults are the decided values.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct StorageConfig {
    /// Packet size limit in bytes (default 64 KiB = 65 536).
    pub packet_limit_bytes: usize,
    /// Data flush interval in seconds (default 60).
    pub flush_interval_s: u64,
    /// Minimum time between (non-forced) checkpoints in seconds (default 60).
    pub checkpoint_interval_s: u64,
    /// Valid checkpoints kept (default 2).
    pub checkpoints_kept: usize,
    /// `.corrupt` checkpoint directories kept (default 5).
    pub corrupt_kept: usize,
}

impl Default for StorageConfig {
    fn default() -> Self {
        StorageConfig {
            packet_limit_bytes: 64 * 1024,
            flush_interval_s: 60,
            checkpoint_interval_s: 60,
            checkpoints_kept: 2,
            corrupt_kept: 5,
        }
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
    /// Checkpoints exist but none is valid (STATE.md 5.4 step 4); the run must
    /// not resume. `errors` lists `(seq, reason)`, newest first.
    #[error("no valid checkpoint ({} tried)", errors.len())]
    NoValidCheckpoint { errors: Vec<(u64, String)> },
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
