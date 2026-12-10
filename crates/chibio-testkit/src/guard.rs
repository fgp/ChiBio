//! The independent guard of a T3 campaign (docs/FAULT-TEST-PLAN.md §5.2, F5).
//!
//! `chibio-fault-guard` has no bus access and takes no lock. It polls the
//! HAL (`info` and `temps` of every ready reactor) and watches the campaign
//! runner's state file. When one of the trip conditions holds it kills the
//! stack, in this order: supervisor, reactors, HAL. Killing the HAL stops
//! the watchdog toggling and the hardware cuts the reactors' power (hal.md,
//! "Watchdog"). Nothing is restarted.
//!
//! This module holds everything testable: the file protocol between runner
//! and guard ([`RunnerState`], [`GuardBeat`], [`Trip`]), the trip logic
//! ([`Guard`], pure: time and readings in, a verdict out) and the killer
//! ([`ProcKiller`]).

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chibio_api::hal::{Controller, Reactor as _, ReactorState};
use chibio_api::ids::Output;
use chibio_rpc::client::HalClient;
use serde::{Deserialize, Serialize};

/// F5: IR above this trips (the test profile's cut-off).
pub const TRIP_IR_C: f64 = 36.0;
/// F5: plausible IR reads (degC).
pub const IR_PLAUSIBLE: std::ops::RangeInclusive<f64> = 5.0..=80.0;
/// F5: implausible reads in a row that trip in H1.
pub const IMPLAUSIBLE_STREAK: u32 = 3;
/// F5: `HEAT > 0` without a good IR read for this long trips.
pub const NO_IR_WITH_HEAT_MS: u64 = 60_000;
/// F5: the HAL silent for this long trips (unless a stop is announced).
pub const HAL_SILENCE_MS: u64 = 20_000;
/// F5: slack beyond an announced stop.
pub const STOP_SLACK_MS: u64 = 5_000;
/// F5: the runner's heartbeat older than this trips.
pub const RUNNER_HEARTBEAT_MS: u64 = 60_000;
/// F4 (H2): heater reported or presumed on for longer than this trips.
pub const H2_HEAT_MS: u64 = 6_000;
/// Poll interval of the guard.
pub const POLL: Duration = Duration::from_secs(2);
/// A guard heartbeat older than this is "dead" for the runner.
pub const GUARD_ALIVE_MS: u64 = 6_000;

pub fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map(|d| d.as_millis() as u64).unwrap_or(0)
}

// ---------------------------------------------------------------------------
// File protocol (all in one state directory; written atomically)
// ---------------------------------------------------------------------------

/// What the runner tells the guard (`runner.json`), rewritten at least every
/// step and on every change. Times are unix ms.
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct RunnerState {
    pub heartbeat_ms: u64,
    pub scenario: String,
    /// `"H0"`, `"H1"` or `"H2"`.
    pub class: Option<String>,
    /// The scenario's hard time limit.
    pub deadline_ms: Option<u64>,
    /// The runner deliberately stops (or kills) the HAL until at most this
    /// time; the guard enforces it plus 5 s.
    pub hal_stop_until_ms: Option<u64>,
    /// H2: since when the heater is commanded on and not yet confirmed off.
    pub heater_presumed_on_since_ms: Option<u64>,
    /// Attachments in progress (start, tids, pattern), for the guard's log.
    pub injections: Vec<String>,
    /// The campaign is over and the stack is being shut down: the guard
    /// stops checking the HAL's silence, the runner's heartbeat and the
    /// time limit (the IR and heater checks stay).
    #[serde(default)]
    pub finished: bool,
}

/// The guard's heartbeat (`guard.json`).
#[derive(Clone, Debug, Default, Serialize, Deserialize, PartialEq)]
pub struct GuardBeat {
    pub heartbeat_ms: u64,
    pub pid: u32,
    pub polls: u64,
    pub last_hal_ok_ms: Option<u64>,
    /// Latest IR per reactor, for the runner's information.
    pub ir: Vec<(String, Option<f64>)>,
}

