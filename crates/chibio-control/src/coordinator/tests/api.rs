//! `ReactorControl`: manual control, measurements, and that API calls never
//! wait for a script.

use crate::adapters::testutil::sess;
use std::sync::mpsc;

use super::*;
use chibio_api::control::{ControlError, HistoryQuery, MeasureRequest, MeasureResult};
use chibio_api::vars::{Owner, VarName};

const HEAT: &str = r#"
own(["heater"]);
on(every(30.0), "c");
fn c(ev) { hw.heater.duty = 0.1; }
"#;

const STIRRER: &str = r#"
own(["stir"]);
on(every(60.0), "c");
fn c(ev) { hw.stir.level = 0.5; }
"#;

const SLEEPER: &str = r#"
export("knob", #{ default: 1.0, min: 0.0, max: 10.0, writable: true, record: true });
on(every(120.0), "s");
fn s(ev) { sleeper.knob; test_block(100.0); }
"#;

const MEASURER: &str = r#"
export("od", #{ default: 0.0, record: true });
on(every(120.0), "m");
fn m(ev) { measurer.od = measure_od_raw(16); }
"#;

fn name(s: &str) -> VarName {
    VarName::new(s).unwrap()
}

#[test]
fn manual_control_and_conflicts() {
    let rig = Rig::new();
    let c = rig.coordinator();
    // Before any run: manual control is always possible.
    assert_eq!(
        c.manual_set(&sess(), &name("hw.stir.level"), Value::Float(0.5))
            .unwrap(),
        Value::Float(0.5)
    );
    assert_eq!(c.store().owner_of("stir"), Some(Owner::Manual(sess())));
    rig.run_for(5.0);
    assert!(
        rig.sim
            .output_level(Slot::M0, chibio_api::ids::Output::Stir)
            .unwrap()
            > 0.0
    );
    c.release_manual(&sess(), "stir").unwrap();
    assert_eq!(c.store().owner_of("stir"), Some(Owner::None));
    assert!(matches!(
        c.release_manual(&sess(), "nonsense"),
        Err(ControlError::InvalidArgument { .. })
    ));

    // Manual holds stir; the run's script takes it (manual yields).
    c.manual_set(&sess(), &name("hw.stir.level"), Value::Float(0.5))
        .unwrap();
    rig.start(&c, &[("heat", HEAT), ("stirrer", STIRRER)]);
    assert_eq!(
        c.store().owner_of("stir"),
        Some(Owner::Script("stirrer".into()))
    );
    // A script-owned resource: ResourceBusy naming the owner.
    match c.manual_set(&sess(), &name("hw.stir.level"), Value::Float(0.2)) {
        Err(ControlError::ResourceBusy { resource, owner }) => {
            assert_eq!(resource, "stir");
            assert_eq!(owner, "script:stirrer");
        }
        r => panic!("{r:?}"),
    }
    // Sensors are read-only, ranges are checked.
    assert!(matches!(
        c.set_variable(&name("hw.temp.ir"), Value::Float(1.0)),
        Err(ControlError::ReadOnly { .. })
    ));
    assert!(matches!(
        c.manual_set(&sess(), &name("hw.uv.level"), Value::Float(3.0)),
        Err(ControlError::OutOfRange { .. })
    ));
    // A free resource is taken by manual during the run.
    c.manual_set(&sess(), &name("hw.led_a.level"), Value::Float(0.2))
        .unwrap();
    rig.run_for(65.0);
    let recs = all_records(&c);
    let own = events(&recs, "ownership_changed");
    assert!(own.iter().any(|r| event_data(r)["resource"] == "stir"
        && event_data(r)["from"] == "manual:t1"
        && event_data(r)["to"] == "script:stirrer"));
    assert!(
        own.iter()
            .any(|r| event_data(r)["resource"] == "led_a" && event_data(r)["to"] == "manual:t1")
    );
    let vs = events(&recs, "variable_set");
    assert!(vs.iter().any(|r| event_data(r)["name"] == "hw.led_a.level"));
    // Manual sessions are not checkpointed: a restart ends them.
    rig.shutdown(c);
    let c = rig.coordinator();
    assert!(running(&c));
    assert_eq!(c.store().owner_of("led_a"), Some(Owner::None));
    assert_eq!(c.store().get_f64("hw.led_a.level"), Some(0.0));
    assert_eq!(
        c.store().owner_of("heater"),
        Some(Owner::Script("heat".into()))
    );
}

/// Runs `f` on another thread and fails if it does not return within 10 s
/// of real time (virtual time is frozen meanwhile).
fn quick<T: Send + 'static>(what: &str, f: impl FnOnce() -> T + Send + 'static) -> T {
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(f());
    });
    rx.recv_timeout(Duration::from_secs(10))
        .unwrap_or_else(|_| panic!("{what} blocked"))
}

