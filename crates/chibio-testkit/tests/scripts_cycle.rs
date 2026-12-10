//! FT-5b: corner cases of the cycle script (docs/FAULT-TEST-PLAN.md §2.3,
//! rows CY1-CY17), closed loop on the simulator, in-process on virtual time.
//!
//! Legacy reference: `git show legacy:app.py` (`runExperiment` L2152,
//! `RegulateOD` L1949, `Zigzag` L2064). Every scenario runs the continuous
//! invariants V1-V10, V13 (see `chibio-testkit`); a waiver says why.
//!
//! Timing of the standard cycle in these scenarios (virtual seconds from the
//! activation): a cycle starts on the 5 s tick grid, the stirrer goes off,
//! the measurement is taken 5 s later and takes 0.8 s (4 laser readings),
//! pump 2 runs `63 s x rate` right after it, 0.5 s later the stirrer is back.
//! A scenario that needs a particular phase finds the times in a dry run of
//! the same scenario (deterministic, same seed): `timing()`.

use std::collections::BTreeMap;
use std::sync::{Arc, Mutex};

use chibio_api::backend::PumpDrive;
use chibio_api::data::RecordBody;
use chibio_api::ids::{Output, PumpId};
use chibio_api::vars::Value;
use chibio_testkit::observe::{ObsRecord, ShotTrace};
use chibio_testkit::*;

// ---------------------------------------------------------------------------
// Data collection: a condition that is always true and copies what it sees
// ---------------------------------------------------------------------------

#[derive(Clone, Debug)]
struct Snap {
    t: f64,
    volume: f64,
    outputs: Vec<(Output, f64)>,
    pumps: [PumpDrive; 4],
    vars: BTreeMap<String, Value>,
}

impl Snap {
    fn stir(&self) -> f64 {
        self.level(Output::Stir)
    }
    fn level(&self, o: Output) -> f64 {
        self.outputs.iter().find(|(x, _)| *x == o).map(|(_, l)| *l).unwrap_or(0.0)
    }
    fn f(&self, name: &str) -> f64 {
        self.vars.get(name).and_then(|v| v.as_f64()).unwrap_or(f64::NAN)
    }
}

/// One `cycle.measured` sample.
#[derive(Clone, Debug)]
struct Samp {
    t: f64,
    v: BTreeMap<String, Value>,
}

impl Samp {
    fn f(&self, k: &str) -> f64 {
        self.v.get(&format!("cycle.{k}")).and_then(|v| v.as_f64()).unwrap_or(f64::NAN)
    }
    fn od(&self) -> f64 {
        self.f("od")
    }
    fn p1(&self) -> f64 {
        self.f("pump1")
    }
    fn p2(&self) -> f64 {
        self.f("pump2")
    }
}

/// A contiguous run of a pump (1 observation = 1 s resolution unless the
/// scenario sets a finer `check_interval`).
#[derive(Clone, Debug)]
struct Run {
    start: f64,
    end: f64,
    drive: PumpDrive,
}

#[derive(Clone, Default)]
struct Tap {
    snaps: Arc<Mutex<Vec<Snap>>>,
    recs: Arc<Mutex<Vec<ObsRecord>>>,
    shots: Arc<Mutex<Vec<ShotTrace>>>,
    samps: Arc<Mutex<Vec<Samp>>>,
    seen: Arc<Mutex<usize>>,
    t0: Arc<Mutex<Option<f64>>>,
}

impl Tap {
    /// Always true; copies the records, shots and a snapshot of reactor 0 at
    /// each observation. Times are scenario times (t = 0 at the activation).
    fn cond(&self) -> Cond {
        let me = self.clone();
        cond("tap", move |cx| {
            let t0 = *me.t0.lock().unwrap().get_or_insert(cx.obs.t);
            let t = cx.obs.t - t0;
            {
                let mut seen = me.seen.lock().unwrap();
                let mut recs = me.recs.lock().unwrap();
                for r in &cx.log[*seen..] {
                    let mut r = r.clone();
                    r.t -= t0;
                    if let ("cycle", RecordBody::Sample { values }) = (r.record.source.as_str(), &r.record.body) {
                        if values.contains_key("cycle.pump1") {
                            me.samps.lock().unwrap().push(Samp { t: r.t, v: values.clone() });
                        }
                    }
                    recs.push(r);
                }
                *seen = cx.log.len();
            }
            let mut snaps = me.snaps.lock().unwrap();
            if snaps.last().is_some_and(|s| s.t >= t - 1e-9) {
                return true;
            }
            me.shots.lock().unwrap().extend(cx.obs.shots.iter().filter(|s| s.reactor == 0).map(|s| {
                let mut s = s.clone();
                s.t -= t0;
                s
            }));
            if let Some(o) = cx.reactor_obs(0) {
                let tr = o.truth.as_ref().unwrap();
                // Only the variables of the cycle and the pumps (copying all of them costs 3x).
                let vars = o
                    .vars
                    .vars
                    .iter()
                    .filter(|e| e.meta.name.as_str().starts_with("cycle.") || e.meta.name.as_str().starts_with("hw.pump"))
                    .map(|e| (e.meta.name.to_string(), e.value.clone()))
                    .collect();
                snaps.push(Snap { t, volume: tr.volume_ml, outputs: tr.outputs.clone(), pumps: tr.pumps, vars });
            }
            true
        })
    }

    fn snaps(&self) -> Vec<Snap> {
        self.snaps.lock().unwrap().clone()
    }

    fn recs(&self) -> Vec<ObsRecord> {
        self.recs.lock().unwrap().clone()
    }

    fn shots(&self) -> Vec<ShotTrace> {
        self.shots.lock().unwrap().clone()
    }

    /// The `cycle.measured` samples (the cycle's own `record(..)`).
    fn samples(&self) -> Vec<Samp> {
        self.samps.lock().unwrap().clone()
    }

    /// `script_log` records at `level` ("warn" / "error") containing `text`: (t, message).
    fn logs(&self, level: &str, text: &str) -> Vec<(f64, String)> {
        self.recs()
            .iter()
            .filter_map(|r| match &r.record.body {
                RecordBody::Event { event, data } if event == "script_log" && data.get("level").and_then(|l| l.as_str()) == Some(level) => {
                    let m = data.get("message").and_then(|m| m.as_str()).unwrap_or("").to_string();
                    m.contains(text).then_some((r.t, m))
                }
                _ => None,
            })
            .collect()
    }

    /// The runs of pump `i` (0-based) from the snapshots.
    fn runs(&self, i: usize) -> Vec<Run> {
        let mut out: Vec<Run> = Vec::new();
        let mut cur: Option<Run> = None;
        let mut last_t = 0.0;
        for s in self.snaps() {
            let d = s.pumps[i];
            match (&mut cur, d) {
                (None, PumpDrive::Off) => {}
                (None, d) => cur = Some(Run { start: s.t, end: s.t, drive: d }),
                (Some(r), d) if d == r.drive => r.end = s.t,
                (Some(_), PumpDrive::Off) => {
                    let mut r = cur.take().unwrap();
                    r.end = s.t;
                    out.push(r);
                }
                (Some(_), d) => {
                    let mut r = cur.replace(Run { start: s.t, end: s.t, drive: d }).unwrap();
                    r.end = s.t;
                    out.push(r);
                }
            }
            last_t = s.t;
        }
        if let Some(mut r) = cur {
            r.end = last_t;
            out.push(r);
        }
        out
    }

    /// The snapshot at or right after `t`.
    fn snap_at(&self, t: f64) -> Snap {
        let s = self.snaps();
        s.iter().find(|s| s.t >= t - 1e-9).or(s.last()).cloned().expect("snapshots")
    }

    /// After every sample (not within `within` s of the end, not in `skip`) the stirrer is on again within `within` s.
    #[track_caller]
    fn assert_stirrer_returns(&self, what: &str, within: f64, skip: Option<(f64, f64)>) {
        let snaps = self.snaps();
        let end = snaps.last().map(|s| s.t).unwrap_or(0.0);
        for s in self.samples().iter().filter(|s| s.t + within < end && !skip.is_some_and(|(a, b)| s.t >= a && s.t <= b)) {
            assert!(
                snaps.iter().any(|x| x.t > s.t && x.t <= s.t + within && x.stir() > 0.05),
                "{what}: the stirrer did not come back within {within} s after the cycle measured at {:.1}",
                s.t
            );
        }
    }

    /// The cycle number (`cycle.cycles`) of a sample.
    fn n_of(&self, s: &Samp) -> i64 {
        self.snap_at(s.t + 0.01).f("cycle.cycles") as i64
    }
}

// ---------------------------------------------------------------------------
// Scenario building blocks
// ---------------------------------------------------------------------------

/// Standard scripts, calibrated; a culture of true OD 0.6 (above the target
/// 0.5, so the turbidostat pumps from the 3rd cycle), vial at 30 C.
fn base(name: &str, tap: &Tap) -> Scenario {
    Scenario::new(name)
        .scripts(Scripts::Std)
        .initial_temp(30.0)
        .set("thermostat.target", 30.0)
        .calibrated()
        .od(0.6)
        .active(&["cycle"])
        .at(secs(0.0), always(tap.cond()))
}

