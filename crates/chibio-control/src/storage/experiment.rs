//! Experiment folders and metadata (docs/STATE.md §1, §2, §3).
//!
//! Ownership (STATE.md §2): the supervisor calls everything about
//! `state/current_experiment.json`, `experiment.json` and `export/`; the
//! reactor process calls the `reactor.json` / `scripts/` functions for its own
//! device folder. Nothing here is written by two processes.
//!
//! # Decisions
//! * `create_experiment` does not set the current pointer; the supervisor
//!   calls [`ExperimentStore::set_current`] right after (it may first have to
//!   apply a time confirmation, §5.5).
//! * A pointer that names an *ended* experiment means `end_experiment` was
//!   interrupted between marking and deleting the pointer: the pointer is
//!   deleted and there is no current experiment (no fallback scan, which would
//!   revive an older run).
//! * Reactor snapshots are immutable: `reactor.json` is written last (it
//!   commits the snapshot) and an existing one is never overwritten.

use std::collections::BTreeMap;
use std::sync::Arc;

use chibio_api::data::{
    CurrentExperimentFile, ExperimentFile, ReactorFile, SCHEMA_VERSION, ScriptSnapshot, experiment_folder_name,
    is_valid_script_name,
};
use chibio_api::ids::DeviceId;
use chibio_api::time::ClockTrust;
use chibio_api::vars::{VarName, Value};
use chibio_clock::{Clock, EpochMs};

use super::io::{list_names, read_json, to_json_pretty};
use super::{Io, Layout, Result, StorageError, sha256_hex};

/// A script to snapshot at the first start.
#[derive(Clone, Debug)]
pub struct ScriptSource {
    /// Script name (`[a-z][a-z0-9_]*`, not reserved).
    pub name: String,
    /// Where it came from (information only, e.g. `scripts/std/thermostat.rhai`).
    pub origin: String,
    pub source: String,
}

/// The current experiment as found by [`ExperimentStore::current_experiment`].
#[derive(Clone, Debug, PartialEq)]
pub struct CurrentExperiment {
    pub folder: String,
    pub experiment: ExperimentFile,
    /// The pointer was missing or unreadable and was rebuilt by scanning.
    pub recovered: bool,
}

#[derive(Clone)]
pub struct ExperimentStore {
    layout: Layout,
    io: Io,
    clock: Arc<dyn Clock>,
}

fn check_folder(folder: &str) -> Result<()> {
    if folder.is_empty() || folder == "." || folder == ".." || folder.contains(['/', '\\', '\0']) {
        return Err(StorageError::Invalid(format!("invalid experiment folder {folder:?}")));
    }
    Ok(())
}

fn check_schema(schema: u32, what: &str) -> Result<()> {
    if schema == SCHEMA_VERSION {
        Ok(())
    } else {
        Err(StorageError::Invalid(format!("{what}: unsupported schema {schema}")))
    }
}

impl ExperimentStore {
    pub fn new(layout: Layout, io: Io, clock: Arc<dyn Clock>) -> Self {
        ExperimentStore { layout, io, clock }
    }

    pub fn layout(&self) -> &Layout {
        &self.layout
    }

    pub fn io(&self) -> &Io {
        &self.io
    }

    /// Supervisor start-up: deletes leftover `*.tmp` in `state/` and in every
    /// experiment folder (`experiment.json.tmp`).
    pub fn cleanup_stale_tmp(&self) -> Result<()> {
        let mut dirs = vec![self.layout.root_state_dir()];
        dirs.extend(list_names(&self.layout.experiments_dir()).into_iter().map(|f| self.layout.experiment_dir(&f)));
        for d in dirs {
            for n in list_names(&d) {
                if n.ends_with(".tmp") {
                    self.io.remove_tree(&d.join(n))?;
                }
            }
        }
        Ok(())
    }

