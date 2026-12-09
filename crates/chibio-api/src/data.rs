//! Persisted data formats (REFACTORING.md §5.4.8, §5.4.11; docs/STATE.md):
//! data records and packets, checkpoint files, experiment/reactor metadata
//! and the current-experiment pointer.
//!
//! All files are UTF-8 JSON. Every top-level file carries `"schema"`; readers
//! reject versions they do not know. Field order in the structs is the
//! serialised order.

use std::collections::BTreeMap;

use chibio_clock::EpochMs;
use serde::{Deserialize, Serialize};

use crate::ids::{DeviceId, Slot};
use crate::time::{ClockTrust, TimeSource};
use crate::vars::{VarName, Value, is_identifier};

/// Schema version of every file defined in this module.
pub const SCHEMA_VERSION: u32 = 1;

// ---------------------------------------------------------------------------
// Records
// ---------------------------------------------------------------------------

/// One entry of a reactor's data stream (§5.4.11).
///
/// ```json
/// { "seq": 18342, "kind": "sample", "values": {"cycle.od": 0.512, "temp.ir": 37.02},
///   "source": "cycle", "slot": "M0", "t_wall": 1765180800123, "t_exp": 86400.12,
///   "t_tentative": false, "segment": 3 }
/// ```
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Record {
    /// Strictly increasing within the reactor run's stream (per experiment and
    /// device), starting at 1, with no gaps in what was written.
    pub seq: u64,
    /// The kind and its payload; serialised flattened, with `"kind"` as tag.
    #[serde(flatten)]
    pub body: RecordBody,
    /// Producer: a script name, `"runtime"`, `"manual"`, `"hal"`, or, for
    /// `clock_confirmed`, the [`TimeSource`] (`"ntp"` / `"user"`).
    pub source: String,
    /// Slot the reactor was plugged into when the record was produced; `None`
    /// if it was absent. The only place the slot is persisted (§3.8).
    pub slot: Option<Slot>,
    /// Wall time (epoch ms) when the record was produced; tentative if
    /// `t_tentative`.
    pub t_wall: EpochMs,
    /// Elapsed experiment time in seconds (accumulated across resumes; see
    /// docs/STATE.md "Experiment time").
    pub t_exp: f64,
    /// `true` while the clock was unconfirmed: add the `gap_s` of the
    /// `clock_confirmed` record of the same `segment` to `t_wall` and `t_exp`.
    pub t_tentative: bool,
    /// Resume counter of this reactor run: 0 for the first start in the
    /// experiment, +1 for every later start or resume (each opens a new
    /// segment).
    pub segment: u32,
}

/// The kind-specific part of a [`Record`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RecordBody {
    /// Recorded values: the `record`-flagged variables (written by the
    /// recorder after each handler run of a script that changed any, and at
    /// least once per minute), or a script's own `record(#{..})` (keys
    /// prefixed with `<script>.`).
    Sample { values: BTreeMap<String, Value> },
    /// Something happened; see [`events`] for the names and their `data`.
    Event {
        event: String,
        #[serde(default)]
        data: serde_json::Value,
    },
    /// The clock became trusted. `segment` (of the record) is the segment the
    /// correction applies to; `source` is `"ntp"` or `"user"`.
    ClockConfirmed {
        /// Correction in seconds to add to `t_wall`/`t_exp` of every tentative
        /// record of that segment. May be negative.
        gap_s: f64,
        /// The true wall time at the segment's resume.
        true_resume_wall: EpochMs,
    },
    /// An earlier segment whose gap can never be computed (several restarts
    /// before the clock was confirmed). Its timestamps stay tentative;
    /// exporters flag or drop it. `segment` is that segment.
    ClockUnresolved {},
}

impl Record {
    /// The record's kind name (`"sample"`, `"event"`, `"clock_confirmed"`,
    /// `"clock_unresolved"`).
    pub fn kind(&self) -> &'static str {
        match self.body {
            RecordBody::Sample { .. } => "sample",
            RecordBody::Event { .. } => "event",
            RecordBody::ClockConfirmed { .. } => "clock_confirmed",
            RecordBody::ClockUnresolved {} => "clock_unresolved",
        }
    }
}