#[test]
fn api_calls_do_not_block_while_scripts_sleep_or_measure() {
    let rig = Rig::new();
    let c = rig.coordinator();
    rig.start(&c, &[("sleeper", SLEEPER), ("measurer", MEASURER)]);
    rig.run_for(1.0);
    // Both scripts are inside a handler now: one sleeping, one between the
    // readings of a measurement.
    let st = c.status().unwrap();
    for s in &st.scripts {
        assert!(
            matches!(s.state, chibio_api::control::ScriptState::InHandler { .. }),
            "{s:?}"
        );
    }
    let c2 = c.clone();
    quick("status", move || c2.status().unwrap());
    let c2 = c.clone();
    quick("ping", move || c2.ping().unwrap());
    let c2 = c.clone();
    quick("variables", move || c2.variables().unwrap());
    let c2 = c.clone();
    let v = quick("set_variable", move || {
        c2.set_variable(&name("sleeper.knob"), Value::Float(2.5))
            .unwrap()
    });
    assert_eq!(v, Value::Float(2.5));
    let c2 = c.clone();
    quick("history", move || {
        c2.history(HistoryQuery::default()).unwrap()
    });
    let c2 = c.clone();
    quick("records", move || {
        c2.records(RecordQuery {
            after_seq: 0,
            limit: 10, ..Default::default()
        })
        .unwrap()
    });
    let c2 = c.clone();
    quick("script_state", move || c2.script_state("sleeper").unwrap());
    let c2 = c.clone();
    let t = quick("measure temperatures", move || {
        c2.measure(MeasureRequest::Temperatures).unwrap()
    });
    assert!(matches!(t, MeasureResult::Temperatures { temperatures } if temperatures.ir.is_some()));
    let c2 = c.clone();
    let od = quick("measure od", move || {
        c2.measure(MeasureRequest::Od { n: 1 }).unwrap()
    });
    // No calibration in this experiment: the raw reading only.
    assert!(matches!(od, MeasureResult::Od { raw, od: None } if raw.is_finite()));
    // The scripts are still in their handlers.
    assert!(
        c.status()
            .unwrap()
            .scripts
            .iter()
            .all(|s| matches!(s.state, chibio_api::control::ScriptState::InHandler { .. }))
    );
    // Stopping interrupts the sleep at once (time runs for the measurement).
    rig.stop(&c);
    let recs = all_records(&c);
    let manual = samples(&recs, "manual");
    assert_eq!(
        manual.len(),
        2,
        "temperatures and od recorded as manual samples"
    );
    assert!(
        c.records(RecordQuery {
            after_seq: 0,
            limit: 0, ..Default::default()
        })
        .is_err()
    );
}

#[test]
fn status_reports_the_run() {
    let rig = Rig::new();
    let c = rig.coordinator();
    let st = c.status().unwrap();
    assert_eq!(st.device_id, rig.id);
    assert_eq!(st.slot, Some(Slot::M0));
    assert!(st.experiment.is_some());
    assert!(!st.joined);
    assert!(st.t_exp.is_none());
    rig.exps
        .set_reactor_name(&rig.exp.folder, &rig.id, Some("R7"))
        .unwrap();
    rig.start(&c, &[("probe", PROBE)]);
    rig.run_for(61.0);
    let st = c.status().unwrap();
    assert_eq!(st.run_state, RunState::Joined);
    assert!(st.joined);
    assert_eq!(st.scripts.len(), 1);
    assert!((st.t_exp.unwrap() - 61.0).abs() < 0.5);
    assert_eq!(st.segment, Some(0));
    assert!(st.last_checkpoint.is_some());
    assert!(c.ping().unwrap().uptime_s >= 61.0);
    assert_eq!(c.script_state("probe").unwrap()["n"], 2);
    let h = c
        .history(HistoryQuery {
            names: vec!["probe.n".into()],
            from_t_exp: Some(30.0),
            ..Default::default()
        })
        .unwrap();
    assert_eq!(h.series.len(), 1);
    assert_eq!(h.series[0].points.iter().map(|p| p.n).sum::<u32>(), 1);
    // Joining the same experiment again is a no-op; another is refused while running.
    c.join_experiment(rig.exp.clone()).unwrap();
    let mut other = rig.exp.clone();
    other.folder = "nope".into();
    assert!(c.join_experiment(other).is_err());
    // Names are refreshed on join (the supervisor re-joins after renames).
    assert_eq!(
        c.status().unwrap().name.as_deref(),
        Some("R7"),
        "names are re-read from the database"
    );
}

