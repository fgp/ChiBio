//! Lifecycle: start/stop, restart within the experiment, faults, leaving.

use super::*;
use chibio_api::control::ControlError;
use chibio_api::data::{PersistedLifecycle, RunCheckpoint};

fn n(c: &Coordinator) -> i64 {
    c.store().get("probe.n").unwrap().as_f64().unwrap() as i64
}

/// ARCH §6.3: stop and start again within one cycle must neither duplicate
/// the handler threads nor lose or repeat a run.
#[test]
fn stop_start_within_one_cycle() {
    let rig = Rig::new();
    let c = rig.coordinator();
    rig.start(&c, &[("probe", PROBE)]);
    assert_eq!(n(&c), 1, "first run at once");
    rig.run_for(1.0);
    c.stop().unwrap();
    assert!(matches!(
        c.status().unwrap().run_state,
        RunState::Idle { .. }
    ));
    rig.run_for(1.0);
    c.start().unwrap();
    rig.settle();
    assert!(running(&c));
    assert_eq!(n(&c), 1, "no extra run: the timer continues");
    rig.run_for(58.5);
    assert_eq!(n(&c), 2, "exactly one run at t = 60 s");
    // Rapid toggling.
    for _ in 0..5 {
        c.stop().unwrap();
        c.start().unwrap();
    }
    rig.settle();
    rig.run_for(60.0);
    assert_eq!(n(&c), 3);
    assert_eq!(c.host().status().len(), 1);

    let recs = all_records(&c);
    assert_contiguous(&recs);
    assert_eq!(events(&recs, "start").len(), 7);
    assert_eq!(events(&recs, "stop").len(), 6);
    let probe = samples(&recs, "probe");
    let ns: Vec<i64> = probe
        .iter()
        .map(|r| val(r, "probe.n").as_f64().unwrap() as i64)
        .collect();
    assert_eq!(ns, vec![1, 2, 3]);
    // Each start opened a segment.
    assert_eq!(c.status().unwrap().segment, Some(6));
}