    /// Reactor start-up: deletes leftover `*.tmp` in the device folder and its
    /// `scripts/` (checkpoints and packets are cleaned by their own owners).
    pub fn cleanup_device_tmp(&self, folder: &str, device: &DeviceId) -> Result<()> {
        check_folder(folder)?;
        for d in [self.layout.device_dir(folder, device), self.layout.scripts_dir(folder, device)] {
            for n in list_names(&d) {
                if n.ends_with(".tmp") {
                    self.io.remove_tree(&d.join(n))?;
                }
            }
        }
        Ok(())
    }

    // ----- experiments -----

    /// Creates `experiments/<created>_<name>[-n]/` and its `experiment.json`.
    /// `created` must be a trusted time (the caller applies `confirm_time`
    /// first if needed).
    pub fn create_experiment(
        &self,
        name: &str,
        created: EpochMs,
        created_clock: ClockTrust,
        devices: Vec<DeviceId>,
        reactor_names: BTreeMap<DeviceId, String>,
    ) -> Result<ExperimentFile> {
        let base = experiment_folder_name(created, name);
        self.io.create_dir_all(&self.layout.experiments_dir())?;
        let mut n = 1u32;
        let folder = loop {
            let candidate = if n == 1 { base.clone() } else { format!("{base}-{n}") };
            match self.io.create_dir(&self.layout.experiment_dir(&candidate)) {
                Ok(()) => break candidate,
                Err(StorageError::AlreadyExists(_)) => n += 1,
                Err(e) => return Err(e),
            }
        };
        let exp = ExperimentFile {
            schema: SCHEMA_VERSION,
            name: name.to_string(),
            folder: folder.clone(),
            created,
            created_clock,
            devices,
            reactor_names,
            ended: None,
        };
        self.write_experiment(&exp)?;
        self.io.sync(&self.layout.experiments_dir())?;
        Ok(exp)
    }

    fn write_experiment(&self, exp: &ExperimentFile) -> Result<()> {
        let path = self.layout.experiment_file(&exp.folder);
        self.io.write_atomic(&path, &to_json_pretty(&path, exp)?)
    }

    pub fn read_experiment(&self, folder: &str) -> Result<ExperimentFile> {
        check_folder(folder)?;
        let e: ExperimentFile = read_json(&self.layout.experiment_file(folder))?;
        check_schema(e.schema, "experiment.json")?;
        Ok(e)
    }

    /// All readable experiments, oldest first (by `created`, then folder).
    /// Folders without a readable `experiment.json` are skipped.
    pub fn list_experiments(&self) -> Vec<ExperimentFile> {
        let mut v: Vec<ExperimentFile> = list_names(&self.layout.experiments_dir())
            .iter()
            .filter_map(|f| match self.read_experiment(f) {
                Ok(e) => Some(e),
                Err(e) => {
                    tracing::warn!("skipping experiment folder {f}: {e}");
                    None
                }
            })
            .collect();
        v.sort_by(|a, b| (a.created, &a.folder).cmp(&(b.created, &b.folder)));
        v
    }

    /// Atomic read-modify-write of `experiment.json`.
    pub fn update_experiment(&self, folder: &str, f: impl FnOnce(&mut ExperimentFile)) -> Result<ExperimentFile> {
        let mut e = self.read_experiment(folder)?;
        f(&mut e);
        e.folder = folder.to_string();
        self.write_experiment(&e)?;
        Ok(e)
    }

    /// Appends `device` to `devices` (idempotent; join order is kept).
    pub fn add_device(&self, folder: &str, device: &DeviceId) -> Result<ExperimentFile> {
        let e = self.read_experiment(folder)?;
        if e.devices.contains(device) {
            return Ok(e);
        }
        self.update_experiment(folder, |e| e.devices.push(device.clone()))
    }