/// Event names used in [`RecordBody::Event`] (docs/STATE.md lists the `data`
/// fields of each). Producers must use these constants.
pub mod events {
    /// The reactor joined the experiment (`data`: scripts with hashes).
    pub const JOINED: &str = "joined";
    /// A script was switched on (`data`: script, by: "user").
    pub const SCRIPT_ACTIVATED: &str = "script_activated";
    /// A script was switched off (`data`: script, by: "user" | "self" |
    /// "failure" | "experiment_end").
    pub const SCRIPT_DEACTIVATED: &str = "script_deactivated";
    /// Resumed after a restart (`data`: checkpoint_seq, data_seq, gap_s or
    /// null if unconfirmed, fallback: bool).
    pub const RESUME: &str = "resume";
    /// The latest checkpoint was invalid; an older one was used
    /// (`data`: bad_seq, used_seq, error).
    pub const CHECKPOINT_FALLBACK: &str = "checkpoint_fallback";
    /// The newest packet's latest version was unreadable; the previous version
    /// was used (`data`: packet, bad_version, used_version, lost_after_seq).
    pub const DATA_FALLBACK: &str = "data_fallback";
    /// A handler run failed (`data`: script, handler, error, consecutive).
    pub const SCRIPT_ERROR: &str = "script_error";
    /// A script became `Failed` (`data`: script, error).
    pub const SCRIPT_FAILED: &str = "script_failed";
    /// A restored `state` field is no longer declared and was dropped
    /// (`data`: script, field).
    pub const STATE_FIELD_DROPPED: &str = "state_field_dropped";
    /// A resource changed owner (`data`: resource, from, to).
    pub const OWNERSHIP_CHANGED: &str = "ownership_changed";
    /// The HAL reported the device Faulted / Absent (`data`: state, reason);
    /// scripts pause.
    pub const DEVICE_UNAVAILABLE: &str = "device_unavailable";
    /// The device is Ready again (`data`: slot, boot_epoch, gap_s).
    pub const DEVICE_READY: &str = "device_ready";
    /// The device appeared in another slot (`data`: from, to).
    pub const SLOT_CHANGED: &str = "slot_changed";
    /// `boot_epoch` changed; outputs were re-applied (`data`: boot_epoch).
    pub const OUTPUTS_REAPPLIED: &str = "outputs_reapplied";
    /// The HAL's thermal interlock locked the heater (`data`: the
    /// `HeaterLock`).
    pub const HEATER_LOCKED: &str = "heater_locked";
    /// The heater lock cleared (`data`: {}).
    pub const HEATER_UNLOCKED: &str = "heater_unlocked";
    /// A variable was written through the API (`data`: name, value, old).
    pub const VARIABLE_SET: &str = "variable_set";
    /// OD calibration (`data`: raw, actual_od, od_zero).
    pub const OD_CALIBRATED: &str = "od_calibrated";
    /// NTP corrected the clock after a user confirmation (`data`: delta_s).
    pub const CLOCK_DISCREPANCY: &str = "clock_discrepancy";
    /// A script `log(...)` at level warn or error (`data`: script, level,
    /// message). Info logs go to the process log only.
    pub const SCRIPT_LOG: &str = "script_log";
}

// ---------------------------------------------------------------------------
// Packets
// ---------------------------------------------------------------------------

/// One version of one packet file (§5.4.11, docs/STATE.md "Packets").
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Packet {
    pub schema: u32,
    /// Experiment folder name.
    pub experiment: String,
    pub device_id: DeviceId,
    /// Packet number, from 1.
    pub packet: u64,
    /// Version of this packet, from 1.
    pub version: u64,
    /// `seq` of the first and last record (never written empty).
    pub first_seq: u64,
    pub last_seq: u64,
    pub records: Vec<Record>,
}

/// File name of a packet: `packet-000041.json` (final) or
/// `packet-000042.v000017.json` (a version of the newest packet). Numbers are
/// zero-padded to at least 6 digits.
pub fn packet_file_name(packet: u64, version: Option<u64>) -> String {
    match version {
        None => format!("packet-{packet:06}.json"),
        Some(v) => format!("packet-{packet:06}.v{v:06}.json"),
    }
}

/// Parses a packet file name; returns `(packet, version)`. Ignores `.tmp`
/// files (returns `None`).
pub fn parse_packet_file_name(name: &str) -> Option<(u64, Option<u64>)> {
    let stem = name.strip_prefix("packet-")?.strip_suffix(".json")?;
    match stem.split_once(".v") {
        None => Some((stem.parse().ok()?, None)),
        Some((p, v)) => Some((p.parse().ok()?, Some(v.parse().ok()?))),
    }
}