fn stir_on() -> Cond {
    cond("stirrer on (truth)", |cx| cx.reactor_obs(cx.reactor).and_then(|o| o.truth.as_ref()).is_some_and(|t| t.level(Output::Stir) > 0.05))
}

fn pump_reversed(p: PumpId) -> Cond {
    cond(&format!("{p:?} runs in reverse (truth)"), move |cx| {
        cx.reactor_obs(cx.reactor).and_then(|o| o.truth.as_ref()).is_some_and(|t| t.pumps[p as usize] == PumpDrive::Reverse)
    })
}

/// Number of complete zigzags in an OD series: a reading >= `hi`, then one <= `lo`.
fn count_zigzags(ods: &[f64], hi: f64, lo: f64) -> usize {
    let (mut n, mut up) = (0, false);
    for &o in ods {
        if !up && o >= hi {
            up = true;
        } else if up && o <= lo {
            up = false;
            n += 1;
        }
    }
    n
}

/// Times of one cycle (its n-th, 1-based) found in a dry run of `sc`.
#[derive(Clone, Copy, Debug)]
struct Timing {
    /// When the `measured` sample was written.
    measured: f64,
    /// When pump 2 started / ended (0.25 s resolution).
    p2_on: f64,
    p2_off: f64,
}

/// Dry run of `make()` for `n` cycles; the observation interval is 0.25 s.
fn timing(n: usize, make: impl Fn(&Tap) -> Scenario) -> Timing {
    let tap = Tap::default();
    let r = make(&tap).check_interval(secs(0.25)).run_for(secs(60.0 * n as f64 + 40.0)).run_in_proc();
    r.assert_ok();
    let s = tap.samples();
    let measured = s[n - 1].t;
    let runs = tap.runs(1);
    let run = runs.iter().find(|r| r.start >= measured - 0.3).expect("pump 2 run of the cycle");
    Timing { measured, p2_on: run.start, p2_off: run.end + 0.25 }
}

// ---------------------------------------------------------------------------
// The CI smoke test
// ---------------------------------------------------------------------------

/// Thermostat on, a culture inoculated near the target temperature (sim OD
/// 0.47), turbidostat + zigzag: the OD rises to the upper zigzag target, the
/// dilution brings it down, twice. About 44 min of virtual time.
#[test]
fn ci_turbidostat_two_zigzags() {
    let tap = Tap::default();
    let t = tap.clone();
    let two_zigzags = cond("two zigzags (OD >= 0.54, then <= 0.47)", move |_| {
        let ods: Vec<f64> = t.samples().iter().map(|s| s.od()).collect();
        count_zigzags(&ods, 0.54, 0.47) >= 2
    });
    let r = Scenario::new("ci-turbidostat-two-zigzags")
        .scripts(Scripts::Std)
        .initial_temp(29.5)
        .set("thermostat.target", 30.0)
        .set("cycle.zigzag", true)
        .calibrated()
        .od(0.47)
        .active(&["cycle"])
        .at(secs(0.0), always(tap.cond()))
        .at(secs(0.0), expect_within(mins(45.0), two_zigzags))
        .at(secs(0.0), always(truth_od_between(0.40, 0.62)))
        .at(secs(30.0), always(truth_temp_between(29.0, 31.0)))
        .bound("hw.pump1.rate", 0.0, 0.02)
        .bound("cycle.od_target", 0.5, 0.5)
        .check_interval(secs(2.0))
        .run_for(mins(45.0))
        .run_in_proc();
    r.assert_ok();
    println!("ci_turbidostat_two_zigzags: wall {:.2} s, virtual {:.0} s", r.wall_s, r.virtual_s);

    let s = tap.samples();
    let ods: Vec<f64> = s.iter().map(|x| x.od()).collect();
    assert_eq!(count_zigzags(&ods, 0.54, 0.47), 2, "exactly two zigzags in 45 min: {ods:?}");
    // The cycle runs on a 60 s grid.
    for w in s.windows(2) {
        assert!((w[1].t - w[0].t - 60.0).abs() <= 2.0, "period {:.1} s at t={:.0}", w[1].t - w[0].t, w[1].t);
    }
    // Start at target 5.0: no pumping in the growth phase before the first
    // peak, and the exported set-point is never the swapped zigzag target.
    let first_peak = ods.iter().position(|o| *o >= 0.54).expect("a first peak");
    assert!(s[..=first_peak].iter().all(|x| x.p1() == 0.0), "pump 1 stays off while growing to the upper target");
    assert!(s.iter().all(|x| x.f("od_target") == 0.5), "od_target never leaks the zigzag target");
    // Dilution phases pump at the clamp, the growth phases not at all.
    assert!(s.iter().any(|x| (x.p1() - 0.02).abs() < 1e-9));
    assert!(s.iter().all(|x| (0.0..=0.02 + 1e-9).contains(&x.p1())));
    // The growth estimate starts at 2.0, is frozen for the first 6 cycles (cycles > 6) and during dilution.
    assert!(s[..6].iter().all(|x| x.f("growth_rate") == 2.0), "{:?}", s[..7].iter().map(|x| x.f("growth_rate")).collect::<Vec<_>>());
    let g_end = s.last().unwrap().f("growth_rate");
    assert!(g_end < 2.0 && g_end > 0.8, "estimate moves from 2.0 towards the true rate (~1.1 /h): {g_end}");
    for w in s.windows(2) {
        if w[1].p1() > 0.0 && w[0].p1() > 0.0 {
            assert_eq!(w[0].f("growth_rate"), w[1].f("growth_rate"), "no update during dilution (t={:.0})", w[1].t);
        }
    }
    // Volume never above the vessel, culture always there.
    assert!(tap.snaps().iter().all(|x| x.volume <= 20.0 + 1e-6 && x.volume >= 18.0));
}

// ---------------------------------------------------------------------------
// CY1: activation without a calibration
// ---------------------------------------------------------------------------

#[test]
fn cy1_activation_without_calibration_is_refused() {
    let r = Scenario::new("cy1-uncalibrated").scripts(Scripts::Std).active(&["cycle"]).run_for(mins(1.0)).run_in_proc();
    assert_eq!(r.result, Outcome::Error, "{}", r.to_markdown());
    let e = r.error.clone().unwrap_or_default();
    assert!(e.contains("OD not calibrated"), "activation error: {e}");
}

#[test]
fn cy1_activation_without_the_calibration_script_is_refused() {
    // The experiment has no `od_calibration` at all: the `needs` check.
    // The rig panics when the run cannot join with the script set.
    let scripts: Vec<(String, String)> = std_scripts().into_iter().filter(|(n, _)| n != "od_calibration").collect();
    assert!(scripts.iter().any(|(n, _)| n == "cycle"));
    let sc = Scenario::new("cy1-no-od-calibration-script").scripts(Scripts::Inline(scripts)).active(&["cycle"]).run_for(mins(1.0));
    let e = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| sc.run_in_proc())).expect_err("joining with `cycle` but without `od_calibration` is refused");
    let msg = e.downcast_ref::<String>().cloned().or_else(|| e.downcast_ref::<&str>().map(|s| s.to_string())).unwrap_or_default();
    assert!(msg.contains("needs the script `od_calibration`"), "the error names the missing script: {msg}");
}

// ---------------------------------------------------------------------------
// CY2 / CY3: deactivation and restarts in each phase of a cycle
// ---------------------------------------------------------------------------

/// The scenario of CY2/CY3: culture above the target; the 4th cycle is the
/// one that is disturbed, it pumps with both pumps.
fn phase_base(name: &str, tap: &Tap) -> Scenario {
    base(name, tap).check_interval(secs(0.25))
}

/// (name, time of the disturbance) for each phase of the 4th cycle.
fn phases() -> Vec<(&'static str, f64)> {
    let tm = timing(4, |tap| phase_base("dry", tap));
    vec![
        ("settling", tm.measured - 3.8),
        ("measuring", tm.measured - 0.4),
        ("pump2 running", tm.p2_on + 3.0),
        ("pumpout_done..pumped_out", tm.p2_off + 0.1),
    ]
}

#[test]
fn cy2_deactivation_in_each_phase_stops_everything_and_reactivation_continues() {
    for (phase, td) in phases() {
        let tap = Tap::default();
        let react = td + 25.0;
        let r = phase_base(&format!("cy2-deactivate-{phase}"), &tap)
            .at(secs(td), deactivate("cycle"))
            .at(secs(td), expect_within(secs(2.0), truth_off("pump1").and(truth_off("pump2"))))
            // Nothing of the aborted cycle is reported afterwards.
            .during(secs(td + 0.05)..secs(react - 0.1), never(event("cycle.measured")))
            .at(secs(react), activate("cycle"))
            .run_for(secs(react + 150.0))
            .run_in_proc();
        r.assert_ok();
        let s = tap.samples();
        let before = s.iter().filter(|x| x.t < td).count();
        let after: Vec<&Samp> = s.iter().filter(|x| x.t > react).collect();
        assert!(after.len() >= 2, "{phase}: cycles after the re-activation: {}", after.len());
        // The aborted cycle is gone, `cycles` just continues counting what was measured.
        let n_after = tap.n_of(after[0]);
        assert_eq!(n_after, before as i64 + 1, "{phase}: cycles continues (before: {before})");
        assert_eq!(tap.snaps().last().unwrap().f("cycle.cycles") as usize, s.len(), "{phase}");
        // The first cycle after a re-activation has no known time step: pump 1 stays off.
        assert!(before >= 3, "{phase}: pump 1 pumped before ({before} cycles)");
        assert_eq!(after[0].p1(), 0.0, "{phase}: first cycle after re-activation: dt unknown, pump 1 off");
        assert!((after[1].p1() - 0.02).abs() < 1e-9, "{phase}: and regulation resumes: {}", after[1].p1());
        tap.assert_stirrer_returns(phase, 40.0, Some((td - 30.0, react)));
    }
}

