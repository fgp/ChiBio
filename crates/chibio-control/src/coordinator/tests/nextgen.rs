//! The simplified scripts in `nextgen/`, coordinated by conditions,
//! against the simulator.

use super::*;
use chibio_api::ids::{Output, PumpId};
use chibio_api::backend::PumpDrive;

const SCRIPTS: [(&str, &str); 5] = [
    ("thermostat", include_str!("nextgen/thermostat.rhai")),
    ("stirring", include_str!("nextgen/stirring.rhai")),
    ("density", include_str!("nextgen/density.rhai")),
    ("turbidostat", include_str!("nextgen/turbidostat.rhai")),
    ("fluorescence", include_str!("nextgen/fluorescence.rhai")),
];

struct Run {
    rig: Rig,
    c: Arc<Coordinator>,
}

impl Run {
    /// The five scripts, on a warm culture of OD `od`, pump 1 being believed
    /// to deliver `flow` ml/s.
    fn new(od: f64, flow: f64) -> Run {
        let rig = Rig::with_poll(Duration::from_secs(10));
        rig.sim.set_temp(Slot::M0, 34.0);
        rig.sim.set_od(Slot::M0, od);
        let c = rig.coordinator();
        c.join(inline(&SCRIPTS)).unwrap();
        c.store().write("turbidostat.flow", Value::Float(flow), crate::store::Writer::Api).unwrap();
        rig.start(&c, &SCRIPTS);
        Run { rig, c }
    }

    fn od(&self) -> f64 {
        self.rig.sim.snapshot(Slot::M0).unwrap().od
    }

    fn var(&self, name: &str) -> f64 {
        self.c.store().get(name).unwrap().as_f64().unwrap()
    }

    /// The true OD, every 7 s for so many minutes.
    fn ods(&self, minutes: f64) -> Vec<f64> {
        (0..(minutes * 60.0 / 7.0) as usize)
            .map(|_| {
                self.rig.run_for(7.0);
                self.od()
            })
            .collect()
    }

    /// Ends the run; no script may have failed or logged a warning.
    fn finish(self) {
        self.rig.stop(&self.c);
        let recs = all_records(&self.c);
        for e in ["script_error", "script_log"] {
            let found: Vec<_> = events(&recs, e).into_iter().map(|r| (r.t_exp, event_data(r))).collect();
            assert!(found.is_empty(), "{e}: {found:?}");
        }
    }
}

fn stats(v: &[f64]) -> (f64, f64, f64) {
    let mean = v.iter().sum::<f64>() / v.len() as f64;
    let (lo, hi) = v.iter().fold((f64::MAX, f64::MIN), |(l, h), x| (l.min(*x), h.max(*x)));
    (mean, lo, hi)
}

/// The culture grows to the target and stays there; after a disturbance in
/// either direction it returns.
#[test]
fn nextgen_turbidostat_holds_the_target() {
    let r = Run::new(0.3, 0.5); // (pump 1's flow in the simulator)
    let mut minutes = 0;
    while r.od() < 0.5 {
        r.rig.run_for(60.0);
        minutes += 1;
        assert!(minutes < 120, "no growth: {}", r.od());
    }
    r.rig.run_for(1800.0);
    let (mean, lo, hi) = stats(&r.ods(360.0));
    eprintln!("target 0.5 after {minutes} min; then 6 h: mean {mean:.4}, {lo:.4} .. {hi:.4}; {:.1} C, {:.2} ml",
        r.rig.sim.snapshot(Slot::M0).unwrap().temp_c, r.rig.sim.snapshot(Slot::M0).unwrap().volume_ml);
    assert!((mean - 0.5).abs() < 0.015, "mean {mean}");
    assert!(lo > 0.48 && hi < 0.53, "{lo} .. {hi}");
    assert!((r.var("density.value") - r.od()).abs() < 0.03, "{} vs {}", r.var("density.value"), r.od());
    assert!(r.var("fluorescence.emission") > 0.0);

    for od in [0.7, 0.4] {
        r.rig.sim.set_od(Slot::M0, od);
        let mut minutes = 0;
        while (r.od() - 0.5).abs() > 0.02 {
            r.rig.run_for(60.0);
            minutes += 1;
            assert!(minutes < 120, "does not return from {od}: {}", r.od());
        }
        eprintln!("from {od} back at the target in {minutes} min");
        r.rig.run_for(600.0);
        let (mean, _, _) = stats(&r.ods(30.0));
        assert!((mean - 0.5).abs() < 0.015, "after {od}: {mean}");
    }

    // Another target.
    r.c.store().write("turbidostat.target", Value::Float(0.8), crate::store::Writer::Api).unwrap();
    r.rig.run_for(7200.0);
    let (mean, _, _) = stats(&r.ods(60.0));
    assert!((mean - 0.8).abs() < 0.025, "target 0.8: {mean}");
    r.finish();
}