// ---------------------------------------------------------------------------
// Checkpoints
// ---------------------------------------------------------------------------

/// Directory name of checkpoint `seq`: `ckpt-000124` (`.tmp` / `.corrupt`
/// suffixes are added by the protocol).
pub fn checkpoint_dir_name(seq: u64) -> String {
    format!("ckpt-{seq:06}")
}

/// `MANIFEST.json`, written last; its presence commits the checkpoint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct CheckpointManifest {
    pub schema: u32,
    pub seq: u64,
    pub device_id: DeviceId,
    /// Experiment folder name.
    pub experiment: String,
    pub written_at: EpochMs,
    /// Script name → SHA-256 (lowercase hex) of its snapshot in `scripts/`.
    pub script_hashes: BTreeMap<String, String>,
    /// Every other file of the checkpoint (relative paths, `/`-separated).
    pub files: Vec<ManifestFile>,
}

/// One file listed in a [`CheckpointManifest`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ManifestFile {
    pub path: String,
    pub size: u64,
    /// Lowercase hex SHA-256 of the file contents.
    pub sha256: String,
}

/// Persisted lifecycle of a reactor run before B1 (docs/UI-BACKEND.md):
/// `running` = every script active, `idle` = none. No longer written; read
/// from older checkpoints only.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PersistedLifecycle {
    Running,
    Idle,
}

/// A timer of a script, persisted so `ev.dt` / `ev.missed` survive restarts.
/// Times are experiment time (`t_exp`, seconds).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TimerState {
    pub handler: String,
    /// `every(period)` timers have a period; `after()` one-shots do not.
    pub period_s: Option<f64>,
    /// Experiment time of this handler's last completed run, if any.
    pub last_run_exp_s: Option<f64>,
    /// When it is next due.
    pub next_due_exp_s: f64,
    /// A queued named event (`<source>.<name>`) to deliver to `handler` at
    /// `next_due_exp_s` (docs/EVENTS.md §4); `None` for a timer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub event: Option<String>,
}

/// Persisted health of a script.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum PersistedScriptState {
    /// Not failed (whether it is active is `RunCheckpoint::active`).
    Active,
    /// Stays failed across a resume until it is activated again.
    Failed { error: String },
}

/// `run.json` in a checkpoint.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunCheckpoint {
    pub schema: u32,
    /// Before B1 only (see [`PersistedLifecycle`]); not written any more.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lifecycle: Option<PersistedLifecycle>,
    /// The active scripts, restored without running their activation check
    /// (a checkpoint exists only for a joined reactor). Use
    /// [`active_set`](Self::active_set).
    #[serde(default)]
    pub active: Vec<String>,
    /// Accumulated experiment time at `last_commit_wall`, seconds.
    pub elapsed_s: f64,
    /// Wall time of the commit (used for the gap and the clock sanity check).
    pub last_commit_wall: EpochMs,
    /// Whether `last_commit_wall` was trusted when written.
    pub last_commit_trusted: bool,
    /// Current segment and whether its timestamps are tentative.
    pub segment: u32,
    pub segment_tentative: bool,
    /// Earlier tentative segments that can no longer be resolved.
    pub unresolved_segments: Vec<u32>,
    /// Highest data `seq` flushed to a packet when the checkpoint was taken.
    pub last_flushed_seq: u64,
    /// Per script: timers.
    pub timers: BTreeMap<String, Vec<TimerState>>,
    /// Per script and handler: experiment time of its last run (also of
    /// inactive scripts, so `ev.first` / `ev.dt` survive a re-activation).
    #[serde(default)]
    pub last_runs: BTreeMap<String, BTreeMap<String, f64>>,
    pub scripts: BTreeMap<String, PersistedScriptState>,
    /// Raw resource namespaces held by the `manual` owner.
    pub manual_owned: Vec<String>,
}

impl RunCheckpoint {
    /// The scripts to re-activate on resume: the saved active set, or, for a
    /// checkpoint written before B1, every script that is not failed if the
    /// lifecycle was `running`.
    pub fn active_set(&self) -> Vec<String> {
        match self.lifecycle {
            Some(PersistedLifecycle::Running) => self
                .scripts
                .iter()
                .filter(|(_, s)| matches!(s, PersistedScriptState::Active))
                .map(|(n, _)| n.clone())
                .collect(),
            Some(PersistedLifecycle::Idle) => Vec::new(),
            None => self.active.clone(),
        }
    }
}