    /// Sets (or with `None` removes) the readable name of a reactor.
    pub fn set_reactor_name(&self, folder: &str, device: &DeviceId, name: Option<&str>) -> Result<ExperimentFile> {
        self.update_experiment(folder, |e| match name {
            Some(n) => {
                e.reactor_names.insert(device.clone(), n.to_string());
            }
            None => {
                e.reactor_names.remove(device);
            }
        })
    }

    /// Marks the experiment ended at `ended` (idempotent: an earlier `ended`
    /// is kept). The caller then calls [`clear_current`](Self::clear_current).
    pub fn end_experiment(&self, folder: &str, ended: EpochMs) -> Result<ExperimentFile> {
        let e = self.read_experiment(folder)?;
        if e.ended.is_some() {
            return Ok(e);
        }
        self.update_experiment(folder, |e| e.ended = Some(ended))
    }

    // ----- current pointer -----

    /// Writes `state/current_experiment.json` atomically.
    pub fn set_current(&self, folder: &str, set_at: EpochMs) -> Result<()> {
        check_folder(folder)?;
        let dir = self.layout.root_state_dir();
        self.io.create_dir_all(&dir)?;
        let path = self.layout.current_pointer();
        let p = CurrentExperimentFile { schema: SCHEMA_VERSION, folder: folder.to_string(), set_at };
        self.io.write_atomic(&path, &to_json_pretty(&path, &p)?)
    }

    /// Deletes the pointer and `fsync`s the directory (end of an experiment).
    pub fn clear_current(&self) -> Result<()> {
        let path = self.layout.current_pointer();
        if path.exists() {
            self.io.remove_file(&path)?;
            self.io.sync(&self.layout.root_state_dir())?;
        }
        Ok(())
    }

    /// The current experiment. If the pointer is missing, unreadable or names
    /// a missing experiment, the newest experiment without `ended` is used and
    /// the pointer rewritten (`recovered`); none left means no current
    /// experiment. See the module docs for the pointer-to-ended case.
    ///
    /// The pointer belongs to the supervisor: only the supervisor calls this.
    /// Reactor processes use [`peek_current_experiment`](Self::peek_current_experiment).
    pub fn current_experiment(&self) -> Result<Option<CurrentExperiment>> {
        self.resolve_current(true)
    }

    /// Like [`current_experiment`](Self::current_experiment) but never writes
    /// or deletes anything (no repair of the pointer): for the reactor
    /// processes, which must not race the supervisor on `state/` and share no
    /// `.tmp` name with it (CONCURRENCY-REVIEW.md C17).
    pub fn peek_current_experiment(&self) -> Result<Option<CurrentExperiment>> {
        self.resolve_current(false)
    }

    fn resolve_current(&self, repair: bool) -> Result<Option<CurrentExperiment>> {
        let pointer = read_json::<CurrentExperimentFile>(&self.layout.current_pointer())
            .and_then(|p| check_schema(p.schema, "current_experiment.json").map(|()| p));
        match pointer {
            Ok(p) => match self.read_experiment(&p.folder) {
                Ok(e) if e.ended.is_none() => {
                    return Ok(Some(CurrentExperiment { folder: p.folder, experiment: e, recovered: false }));
                }
                Ok(_) => {
                    if repair {
                        self.clear_current()?;
                    }
                    return Ok(None);
                }
                Err(e) => tracing::warn!("current experiment pointer is unusable ({e}); scanning"),
            },
            Err(StorageError::NotFound(_)) => {}
            Err(e) => tracing::warn!("current experiment pointer is unreadable ({e}); scanning"),
        }
        let newest = self.list_experiments().into_iter().rfind(|e| e.ended.is_none());
        match newest {
            Some(e) => {
                tracing::warn!("current experiment restored by scan: {}", e.folder);
                if repair {
                    self.set_current(&e.folder, self.clock.wall())?;
                }
                Ok(Some(CurrentExperiment { folder: e.folder.clone(), experiment: e, recovered: true }))
            }
            None => Ok(None),
        }
    }

    // ----- reactor snapshot -----