#[test]
fn cy3_reactor_restart_in_each_phase_resumes_without_a_second_pump_out() {
    for how in [Restart::Crash, Restart::Clean] {
        for (phase, td) in phases() {
            let tap = Tap::default();
            let mut sc = phase_base(&format!("cy3-restart-{how:?}-{phase}"), &tap);
            if how == Restart::Clean {
                // Testkit finding: after a clean restart `InProcRig` continues reading at the newest committed
                // record, skipping the ones the shutdown wrote after the last observation: V9 reports a gap.
                sc = sc.waive(Inv::V9);
            }
            let r = sc
                .at(secs(td), restart_reactor(how))
                .at(secs(td), expect_within(secs(75.0), event("cycle.measured")))
                .at(secs(td + 1.0), always(run_joined()))
                .run_for(secs(td + 200.0))
                .run_in_proc();
            r.assert_ok();
            let name = format!("{how:?} in {phase}");
            let s = tap.samples();
            let runs2 = tap.runs(1);
            // Each pump-out belongs to one cycle: at most one run per sample, none longer than planned + 1 s.
            for run in &runs2 {
                let owner = s.iter().rev().find(|x| x.t <= run.start + 0.3);
                let owner = owner.unwrap_or_else(|| panic!("{name}: pump 2 run at {:.1} without a measurement before it", run.start));
                let planned = owner.p2().abs() * 63.0;
                assert!(run.end - run.start <= planned + 1.5, "{name}: run {run:?} longer than planned {planned:.1} s");
                let n = runs2.iter().filter(|o| s.iter().rev().find(|x| x.t <= o.start + 0.3).map(|x| x.t) == Some(owner.t)).count();
                assert_eq!(n, 1, "{name}: {n} pump-out runs for the cycle measured at {:.1}", owner.t);
            }
            // Pump 1's slow PWM is never left on (planned 1.26 s per pulse).
            for run in tap.runs(0) {
                assert!(run.end - run.start <= 1.26 + 2.0, "{name}: pump 1 on for {:.1} s", run.end - run.start);
            }
            // `state` and `persist` survive the restart and the clock is confirmed (the rig's trust is
            // `Synced`): the time step is known, regulation goes on at once. (The unreliable-clock path
            // is the reactor crate's: `info.dt_reliable`.)
            let first = s.iter().find(|x| x.t > td + 0.3).expect("a cycle after the restart");
            assert!((first.p1() - 0.02).abs() < 1e-9, "{name}: first cycle after the restart: pump 1 {}", first.p1());
            // A clean restart while pump 2 runs stops the pump and loses its completion: the stirrer
            // stays off until the end of the next cycle (up to one period + the pump-out).
            tap.assert_stirrer_returns(&name, 85.0, None);
        }
    }
}

// ---------------------------------------------------------------------------
// CY4: measurement failures
// ---------------------------------------------------------------------------

fn spectrum_fails() -> Fault {
    Fault::Spectrum(SpectrumFault::Fail(FailKind::Bus))
}

#[test]
fn cy4_one_failed_measurement_skips_that_cycle_only() {
    let tap = Tap::default();
    // Cycle 4 (start ~180.75, measures at ~185.75; pump 1 pumps since cycle 3): the first spectrum read fails.
    let r = base("cy4-od-fails-once", &tap)
        .at(secs(182.0), inject(Fault::FailNext { count: 1, kind: FailKind::Bus, only: Some(OpKind::ReadSpectrum) }, None::<For>))
        .at(secs(186.0), expect_within(secs(3.0), stir_on()))
        .at(secs(186.0), expect_within(secs(3.0), var_eq("hw.pump1.rate", 0.0)))
        // pump 2 does not run for the failed cycle
        .during(secs(186.0)..secs(238.0), never(truth_pump_on(PumpId::P2)))
        .during(secs(186.0)..secs(238.0), never(event("cycle.measured")))
        .at(secs(239.0), expect_within(secs(10.0), event("cycle.measured")))
        .at(secs(0.0), always(script_is("cycle", ScriptIs::Active)))
        .allow(log_errors("measurement failed"))
        .run_for(secs(330.0))
        .run_in_proc();
    r.assert_ok();
    let s = tap.samples();
    let ts: Vec<i64> = s.iter().map(|x| x.t.round() as i64).collect();
    assert_eq!(ts, vec![6, 66, 126, 246, 306], "the next cycle is on time; the failed one has no sample");
    assert_eq!(tap.n_of(&s[3]), 4, "the failed cycle is not counted");
    assert_eq!(tap.logs("error", "measurement failed").len(), 1);
    // The cycle after the failure still regulates (pump 1 at the clamp, the time step is start to start).
    assert!((s[3].p1() - 0.02).abs() < 1e-9, "{}", s[3].p1());
}

#[test]
fn cy4_failures_for_three_cycles_then_recovery() {
    let tap = Tap::default();
    let r = base("cy4-od-fails-3-cycles", &tap)
        .at(secs(190.0), inject(spectrum_fails(), for_(mins(3.0))))
        .during(secs(250.0)..secs(369.0), always(var_eq("hw.pump1.rate", 0.0)))
        .during(secs(250.0)..secs(369.0), always(truth_off("pump1").and(truth_off("pump2"))))
        .during(secs(190.0)..secs(370.0), never(event("cycle.measured")))
        .at(secs(370.0), expect_within(secs(70.0), event("cycle.measured")))
        .at(secs(0.0), always(script_is("cycle", ScriptIs::Active)))
        .allow(log_errors("measurement failed"))
        .waive(Inv::V13) // the cycle starts every 60 s but a failed one writes nothing: V13 counts measured cycles
        .run_for(secs(520.0))
        .run_in_proc();
    r.assert_ok();
    assert_eq!(tap.logs("error", "measurement failed").len(), 3);
    tap.assert_stirrer_returns("after failures", 40.0, None);
}

#[test]
fn cy4_failures_for_ever_never_fail_the_script() {
    let tap = Tap::default();
    let r = base("cy4-od-fails-for-ever", &tap)
        .at(secs(130.0), inject(spectrum_fails(), None::<For>))
        .at(secs(0.0), always(script_is("cycle", ScriptIs::Active)))
        .at(secs(190.0), always(var_eq("hw.pump1.rate", 0.0)))
        .at(secs(190.0), always(truth_off("pump2")))
        .allow(log_errors("measurement failed"))
        .waive(Inv::V10) // the fault is never cleared
        .waive(Inv::V13)
        .run_for(mins(12.0))
        .run_in_proc();
    r.assert_ok();
    let n_err = tap.logs("error", "measurement failed").len();
    assert!(n_err >= 8, "one error per cycle: {n_err}");
    assert_eq!(tap.samples().len(), 3, "no further sample");
    // The stirrer is off for the 5 s of each settling only.
    let late: Vec<Snap> = tap.snaps().into_iter().filter(|s| s.t > 300.0).collect();
    let on = late.iter().filter(|s| s.stir() > 0.05).count();
    assert!(on as f64 > 0.8 * late.len() as f64, "stirrer on {on} of {} observations", late.len());
}

#[test]
fn cy4_a_failing_external_or_ir_thermometer_does_not_stop_the_cycle() {
    use chibio_api::backend::TempSensor;
    // `read_temperatures()` gives `()` for a missing External / IR reading: the measurement goes on, the
    // cycle keeps regulating. (The Internal thermometer is the presence probe: 5 failed reads make the HAL
    // fault the device, which only a scan clears: not a T1 matter, see FT-6/FT-7.)
    for sensor in [TempSensor::External, TempSensor::Ir] {
        let tap = Tap::default();
        let r = base(&format!("cy4-thermometer-{sensor:?}-fails"), &tap)
            .at(secs(130.0), inject(Fault::Sensor { sensor, fault: SensorFault::Fail(FailKind::Bus) }, for_(mins(3.0))))
            .at(secs(0.0), always(script_is("cycle", ScriptIs::Active)))
            .at(secs(130.0), expect_within(secs(65.0), event("cycle.measured")))
            .allow(log_errors("no usable IR reading")) // the thermostat's warning is a warn: nothing to allow
            .waive(Inv::V1) // the thermostat flies blind while the IR sensor is down
            .waive(Inv::V10)
            .run_for(mins(9.0))
            .run_in_proc();
        r.assert_ok();
        assert_eq!(tap.logs("error", "measurement failed").len(), 0, "{sensor:?}");
        let n = tap.samples().iter().filter(|s| s.t > 130.0 && s.t < 310.0).count();
        assert_eq!(n, 3, "{sensor:?}: the cycle goes on");
        tap.assert_stirrer_returns(&format!("{sensor:?}"), 40.0, None);
    }
}

