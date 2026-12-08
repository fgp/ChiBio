//! Checkpoints (docs/STATE.md §5; REFACTORING.md §5.4.8).
//!
//! # Write protocol ([`CheckpointWriter::write`])
//! 1. create `ckpt-<seq>.tmp/` and `script_state/`, write every file, `fsync`
//!    each;
//! 2. write `MANIFEST.json` last (sizes and SHA-256 of every other file,
//!    script hashes), `fsync` it and the directories;
//! 3. `rename` `ckpt-<seq>.tmp` to `ckpt-<seq>`, `fsync` the state directory;
//! 4. keep the two newest valid checkpoints, delete older ones, rename
//!    invalid ones to `.corrupt` (at most 5 of those are kept).
//!
//! A crash at any step leaves the previous valid checkpoint intact; before
//! step 3 the new one does not exist (a `.tmp` directory is garbage); after it,
//! the new one is complete.
//!
//! # Load ([`CheckpointLoader::load`])
//! Deletes `*.tmp`, validates newest to oldest, uses the first valid one,
//! renames newer invalid ones to `.corrupt` and reports them as
//! [`CheckpointFallback`]s (the coordinator writes the `checkpoint_fallback`
//! event). If checkpoints exist but none is valid the result is
//! `StorageError::NoValidCheckpoint` and nothing is touched.
//!
//! The payload is the typed set of contract structs ([`CheckpointPayload`]);
//! what goes into them is the coordinator's business.

use std::collections::{BTreeMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;

use chibio_api::data::{
    CheckpointManifest, HistoryFile, ManifestFile, RunCheckpoint, SCHEMA_VERSION, ScriptStateFile, VarsFile,
    checkpoint_dir_name, is_valid_script_name,
};
use chibio_api::ids::DeviceId;
use chibio_clock::{Clock, MonoTime};

use super::io::{list_names, to_json_pretty};
use super::{Io, Result, StorageConfig, StorageError, sha256_hex};

/// Everything a checkpoint stores.
#[derive(Clone, Debug, PartialEq)]
pub struct CheckpointPayload {
    pub run: RunCheckpoint,
    pub vars: VarsFile,
    pub history: HistoryFile,
    /// Committed `state` of each script, keyed by script name.
    pub script_state: BTreeMap<String, ScriptStateFile>,
    /// Script name to SHA-256 of its snapshot in `scripts/` (from
    /// `reactor.json`).
    pub script_hashes: BTreeMap<String, String>,
}

/// A checkpoint that passed validation.
#[derive(Clone, Debug, PartialEq)]
pub struct LoadedCheckpoint {
    pub seq: u64,
    pub manifest: CheckpointManifest,
    pub run: RunCheckpoint,
    pub vars: VarsFile,
    pub history: HistoryFile,
    pub script_state: BTreeMap<String, ScriptStateFile>,
}

/// A newer checkpoint was invalid and an older one was used; becomes the
/// `checkpoint_fallback` event `{bad_seq, used_seq, error}`.
#[derive(Clone, Debug, PartialEq)]
pub struct CheckpointFallback {
    pub bad_seq: u64,
    pub used_seq: u64,
    pub error: String,
}

#[derive(Debug)]
pub enum LoadOutcome {
    /// No checkpoint at all.
    Fresh,
    Loaded { checkpoint: Box<LoadedCheckpoint>, fallbacks: Vec<CheckpointFallback> },
}

/// Result of [`CheckpointWriter::write`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WriteOutcome {
    Written { seq: u64 },
    /// Less than the checkpoint interval since the last one, and not forced.
    RateLimited,
}