    /// Writes `<device>/scripts/<name>.rhai` for every script and then
    /// `<device>/reactor.json` (written last: it commits the snapshot). Fails
    /// with `AlreadyExists` if `reactor.json` exists; snapshots are immutable.
    pub fn write_reactor_snapshot(
        &self,
        folder: &str,
        device: &DeviceId,
        first_start: EpochMs,
        scripts: &[ScriptSource],
        initial_values: BTreeMap<VarName, Value>,
    ) -> Result<ReactorFile> {
        check_folder(folder)?;
        let rf = self.layout.reactor_file(folder, device);
        if rf.exists() {
            return Err(StorageError::AlreadyExists(rf));
        }
        let mut seen = std::collections::BTreeSet::new();
        for s in scripts {
            if !is_valid_script_name(&s.name) || !seen.insert(s.name.as_str()) {
                return Err(StorageError::Invalid(format!("invalid or duplicate script name {:?}", s.name)));
            }
        }
        let sdir = self.layout.scripts_dir(folder, device);
        self.io.create_dir_all(&sdir)?;
        let mut snaps = Vec::new();
        for s in scripts {
            let file = format!("scripts/{}.rhai", s.name);
            let path = self.layout.device_dir(folder, device).join(&file);
            self.io.write_atomic(&path, s.source.as_bytes())?;
            snaps.push(ScriptSnapshot {
                name: s.name.clone(),
                file,
                sha256: sha256_hex(s.source.as_bytes()),
                origin: s.origin.clone(),
            });
        }
        self.io.sync(&self.layout.device_dir(folder, device))?;
        let file = ReactorFile { schema: SCHEMA_VERSION, device_id: device.clone(), first_start, scripts: snaps, initial_values };
        self.io.write_atomic(&rf, &to_json_pretty(&rf, &file)?)?;
        self.io.sync(&self.layout.experiment_dir(folder))?;
        Ok(file)
    }

    /// `reactor.json` of the device, if it exists.
    pub fn read_reactor(&self, folder: &str, device: &DeviceId) -> Result<Option<ReactorFile>> {
        check_folder(folder)?;
        match read_json::<ReactorFile>(&self.layout.reactor_file(folder, device)) {
            Ok(r) => {
                check_schema(r.schema, "reactor.json")?;
                if &r.device_id != device {
                    return Err(StorageError::Invalid("reactor.json: device id mismatch".into()));
                }
                Ok(Some(r))
            }
            Err(StorageError::NotFound(_)) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Checks that every snapshot listed in `reactor.json` exists with the
    /// recorded hash (STATE.md 3.3: otherwise the run refuses to start).
    pub fn verify_snapshot(&self, folder: &str, device: &DeviceId, reactor: &ReactorFile) -> Result<()> {
        for s in &reactor.scripts {
            let src = self.read_script(folder, device, s)?;
            if sha256_hex(src.as_bytes()) != s.sha256 {
                return Err(StorageError::Invalid(format!("script {}: snapshot hash differs from reactor.json", s.name)));
            }
        }
        Ok(())
    }

    /// Source of a snapshotted script (not verified; see `verify_snapshot`).
    pub fn read_script(&self, folder: &str, device: &DeviceId, s: &ScriptSnapshot) -> Result<String> {
        let expected = format!("scripts/{}.rhai", s.name);
        if s.file != expected {
            return Err(StorageError::Invalid(format!("script {}: unexpected path {}", s.name, s.file)));
        }
        let path = self.layout.device_dir(folder, device).join(&s.file);
        std::fs::read_to_string(&path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                StorageError::NotFound(path)
            } else {
                StorageError::Io { path, source: e }
            }
        })
    }

    /// Script name to hash, as expected by `CheckpointLoader::load`.
    pub fn script_hashes(reactor: &ReactorFile) -> BTreeMap<String, String> {
        reactor.scripts.iter().map(|s| (s.name.clone(), s.sha256.clone())).collect()
    }
}