/// Written when the guard trips (`trip.json`); its presence ends the campaign.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq)]
pub struct Trip {
    pub t_ms: u64,
    pub reason: String,
    pub killed: Vec<String>,
    /// `Some(true)`: the watchdog pin did not change for 3 s after the kill.
    pub gpio_static: Option<bool>,
}

pub struct StateDir(pub PathBuf);

impl StateDir {
    pub fn runner_path(&self) -> PathBuf {
        self.0.join("runner.json")
    }
    pub fn guard_path(&self) -> PathBuf {
        self.0.join("guard.json")
    }
    pub fn trip_path(&self) -> PathBuf {
        self.0.join("trip.json")
    }
    pub fn log_path(&self) -> PathBuf {
        self.0.join("guard.log")
    }

    fn write_atomic<T: Serialize>(&self, name: &str, v: &T) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.0)?;
        let tmp = self.0.join(format!(".{name}.tmp"));
        std::fs::write(&tmp, serde_json::to_vec_pretty(v).map_err(std::io::Error::other)?)?;
        std::fs::rename(tmp, self.0.join(name))
    }

    fn read<T: for<'de> Deserialize<'de>>(&self, name: &str) -> Option<T> {
        serde_json::from_slice(&std::fs::read(self.0.join(name)).ok()?).ok()
    }

    pub fn write_runner(&self, s: &RunnerState) -> std::io::Result<()> {
        self.write_atomic("runner.json", s)
    }
    pub fn read_runner(&self) -> Option<RunnerState> {
        self.read("runner.json")
    }
    pub fn write_beat(&self, b: &GuardBeat) -> std::io::Result<()> {
        self.write_atomic("guard.json", b)
    }
    pub fn read_beat(&self) -> Option<GuardBeat> {
        self.read("guard.json")
    }
    pub fn write_trip(&self, t: &Trip) -> std::io::Result<()> {
        self.write_atomic("trip.json", t)
    }
    pub fn read_trip(&self) -> Option<Trip> {
        self.read("trip.json")
    }

    /// Appends a line to `guard.log`.
    pub fn log(&self, line: &str) {
        let _ = std::fs::create_dir_all(&self.0);
        if let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(self.log_path()) {
            let _ = writeln!(f, "{} {line}", now_ms());
        }
    }

    /// The runner's check (every step): the guard's heartbeat is fresh and
    /// there is no trip.
    pub fn guard_alive(&self, now: u64) -> bool {
        self.read_trip().is_none() && self.read_beat().is_some_and(|b| now.saturating_sub(b.heartbeat_ms) <= GUARD_ALIVE_MS)
    }
}

// ---------------------------------------------------------------------------
// Trip logic
// ---------------------------------------------------------------------------

/// What one poll of one reactor saw.
#[derive(Clone, Debug, PartialEq)]
pub struct Reading {
    /// Slot name (`M0`) or device ID if the slot is unknown.
    pub name: String,
    /// `HEAT` level from `info` (0 if the output is not listed).
    pub heat: f64,
    /// IR from `temps` (`None` if the read failed).
    pub ir: Option<f64>,
    pub ir_glitch: bool,
}

/// One poll of the HAL.
#[derive(Clone, Debug, PartialEq)]
pub struct Poll {
    pub t_ms: u64,
    /// The HAL answered (`devices`).
    pub hal_ok: bool,
    pub readings: Vec<Reading>,
}

#[derive(Default)]
struct PerReactor {
    last_good_ir_ms: Option<u64>,
    implausible: u32,
    heat_since_ms: Option<u64>,
}

/// The trip conditions of F5.
pub struct Guard {
    start_ms: u64,
    last_hal_ok_ms: Option<u64>,
    per: std::collections::BTreeMap<String, PerReactor>,
    pub polls: u64,
    pub latest_ir: Vec<(String, Option<f64>)>,
}