// ---------------------------------------------------------------------------
// CY5: a cycle longer than the period
// ---------------------------------------------------------------------------

/// Interval between consecutive `measured` samples, in seconds.
fn intervals(tap: &Tap) -> Vec<f64> {
    let s = tap.samples();
    s.windows(2).map(|w| w[1].t - w[0].t).collect()
}

#[test]
fn cy5_a_long_pump_out_delays_the_next_cycle_instead_of_overlapping_it() {
    // Chemostat with p1 = 0.5: pump 2 = 4 * 0.5 + 0.07 -> clamped to 1.0: it runs 63 s per cycle.
    let tap = Tap::default();
    let r = base("cy5-chemostat-long-pump-out", &tap)
        .set("cycle.mode", "chemostat")
        .set("cycle.chemostat_p1", 0.5)
        .waive(Inv::V13) // V13 expects the 60 s grid
        .run_for(mins(9.0))
        .run_in_proc();
    r.assert_ok();
    let iv = intervals(&tap);
    assert!(iv.len() >= 5);
    let samples = tap.samples();
    for (i, d) in iv.iter().enumerate() {
        // The cycle measured at `t` pumps out for 63 s * p2 right after it (flush cycles: 0.25).
        let pump_out = samples[i].p2().abs() * 63.0;
        let min = (5.8 + pump_out + 0.5).max(58.0);
        // Then 20 s of mixing, and the next tick of the 5 s grid.
        assert!(*d >= min - 1.0 && *d <= min + 20.0 + 5.0 + 1.0, "interval {i}: {d:.1} s, expected >= {min:.1} (measure 5.8 s + pump-out {pump_out:.1} s + 0.5 s), 5 s tick grid");
    }
    assert!(iv.iter().any(|d| *d >= 70.0), "the pump-out of 63 s delayed cycles: {iv:?}");
    // No overlap: the stirrer is never on while pump 2 runs, a measurement never during a pump-out (V4 + this).
    for s in tap.snaps() {
        if s.pumps[1] != PumpDrive::Off {
            assert!(s.stir() < 1e-9, "stirrer on while pump 2 runs (t={:.1})", s.t);
        }
    }
    for sh in tap.shots() {
        let before = tap.snaps().into_iter().rev().find(|x| x.t <= sh.t + 1e-9).expect("snapshot before the shot");
        assert!(before.pumps[1] == PumpDrive::Off, "spectrum shot at {:.1} while pump 2 runs", sh.t);
    }
    // One warning per delayed cycle, and not more.
    let w = tap.logs("warn", "delayed");
    let uniq: std::collections::BTreeSet<&String> = w.iter().map(|(_, m)| m).collect();
    assert_eq!(w.len(), uniq.len(), "one warning per delayed cycle: {w:?}");
    let delayed = iv.iter().filter(|d| **d >= 70.0).count();
    assert!(w.len() >= delayed, "a warning for each delayed cycle: {} for {iv:?}", w.len());
}

#[test]
fn cy5_min_mix_s_longer_than_the_period_delays_the_cycles() {
    let tap = Tap::default();
    let r = base("cy5-min-mix-100-s", &tap).set("cycle.min_mix_s", 100.0).waive(Inv::V13).run_for(mins(10.0)).run_in_proc();
    r.assert_ok();
    let s = tap.samples();
    assert_eq!(s[0].t.round(), 6.0, "the first cycle does not wait");
    for d in intervals(&tap) {
        assert!((100.0..=140.0).contains(&d), "interval {d:.1} s with 100 s of mixing before each cycle");
    }
    let w = tap.logs("warn", "delayed");
    let uniq: std::collections::BTreeSet<&String> = w.iter().map(|(_, m)| m).collect();
    assert_eq!(w.len(), uniq.len(), "one warning per delayed cycle: {w:?}");
    assert!(!w.is_empty() && w.iter().all(|(_, m)| m.contains("min_mix_s")));
}

#[test]
fn cy5_min_mix_s_is_ignored_while_stirring_is_off() {
    let tap = Tap::default();
    let r = base("cy5-min-mix-no-stirring", &tap).set("cycle.min_mix_s", 100.0).set("cycle.stir_on", false).run_for(mins(5.0)).run_in_proc();
    r.assert_ok();
    for d in intervals(&tap) {
        assert!((d - 60.0).abs() <= 2.0, "interval {d:.1} s");
    }
}

#[test]
#[ignore = "finding (testkit/sim, not the script): Fault::Slow stalls the VirtualClock (participants did not all block within 60 s) ~30 s of virtual time after the injection, even for 0.2 s; the test fails after 60 s of real time"]
fn cy5_a_slow_bus_does_not_overlap_cycles() {
    // Every bus operation takes 1 s more: the 4 readings, the temperature reads and the LED / pump / stirrer
    // switching all take longer.
    let tap = Tap::default();
    let r = base("cy5-slow-bus", &tap)
        .at(secs(100.0), inject(Fault::Slow { delay: secs(0.2) }, for_(mins(4.0))))
        .waive(Inv::V13)
        .waive(Inv::V10)
        .run_for(mins(9.0))
        .run_in_proc();
    r.assert_ok();
    for d in intervals(&tap) {
        assert!(d >= 58.0, "interval {d:.1} s: cycles do not overlap");
    }
    assert!(tap.samples().len() >= 7, "the cycle keeps running: {}", tap.samples().len());
    for s in tap.snaps() {
        if s.pumps[1] != PumpDrive::Off {
            assert!(s.stir() < 1e-9, "stirrer on while pump 2 runs (t={:.1})", s.t);
        }
    }
}

// ---------------------------------------------------------------------------
// CY6: stirring options
// ---------------------------------------------------------------------------

#[test]
fn cy6_stirring_off_keeps_the_stirrer_off_in_all_phases() {
    let tap = Tap::default();
    let r = base("cy6-stir-off", &tap).set("cycle.stir_on", false).run_for(mins(5.0)).run_in_proc();
    r.assert_ok();
    assert!(tap.snaps().iter().filter(|s| s.t > 1.0).all(|s| s.stir() < 1e-9), "stirrer on although stir_on is false");
    assert!(tap.samples().len() >= 4);
}

#[test]
fn cy6_stir_level_zero_and_one() {
    for level in [0.0, 1.0] {
        let tap = Tap::default();
        let r = base(&format!("cy6-stir-level-{level}"), &tap).set("cycle.stir_level", level).run_for(mins(5.0)).run_in_proc();
        r.assert_ok();
        // The HAL spins the stirrer up (1.0, 0.5, 0.7, then the level) for about 4 s after each start.
        let (mut on, mut on_since) = (0, None::<f64>);
        for s in tap.snaps().iter().filter(|s| s.t > 1.0) {
            if s.stir() < 1e-9 {
                on_since = None;
                continue;
            }
            let since = *on_since.get_or_insert(s.t);
            if s.t - since > 4.5 {
                assert!((s.stir() - level).abs() < 0.01, "level {level}: stirrer at {} (t={:.1}, on since {since:.1})", s.stir(), s.t);
                on += 1;
            }
        }
        assert_eq!(on > 100, level > 0.0, "level {level}: on for {on} observations");
    }
}

#[test]
fn cy6_stirring_options_changed_mid_run_apply_at_the_next_restore() {
    let tap = Tap::default();
    let r = base("cy6-stir-toggled", &tap)
        .at(secs(100.0), set("cycle.stir_level", 1.0))
        .at(secs(250.0), set("cycle.stir_on", false))
        .at(secs(400.0), set("cycle.stir_on", true))
        .run_for(mins(10.0))
        .run_in_proc();
    r.assert_ok();
    let snaps = tap.snaps();
    let at = |t: f64| tap.snap_at(t).stir();
    // The level change does not touch the running stirrer; the next restore uses it (no spin-up: a step to 1.0).
    assert!((at(110.0) - 0.5).abs() < 0.01, "stirrer {}", at(110.0));
    assert!((at(170.0) - 1.0).abs() < 0.01, "stirrer {}", at(170.0));
    // Off: after the cycle that follows the switch-off, 0 in all phases until it is switched on again.
    assert!(snaps.iter().filter(|s| s.t > 330.0 && s.t < 420.0).all(|s| s.stir() < 1e-9));
    // On again: the next restore brings it back.
    assert!((at(500.0) - 1.0).abs() < 0.01, "stirrer {}", at(500.0));
    // Never on during a spectrum shot (the OD measurement), whatever the option.
    assert!(tap.shots().len() >= 9);
    assert!(tap.shots().iter().all(|s| s.stir_start < 1e-9 && s.stir_end < 1e-9), "stirrer on during a shot");
}

// ---------------------------------------------------------------------------
// CY7-CY10: the OD measurement under odd readings
// ---------------------------------------------------------------------------

