//! Where the runtime sends data: the [`Recorder`] trait. The coordinator's
//! data sink implements it; [`MemoryRecorder`] is a test implementation.

use std::collections::BTreeMap;
use std::sync::Mutex;

use chibio_api::control::HandlerRun;
use chibio_api::vars::Value;

/// Receives what scripts and the runtime produce (docs/design.md, "Records").
///
/// Called from script threads (and the runtime's monitor thread). Must be
/// quick and must not block on a script (it may buffer).
pub trait Recorder: Send + Sync {
    /// A sample record: `values` are keyed `<script>.<key>` (from
    /// `record(#{..})`). `source` is the script name.
    fn sample(&self, source: &str, values: BTreeMap<String, Value>);
    /// An event record (`chibio_api::data::events`), e.g. `script_error`
    /// (source: the script) or `script_failed` (source: `"runtime"`).
    fn event(&self, source: &str, event: &str, data: serde_json::Value);
    /// A handler run finished (ok or not). The coordinator uses this to mark
    /// the checkpoint dirty (after a commit) and to write the `record`-flagged
    /// variables of the script.
    fn run_finished(&self, _script: &str, _run: &HandlerRun) {}
}

/// A recorder that drops everything.
#[derive(Debug, Default)]
pub struct NullRecorder;

impl Recorder for NullRecorder {
    fn sample(&self, _source: &str, _values: BTreeMap<String, Value>) {}
    fn event(&self, _source: &str, _event: &str, _data: serde_json::Value) {}
}

/// One entry of a [`MemoryRecorder`].
#[derive(Clone, Debug, PartialEq)]
pub enum Recorded {
    Sample {
        source: String,
        values: BTreeMap<String, Value>,
    },
    Event {
        source: String,
        event: String,
        data: serde_json::Value,
    },
    RunFinished {
        script: String,
        run: HandlerRun,
    },
}

/// A recorder keeping everything in memory (tests, `chibioctl script test`).
#[derive(Debug, Default)]
pub struct MemoryRecorder {
    entries: Mutex<Vec<Recorded>>,
}

impl MemoryRecorder {
    pub fn new() -> std::sync::Arc<MemoryRecorder> {
        std::sync::Arc::new(MemoryRecorder::default())
    }

    /// Everything recorded so far.
    pub fn entries(&self) -> Vec<Recorded> {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }

    /// Events named `event`: `(source, data)`.
    pub fn events(&self, event: &str) -> Vec<(String, serde_json::Value)> {
        self.entries()
            .into_iter()
            .filter_map(|r| match r {
                Recorded::Event {
                    source,
                    event: e,
                    data,
                } if e == event => Some((source, data)),
                _ => None,
            })
            .collect()
    }

    /// Samples.
    pub fn samples(&self) -> Vec<(String, BTreeMap<String, Value>)> {
        self.entries()
            .into_iter()
            .filter_map(|r| match r {
                Recorded::Sample { source, values } => Some((source, values)),
                _ => None,
            })
            .collect()
    }

    /// Finished runs of `script`.
    pub fn runs(&self, script: &str) -> Vec<HandlerRun> {
        self.entries()
            .into_iter()
            .filter_map(|r| match r {
                Recorded::RunFinished { script: s, run } if s == script => Some(run),
                _ => None,
            })
            .collect()
    }

    fn push(&self, r: Recorded) {
        self.entries
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .push(r);
    }
}

impl Recorder for MemoryRecorder {
    fn sample(&self, source: &str, values: BTreeMap<String, Value>) {
        self.push(Recorded::Sample {
            source: source.into(),
            values,
        });
    }
    fn event(&self, source: &str, event: &str, data: serde_json::Value) {
        self.push(Recorded::Event {
            source: source.into(),
            event: event.into(),
            data,
        });
    }
    fn run_finished(&self, script: &str, run: &HandlerRun) {
        self.push(Recorded::RunFinished {
            script: script.into(),
            run: run.clone(),
        });
    }
}