impl Guard {
    pub fn new(start_ms: u64) -> Guard {
        Guard { start_ms, last_hal_ok_ms: None, per: Default::default(), polls: 0, latest_ir: Vec::new() }
    }

    pub fn last_hal_ok_ms(&self) -> Option<u64> {
        self.last_hal_ok_ms
    }

    /// Takes in a poll.
    pub fn observe(&mut self, p: &Poll) {
        self.polls += 1;
        if p.hal_ok {
            self.last_hal_ok_ms = Some(p.t_ms);
        }
        self.latest_ir.clear();
        for r in &p.readings {
            let s = self.per.entry(r.name.clone()).or_default();
            self.latest_ir.push((r.name.clone(), r.ir));
            match r.ir {
                Some(ir) if IR_PLAUSIBLE.contains(&ir) && !r.ir_glitch => {
                    s.last_good_ir_ms = Some(p.t_ms);
                    s.implausible = 0;
                }
                Some(ir) if !r.ir_glitch && !IR_PLAUSIBLE.contains(&ir) => s.implausible += 1,
                _ => {}
            }
            if r.heat > 0.0 {
                s.heat_since_ms.get_or_insert(p.t_ms);
            } else if p.hal_ok {
                s.heat_since_ms = None;
            }
        }
    }

    /// The first trip condition that holds at `now`, if any. `latest` is the
    /// newest poll (for the IR level).
    pub fn evaluate(&self, now: u64, latest: Option<&Poll>, runner: Option<&RunnerState>) -> Option<String> {
        // IR above the cut-off, whatever the heater class.
        if let Some(p) = latest {
            for r in &p.readings {
                if let Some(ir) = r.ir.filter(|ir| *ir > TRIP_IR_C) {
                    return Some(format!("{}: IR {ir:.2} degC above {TRIP_IR_C}", r.name));
                }
            }
        }
        let class = runner.and_then(|r| r.class.as_deref());
        for (name, s) in &self.per {
            if class == Some("H1") && s.implausible >= IMPLAUSIBLE_STREAK {
                return Some(format!("{name}: {} consecutive implausible IR reads in H1", s.implausible));
            }
            if let Some(h) = s.heat_since_ms {
                let reference = s.last_good_ir_ms.unwrap_or(0).max(h);
                if now.saturating_sub(reference) > NO_IR_WITH_HEAT_MS {
                    return Some(format!("{name}: HEAT > 0 with no good IR read for {} s", now.saturating_sub(reference) / 1000));
                }
            }
        }
        // H2: heater reported or presumed on for too long.
        if class == Some("H2") {
            let reported = self.per.values().filter_map(|s| s.heat_since_ms).min();
            let presumed = runner.and_then(|r| r.heater_presumed_on_since_ms);
            if let Some(since) = [reported, presumed].into_iter().flatten().min()
                && now.saturating_sub(since) > H2_HEAT_MS
            {
                return Some(format!("H2: heater reported or presumed on for {:.1} s (> {} s)", now.saturating_sub(since) as f64 / 1000.0, H2_HEAT_MS / 1000));
            }
        }
        if runner.is_some_and(|r| r.finished) {
            return None;
        }
        // The HAL silent, unless the runner announced a stop (enforced at its
        // length + 5 s; afterwards the HAL must answer within 20 s again).
        let stop_end = runner.and_then(|r| r.hal_stop_until_ms).map(|u| u + STOP_SLACK_MS);
        if !stop_end.is_some_and(|e| now <= e) {
            let reference = self.last_hal_ok_ms.unwrap_or(self.start_ms).max(stop_end.unwrap_or(0));
            if now.saturating_sub(reference) > HAL_SILENCE_MS {
                return Some(format!("the HAL has not answered for {} s (no stop announced)", now.saturating_sub(reference) / 1000));
            }
        }
        // The runner.
        let hb = runner.map(|r| r.heartbeat_ms).filter(|h| *h > 0).unwrap_or(self.start_ms).max(self.start_ms);
        if now.saturating_sub(hb) > RUNNER_HEARTBEAT_MS {
            return Some(format!("the runner's heartbeat is {} s old", now.saturating_sub(hb) / 1000));
        }
        if let Some(d) = runner.and_then(|r| r.deadline_ms)
            && now > d
        {
            return Some(format!("scenario '{}' exceeded its time limit by {} s", runner.map(|r| r.scenario.as_str()).unwrap_or(""), (now - d) / 1000));
        }
        None
    }
}