fn spectrum_from(t: f64, f: SpectrumFault, name: &str, tap: &Tap) -> ScenarioResult {
    base(name, tap).at(secs(t), inject(Fault::Spectrum(f), None::<For>)).waive(Inv::V10).run_for(mins(9.0)).run_in_proc()
}

#[test]
fn cy7_a_dead_laser_reads_od_zero_and_pump_1_stays_off() {
    let tap = Tap::default();
    let r = spectrum_from(130.0, SpectrumFault::Stuck(0), "cy7-raw-zero", &tap);
    r.assert_ok();
    let s = tap.samples();
    let faulty: Vec<&Samp> = s.iter().filter(|x| x.t > 150.0).collect();
    assert!(faulty.len() >= 5);
    assert!(faulty.iter().all(|x| x.od() == 0.0), "OD 0 for a raw reading of 0 (legacy: no division by zero)");
    // The turbidostat sees OD below the target: no dilution (the safe direction); pump 2 still at its base rate.
    assert!(faulty.iter().all(|x| x.p1() == 0.0), "pump 1 stays off");
    assert!(faulty.iter().all(|x| x.p2() == 0.07 || x.p2() == 0.25));
}

#[test]
fn cy8_a_raw_reading_above_the_zero_gives_a_negative_od_and_no_pumping() {
    let tap = Tap::default();
    let r = spectrum_from(130.0, SpectrumFault::Stuck(50000), "cy8-negative-od", &tap);
    r.assert_ok();
    let s = tap.samples();
    let faulty: Vec<&Samp> = s.iter().filter(|x| x.t > 150.0).collect();
    assert!(faulty.len() >= 5);
    assert!(faulty.iter().all(|x| x.od() < -0.1 && x.od() > -3.7), "negative OD in the legacy range: {:?}", faulty.iter().map(|x| x.od()).collect::<Vec<_>>());
    assert!(faulty.iter().all(|x| x.p1() == 0.0), "growth 0 (log of a negative ratio is not taken); integrals reset: pump 1 off");
    assert!(faulty.iter().all(|x| x.p1().is_finite() && x.p2().is_finite()));
}

#[test]
fn cy9_saturated_stuck_and_garbage_readings() {
    // Saturated: 65535 on every channel is just a reading far above the zero (legacy has no saturation check):
    // negative OD, pump 1 off. Stuck low (raw 1): a huge OD, a one-cycle spike guard, then the clamp, steady.
    // Garbage: a random OD every cycle (no outlier rejection: plain mean of 4), always finite and in range.
    let tap = Tap::default();
    spectrum_from(130.0, SpectrumFault::Saturated, "cy9-saturated", &tap).assert_ok();
    let s: Vec<Samp> = tap.samples().into_iter().filter(|x| x.t > 150.0).collect();
    assert!(s.len() >= 5 && s.iter().all(|x| x.od() < 0.0 && x.p1() == 0.0 && x.od() == s[0].od()), "{s:?}");

    let tap = Tap::default();
    spectrum_from(130.0, SpectrumFault::Stuck(1), "cy9-stuck-low", &tap).assert_ok();
    let all = tap.samples();
    let first = all.iter().find(|x| x.t > 150.0).unwrap();
    assert!(first.od() > 5.0, "{}", first.od());
    assert_eq!(first.p1(), 0.0, "the jump of the OD is a noisy jump: spike guard (legacy L2025)");
    for x in all.iter().filter(|x| x.t > 200.0) {
        assert_eq!(x.od(), first.od(), "stuck: constant OD");
        assert!((x.p1() - 0.02).abs() < 1e-9, "stuck: pumps steady at the clamp: {}", x.p1());
    }

    let tap = Tap::default();
    spectrum_from(130.0, SpectrumFault::Garbage, "cy9-garbage", &tap).assert_ok();
    let g: Vec<Samp> = tap.samples().into_iter().filter(|x| x.t > 150.0).collect();
    assert!(g.len() >= 5);
    assert!(g.iter().all(|x| x.od().is_finite() && (-5.0..=20.0).contains(&x.od())), "{:?}", g.iter().map(|x| x.od()).collect::<Vec<_>>());
    assert!(g.iter().all(|x| (0.0..=0.02 + 1e-9).contains(&x.p1()) && (0.0..=1.0).contains(&x.p2())));
}

#[test]
fn cy10_od_beyond_the_calibrated_range() {
    for od in [3.0, 10.0] {
        let tap = Tap::default();
        let r = base(&format!("cy10-od-{od}"), &tap).od(od).bound("hw.pump1.rate", 0.0, 0.02).run_for(mins(8.0)).run_in_proc();
        r.assert_ok(); // V8: every export finite and in its range; V7: no script error
        let s = tap.samples();
        assert!(s.iter().all(|x| x.od().is_finite() && x.od() >= 0.0), "{:?}", s.iter().map(|x| x.od()).collect::<Vec<_>>());
        for x in s.iter().skip(2) {
            assert!(x.p1() <= 0.02 + 1e-9);
            let n = tap.n_of(x);
            if n % 5 != 1 {
                assert!((x.p2() - (4.0 * x.p1() + 0.07)).abs() < 1e-9, "pump 2 = 4 p1 + 0.07 (cycle {n})");
            }
        }
    }
}

// ---------------------------------------------------------------------------
// CY11: set-point corner cases
// ---------------------------------------------------------------------------

#[test]
fn cy11_set_point_zero_and_tiny_saturate_pump_1_and_ten_stops_it() {
    // Legacy: a target <= 0 becomes 1e-6 (no log of 0). OD 0.6 is far above: pump 1 at the clamp from cycle 3.
    for target in [0.0, 1e-6] {
        let tap = Tap::default();
        let r = base(&format!("cy11-target-{target}"), &tap).set("cycle.od_target", target).bound("hw.pump1.rate", 0.0, 0.02).run_for(mins(8.0)).run_in_proc();
        r.assert_ok();
        let s = tap.samples();
        assert!(s.iter().all(|x| x.f("od_target") == target), "the export is what was set");
        assert!(s.iter().skip(2).all(|x| (x.p1() - 0.02).abs() < 1e-9), "target {target}: {:?}", s.iter().map(|x| x.p1()).collect::<Vec<_>>());
        assert!(s.iter().all(|x| x.p2().is_finite() && x.p2() <= 1.0));
    }
    // Target 10: far above the OD: the dilution never starts.
    let tap = Tap::default();
    let r = base("cy11-target-10", &tap).set("cycle.od_target", 10.0).run_for(mins(8.0)).run_in_proc();
    r.assert_ok();
    assert!(tap.samples().iter().all(|x| x.p1() == 0.0));
}

#[test]
fn cy11_set_point_jumps_up_and_down_in_a_running_experiment() {
    let tap = Tap::default();
    let r = base("cy11-target-jumps", &tap)
        .at(secs(300.0), set("cycle.od_target", 3.0))
        .at(secs(600.0), set("cycle.od_target", 0.5))
        .bound("hw.pump1.rate", 0.0, 0.02)
        .run_for(mins(15.0))
        .run_in_proc();
    r.assert_ok();
    let s = tap.samples();
    let sel = |a: f64, b: f64| s.iter().filter(|x| x.t > a && x.t < b).collect::<Vec<_>>();
    assert!(sel(250.0, 300.0).iter().all(|x| x.p1() > 0.0), "pumping towards 0.5 before the jump");
    let up = sel(310.0, 600.0);
    assert!(up.len() >= 4 && up.iter().all(|x| x.p1() == 0.0), "target 3.0: pump 1 off: {:?}", up.iter().map(|x| x.p1()).collect::<Vec<_>>());
    assert!(up.iter().all(|x| x.f("od_target") == 3.0));
    let down = sel(610.0, 900.0);
    assert!(down.iter().all(|x| x.f("od_target") == 0.5));
    assert!(down.iter().all(|x| x.p1() > 0.01), "target back at 0.5 with the OD above it: pump 1 saturates: {:?}", down.iter().map(|x| x.p1()).collect::<Vec<_>>());
    assert!(down.last().unwrap().od() < up.last().unwrap().od(), "the OD comes down again");
}

#[test]
fn cy11_od_jump_above_the_target_is_pumped_down_without_oscillation() {
    // The culture is at the target 0.5; at t = 600 the (true) OD jumps to 0.75: one spike-guard cycle, then
    // pump 1 saturates at 0.02 until the OD is back; it settles at the target without undershooting.
    let tap = Tap::default();
    let r = base("cy11-od-jump", &tap).od(0.5).at(secs(600.0), sim_od(0.75)).bound("hw.pump1.rate", 0.0, 0.02).run_for(mins(40.0)).run_in_proc();
    r.assert_ok();
    let s = tap.samples();
    let after: Vec<&Samp> = s.iter().filter(|x| x.t > 600.0).collect();
    assert_eq!(after[0].p1(), 0.0, "the OD jump itself is a spike for the guard (> 0.04 per cycle)");
    let mut it = after.iter().skip(1).take_while(|x| x.od() > 0.56);
    assert!(it.all(|x| (x.p1() - 0.02).abs() < 1e-9), "saturated while far above the target");
    assert!(after.iter().all(|x| x.od() > 0.43), "no undershoot: min {}", after.iter().map(|x| x.od()).fold(f64::MAX, f64::min));
    assert!(after.last().unwrap().od() < 0.56, "settled near the target: {}", after.last().unwrap().od());
    // No growing oscillation: the swing in the last 10 min is smaller than the one after the jump.
    let tail: Vec<f64> = s.iter().filter(|x| x.t > 40.0 * 60.0 - 600.0).map(|x| x.od()).collect();
    let (lo, hi) = tail.iter().fold((f64::MAX, f64::MIN), |(l, h), o| (l.min(*o), h.max(*o)));
    assert!(hi - lo < 0.08, "last 10 min swing {:.3}", hi - lo);
}