/// `ckpt-NNNNNN` (exact) to its sequence number.
fn parse_ckpt(name: &str) -> Option<u64> {
    let digits = name.strip_prefix("ckpt-")?;
    if digits.is_empty() || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// `ckpt-NNNNNN<suffix>` to its sequence number.
fn parse_ckpt_suffix(name: &str, suffix: &str) -> Option<u64> {
    parse_ckpt(name.strip_suffix(suffix)?)
}

/// Highest checkpoint sequence number present in any form (final, `.tmp`,
/// `.corrupt`), so numbers are never reused.
fn highest_seq(state_dir: &Path) -> u64 {
    list_names(state_dir)
        .iter()
        .filter_map(|n| parse_ckpt(n).or_else(|| parse_ckpt_suffix(n, ".tmp")).or_else(|| parse_ckpt_suffix(n, ".corrupt")))
        .max()
        .unwrap_or(0)
}

fn final_seqs_desc(state_dir: &Path) -> Vec<u64> {
    let mut v: Vec<u64> = list_names(state_dir).iter().filter_map(|n| parse_ckpt(n)).collect();
    v.sort_unstable_by(|a, b| b.cmp(a));
    v
}

fn ckpt_path(state_dir: &Path, seq: u64) -> PathBuf {
    state_dir.join(checkpoint_dir_name(seq))
}

/// Validates the checkpoint directory `dir` read-only (STATE.md 5.4 step 2).
/// `expected_scripts`: `script_hashes` that must match (from `reactor.json`);
/// `None` skips that check.
fn validate(
    dir: &Path,
    seq: u64,
    device_id: &DeviceId,
    experiment: &str,
    expected_scripts: Option<&BTreeMap<String, String>>,
) -> std::result::Result<LoadedCheckpoint, String> {
    let read = |rel: &str| std::fs::read(dir.join(rel)).map_err(|e| format!("{rel}: {e}"));
    let manifest: CheckpointManifest =
        serde_json::from_slice(&read("MANIFEST.json")?).map_err(|e| format!("MANIFEST.json: {e}"))?;
    if manifest.schema != SCHEMA_VERSION {
        return Err(format!("unsupported manifest schema {}", manifest.schema));
    }
    if manifest.seq != seq {
        return Err(format!("manifest seq {} does not match directory {seq}", manifest.seq));
    }
    if &manifest.device_id != device_id {
        return Err(format!("device id mismatch: {} != {}", manifest.device_id.as_str(), device_id.as_str()));
    }
    if manifest.experiment != experiment {
        return Err(format!("experiment mismatch: {} != {experiment}", manifest.experiment));
    }
    let mut contents: BTreeMap<&str, Vec<u8>> = BTreeMap::new();
    for f in &manifest.files {
        if f.path.contains("..") || f.path.starts_with('/') {
            return Err(format!("bad path {}", f.path));
        }
        let b = read(&f.path)?;
        if b.len() as u64 != f.size {
            return Err(format!("{}: size {} != {}", f.path, b.len(), f.size));
        }
        if sha256_hex(&b) != f.sha256 {
            return Err(format!("{}: sha256 mismatch", f.path));
        }
        contents.insert(f.path.as_str(), b);
    }
    fn parse<T: serde::de::DeserializeOwned>(
        contents: &BTreeMap<&str, Vec<u8>>,
        path: &str,
    ) -> std::result::Result<T, String> {
        let b = contents.get(path).ok_or_else(|| format!("{path}: not listed in manifest"))?;
        serde_json::from_slice(b).map_err(|e| format!("{path}: {e}"))
    }
    let run: RunCheckpoint = parse(&contents, "run.json")?;
    let vars: VarsFile = parse(&contents, "vars.json")?;
    let history: HistoryFile = parse(&contents, "history.json")?;
    for (name, schema) in [("run.json", run.schema), ("vars.json", vars.schema), ("history.json", history.schema)] {
        if schema != SCHEMA_VERSION {
            return Err(format!("{name}: unsupported schema {schema}"));
        }
    }
    let mut script_state = BTreeMap::new();
    for path in contents.keys() {
        if let Some(name) = path.strip_prefix("script_state/").and_then(|n| n.strip_suffix(".json")) {
            let s: ScriptStateFile = parse(&contents, path)?;
            if s.schema != SCHEMA_VERSION || s.script != name {
                return Err(format!("{path}: wrong schema or script name"));
            }
            script_state.insert(name.to_string(), s);
        }
    }
    if let Some(exp) = expected_scripts
        && exp != &manifest.script_hashes
    {
        return Err("script hashes differ from reactor.json".to_string());
    }
    Ok(LoadedCheckpoint { seq, manifest, run, vars, history, script_state })
}

/// Writes checkpoints of one reactor run (one per device folder).
pub struct CheckpointWriter {
    io: Io,
    state_dir: PathBuf,
    device_id: DeviceId,
    experiment: String,
    config: StorageConfig,
    clock: Arc<dyn Clock>,
    next_seq: u64,
    last_write: Option<MonoTime>,
    /// Sequence numbers written by this process (known valid).
    own_valid: HashSet<u64>,
}

impl CheckpointWriter {
    /// `state_dir` is `<device>/state` (`Layout::checkpoint_dir`). The next
    /// sequence number continues after whatever is on disk.
    pub fn new(
        io: Io,
        state_dir: PathBuf,
        device_id: DeviceId,
        experiment: String,
        config: StorageConfig,
        clock: Arc<dyn Clock>,
    ) -> Result<Self> {
        io.create_dir_all(&state_dir)?;
        let next_seq = highest_seq(&state_dir) + 1;
        Ok(CheckpointWriter {
            io,
            state_dir,
            device_id,
            experiment,
            config,
            clock,
            next_seq,
            last_write: None,
            own_valid: HashSet::new(),
        })
    }

    /// Sequence number the next checkpoint gets.
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// Whether a non-forced write would be done now (the interval has passed
    /// since the last checkpoint of this writer, or none was written yet).
    pub fn is_due(&self) -> bool {
        match self.last_write {
            None => true,
            Some(t) => self.clock.now().saturating_duration_since(t) >= self.config.checkpoint_interval(),
        }
    }

    /// Writes a checkpoint. Without `force`, at most one per checkpoint
    /// interval ([`WriteOutcome::RateLimited`] otherwise). `force` (run start,
    /// stop, leave, shutdown; D20) ignores the limit and restarts it. The caller
    /// flushes the record writer first and puts its `last_flushed_seq` into
    /// `run`.
    ///
    /// On error nothing is committed and the rate limit is not restarted; the
    /// state directory is left consistent.
    pub fn write(&mut self, payload: &CheckpointPayload, force: bool) -> Result<WriteOutcome> {
        if !force && !self.is_due() {
            return Ok(WriteOutcome::RateLimited);
        }
        let seq = self.next_seq;
        self.write_dir(seq, payload)?;
        self.next_seq = seq + 1;
        self.last_write = Some(self.clock.now());
        self.own_valid.insert(seq);
        self.cleanup()?;
        Ok(WriteOutcome::Written { seq })
    }

    fn write_dir(&mut self, seq: u64, p: &CheckpointPayload) -> Result<()> {
        for name in p.script_state.keys().chain(p.script_hashes.keys()) {
            if !is_valid_script_name(name) {
                return Err(StorageError::Invalid(format!("invalid script name {name:?}")));
            }
        }
        let fin = ckpt_path(&self.state_dir, seq);
        let tmp = PathBuf::from(format!("{}.tmp", fin.display()));
        // A leftover from an earlier failed attempt.
        self.io.remove_tree(&tmp)?;
        self.io.create_dir(&tmp)?;
        let ss_dir = tmp.join("script_state");
        self.io.create_dir(&ss_dir)?;

        let mut files: Vec<ManifestFile> = Vec::new();
        let mut put = |io: &Io, rel: String, bytes: Vec<u8>| -> Result<()> {
            io.write_synced(&tmp.join(&rel), &bytes)?;
            files.push(ManifestFile { path: rel, size: bytes.len() as u64, sha256: sha256_hex(&bytes) });
            Ok(())
        };
        let dummy = Path::new("checkpoint");
        put(&self.io, "run.json".into(), to_json_pretty(dummy, &p.run)?)?;
        put(&self.io, "vars.json".into(), to_json_pretty(dummy, &p.vars)?)?;
        put(&self.io, "history.json".into(), to_json_pretty(dummy, &p.history)?)?;
        for (name, s) in &p.script_state {
            put(&self.io, format!("script_state/{name}.json"), to_json_pretty(dummy, s)?)?;
        }
        files.sort_by(|a, b| a.path.cmp(&b.path));
        let manifest = CheckpointManifest {
            schema: SCHEMA_VERSION,
            seq,
            device_id: self.device_id.clone(),
            experiment: self.experiment.clone(),
            written_at: self.clock.wall(),
            script_hashes: p.script_hashes.clone(),
            files,
        };
        // MANIFEST.json last: its presence commits the contents.
        self.io.write_synced(&tmp.join("MANIFEST.json"), &to_json_pretty(dummy, &manifest)?)?;
        self.io.sync(&ss_dir)?;
        self.io.sync(&tmp)?;
        self.io.rename(&tmp, &fin)?;
        self.io.sync(&self.state_dir)
    }

    /// Step 4: keep the newest `checkpoints_kept` valid ones, delete older,
    /// quarantine invalid ones, cap the `.corrupt` directories.
    fn cleanup(&mut self) -> Result<()> {
        let mut kept = 0;
        for seq in final_seqs_desc(&self.state_dir) {
            let dir = ckpt_path(&self.state_dir, seq);
            if kept < self.config.checkpoints_kept {
                let ok = self.own_valid.contains(&seq)
                    || validate(&dir, seq, &self.device_id, &self.experiment, None).is_ok();
                if ok {
                    kept += 1;
                } else {
                    self.io.rename(&dir, &PathBuf::from(format!("{}.corrupt", dir.display())))?;
                }
            } else {
                self.io.remove_tree(&dir)?;
                self.own_valid.remove(&seq);
            }
        }
        prune_corrupt(&self.io, &self.state_dir, self.config.corrupt_kept)?;
        self.io.sync(&self.state_dir)
    }
}

/// Keeps the `keep` newest `.corrupt` directories.
fn prune_corrupt(io: &Io, state_dir: &Path, keep: usize) -> Result<()> {
    let mut c: Vec<u64> = list_names(state_dir).iter().filter_map(|n| parse_ckpt_suffix(n, ".corrupt")).collect();
    c.sort_unstable_by(|a, b| b.cmp(a));
    for seq in c.into_iter().skip(keep) {
        io.remove_tree(&state_dir.join(format!("{}.corrupt", checkpoint_dir_name(seq))))?;
    }
    Ok(())
}

pub struct CheckpointLoader;

impl CheckpointLoader {
    /// Loads the newest valid checkpoint of `state_dir` (STATE.md 5.4).
    /// `expected_scripts`: the script hashes from `reactor.json` (`None` skips
    /// that check). Run once at process start, before the writers exist.
    pub fn load(
        io: &Io,
        state_dir: &Path,
        device_id: &DeviceId,
        experiment: &str,
        expected_scripts: Option<&BTreeMap<String, String>>,
        config: &StorageConfig,
    ) -> Result<LoadOutcome> {
        // 1. Leftover .tmp directories.
        for n in list_names(state_dir) {
            if n.ends_with(".tmp") {
                io.remove_tree(&state_dir.join(&n))?;
            }
        }
        let seqs = final_seqs_desc(state_dir);
        if seqs.is_empty() {
            return Ok(LoadOutcome::Fresh);
        }
        let mut bad: Vec<(u64, String)> = Vec::new();
        for &seq in &seqs {
            match validate(&ckpt_path(state_dir, seq), seq, device_id, experiment, expected_scripts) {
                Ok(cp) => {
                    // 3. Quarantine the newer invalid ones.
                    let mut fallbacks = Vec::new();
                    for (bad_seq, error) in bad {
                        let dir = ckpt_path(state_dir, bad_seq);
                        io.rename(&dir, &PathBuf::from(format!("{}.corrupt", dir.display())))?;
                        fallbacks.push(CheckpointFallback { bad_seq, used_seq: seq, error });
                    }
                    if !fallbacks.is_empty() {
                        prune_corrupt(io, state_dir, config.corrupt_kept)?;
                        io.sync(state_dir)?;
                    }
                    return Ok(LoadOutcome::Loaded { checkpoint: Box::new(cp), fallbacks });
                }
                Err(e) => bad.push((seq, e)),
            }
        }
        Err(StorageError::NoValidCheckpoint { errors: bad })
    }
}