const TICKER: &str = r#"
export("n", #{ default: 0, record: true });
on(every(2.0), "tick");
fn tick(ev) { ticker.n += 1; }
"#;

#[test]
fn records_are_filtered_and_paged_backwards_across_memory_and_database() {
    use chibio_api::control::RecordFilter;
    let rig = Rig::new();
    let c = rig.coordinator();
    rig.start(&c, &[("ticker", TICKER)]);
    // Events early on (they end up older than the in-memory tail), samples
    // every 2 s, more events at the end.
    for i in 0..3 {
        c.manual_set(&sess(), &name("hw.led_a.level"), Value::Float(0.1 * (i + 1) as f64)).unwrap();
        rig.run_for(10.0);
    }
    rig.run_for(2200.0);
    for i in 0..2 {
        c.manual_set(&sess(), &name("hw.led_a.level"), Value::Float(0.5 + 0.1 * i as f64)).unwrap();
        rig.run_for(10.0);
    }
    rig.run_for(65.0);
    let all = all_records(&c);
    assert!(all.len() > 1100, "{}", all.len());
    let tail_first = all.len() as u64 - 999;
    let old_events = all.iter().filter(|r| r.seq < tail_first && r.kind() == "event").count();
    assert!(old_events >= 3, "some events must be older than the tail ({old_events})");

    let f = |kinds: &[&str], events: &[&str], sources: &[&str]| {
        let v = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        RecordFilter { kinds: v(kinds), events: v(events), sources: v(sources) }
    };
    let model = |f: &RecordFilter, before: Option<u64>, limit: usize| -> Vec<u64> {
        let mut v: Vec<u64> =
            all.iter().filter(|r| f.matches(r) && before.is_none_or(|b| r.seq < b)).map(|r| r.seq).collect();
        v.reverse();
        v.truncate(limit);
        v
    };
    let back = |f: &RecordFilter, before: u64, limit: u32| -> Vec<u64> {
        let p = c
            .records(RecordQuery { limit, before_seq: Some(before), filter: f.clone(), ..Default::default() })
            .unwrap();
        p.records.iter().map(|r| r.seq).collect()
    };
    for filt in [
        f(&["event"], &[], &[]),
        f(&[], &["variable_set"], &[]),
        f(&[], &["variable_set", "ownership_changed"], &["manual", "runtime"]),
        f(&["sample"], &[], &["ticker"]),
        f(&[], &[], &[]),
    ] {
        for limit in [1, 3, 1000] {
            assert_eq!(back(&filt, 0, limit), model(&filt, None, limit as usize), "{filt:?} newest {limit}");
        }
        assert_eq!(back(&filt, tail_first + 5, 4), model(&filt, Some(tail_first + 5), 4), "{filt:?} inside the tail");
        assert_eq!(back(&filt, tail_first - 1, 4), model(&filt, Some(tail_first - 1), 4), "{filt:?} below the tail");
    }
    // All variable_set events, three at a time, newest first, across the boundary.
    let vs = f(&[], &["variable_set"], &[]);
    let mut seen = Vec::new();
    let mut before = 0;
    loop {
        let page = back(&vs, before, 3);
        let Some(&last) = page.last() else { break };
        before = last;
        seen.extend(page);
    }
    assert_eq!(seen, model(&vs, None, usize::MAX));
    assert!(seen.len() >= 5 && seen.iter().any(|s| *s < tail_first) && seen.iter().any(|s| *s >= tail_first));
    // Forward with a filter, from the start (database) and from the tail.
    for after in [0, tail_first + 3] {
        let p = c
            .records(RecordQuery { after_seq: after, limit: 2, filter: vs.clone(), ..Default::default() })
            .unwrap();
        let want: Vec<u64> = all.iter().filter(|r| vs.matches(r) && r.seq > after).take(2).map(|r| r.seq).collect();
        assert_eq!(p.records.iter().map(|r| r.seq).collect::<Vec<_>>(), want);
        assert_eq!(p.last_seq, all.last().unwrap().seq);
    }
    // Bad queries.
    let bad = |q: RecordQuery| matches!(c.records(q), Err(ControlError::InvalidArgument { .. }));
    assert!(bad(RecordQuery { limit: 5, after_seq: 3, before_seq: Some(10), ..Default::default() }));
    assert!(bad(RecordQuery { limit: 5, filter: f(&["bogus"], &[], &[]), ..Default::default() }));
}

/// A manual OD measurement converts the raw reading with the experiment's
/// calibration (`od_calibration.zero` / `.calibrated`) once there is one.
#[test]
fn manual_od_uses_the_experiment_calibration() {
    let rig = Rig::new();
    let c = rig.coordinator();
    c.join(inline(&[(
        "od_calibration",
        r#"export("zero", #{ default: 0.0 }); export("calibrated", #{ default: false });"#,
    )]))
    .unwrap();
    let raw_of = |r: MeasureResult| match r {
        MeasureResult::Od { raw, od } => (raw, od),
        r => panic!("{r:?}"),
    };
    let (raw, od) = raw_of(c.measure(MeasureRequest::Od { n: 1 }).unwrap());
    assert_eq!(od, None, "not calibrated yet");
    let store = c.store();
    store.write("od_calibration.zero", Value::Float(raw), crate::store::Writer::Runtime).unwrap();
    store
        .write("od_calibration.calibrated", Value::Bool(true), crate::store::Writer::Runtime)
        .unwrap();
    let (raw2, od) = raw_of(c.measure(MeasureRequest::Od { n: 1 }).unwrap());
    // zero == raw: log10(1) = 0, OD 0 (the second reading may differ by noise).
    let (a, b) = (store.get_f64("hw.od.cal_a").unwrap(), store.get_f64("hw.od.cal_b").unwrap());
    let want = crate::adapters::measure::od_from_raw(raw2, raw, a, b);
    assert_eq!(od, Some(want));
}