// ---------------------------------------------------------------------------
// CY12: start-up, flush and "nothing pumped recently" rules
// ---------------------------------------------------------------------------

/// The expected pump-2 rate of cycle `n` when pump 1 has never pumped (OD below the target).
fn p2_without_pumping(n: i64) -> f64 {
    if n > 15 {
        0.0
    } else if n % 5 == 1 {
        0.25
    } else {
        0.07
    }
}

#[test]
fn cy12_first_cycles_flush_and_pastpumping_without_pumping() {
    for restart in [false, true] {
        let tap = Tap::default();
        let mut sc = base(&format!("cy12-no-pumping-restart-{restart}"), &tap).od(0.3);
        if restart {
            sc = sc.at(secs(600.0), restart_reactor(Restart::Crash));
        }
        let r = sc.run_for(mins(19.0)).run_in_proc();
        r.assert_ok();
        let s = tap.samples();
        assert!(s.len() >= 17, "{} cycles", s.len());
        for x in &s {
            let n = tap.n_of(x);
            assert_eq!(x.p1(), 0.0, "cycle {n}");
            assert!((x.p2() - p2_without_pumping(n)).abs() < 1e-9, "cycle {n}: pump 2 {} (restart: {restart})", x.p2());
        }
    }
}

#[test]
fn cy12_first_three_cycles_do_not_pump_and_the_flush_survives_pumping() {
    let tap = Tap::default();
    let r = base("cy12-pumping", &tap).run_for(mins(19.0)).run_in_proc();
    r.assert_ok();
    let s = tap.samples();
    assert_eq!((s[0].p1(), s[1].p1()), (0.0, 0.0), "cycles 1 and 2: no pumping");
    assert!((s[2].p1() - 0.02).abs() < 1e-9, "cycle 3 regulates: {}", s[2].p1());
    assert_eq!((s[0].p2(), s[5].p2(), s[10].p2(), s[15].p2()), (0.25, 0.25, 0.25, 0.25), "cycles 1, 6, 11, 16 flush; 16 too: pump 1 pumped lately");
    assert!((s[3].p2() - 0.15).abs() < 1e-9);
}

// ---------------------------------------------------------------------------
// CY13: mode switches
// ---------------------------------------------------------------------------

#[test]
fn cy13_mode_switches_take_effect_at_the_next_regulation_step() {
    let tap = Tap::default();
    let r = base("cy13-mode-switches", &tap)
        .set("cycle.chemostat_p1", 0.01)
        .at(secs(250.0), set("cycle.mode", "chemostat"))
        .at(secs(450.0), set("cycle.mode", "off"))
        .at(secs(650.0), set("cycle.mode", "turbidostat"))
        .at(secs(850.0), set("cycle.mode", "chemostat"))
        .at(secs(1000.0), set("cycle.mode", "off"))
        .run_for(mins(19.0))
        .run_in_proc();
    r.assert_ok();
    let s = tap.samples();
    let rng = |a: f64, b: f64| s.iter().filter(|x| x.t > a && x.t < b).collect::<Vec<_>>();
    assert!(rng(150.0, 250.0).iter().all(|x| (x.p1() - 0.02).abs() < 1e-9), "turbidostat");
    let chemo = rng(260.0, 450.0);
    assert!(chemo.len() >= 3 && chemo.iter().all(|x| x.p1() == 0.01 && (x.p2() - (0.04 + 0.07)).abs() < 1e-9 || x.p2() == 0.25), "chemostat: pump 1 at the set rate: {:?}", chemo.iter().map(|x| (x.p1(), x.p2())).collect::<Vec<_>>());
    let off = rng(460.0, 650.0);
    assert!(off.len() >= 3 && off.iter().all(|x| x.p1() == 0.0 && x.p2() == 0.0), "off: no regulation, pumps 0 (also the flush): {:?}", off.iter().map(|x| (x.p1(), x.p2())).collect::<Vec<_>>());
    let tb = rng(660.0, 850.0);
    assert!(tb.len() >= 3 && tb.iter().all(|x| x.p1() >= 0.0 && x.p1() <= 0.02), "turbidostat again");
    let chemo2 = rng(860.0, 1000.0);
    assert!(chemo2.iter().all(|x| x.p1() == 0.01));
    assert!(rng(1010.0, 1200.0).iter().all(|x| x.p1() == 0.0 && x.p2() == 0.0));
    // The cycle goes on throughout: measurements, OD, stirring.
    assert!(s.iter().all(|x| x.od() > 0.0));
    tap.assert_stirrer_returns("mode switches", 40.0, None);
}

#[test]
fn cy13_switching_off_during_the_pump_out_lets_the_run_finish() {
    let tm = timing(4, |tap| phase_base("dry", tap));
    let tap = Tap::default();
    let r = phase_base("cy13-off-during-pump-out", &tap).at(secs(tm.p2_on + 3.0), set("cycle.mode", "off")).run_for(secs(tm.p2_on + 150.0)).run_in_proc();
    r.assert_ok();
    let run = tap.runs(1).into_iter().find(|r| r.start >= tm.p2_on - 0.3).expect("the pump-out run");
    let planned = 0.15 * 63.0;
    assert!((run.end - run.start - planned).abs() <= 1.5, "pump 2 ran {:.2} s of the planned {planned:.2} s", run.end - run.start);
    let after: Vec<Samp> = tap.samples().into_iter().filter(|x| x.t > tm.p2_on + 5.0).collect();
    assert!(after.len() >= 2 && after.iter().all(|x| x.p1() == 0.0 && x.p2() == 0.0), "{after:?}");
}

#[test]
fn cy13_an_invalid_mode_is_rejected_by_the_store() {
    let tap = Tap::default();
    let r = base("cy13-invalid-mode", &tap).at(secs(30.0), set("cycle.mode", "batch")).run_for(mins(2.0)).run_in_proc();
    assert_eq!(r.result, Outcome::Error, "{}", r.to_markdown());
    let e = r.error.clone().unwrap_or_default();
    assert!(e.contains("cycle.mode") && e.contains("turbidostat"), "the error names the choices: {e}");
}

// ---------------------------------------------------------------------------
// CY14: chemostat edges, volume, directions
// ---------------------------------------------------------------------------

#[test]
fn cy14_chemostat_rates_are_not_clamped_for_pump_1() {
    for p1 in [0.0, 0.02, 1.0] {
        let tap = Tap::default();
        let mut sc = base(&format!("cy14-chemostat-p1-{p1}"), &tap).set("cycle.mode", "chemostat").set("cycle.chemostat_p1", p1);
        if p1 > 0.5 {
            // Pump 2 runs 63 s: a cycle takes more than the period (CY5): V13 expects 60 s.
            // Pump 1 at 1.0 runs continuously (for ever: the slow-PWM adapter renews it, 474 s in a row at
            // 0.25 s resolution): V3's "longest run" (HAL max_pump_run 300 s + 1 s) cannot tell that
            // from an overlong run. Finding for the V3 owner / the HAL.
            sc = sc.waive(Inv::V13).waive(Inv::V3);
        }
        let r = sc.run_for(mins(9.0)).run_in_proc();
        r.assert_ok();
        let s = tap.samples();
        for x in s.iter().skip(1) {
            let n = tap.n_of(x);
            assert_eq!(x.p1(), p1, "cycle {n}");
            let want = if n % 5 == 1 { 0.25 } else { (4.0 * p1 + 0.07).min(1.0) };
            assert!((x.p2() - want).abs() < 1e-9, "p1 {p1}, cycle {n}: pump 2 {} (want {want})", x.p2());
        }
        // The vessel never overflows beyond its volume, whatever is pumped.
        assert!(tap.snaps().iter().all(|x| x.volume <= 20.0 + 1e-6));
        if p1 == 1.0 {
            let on = tap.snaps().iter().filter(|x| x.t > 30.0 && x.pumps[0] == PumpDrive::Forward).count();
            let total = tap.snaps().iter().filter(|x| x.t > 30.0).count();
            assert!(on as f64 > 0.95 * total as f64, "pump 1 runs continuously at 1.0: {on} of {total}");
        }
    }
}