/// `script_state/<script>.json` in a checkpoint: the committed `state` map.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ScriptStateFile {
    pub schema: u32,
    pub script: String,
    /// Plain data only (numbers, bools, strings, arrays and maps of those).
    pub state: serde_json::Map<String, serde_json::Value>,
}

/// `vars.json` in a checkpoint: all `persist`-flagged variables.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct VarsFile {
    pub schema: u32,
    pub values: BTreeMap<VarName, Value>,
}

/// One point of the downsampled UI history.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HistoryPoint {
    pub t_exp: f64,
    pub t_wall: EpochMs,
    pub t_tentative: bool,
    pub segment: u32,
    /// Numeric `record` variables at that time.
    pub values: BTreeMap<String, f64>,
}

/// `history.json` in a checkpoint (≤ 200 points, legacy downsampling).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HistoryFile {
    pub schema: u32,
    pub points: Vec<HistoryPoint>,
}

// ---------------------------------------------------------------------------
// Experiment metadata
// ---------------------------------------------------------------------------

/// `experiments/<folder>/experiment.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ExperimentFile {
    pub schema: u32,
    /// The name exactly as the user typed it.
    pub name: String,
    /// The folder name (`<created>_<sanitised name>[-n]`).
    pub folder: String,
    /// Creation time (trusted: experiments are only created with a trusted
    /// or just-confirmed clock).
    pub created: EpochMs,
    /// How the creation time was trusted.
    pub created_clock: ClockTrust,
    /// Devices that have joined (started at least once), in join order.
    pub devices: Vec<DeviceId>,
    /// Optional readable names. UI and CSV only; never used in paths.
    #[serde(default)]
    pub reactor_names: BTreeMap<DeviceId, String>,
    /// Set when the experiment was ended.
    pub ended: Option<EpochMs>,
    /// Free-text notes (at most 64 KiB; docs/UI-BACKEND.md B7). Empty if none.
    #[serde(default)]
    pub notes: String,
}

/// Source snapshot of one attached script.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScriptSnapshot {
    /// Script name (namespace of its exports), `[a-z][a-z0-9_]*`.
    pub name: String,
    /// Path relative to the reactor folder: `scripts/<name>.rhai`.
    pub file: String,
    /// Lowercase hex SHA-256 of the file.
    pub sha256: String,
    /// Where it was copied from (e.g. `scripts/std/thermostat.rhai`), for
    /// information.
    pub origin: String,
}

/// `experiments/<folder>/<device-id>/reactor.json`.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ReactorFile {
    pub schema: u32,
    pub device_id: DeviceId,
    /// First start of this reactor in the experiment.
    pub first_start: EpochMs,
    pub scripts: Vec<ScriptSnapshot>,
    /// Obsolete (B1): the run configuration has no initial values.
    #[serde(default)]
    pub initial_values: BTreeMap<VarName, Value>,
}

/// `state/current_experiment.json`: pointer to the current experiment.
/// Absent file = no current experiment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CurrentExperimentFile {
    pub schema: u32,
    /// Folder name under `experiments/`.
    pub folder: String,
    pub set_at: EpochMs,
}

/// Reduces a user-typed experiment name to `[A-Za-z0-9._-]` for the folder
/// name: each run of other characters becomes one `-`; leading/trailing `-`
/// and `.` are trimmed; at most 64 characters; empty → `"experiment"`.
pub fn sanitise_experiment_name(name: &str) -> String {
    let mut out = String::new();
    let mut pending_dash = false;
    for c in name.chars() {
        if c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-' {
            if pending_dash && !out.is_empty() {
                out.push('-');
            }
            pending_dash = false;
            out.push(c);
        } else {
            pending_dash = true;
        }
    }
    let trimmed: String = out.trim_matches(['-', '.']).chars().take(64).collect();
    let trimmed = trimmed.trim_end_matches(['-', '.']).to_string();
    if trimmed.is_empty() { "experiment".to_string() } else { trimmed }
}

/// The folder name for an experiment created at `created`:
/// `2026-12-08T15-30-00_glucose-pulse`. On collision the supervisor appends
/// `-2`, `-3`, ….
pub fn experiment_folder_name(created: EpochMs, name: &str) -> String {
    format!("{}_{}", crate::time::folder_timestamp(created), sanitise_experiment_name(name))
}