/// Polls the HAL like the guard does: `devices`, then `info` and `temps` of
/// every ready reactor, each with a 2 s deadline.
pub fn poll_hal(client: &HalClient) -> Poll {
    let t_ms = now_ms();
    let client = client.with_deadline(Duration::from_secs(2));
    let Ok(devs) = client.devices() else { return Poll { t_ms, hal_ok: false, readings: Vec::new() } };
    let mut readings = Vec::new();
    for d in devs {
        if !matches!(d.state, ReactorState::Ready) {
            continue;
        }
        let r = client.device(&d.device_id);
        let info = r.info().ok();
        let name = info.as_ref().and_then(|i| i.slot).map(|s| s.to_string()).unwrap_or_else(|| d.device_id.to_string());
        let heat = info.as_ref().map(|i| i.outputs.iter().filter(|o| o.output == Output::Heat).map(|o| o.level).fold(0.0, f64::max)).unwrap_or(0.0);
        let t = r.read_temperatures().ok();
        readings.push(Reading { name, heat, ir: t.as_ref().and_then(|t| t.ir), ir_glitch: t.as_ref().is_some_and(|t| t.ir_glitch) });
    }
    Poll { t_ms, hal_ok: true, readings }
}

// ---------------------------------------------------------------------------
// The kill
// ---------------------------------------------------------------------------

/// Kills the stack on a trip. A trait so that the guard logic can be tested
/// without killing anything.
pub trait Killer {
    /// Kills supervisor, reactors, then the HAL; returns what it did.
    fn kill_stack(&mut self) -> (Vec<String>, Option<bool>);
}

/// Process names (as in `/proc/<pid>/comm`: at most 15 characters) in kill
/// order.
pub const KILL_ORDER: [&str; 3] = ["chibio-supervisor", "chibio-reactor", "chibio-hal"];

fn comm_of(name: &str) -> String {
    name.chars().take(15).collect()
}

/// Pids of processes whose `comm` is `name` (truncated to 15 characters as
/// the kernel does) and, if given, whose command line contains `cmdline_match`.
/// Never the calling process.
pub fn find_pids(proc_root: &Path, name: &str, cmdline_match: Option<&str>) -> Vec<u32> {
    let want = comm_of(name);
    let me = std::process::id();
    let mut out = Vec::new();
    let Ok(rd) = std::fs::read_dir(proc_root) else { return out };
    for e in rd.flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
        if pid == me {
            continue;
        }
        let comm = std::fs::read_to_string(e.path().join("comm")).unwrap_or_default();
        if comm.trim_end() != want {
            continue;
        }
        if let Some(m) = cmdline_match {
            let cl = String::from_utf8_lossy(&std::fs::read(e.path().join("cmdline")).unwrap_or_default()).replace('\0', " ");
            if !cl.contains(m) {
                continue;
            }
        }
        out.push(pid);
    }
    out.sort();
    out
}

pub struct ProcKiller {
    pub proc_root: PathBuf,
    /// Only processes whose command line contains this (the socket dir or a
    /// test directory); `None`: every process of that name.
    pub cmdline_match: Option<String>,
    /// The watchdog pin's sysfs `value` file (read-only), to check that it
    /// is static after the kill.
    pub gpio_value: Option<PathBuf>,
}