/// With the legacy assumption of 4 ml/s for pump 1 (the simulator's gives
/// 0.5) the doses are too small: it regulates, but above the target.
#[test]
fn nextgen_turbidostat_with_a_wrong_flow_settles_above_the_target() {
    let r = Run::new(0.5, 4.0);
    r.rig.run_for(3.0 * 3600.0);
    let (mean, lo, hi) = stats(&r.ods(120.0));
    eprintln!("flow 4 assumed: mean {mean:.4}, {lo:.4} .. {hi:.4}");
    assert!((0.54..0.64).contains(&mean) && hi - lo < 0.04, "{mean}, {lo} .. {hi}");
    r.finish();
}

/// The order of things in a pause: settle, measure, drain, stir and feed.
#[test]
fn nextgen_stirring_pauses_for_measuring_and_draining() {
    let r = Run::new(0.6, 0.5); // every pause drains and feeds
    let sim = &r.rig.sim;
    let mut pauses: Vec<(f64, f64)> = Vec::new(); // (drained, pause) in s
    let (mut pause, mut drained, mut fed) = (0.0, 0.0, 0.0);
    r.rig.run_for(50.0);
    const DT: f64 = 0.1;
    for _ in 0..(300.0 / DT) as usize {
        r.rig.run_for(DT);
        let stirred = sim.output_level(Slot::M0, Output::Stir).unwrap() > 0.0;
        let drain = sim.pump_drive(Slot::M0, PumpId::P2).unwrap() == PumpDrive::Forward;
        let feed = sim.pump_drive(Slot::M0, PumpId::P1).unwrap() == PumpDrive::Forward;
        let laser = sim.output_level(Slot::M0, Output::Laser650).unwrap() > 0.0;
        assert!(!(drain && stirred), "drained while stirring");
        assert!(!(laser && (stirred || drain || feed)), "measured while stirring or pumping");
        assert!(!(drain && feed), "both pumps at once");
        assert!(!feed || drained > 0.0 || stirred, "fed before draining");
        if feed { fed += DT; }
        if !stirred {
            pause += DT;
            if drain { drained += DT; }
        } else if pause > 0.0 {
            pauses.push((drained, pause));
            (pause, drained) = (0.0, 0.0);
        }
    }
    eprintln!("pauses (drained, length): {pauses:.1?}; fed {fed:.1} s");
    assert_eq!(pauses.len(), 5);
    for (drained, pause) in &pauses {
        assert!((8.0..10.0).contains(drained), "drained for {drained} s");
        // 5 s to settle, the measurements, the drain, and little else.
        assert!((drained + 5.5..drained + 15.0).contains(pause), "a pause of {pause} s");
    }
    assert!(fed > 4.0, "fed {fed} s");
    r.finish();
}

/// No OD, no medium: without `density` the pumps stay off and the stirrer
/// carries on.
#[test]
fn nextgen_no_medium_without_a_reading() {
    let r = Run::new(0.6, 0.5);
    let on = |p| r.rig.sim.pump_on_total_s(Slot::M0, p).unwrap();
    r.rig.run_for(300.0);
    assert!(on(PumpId::P1) > 2.0);
    r.c.deactivate_script("density").unwrap();
    r.rig.run_for(90.0);
    let before = (on(PumpId::P1), on(PumpId::P2));
    let mut stirred = 0;
    for _ in 0..600 {
        r.rig.run_for(1.0);
        stirred += (r.rig.sim.output_level(Slot::M0, Output::Stir).unwrap() > 0.0) as u32;
    }
    assert_eq!(before, (on(PumpId::P1), on(PumpId::P2)));
    assert!(stirred > 420, "stirred for {stirred} of 600 s");
    r.finish();
}
