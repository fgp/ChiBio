//! Results of scenario runs: one JSON line per scenario and a markdown
//! summary (`fault-report.md`), docs/FAULT-TEST-PLAN.md §6.4. A failing
//! scenario never stops a set; the report lists them all.

use std::fmt::Write as _;
use std::path::Path;

use serde::Serialize;

use crate::invariants::{FaultLogEntry, Inv};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Outcome {
    Pass,
    /// An invariant was violated or an expectation not met.
    Fail,
    /// The harness could not run the scenario (an API call failed, time
    /// stalled).
    Error,
}

/// One violated invariant (repeats of the same message are counted).
#[derive(Clone, Debug, Serialize)]
pub struct ViolationEntry {
    pub invariant: Inv,
    pub reactor: Option<usize>,
    pub first_t: f64,
    pub count: u32,
    pub message: String,
}

/// An expectation (`expect_within`, `never`, `always`) that failed.
#[derive(Clone, Debug, Serialize)]
pub struct ExpectationFailure {
    pub kind: &'static str,
    pub condition: String,
    /// Scenario time of the failure.
    pub t: f64,
    pub message: String,
}

#[derive(Clone, Debug, Serialize)]
pub struct ScenarioResult {
    pub name: String,
    pub tier: String,
    pub seed: u64,
    pub result: Outcome,
    /// The first thing that went wrong: invariant id or expectation.
    pub first_failure: Option<String>,
    /// Scenario time of the first failure.
    pub failure_t: Option<f64>,
    pub violations: Vec<ViolationEntry>,
    pub expectation_failures: Vec<ExpectationFailure>,
    /// Checks that could not be judged (e.g. V10 with too short a tail).
    pub not_evaluated: Vec<String>,
    /// Actions the rig could not do (e.g. signals in-process).
    pub skipped_actions: Vec<String>,
    pub virtual_s: f64,
    pub wall_s: f64,
    /// Counters of what the checks saw (observations, records, spectrum
    /// shots checked): a scenario that checked nothing proves nothing.
    pub stats: std::collections::BTreeMap<String, u64>,
    pub fault_log: Vec<FaultLogEntry>,
    /// The last 50 records of the run (all reactors).
    pub last_records: Vec<serde_json::Value>,
    /// Tails of the process logs (T2/T3).
    pub process_logs: Vec<(String, String)>,
    pub error: Option<String>,
}

impl ScenarioResult {
    pub fn passed(&self) -> bool {
        self.result == Outcome::Pass
    }

    /// A markdown description of this one result.
    pub fn to_markdown(&self) -> String {
        let mut s = String::new();
        let _ = writeln!(s, "### {} ({}, seed {}): {:?}", self.name, self.tier, self.seed, self.result);
        let _ = writeln!(s, "virtual {:.0} s, wall {:.1} s", self.virtual_s, self.wall_s);
        if let Some(e) = &self.error {
            let _ = writeln!(s, "\nharness error: {e}");
        }
        for v in &self.violations {
            let r = v.reactor.map(|r| format!(" r{r}")).unwrap_or_default();
            let _ = writeln!(s, "- **{:?}**{r} t={:.1}s x{}: {}", v.invariant, v.first_t, v.count, v.message);
        }
        for e in &self.expectation_failures {
            let _ = writeln!(s, "- **{}** t={:.1}s `{}`: {}", e.kind, e.t, e.condition, e.message);
        }
        for n in &self.not_evaluated {
            let _ = writeln!(s, "- not evaluated: {n}");
        }
        for n in &self.skipped_actions {
            let _ = writeln!(s, "- skipped: {n}");
        }
        if !self.fault_log.is_empty() {
            let _ = writeln!(s, "\nfault log:");
            for f in &self.fault_log {
                let _ = writeln!(s, "- t={:.1}s {} r{:?}: {}", f.t, f.kind, f.reactor, f.what);
            }
        }
        s
    }
}

/// The results of a set of scenarios.
#[derive(Clone, Debug, Default)]
pub struct Report {
    pub results: Vec<ScenarioResult>,
}

impl Report {
    pub fn new() -> Report {
        Report::default()
    }

    pub fn push(&mut self, r: ScenarioResult) {
        self.results.push(r);
    }

    pub fn all_passed(&self) -> bool {
        self.results.iter().all(|r| r.passed())
    }

    pub fn failures(&self) -> impl Iterator<Item = &ScenarioResult> {
        self.results.iter().filter(|r| !r.passed())
    }

    /// One JSON object per line.
    pub fn to_jsonl(&self) -> String {
        let mut s = String::new();
        for r in &self.results {
            s.push_str(&serde_json::to_string(r).unwrap_or_else(|e| format!("{{\"error\":\"{e}\"}}")));
            s.push('\n');
        }
        s
    }

    /// A table of every scenario, then the details of the failures.
    pub fn to_markdown(&self) -> String {
        let mut s = String::from("# Fault-test report\n\n| scenario | tier | seed | result | first failure | virtual s | wall s |\n|---|---|---|---|---|---|---|\n");
        for r in &self.results {
            let _ = writeln!(
                s,
                "| {} | {} | {} | {:?} | {} | {:.0} | {:.1} |",
                r.name,
                r.tier,
                r.seed,
                r.result,
                r.first_failure.as_deref().unwrap_or(""),
                r.virtual_s,
                r.wall_s
            );
        }
        let bad: Vec<_> = self.failures().collect();
        let _ = writeln!(s, "\n{} of {} scenarios passed.\n", self.results.len() - bad.len(), self.results.len());
        for r in bad {
            s.push_str(&r.to_markdown());
            let _ = writeln!(s, "\nlast records:");
            for rec in r.last_records.iter().rev().take(10).rev() {
                let _ = writeln!(s, "    {rec}");
            }
            for (name, log) in &r.process_logs {
                let _ = writeln!(s, "\nlog {name}:\n```\n{log}\n```");
            }
            s.push('\n');
        }
        s
    }

    /// Writes `fault-report.jsonl` and `fault-report.md` into `dir`.
    pub fn write(&self, dir: &Path) -> std::io::Result<()> {
        std::fs::create_dir_all(dir)?;
        std::fs::write(dir.join("fault-report.jsonl"), self.to_jsonl())?;
        std::fs::write(dir.join("fault-report.md"), self.to_markdown())
    }
}