/// A stopped run started again continues the stream, the state and the
/// timers; `ev.dt` covers the stopped time.
#[test]
fn restart_within_experiment() {
    let rig = Rig::new();
    let c = rig.coordinator();
    rig.start(&c, &[("probe", PROBE)]);
    rig.run_for(150.0);
    assert_eq!(n(&c), 3);
    rig.stop(&c);
    // Outputs safe / ownership released, state kept.
    assert_eq!(c.script_state("probe").unwrap()["n"], 3);
    rig.run_for(600.0);
    assert_eq!(n(&c), 3, "nothing runs while stopped");
    // configure is refused now: the snapshot is fixed.
    assert!(matches!(
        c.configure(inline(&[("probe", PROBE)])),
        Err(ControlError::InvalidState { .. })
    ));
    c.start().unwrap();
    rig.settle();
    assert_eq!(n(&c), 4, "the missed run executes once");
    let dt = c.store().get_f64("probe.dt").unwrap();
    assert!((dt - 630.0).abs() < 5.0, "dt {dt}");
    assert!(c.store().get("probe.missed").unwrap().as_f64().unwrap() as i64 >= 9);
    assert_eq!(c.store().get("probe.first").unwrap(), Value::Bool(false));
    let recs = all_records(&c);
    assert_contiguous(&recs);
    let last = samples(&recs, "probe").last().cloned().unwrap();
    assert_eq!(last.segment, 1);
    assert!(
        (last.t_exp - 750.0).abs() < 5.0,
        "t_exp continues through the stop: {}",
        last.t_exp
    );

    // Leaving the experiment stops the run and writes the final checkpoint.
    rig.drive(|| c.leave_experiment().unwrap());
    let st = c.status().unwrap();
    assert!(st.experiment.is_none());
    assert!(!st.joined);
    assert!(matches!(c.start(), Err(ControlError::NoExperiment)));
    let state_dir = rig.exps.layout().checkpoint_dir(&rig.exp.folder, &rig.id);
    let mut ck: Vec<String> = std::fs::read_dir(&state_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    ck.sort();
    let run: RunCheckpoint = serde_json::from_slice(
        &std::fs::read(state_dir.join(ck.last().unwrap()).join("run.json")).unwrap(),
    )
    .unwrap();
    assert_eq!(run.lifecycle, PersistedLifecycle::Idle);
    // The final checkpoint knows every record.
    let recs2 = crate::storage::RecordReader::new(
        rig.exps.layout().data_dir(&rig.exp.folder, &rig.id),
        rig.exp.folder.clone(),
        rig.id.clone(),
    )
    .read_all()
    .records;
    assert_eq!(run.last_flushed_seq, recs2.last().unwrap().seq);
    assert!(!events(&recs2, "stop").is_empty());
    assert_eq!(
        event_data(events(&recs2, "stop").last().unwrap())["reason"],
        "experiment_end"
    );
}

/// A faulted / absent device pauses the scripts with their state kept; the
/// run resumes by itself when the device is Ready again.
#[test]
fn faulted_device_pauses_and_resumes() {
    let rig = Rig::new();
    let c = rig.coordinator();
    rig.start(&c, &[("probe", PROBE)]);
    rig.run_for(130.0);
    assert_eq!(n(&c), 3);

    // Unplugged: the next scan marks it Absent.
    let key = rig.sim.unplug(Slot::M0).unwrap();
    rig.hal.scan().unwrap();
    rig.run_for(5.0);
    assert!(
        matches!(c.status().unwrap().run_state, RunState::Paused { .. }),
        "{:?}",
        c.status().unwrap().run_state
    );
    rig.run_for(300.0);
    assert_eq!(n(&c), 3, "no handler runs while paused");
    assert_eq!(c.script_state("probe").unwrap()["n"], 3, "state kept");
    assert!(
        c.status()
            .unwrap()
            .alerts
            .iter()
            .any(|a| a.contains("paused"))
    );

    // Plugged in again (another slot, even): resumes.
    rig.sim.plug_existing(key, Slot::M2);
    rig.hal.scan().unwrap();
    rig.run_for(5.0);
    assert!(running(&c));
    assert_eq!(n(&c), 4, "the due run executes once after the pause");
    assert!(c.store().get("probe.missed").unwrap().as_f64().unwrap() as i64 >= 4);
    rig.run_for(60.0);
    assert_eq!(n(&c), 5);
    let recs = all_records(&c);
    assert_eq!(events(&recs, "device_unavailable").len(), 1);
    assert_eq!(events(&recs, "device_ready").len(), 1);
    assert_eq!(samples(&recs, "probe").last().unwrap().slot, Some(Slot::M2));

    // A faulted device (repeated bus failures) pauses as well.
    rig.sim
        .fail_next(Slot::M2, 100, chibio_sim::FailKind::Bus, None);
    for _ in 0..10 {
        let _ = rig.hal.reactor(&rig.id).read_temperatures();
    }
    rig.run_for(5.0);
    assert!(
        matches!(c.status().unwrap().run_state, RunState::Paused { .. }),
        "{:?}",
        c.status().unwrap()
    );
    rig.sim
        .fail_next(Slot::M2, 0, chibio_sim::FailKind::Bus, None);
    rig.drive(|| {
        let _ = rig.hal.scan();
        let _ = rig.hal.scan();
    });
    rig.run_for(65.0);
    assert!(running(&c), "{:?}", c.status().unwrap());
}

#[test]
fn first_start_needs_a_trusted_clock_and_an_experiment() {
    let rig = Rig::new();
    rig.trust.set(ClockTrust::Unconfirmed);
    let c = rig.coordinator();
    c.configure(inline(&[("probe", PROBE)])).unwrap();
    assert!(matches!(c.start(), Err(ControlError::ClockUnconfirmed)));
    assert!(!c.status().unwrap().joined);
    rig.trust.set(ClockTrust::UserConfirmed);
    rig.run_for(2.0);
    c.start().unwrap();
    assert!(c.status().unwrap().joined);
    rig.drive(|| c.leave_experiment().unwrap());
    assert!(matches!(c.start(), Err(ControlError::NoExperiment)));
}

#[test]
fn bad_scripts_are_refused_without_side_effects() {
    let rig = Rig::new();
    let c = rig.coordinator();
    let bad = inline(&[("a", "own([\"heater\"]);"), ("b", "own([\"heater\"]);")]);
    assert!(matches!(c.configure(bad), Err(ControlError::Script { .. })));
    // Default config: library scripts that do not exist here.
    assert!(c.start().is_err());
    assert!(!c.status().unwrap().joined);
    // Invalid initial values abort the first start; nothing is committed.
    let mut cfg = inline(&[("probe", PROBE)]);
    cfg.initial_values.insert(
        chibio_api::vars::VarName::new("probe.n").unwrap(),
        Value::String("x".into()),
    );
    c.configure(cfg).unwrap();
    assert!(c.start().is_err());
    assert!(!c.status().unwrap().joined);
    assert!(
        rig.exps
            .read_reactor(&rig.exp.folder, &rig.id)
            .unwrap()
            .is_none()
    );
    c.configure(inline(&[("probe", PROBE)])).unwrap();
    c.start().unwrap();
    rig.settle();
    let recs = all_records(&c);
    assert_eq!(recs[0].seq, 1);
    assert_eq!(events(&recs, "start").len(), 1);
}