/// Whether `s` is a valid script name (`[a-z][a-z0-9_]{0,31}`, not a reserved
/// namespace; see docs/SCRIPTING.md).
pub fn is_valid_script_name(s: &str) -> bool {
    is_identifier(s) && !crate::RESERVED_NAMESPACES.contains(&s)
}

/// Convenience: the `source` string for a [`TimeSource`].
pub fn time_source_str(s: TimeSource) -> &'static str {
    s.as_str()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ids::Slot;

    #[test]
    fn legacy_checkpoint_maps_to_an_active_set() {
        let mut j = serde_json::json!({
            "schema": 1, "lifecycle": "running", "elapsed_s": 1.0, "last_commit_wall": 1,
            "last_commit_trusted": true, "segment": 0, "segment_tentative": false,
            "unresolved_segments": [], "last_flushed_seq": 0, "timers": {},
            "scripts": {"a": {"state": "active"}, "b": {"state": "failed", "error": "x"}},
            "manual_owned": []
        });
        let cp: RunCheckpoint = serde_json::from_value(j.clone()).unwrap();
        assert_eq!(cp.active_set(), vec!["a".to_string()]);
        j["lifecycle"] = "idle".into();
        let cp: RunCheckpoint = serde_json::from_value(j.clone()).unwrap();
        assert!(cp.active_set().is_empty());
        // New format: no lifecycle, an explicit set; round trip.
        let cp = RunCheckpoint { lifecycle: None, active: vec!["b".into()], ..cp };
        let back: RunCheckpoint = serde_json::from_str(&serde_json::to_string(&cp).unwrap()).unwrap();
        assert_eq!(back.active_set(), vec!["b".to_string()]);
        assert!(!serde_json::to_string(&cp).unwrap().contains("lifecycle"));
    }

    #[test]
    fn record_json_shape() {
        let r = Record {
            seq: 18342,
            body: RecordBody::Sample { values: [("cycle.od".to_string(), Value::Float(0.512))].into() },
            source: "cycle".into(),
            slot: Some(Slot::M0),
            t_wall: EpochMs(1765180800123),
            t_exp: 86400.12,
            t_tentative: false,
            segment: 3,
        };
        let j = serde_json::to_value(&r).unwrap();
        assert_eq!(j["kind"], "sample");
        assert_eq!(j["values"]["cycle.od"], 0.512);
        assert_eq!(j["slot"], "M0");
        assert_eq!(serde_json::from_value::<Record>(j).unwrap(), r);

        let e = Record {
            body: RecordBody::Event { event: events::SCRIPT_FAILED.into(), data: serde_json::json!({"script": "light"}) },
            ..r.clone()
        };
        let j = serde_json::to_value(&e).unwrap();
        assert_eq!(j["kind"], "event");
        assert_eq!(j["event"], "script_failed");
        assert_eq!(serde_json::from_value::<Record>(j).unwrap(), e);

        let c = Record { body: RecordBody::ClockConfirmed { gap_s: -3.5, true_resume_wall: EpochMs(5) }, ..r };
        let j = serde_json::to_value(&c).unwrap();
        assert_eq!(j["kind"], "clock_confirmed");
        assert_eq!(serde_json::from_value::<Record>(j).unwrap(), c);
    }

    #[test]
    fn packet_names() {
        assert_eq!(packet_file_name(41, None), "packet-000041.json");
        assert_eq!(packet_file_name(42, Some(17)), "packet-000042.v000017.json");
        assert_eq!(parse_packet_file_name("packet-000042.v000017.json"), Some((42, Some(17))));
        assert_eq!(parse_packet_file_name("packet-000041.json"), Some((41, None)));
        assert_eq!(parse_packet_file_name("packet-000042.v000017.json.tmp"), None);
        assert_eq!(checkpoint_dir_name(124), "ckpt-000124");
    }

    #[test]
    fn folder_names() {
        assert_eq!(sanitise_experiment_name("glucose pulse"), "glucose-pulse");
        assert_eq!(sanitise_experiment_name("  ../Ä ö//x  "), "x");
        assert_eq!(sanitise_experiment_name("///"), "experiment");
        assert_eq!(experiment_folder_name(EpochMs(0), "a b"), "1970-01-01T00-00-00_a-b");
    }
}