impl ProcKiller {
    fn find(&self, name: &str) -> Vec<u32> {
        find_pids(&self.proc_root, name, self.cmdline_match.as_deref())
    }

    fn alive(&self, pid: u32) -> bool {
        std::fs::read_to_string(self.proc_root.join(pid.to_string()).join("stat")).ok().and_then(|s| s.rsplit_once(')').map(|(_, r)| !r.trim_start().starts_with('Z'))).unwrap_or(false)
    }

    fn kill_group(&self, name: &str, done: &mut Vec<String>) {
        let pids = self.find(name);
        for p in &pids {
            // SAFETY: kill(2); SIGKILL needs no SIGCONT for a stopped process.
            unsafe { libc::kill(*p as libc::pid_t, libc::SIGKILL) };
            done.push(format!("SIGKILL {name} pid {p}"));
        }
        let t0 = std::time::Instant::now();
        while pids.iter().any(|p| self.alive(*p)) && t0.elapsed() < Duration::from_secs(3) {
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    fn gpio_static_3s(&self) -> Option<bool> {
        let path = self.gpio_value.as_ref()?;
        let t0 = std::time::Instant::now();
        let first = std::fs::read_to_string(path).ok()?;
        let mut changed = false;
        while t0.elapsed() < Duration::from_secs(3) {
            match std::fs::read_to_string(path) {
                Ok(v) if v != first => changed = true,
                Ok(_) => {}
                Err(_) => return None,
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Some(!changed)
    }
}

impl Killer for ProcKiller {
    fn kill_stack(&mut self) -> (Vec<String>, Option<bool>) {
        let mut done = Vec::new();
        for name in KILL_ORDER {
            self.kill_group(name, &mut done);
        }
        // Nothing may respawn: look again, in the same order.
        for _ in 0..3 {
            if KILL_ORDER.iter().all(|n| self.find(n).is_empty()) {
                break;
            }
            for name in KILL_ORDER {
                self.kill_group(name, &mut done);
            }
        }
        let leftover: Vec<_> = KILL_ORDER.iter().flat_map(|n| self.find(n).into_iter().map(move |p| format!("STILL ALIVE {n} pid {p}"))).collect();
        done.extend(leftover);
        let gpio = self.gpio_static_3s();
        (done, gpio)
    }
}

/// Trips: kills, records, returns the [`Trip`] that was written.
pub fn trip(dir: &StateDir, killer: &mut dyn Killer, reason: String) -> Trip {
    dir.log(&format!("TRIP: {reason}"));
    let (killed, gpio_static) = killer.kill_stack();
    for k in &killed {
        dir.log(k);
    }
    dir.log(&format!("gpio static for 3 s: {gpio_static:?}"));
    let t = Trip { t_ms: now_ms(), reason, killed, gpio_static };
    if let Err(e) = dir.write_trip(&t) {
        dir.log(&format!("cannot write trip.json: {e}"));
    }
    t
}

/// A helper for tests and the dry run: a path in the state dir.
pub fn path_in(dir: &Path, name: &str) -> PathBuf {
    dir.join(name)
}

#[cfg(test)]
mod tests {
    use super::*;

    const T0: u64 = 1_000_000;

    fn rd(name: &str, heat: f64, ir: Option<f64>) -> Reading {
        Reading { name: name.into(), heat, ir, ir_glitch: false }
    }

    fn poll(t: u64, rs: Vec<Reading>) -> Poll {
        Poll { t_ms: t, hal_ok: true, readings: rs }
    }

    fn runner(t: u64, class: &str) -> RunnerState {
        RunnerState { heartbeat_ms: t, scenario: "s".into(), class: Some(class.into()), ..Default::default() }
    }

    fn step(g: &mut Guard, p: &Poll, r: &RunnerState) -> Option<String> {
        g.observe(p);
        g.evaluate(p.t_ms, Some(p), Some(r))
    }

    #[test]
    fn healthy_polls_do_not_trip() {
        let mut g = Guard::new(T0);
        for i in 0..100 {
            let t = T0 + i * 2000;
            assert_eq!(step(&mut g, &poll(t, vec![rd("M0", 0.1, Some(30.0))]), &runner(t, "H1")), None);
        }
    }

    #[test]
    fn ir_above_36_trips_at_any_class() {
        for class in ["H0", "H1", "H2"] {
            let mut g = Guard::new(T0);
            let r = step(&mut g, &poll(T0 + 2000, vec![rd("M2", 0.0, Some(36.01))]), &runner(T0 + 2000, class));
            assert!(r.unwrap().contains("M2"), "{class}");
        }
        let mut g = Guard::new(T0);
        assert_eq!(step(&mut g, &poll(T0 + 2000, vec![rd("M2", 0.0, Some(36.0))]), &runner(T0 + 2000, "H0")), None);
        // A glitch read (> 100 degC raw) is the HAL's filtered value: not a trip by itself,
        // but an IR that is really above the cut-off is.
        let mut g = Guard::new(T0);
        let mut x = rd("M0", 0.0, Some(37.0));
        x.ir_glitch = true;
        assert!(step(&mut g, &poll(T0 + 2000, vec![x]), &runner(T0 + 2000, "H0")).is_some());
    }

    #[test]
    fn three_implausible_reads_trip_in_h1_only() {
        let mut g = Guard::new(T0);
        let mut res = Vec::new();
        for i in 1..=3u64 {
            let t = T0 + i * 2000;
            res.push(step(&mut g, &poll(t, vec![rd("M0", 0.1, Some(3.0))]), &runner(t, "H1")));
        }
        assert_eq!(res[0], None);
        assert_eq!(res[1], None);
        assert!(res[2].as_ref().unwrap().contains("implausible"));
        // a good read resets the streak
        let mut g = Guard::new(T0);
        for (i, ir) in [3.0, 3.0, 30.0, 3.0, 3.0].into_iter().enumerate() {
            let t = T0 + (i as u64 + 1) * 2000;
            assert_eq!(step(&mut g, &poll(t, vec![rd("M0", 0.1, Some(ir))]), &runner(t, "H1")), None);
        }
        // not in H0
        let mut g = Guard::new(T0);
        for i in 1..=5u64 {
            let t = T0 + i * 2000;
            assert_eq!(step(&mut g, &poll(t, vec![rd("M0", 0.0, Some(3.0))]), &runner(t, "H0")), None);
        }
    }

    #[test]
    fn heat_without_good_ir_for_60s_trips() {
        let mut g = Guard::new(T0);
        let mut tripped = None;
        for i in 1..=40u64 {
            let t = T0 + i * 2000;
            if let Some(r) = step(&mut g, &poll(t, vec![rd("M0", 0.2, None)]), &runner(t, "H1")) {
                tripped = Some((i, r));
                break;
            }
        }
        let (i, r) = tripped.unwrap();
        assert!(r.contains("no good IR"), "{r}");
        assert_eq!(i, 32, "first poll more than 60 s after the heater was first seen on");
        // Heat off: missing IR does not matter.
        let mut g = Guard::new(T0);
        for i in 1..=40u64 {
            let t = T0 + i * 2000;
            assert_eq!(step(&mut g, &poll(t, vec![rd("M0", 0.0, None)]), &runner(t, "H0")), None);
        }
        // A good read in between restarts the clock.
        let mut g = Guard::new(T0);
        for i in 1..=100u64 {
            let t = T0 + i * 2000;
            let ir = (i % 10 == 0).then_some(30.0);
            assert_eq!(step(&mut g, &poll(t, vec![rd("M0", 0.2, ir)]), &runner(t, "H1")), None, "i={i}");
        }
    }

    #[test]
    fn hal_silence_needs_an_announcement() {
        let mut g = Guard::new(T0);
        g.observe(&poll(T0 + 2000, vec![]));
        let mut rs = runner(T0, "H0");
        // 19 s: fine; 21 s: trip.
        rs.heartbeat_ms = T0 + 20_000;
        assert_eq!(g.evaluate(T0 + 2000 + 19_000, None, Some(&rs)), None);
        rs.heartbeat_ms = T0 + 23_000;
        assert!(g.evaluate(T0 + 2000 + 21_000, None, Some(&rs)).unwrap().contains("not answered"));
        // An announced 45 s stop from T0+2000: allowed until +50 s, then 20 s of silence more are tolerated by the normal rule.
        let mut rs = runner(0, "H0");
        rs.hal_stop_until_ms = Some(T0 + 2000 + 45_000);
        for now in [T0 + 30_000, T0 + 40_000, T0 + 2000 + 45_000 + 5_000] {
            rs.heartbeat_ms = now;
            assert_eq!(g.evaluate(now, None, Some(&rs)), None, "{now}");
        }
        // after stop + 5 s, the HAL must be back within 20 s
        let after = T0 + 2000 + 45_000 + 5_000;
        rs.heartbeat_ms = after + 19_000;
        assert_eq!(g.evaluate(after + 19_000, None, Some(&rs)), None);
        rs.heartbeat_ms = after + 21_000;
        assert!(g.evaluate(after + 21_000, None, Some(&rs)).is_some());
    }

    #[test]
    fn a_finished_campaign_is_not_policed_for_silence() {
        let mut g = Guard::new(T0);
        g.observe(&poll(T0 + 2000, vec![]));
        let mut rs = runner(T0, "H0");
        assert!(g.evaluate(T0 + 200_000, None, Some(&rs)).is_some());
        rs.finished = true;
        assert_eq!(g.evaluate(T0 + 200_000, None, Some(&rs)), None);
        // but a hot vial still trips
        let p = poll(T0 + 200_000, vec![rd("M0", 0.0, Some(37.0))]);
        assert!(g.evaluate(T0 + 200_000, Some(&p), Some(&rs)).is_some());
    }

    #[test]
    fn runner_heartbeat_and_deadline() {
        let mut g = Guard::new(T0);
        let mut rs = runner(T0, "H0");
        g.observe(&poll(T0 + 59_000, vec![]));
        assert_eq!(g.evaluate(T0 + 59_000, None, Some(&rs)), None);
        g.observe(&poll(T0 + 61_000, vec![]));
        assert!(g.evaluate(T0 + 61_000, None, Some(&rs)).unwrap().contains("heartbeat"));
        // no runner file at all: measured from the guard's start
        assert!(g.evaluate(T0 + 61_000, None, None).unwrap().contains("heartbeat"));
        rs.heartbeat_ms = T0 + 60_000;
        rs.deadline_ms = Some(T0 + 60_500);
        assert_eq!(g.evaluate(T0 + 60_500, None, Some(&rs)), None);
        assert!(g.evaluate(T0 + 61_000, None, Some(&rs)).unwrap().contains("time limit"));
    }

    #[test]
    fn h2_trips_after_6s_of_heater_reported_or_presumed() {
        let mut g = Guard::new(T0);
        let mut rs = runner(T0, "H2");
        // reported
        for (i, expect) in [(1u64, false), (2, false), (3, false), (4, false), (5, true)] {
            let t = T0 + i * 2000;
            rs.heartbeat_ms = t;
            let r = step(&mut g, &poll(t, vec![rd("M0", 0.3, Some(25.0))]), &rs);
            assert_eq!(r.is_some(), expect, "i={i}: {r:?}");
        }
        // presumed on, HAL reports 0
        let mut g = Guard::new(T0);
        let mut rs = runner(T0, "H2");
        rs.heater_presumed_on_since_ms = Some(T0);
        rs.heartbeat_ms = T0 + 5000;
        assert_eq!(step(&mut g, &poll(T0 + 5000, vec![rd("M0", 0.0, Some(25.0))]), &rs), None);
        rs.heartbeat_ms = T0 + 7000;
        assert!(step(&mut g, &poll(T0 + 7000, vec![rd("M0", 0.0, Some(25.0))]), &rs).unwrap().contains("presumed"));
        // not in H1
        let mut g = Guard::new(T0);
        for i in 1..=10u64 {
            let t = T0 + i * 2000;
            assert_eq!(step(&mut g, &poll(t, vec![rd("M0", 0.1, Some(25.0))]), &runner(t, "H1")), None);
        }
    }

    #[test]
    fn state_files_round_trip() {
        let tmp = tempfile::tempdir().unwrap();
        let d = StateDir(tmp.path().join("state"));
        assert!(!d.guard_alive(T0));
        d.write_beat(&GuardBeat { heartbeat_ms: T0, pid: 1, polls: 3, last_hal_ok_ms: None, ir: vec![] }).unwrap();
        assert!(d.guard_alive(T0 + 5000));
        assert!(!d.guard_alive(T0 + 7000));
        let rs = runner(T0, "H1");
        d.write_runner(&rs).unwrap();
        assert_eq!(d.read_runner(), Some(rs));
        d.write_trip(&Trip { t_ms: 1, reason: "x".into(), killed: vec![], gpio_static: None }).unwrap();
        assert!(!d.guard_alive(T0 + 1000), "a trip ends the campaign");
    }

    #[test]
    fn killer_kills_in_order_and_only_matching_processes() {
        use std::os::unix::fs::PermissionsExt;
        use std::process::{Command, Stdio};
        let tmp = tempfile::tempdir().unwrap();
        let mut kids = Vec::new();
        for name in ["chibio-supervisor", "chibio-reactor", "chibio-reactor", "chibio-hal", "chibio-web"] {
            let dir = tmp.path().join(format!("d{}", kids.len()));
            std::fs::create_dir_all(&dir).unwrap();
            let p = dir.join(name);
            std::fs::write(&p, "#!/bin/sh\nwhile :; do sleep 1; done\n").unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            kids.push((name, Command::new(&p).stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap()));
        }
        // Wait until the shell has really started (comm is set at exec).
        std::thread::sleep(Duration::from_millis(300));
        let mut k = ProcKiller { proc_root: "/proc".into(), cmdline_match: Some(tmp.path().display().to_string()), gpio_value: None };
        let (done, gpio) = k.kill_stack();
        assert_eq!(gpio, None);
        let order: Vec<&str> = done.iter().filter_map(|l| l.split(' ').nth(1)).collect();
        assert_eq!(order, ["chibio-supervisor", "chibio-reactor", "chibio-reactor", "chibio-hal"], "{done:?}");
        assert!(!done.iter().any(|l| l.contains("STILL")));
        for (name, mut c) in kids {
            std::thread::sleep(Duration::from_millis(50));
            let st = c.try_wait().unwrap();
            if name == "chibio-web" {
                assert!(st.is_none(), "web must not be killed");
                let _ = c.kill();
                let _ = c.wait();
            } else {
                assert!(st.is_some(), "{name} survived");
            }
        }
    }

    #[test]
    fn gpio_static_check() {
        let tmp = tempfile::tempdir().unwrap();
        let f = tmp.path().join("value");
        std::fs::write(&f, "1\n").unwrap();
        let k = ProcKiller { proc_root: "/proc".into(), cmdline_match: Some("nothing-matches-this".into()), gpio_value: Some(f.clone()) };
        let f2 = f.clone();
        let flip = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(500));
            std::fs::write(&f2, "0\n").unwrap();
        });
        assert_eq!(k.gpio_static_3s(), Some(false));
        flip.join().unwrap();
        assert_eq!(k.gpio_static_3s(), Some(true));
    }
}