#[test]
#[ignore = "known todo, docs/todos.md `Review chemostat mode`: the adapter repeats pump 1's slow PWM on its own 63 s grid when the rate is unchanged, legacy restarts it every cycle (app.py:2051): 60/63 of the inflow, pulses drift into the measurement"]
fn cy14_chemostat_pump_1_pulses_once_per_cycle_right_after_the_regulation_step() {
    let tap = Tap::default();
    let r = base("cy14-chemostat-p1-restart-grid", &tap).set("cycle.mode", "chemostat").set("cycle.chemostat_p1", 0.02).run_for(mins(30.0)).run_in_proc();
    r.assert_ok();
    let s = tap.samples();
    let runs = tap.runs(0);
    // Legacy: one pulse per cycle, starting within a second or two of the sample.
    for x in s.iter().skip(1) {
        assert!(runs.iter().any(|p| p.start >= x.t - 0.5 && p.start <= x.t + 3.0), "no pump 1 pulse right after the cycle measured at {:.1}", x.t);
    }
}

#[test]
fn cy14_directions_and_volumes() {
    // Both pumps reversed: negative rates, reverse drive, the vessel still never above its volume.
    let tap = Tap::default();
    let r = base("cy14-reverse-pumps", &tap)
        .set("cycle.mode", "chemostat")
        .set("cycle.chemostat_p1", 0.02)
        .set("cycle.pump1_direction", -1.0)
        .set("cycle.pump2_direction", -1.0)
        .at(secs(0.0), always(cond("volume <= vessel", |cx| cx.reactor_obs(cx.reactor).and_then(|o| o.truth.as_ref()).is_some_and(|t| t.volume_ml <= 20.0 + 1e-6))))
        .at(secs(100.0), expect_within(mins(3.0), pump_reversed(PumpId::P2)))
        .at(secs(100.0), expect_within(mins(5.0), pump_reversed(PumpId::P1)))
        .bound("hw.pump1.rate", -0.02, 0.0)
        .run_for(mins(8.0))
        .run_in_proc();
    r.assert_ok();
    let s = tap.samples();
    assert!(s.iter().skip(1).all(|x| x.p1() == -0.02 && x.p2() < 0.0), "signed rates: {:?}", s.iter().map(|x| (x.p1(), x.p2())).collect::<Vec<_>>());
    // Culture volume 1 ml (p1 = growth / 240: tiny) and 50 ml (clamped) in the turbidostat formula.
    let mut p1_at = Vec::new();
    for v in [1.0, 50.0] {
        let tap = Tap::default();
        let r = base(&format!("cy14-volume-{v}"), &tap).set("cycle.volume_ml", v).run_for(mins(6.0)).run_in_proc();
        r.assert_ok();
        let x = tap.samples()[2].clone(); // cycle 3: the first regulated one (integrator 1 has one step)
        assert!(x.p1().is_finite() && (0.0..=0.02 + 1e-9).contains(&x.p1()));
        p1_at.push(x.p1());
    }
    assert!(p1_at[0] < p1_at[1], "a small culture needs a smaller pump rate for the same dilution: {p1_at:?}");
}

// ---------------------------------------------------------------------------
// CY15: zigzag
// ---------------------------------------------------------------------------

/// The cycle numbers (`cycle.cycles`) with the growth-rate value of each sample.
fn growth_by_cycle(tap: &Tap) -> Vec<(i64, f64, f64)> {
    tap.samples().iter().map(|x| (tap.n_of(x), tap.snap_at(x.t + 0.01).f("cycle.growth_rate"), x.f("growth_rate"))).collect()
}

#[test]
fn cy15_zigzag_toggled_in_a_running_experiment() {
    let tap = Tap::default();
    let r = base("cy15-zigzag-toggled", &tap)
        .od(0.47)
        .at(secs(600.0), set("cycle.zigzag", true))
        .at(secs(1300.0), set("cycle.zigzag", false))
        .at(secs(1700.0), set("cycle.zigzag", true))
        .bound("hw.pump1.rate", 0.0, 0.02)
        .run_for(mins(34.0))
        .run_in_proc();
    r.assert_ok();
    let s = tap.samples();
    // The exported set-point never shows the swapped zigzag target (5.0 / centre - 1.5 zig).
    assert!(s.iter().all(|x| x.f("od_target") == 0.5), "od_target leaked");
    let g = growth_by_cycle(&tap);
    // Switching zigzag on (cycle 11 at t = 600) starts a growth phase: the estimate waits 5 cycles after
    // the switch point and cycle > 6.
    assert!(g.iter().filter(|(n, _, _)| *n <= 15).all(|(_, v, _)| *v == 2.0), "{g:?}");
    // The recorded growth rate is 0 while zigzag is off (legacy: value x Zigzag.ON), the export keeps its value.
    for (x, (n, v, rec)) in s.iter().zip(&g) {
        let on = (x.t > 610.0 && x.t < 1300.0) || x.t > 1710.0;
        let off = x.t < 600.0 || (x.t > 1310.0 && x.t < 1700.0);
        if on {
            assert_eq!(rec, v, "cycle {n}");
        }
        if off {
            assert_eq!(*rec, 0.0, "cycle {n}: growth rate recorded while zigzag is off");
        }
    }
    // Turbidostat regulation resumes when it is switched off in the middle of a phase.
    assert!(s.iter().filter(|x| x.t > 1310.0 && x.t < 1700.0).all(|x| x.p1() <= 0.02 && x.p1() >= 0.0));
}

#[test]
fn cy15_zigzag_width_zero_and_large() {
    // Width 0: the band collapses to the centre: bang-bang around it, no error, finite.
    let tap = Tap::default();
    let r = base("cy15-zigzag-width-0", &tap).od(0.47).set("cycle.zigzag", true).set("cycle.zigzag_width", 0.0).bound("hw.pump1.rate", 0.0, 0.02).run_for(mins(30.0)).run_in_proc();
    r.assert_ok();
    let s = tap.samples();
    assert!(s.iter().all(|x| x.od().is_finite() && x.f("growth_rate").is_finite() && x.f("od_target") == 0.5));
    assert!(s.iter().any(|x| x.p1() == 0.0) && s.iter().any(|x| x.p1() > 0.0), "both phases occur");
    // Width 1.0: OD never goes below centre - 1 or above centre + 1 (centre 0.5): it stays in the growth phase
    // for ever: pump 1 never pumps, the OD just grows.
    let tap = Tap::default();
    let r = base("cy15-zigzag-width-1", &tap).od(0.5).set("cycle.zigzag", true).set("cycle.zigzag_width", 1.0).run_for(mins(12.0)).run_in_proc();
    r.assert_ok();
    let s = tap.samples();
    assert!(s.iter().all(|x| x.p1() == 0.0), "no dilution: the target stays at 5.0");
    assert!(s.last().unwrap().od() > 0.58, "the OD grows past the usual band: {}", s.last().unwrap().od());
}

#[test]
fn cy15_centre_changed_in_the_middle_of_a_phase() {
    let tap = Tap::default();
    let r = base("cy15-centre-changed", &tap)
        .od(0.47)
        .set("cycle.zigzag", true)
        .at(secs(400.0), set("cycle.od_target", 0.7))
        .at(secs(1200.0), set("cycle.od_target", 0.5))
        .bound("hw.pump1.rate", 0.0, 0.02)
        .run_for(mins(32.0))
        .run_in_proc();
    r.assert_ok();
    let s = tap.samples();
    assert!(s.iter().all(|x| x.f("od_target") == 0.5 || x.f("od_target") == 0.7), "{:?}", s.iter().map(|x| x.f("od_target")).collect::<Vec<_>>());
    // With the centre at 0.7 the upper threshold is 0.74: the culture grows past the old one (0.54).
    let hi = s.iter().filter(|x| x.t > 410.0 && x.t < 1200.0).map(|x| x.od()).fold(0.0, f64::max);
    assert!(hi > 0.6, "{hi}");
    // Back at 0.5 the OD is above the band: dilution.
    assert!(s.iter().filter(|x| x.t > 1250.0).any(|x| x.p1() > 0.0));
}

#[test]
fn cy15_restart_in_the_dilution_phase_keeps_diluting() {
    // The culture starts above the upper band: dilution from the first cycles. A restart in the middle of
    // it must not forget the phase (`persist.zz_target`): pump 1 goes on pumping at once.
    for how in [Restart::Crash, Restart::Clean] {
        let tap = Tap::default();
        let mut sc = base(&format!("cy15-restart-{how:?}-in-dilution"), &tap).od(0.7).set("cycle.zigzag", true);
        if how == Restart::Clean {
            sc = sc.waive(Inv::V9); // testkit: see CY3
        }
        let r = sc.at(secs(400.0), restart_reactor(how)).bound("hw.pump1.rate", 0.0, 0.02).run_for(mins(14.0)).run_in_proc();
        r.assert_ok();
        let s = tap.samples();
        let after: Vec<&Samp> = s.iter().filter(|x| x.t > 405.0).take(4).collect();
        assert!(after.len() == 4 && after.iter().all(|x| (x.p1() - 0.02).abs() < 1e-9), "{how:?}: {:?}", after.iter().map(|x| (x.t, x.od(), x.p1())).collect::<Vec<_>>());
    }
}

#[test]
fn cy15_od_at_or_below_zero_during_zigzag() {
    // A dead laser (OD 0) while zigzag runs: ln() is never taken of 0 (legacy e36bc48), the estimate stays finite.
    let tap = Tap::default();
    let r = base("cy15-od-zero", &tap)
        .od(0.47)
        .set("cycle.zigzag", true)
        .at(secs(500.0), inject(Fault::Spectrum(SpectrumFault::Stuck(0)), None::<For>))
        .waive(Inv::V10)
        .run_for(mins(16.0))
        .run_in_proc();
    r.assert_ok();
    let s = tap.samples();
    let late: Vec<&Samp> = s.iter().filter(|x| x.t > 520.0).collect();
    assert!(late.len() >= 5 && late.iter().all(|x| x.od() == 0.0));
    assert!(s.iter().all(|x| x.f("growth_rate").is_finite()));
    let g: Vec<f64> = late.iter().map(|x| x.f("growth_rate")).collect();
    assert!(g.windows(2).all(|w| w[0] == w[1]), "no update with OD 0: {g:?}");
}

// ---------------------------------------------------------------------------
// CY16: the growth-rate estimate
// ---------------------------------------------------------------------------

#[test]
fn cy16_blank_vial_gives_a_finite_estimate() {
    // True OD 0: the readings are noise around 0 (positive and negative); only positive pairs update the
    // estimate. Whatever it does, it stays finite and the script does not fail.
    let tap = Tap::default();
    let r = base("cy16-blank", &tap).od(0.0).set("cycle.zigzag", true).run_for(mins(25.0)).run_in_proc();
    r.assert_ok();
    let s = tap.samples();
    assert!(s.len() >= 20 && s.iter().all(|x| x.f("growth_rate").is_finite() && x.od().is_finite()));
    assert!(s.iter().all(|x| x.p1() == 0.0), "OD around 0: no dilution");
}

#[test]
fn cy16_washout_pulls_the_estimate_down_and_keeps_it_finite() {
    // Chemostat with pump 1 at 0.02 dilutes faster than the culture grows; zigzag stays in its growth phase
    // (the OD is below the band), so the estimator sees a shrinking OD: its value falls from 2.0.
    let tap = Tap::default();
    let r = base("cy16-washout", &tap)
        .od(0.2)
        .set("cycle.zigzag", true)
        .set("cycle.mode", "chemostat")
        .set("cycle.chemostat_p1", 0.02)
        .run_for(mins(32.0))
        .run_in_proc();
    r.assert_ok();
    let g: Vec<f64> = tap.samples().iter().map(|x| x.f("growth_rate")).collect();
    assert!(g.iter().all(|v| v.is_finite()));
    assert!(g[0] == 2.0 && *g.last().unwrap() < 0.6, "falls from 2.0 towards the (negative) net rate: {g:?}");
    let ods: Vec<f64> = tap.samples().iter().map(|x| x.od()).collect();
    assert!(ods.last().unwrap() < &(ods[0] * 0.8), "the culture is washing out: {ods:?}");
}

#[test]
fn cy16_no_update_in_the_first_cycle_after_a_long_gap() {
    // Deactivated for > 3 periods: the first cycle after the re-activation has no usable time step: the
    // estimate is skipped (and pump 1 is 0); the next one updates again.
    let tap = Tap::default();
    // (OD 0.40: a long growth phase, still in it after the gap.)
    let r = base("cy16-gap", &tap).od(0.40).set("cycle.zigzag", true).at(secs(440.0), deactivate("cycle")).at(secs(700.0), activate("cycle")).run_for(mins(17.0)).run_in_proc();
    r.assert_ok();
    let g = growth_by_cycle(&tap);
    let s = tap.samples();
    let first = s.iter().position(|x| x.t > 700.0).unwrap();
    assert_eq!(g[first].1, g[first - 1].1, "estimate unchanged in the first cycle after the gap: {g:?}");
    assert!(g[first + 1].1 != g[first].1, "and updated in the next one: {g:?}");
}

// ---------------------------------------------------------------------------
// CY17: fluorescence measurements
// ---------------------------------------------------------------------------

fn fp_base(name: &str, tap: &Tap) -> Scenario {
    base(name, tap).od(0.5)
}

fn led_off_between_cycles(tap: &Tap, led: chibio_api::ids::Led, what: &str) {
    for s in tap.samples() {
        for x in tap.snaps().iter().filter(|x| x.t > s.t + 2.0 && x.t < s.t + 20.0) {
            assert!(x.level(Output::Led(led)) < 1e-9, "{what}: LED {led:?} on at t={:.1} after the measurement at {:.1}", x.t, s.t);
        }
    }
}

#[test]
fn cy17_one_fp_enabled_measures_exports_and_restores_its_led() {
    let tap = Tap::default();
    let r = fp_base("cy17-fp1", &tap).set("cycle.fp1_enabled", true).run_for(mins(5.0)).run_in_proc();
    r.assert_ok();
    let s = tap.samples();
    assert!(s.len() >= 4);
    for x in &s {
        let (b, e1, e2) = (x.f("fp1_base"), x.f("fp1_emit1"), x.f("fp1_emit2"));
        assert!(b > 0.0 && b.is_finite() && e1 >= 0.0 && e1.is_finite() && e2 >= 0.0 && e2.is_finite(), "{b} {e1} {e2}");
        // Disabled FPs: records and exports are 0.
        for k in ["fp2_base", "fp2_emit1", "fp2_emit2", "fp3_base", "fp3_emit1", "fp3_emit2"] {
            assert_eq!(x.f(k), 0.0, "{k}");
        }
    }
    let last = tap.snaps().last().unwrap().clone();
    assert_eq!(last.f("cycle.fp1_base"), s.last().unwrap().f("fp1_base"));
    assert_eq!(last.f("cycle.fp2_base"), 0.0);
    led_off_between_cycles(&tap, chibio_api::ids::Led::B, "FP1");
    // The OD measurement is not disturbed by the extra shots: still the culture's OD.
    assert!(s.iter().all(|x| (x.od() - 0.5).abs() < 0.15), "{:?}", s.iter().map(|x| x.od()).collect::<Vec<_>>());
}

#[test]
fn cy17_three_fps_and_toggling_mid_run() {
    let tap = Tap::default();
    let r = fp_base("cy17-three-fps", &tap)
        .set("cycle.fp1_enabled", true)
        .set("cycle.fp2_enabled", true)
        .set("cycle.fp3_enabled", true)
        .at(secs(250.0), set("cycle.fp2_enabled", false))
        .at(secs(430.0), set("cycle.fp2_enabled", true))
        .run_for(mins(10.0))
        .run_in_proc();
    r.assert_ok();
    let s = tap.samples();
    let mut last_fp2 = 0.0;
    for x in &s {
        assert!(x.f("fp1_base") > 0.0 && x.f("fp3_base") > 0.0, "t={:.0}", x.t);
        if x.t < 250.0 || x.t > 440.0 {
            assert!(x.f("fp2_base") > 0.0, "t={:.0}: FP2 enabled", x.t);
            last_fp2 = x.f("fp2_base");
        } else if x.t > 260.0 && x.t < 430.0 {
            // Disabled: the record is 0, the export keeps its last value (no measurement).
            assert_eq!(x.f("fp2_base"), 0.0, "t={:.0}", x.t);
            assert_eq!(tap.snap_at(x.t + 0.01).f("cycle.fp2_base"), last_fp2, "t={:.0}: export unchanged", x.t);
        }
    }
    for led in [chibio_api::ids::Led::B, chibio_api::ids::Led::D, chibio_api::ids::Led::E] {
        led_off_between_cycles(&tap, led, "three FPs");
    }
}

#[test]
fn cy17_emit2_off_gain_and_odd_readings() {
    // "OFF" emit band: no second emission, no error. Gain 0 and 10, a dead (0) and a saturated spectrometer:
    // finite values, no division error (a base of 0 gives raw emission counts), the cycle goes on.
    for (name, gain, fault) in [
        ("gain-0", 0, None),
        ("gain-10", 10, None),
        ("dead", 10, Some(SpectrumFault::Stuck(0))),
        ("saturated", 10, Some(SpectrumFault::Saturated)),
    ] {
        let tap = Tap::default();
        let mut sc = fp_base(&format!("cy17-{name}"), &tap)
            .set("cycle.fp1_enabled", true)
            .set("cycle.fp1_emit2_band", "OFF")
            .set("cycle.fp1_gain", gain as i64)
            .waive(Inv::V10);
        if let Some(f) = fault {
            sc = sc.at(secs(100.0), inject(Fault::Spectrum(f), None::<For>)).waive(Inv::V8);
        }
        let r = sc.run_for(mins(6.0)).run_in_proc();
        r.assert_ok();
        let s = tap.samples();
        assert!(s.len() >= 5, "{name}: the cycle goes on");
        for x in &s {
            for k in ["fp1_base", "fp1_emit1", "fp1_emit2"] {
                assert!(x.f(k).is_finite(), "{name}: {k}");
            }
            assert_eq!(x.f("fp1_emit2"), 0.0, "{name}: emit2 band OFF");
        }
        if name == "dead" {
            let late = s.iter().filter(|x| x.t > 130.0).collect::<Vec<_>>();
            assert!(late.iter().all(|x| x.f("fp1_base") == 0.0 && x.f("fp1_emit1") == 0.0), "base 0: raw (zero) emission, no division");
        }
    }
}
