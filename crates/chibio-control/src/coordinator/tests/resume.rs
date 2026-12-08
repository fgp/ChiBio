//! Resume after a crash or a clean shutdown: gap handling with a trusted
//! and an unconfirmed clock, slot moves, fallbacks, device-ID mismatch.

use super::*;
use chibio_api::control::{ControlError, ExportRequest};
use chibio_api::time::TimeSource;

use crate::storage::export_csv;

fn bool_of(r: &Record, k: &str) -> bool {
    matches!(val(r, k), Value::Bool(true))
}

/// Runs the probe for `secs`, then crashes.
fn run_then_crash(rig: &Rig, secs: f64) -> Vec<Record> {
    let c = rig.coordinator();
    rig.start(&c, &[("probe", PROBE)]);
    rig.run_for(secs);
    let recs = all_records(&c);
    rig.crash(c);
    recs
}

fn downtime(rig: &Rig, secs: f64) {
    // Nothing of ours runs; the HAL keeps going.
    rig.run_for(secs);
}

#[test]
fn resume_after_crash_with_trusted_clock() {
    let rig = Rig::new();
    let before = run_then_crash(&rig, 10.0 * 60.0 + 30.0);
    assert_eq!(
        f(samples(&before, "probe").last().unwrap(), "probe.n"),
        11.0
    );
    downtime(&rig, 3600.0);

    let c = rig.coordinator();
    assert!(running(&c), "{:?}", c.status().unwrap().run_state);
    let recs = all_records(&c);
    assert_contiguous(&recs);
    let resume = events(&recs, "resume");
    assert_eq!(resume.len(), 1);
    let d = event_data(resume[0]);
    let gap = d["gap_s"].as_f64().unwrap();
    // The crash lost at most a minute of controller state.
    assert!((3600.0..3600.0 + 61.0).contains(&gap), "gap {gap}");
    assert!(d["checkpoint_seq"].as_u64().unwrap() >= 1);
    assert_eq!(d["fallback"], false);
    // The first run after the resume sees the downtime.
    let s = samples(&recs, "probe");
    let first = s.iter().find(|r| r.segment == 1).unwrap();
    assert!(f(first, "probe.dt") > 3600.0, "{first:?}");
    assert!(f(first, "probe.missed") >= 59.0);
    assert!(bool_of(first, "probe.reliable"));
    assert!(!first.t_tentative);
    // Experiment time includes the gap.
    assert!(
        (first.t_exp - (630.0 + 3600.0)).abs() < 5.0,
        "t_exp {}",
        first.t_exp
    );
    // State resumed from the checkpoint (≤ 1 min old).
    let n = f(first, "probe.n");
    assert!((11.0..=12.0).contains(&n), "n {n}");
    rig.run_for(120.0);
    assert_eq!(c.status().unwrap().segment, Some(1));
}

#[test]
fn clean_shutdown_resumes_and_reapplies_outputs() {
    let rig = Rig::new();
    let c = rig.coordinator();
    rig.start(&c, &[("thermostat", THERMOSTAT), ("probe", PROBE)]);
    rig.run_for(300.0);
    let duty = c.store().get_f64("heater.duty").unwrap();
    assert!(duty > 0.0);
    let n_before = c.store().get("probe.n").unwrap();
    let seq_before = all_records(&c).last().unwrap().seq;
    rig.shutdown(c);
    downtime(&rig, 10.0);

    let c = rig.coordinator();
    assert!(running(&c));
    let recs = all_records(&c);
    assert_contiguous(&recs);
    // Nothing lost: the stop record and everything before were flushed.
    let stop = events(&recs, "stop");
    assert_eq!(event_data(stop[0])["reason"], "shutdown");
    assert!(stop[0].seq > seq_before);
    // The desired output came back before any handler ran again.
    let restored = c.store().get_f64("heater.duty").unwrap();
    assert!(restored > 0.0, "heater.duty restored: {restored}");
    assert_eq!(
        c.script_state("probe").unwrap()["n"].as_i64(),
        n_before.as_f64().map(|x| x as i64)
    );
    let gap = event_data(events(&recs, "resume")[0])["gap_s"]
        .as_f64()
        .unwrap();
    assert!(gap < 15.0, "gap {gap}");
}

#[test]
fn resume_with_unconfirmed_clock_and_later_correction() {
    let rig = Rig::new();
    run_then_crash(&rig, 5.0 * 60.0 + 30.0);
    downtime(&rig, 7200.0);

    rig.trust.set(ClockTrust::Unconfirmed);
    let c = rig.coordinator();
    assert!(running(&c), "never waits for the clock");
    let st = c.status().unwrap();
    assert!(st.t_tentative);
    let t_exp_resume = st.t_exp.unwrap();
    assert!(t_exp_resume < 400.0, "zero gap assumed: {t_exp_resume}");
    rig.run_for(190.0);
    let recs = all_records(&c);
    let resume = events(&recs, "resume");
    assert!(event_data(resume[0])["gap_s"].is_null());
    let s: Vec<&Record> = samples(&recs, "probe")
        .into_iter()
        .filter(|r| r.segment == 1)
        .collect();
    assert!(s.len() >= 3, "{} samples", s.len());
    assert!(s.iter().all(|r| r.t_tentative));
    assert!(
        !bool_of(s[0], "probe.reliable"),
        "first run after the resume: dt unreliable"
    );
    assert!(f(s[0], "probe.dt") < 120.0, "zero gap assumed");
    assert!(bool_of(s[1], "probe.reliable"));
    assert_eq!(c.store().get("probe.first").unwrap(), Value::Bool(false));
    // Tentative wall times continue from the checkpoint.
    let tw = s[0].t_wall;
    assert!(
        tw.0 < rig.clock.wall().0 - 7_000_000,
        "tentative t_wall {tw:?}"
    );

    // The clock becomes trusted (NTP).
    rig.trust.set(ClockTrust::Synced);
    rig.run_for(5.0);
    let st = c.status().unwrap();
    assert!(!st.t_tentative);
    assert!(st.t_exp.unwrap() > 7200.0, "t_exp shifted: {:?}", st.t_exp);
    rig.run_for(60.0);
    let recs = all_records(&c);
    assert_contiguous(&recs);
    let conf: Vec<&Record> = recs
        .iter()
        .filter(|r| matches!(r.body, RecordBody::ClockConfirmed { .. }))
        .collect();
    assert_eq!(conf.len(), 1);
    assert_eq!(conf[0].segment, 1);
    assert_eq!(conf[0].source, TimeSource::Ntp.as_str());
    let RecordBody::ClockConfirmed { gap_s, .. } = conf[0].body else {
        unreachable!()
    };
    assert!((7200.0..7200.0 + 61.0).contains(&gap_s), "gap {gap_s}");
    // Records after the confirmation are final; the scheduling was not
    // disturbed (one run per minute).
    let after: Vec<&Record> = samples(&recs, "probe")
        .into_iter()
        .filter(|r| r.seq > conf[0].seq)
        .collect();
    assert_eq!(after.len(), 1);
    assert!(!after[0].t_tentative);
    assert!(bool_of(after[0], "probe.reliable"));
    // The history was corrected in place.
    let h = c.history(Default::default()).unwrap();
    assert!(h.points.iter().all(|p| !p.t_tentative));
    assert!(h.points.windows(2).all(|w| w[0].t_exp <= w[1].t_exp));

    // The CSV export applies the correction: corrected rows are not tentative
    // and their times line up with the final ones.
    rig.stop(&c);
    rig.exps.add_device(&rig.exp.folder, &rig.id).unwrap();
    let res = export_csv(
        &rig.exps,
        &ExportRequest {
            experiment: None,
            devices: None,
            include_unresolved: false,
        },
    )
    .unwrap();
    let csv = std::fs::read_to_string(&res.files[0]).unwrap();
    let header: Vec<&str> = csv.lines().next().unwrap().split(',').collect();
    let col = |n: &str| header.iter().position(|h| *h == n).unwrap();
    let rows: Vec<Vec<String>> = csv
        .lines()
        .skip(1)
        .map(|l| l.split(',').map(str::to_string).collect())
        .collect();
    assert!(rows.iter().all(|r| r[col("tentative")] == "0"));
    let t: Vec<f64> = rows
        .iter()
        .map(|r| r[col("t_exp_s")].parse().unwrap())
        .collect();
    assert!(
        t.windows(2).all(|w| w[0] < w[1]),
        "monotonic corrected t_exp"
    );
}

#[test]
fn several_unconfirmed_resumes_leave_unresolved_segments() {
    let rig = Rig::new();
    run_then_crash(&rig, 130.0);
    rig.trust.set(ClockTrust::Unconfirmed);
    downtime(&rig, 600.0);
    let c = rig.coordinator();
    rig.run_for(130.0);
    rig.crash(c);
    downtime(&rig, 600.0);
    let c = rig.coordinator();
    rig.run_for(10.0);
    rig.trust.set(ClockTrust::UserConfirmed);
    rig.run_for(10.0);
    let recs = all_records(&c);
    let unresolved: Vec<&Record> = recs
        .iter()
        .filter(|r| matches!(r.body, RecordBody::ClockUnresolved {}))
        .collect();
    assert_eq!(unresolved.len(), 1);
    assert_eq!(unresolved[0].segment, 1);
    let conf: Vec<&Record> = recs
        .iter()
        .filter(|r| matches!(r.body, RecordBody::ClockConfirmed { .. }))
        .collect();
    assert_eq!(conf.len(), 1);
    assert_eq!(conf[0].segment, 2);
    assert_eq!(conf[0].source, "user");
}

/// The device moved to another slot while the process was down: the run
/// resumes (identity is the device ID) and the records show the new slot.
#[test]
fn resume_after_the_device_moved_slots() {
    let rig = Rig::new();
    let before = run_then_crash(&rig, 200.0);
    assert!(
        samples(&before, "probe")
            .iter()
            .all(|r| r.slot == Some(Slot::M0))
    );
    rig.sim.move_reactor(Slot::M0, Slot::M5);
    rig.hal.scan().unwrap();
    downtime(&rig, 30.0);

    let c = rig.coordinator();
    assert!(running(&c));
    assert_eq!(c.status().unwrap().slot, Some(Slot::M5));
    rig.run_for(120.0);
    let recs = all_records(&c);
    let after: Vec<&Record> = recs.iter().filter(|r| r.segment == 1).collect();
    assert!(!after.is_empty());
    assert!(after.iter().all(|r| r.slot == Some(Slot::M5)), "{after:?}");

    // And during a run: a `slot_changed` event, then the new slot.
    rig.sim.move_reactor(Slot::M5, Slot::M1);
    rig.hal.scan().unwrap();
    rig.run_for(65.0);
    let recs = all_records(&c);
    let ev = events(&recs, "slot_changed");
    assert_eq!(ev.len(), 1);
    assert_eq!(event_data(ev[0])["from"], "M5");
    assert_eq!(event_data(ev[0])["to"], "M1");
    assert_eq!(samples(&recs, "probe").last().unwrap().slot, Some(Slot::M1));
    assert!(running(&c));
}

#[test]
fn checkpoint_and_data_fallbacks_are_recorded() {
    let rig = Rig::new();
    run_then_crash(&rig, 10.0 * 60.0 + 30.0);
    let layout = rig.exps.layout();
    // Corrupt the newest checkpoint.
    let state_dir = layout.checkpoint_dir(&rig.exp.folder, &rig.id);
    let mut ck: Vec<String> = std::fs::read_dir(&state_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    ck.sort();
    assert_eq!(ck.len(), 2);
    std::fs::write(state_dir.join(&ck[1]).join("run.json"), b"{ broken").unwrap();
    // Corrupt the newest version of the newest packet.
    let data_dir = layout.data_dir(&rig.exp.folder, &rig.id);
    let mut pk: Vec<String> = std::fs::read_dir(&data_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    pk.sort();
    let newest = pk
        .iter()
        .filter(|n| n.contains(".v"))
        .max()
        .unwrap()
        .clone();
    std::fs::write(data_dir.join(&newest), b"garbage").unwrap();

    let c = rig.coordinator();
    assert!(running(&c), "{:?}", c.status().unwrap().run_state);
    let recs = all_records(&c);
    assert_contiguous(&recs);
    let cf = events(&recs, "checkpoint_fallback");
    assert_eq!(cf.len(), 1);
    assert!(
        event_data(cf[0])["error"]
            .as_str()
            .unwrap()
            .contains("run.json")
    );
    let df = events(&recs, "data_fallback");
    assert_eq!(df.len(), 1);
    assert_eq!(event_data(events(&recs, "resume")[0])["fallback"], true);
    assert!(c.status().unwrap().alerts.len() >= 2);
    assert!(state_dir.join(format!("{}.corrupt", ck[1])).exists());
}

#[test]
fn no_valid_checkpoint_refuses_to_resume() {
    let rig = Rig::new();
    run_then_crash(&rig, 200.0);
    let state_dir = rig.exps.layout().checkpoint_dir(&rig.exp.folder, &rig.id);
    for e in std::fs::read_dir(&state_dir).unwrap() {
        std::fs::write(e.unwrap().path().join("MANIFEST.json"), b"x").unwrap();
    }
    let c = rig.coordinator();
    let st = c.status().unwrap();
    assert!(
        matches!(&st.run_state, RunState::Idle { error: Some(e) } if e.contains("no valid checkpoint")),
        "{st:?}"
    );
    assert!(matches!(c.start(), Err(ControlError::InvalidState { .. })));
    // Left untouched for inspection.
    assert_eq!(std::fs::read_dir(&state_dir).unwrap().count(), 2);
}

/// Another device's checkpoints in this device's folder are rejected
/// (MANIFEST device ID), so a run never resumes with foreign state.
#[test]
fn device_id_mismatch_is_rejected() {
    let rig = Rig::new();
    run_then_crash(&rig, 200.0);
    let layout = rig.exps.layout();
    let other = DeviceId::new("11111111111111111111").unwrap();
    let from = layout.device_dir(&rig.exp.folder, &rig.id);
    let to = layout.device_dir(&rig.exp.folder, &other);
    std::fs::create_dir_all(to.join("state")).unwrap();
    std::fs::create_dir_all(to.join("scripts")).unwrap();
    for sub in ["scripts"] {
        for e in std::fs::read_dir(from.join(sub)).unwrap() {
            let e = e.unwrap();
            std::fs::copy(e.path(), to.join(sub).join(e.file_name())).unwrap();
        }
    }
    let rf = std::fs::read_to_string(from.join("reactor.json"))
        .unwrap()
        .replace(rig.id.as_str(), other.as_str());
    std::fs::write(to.join("reactor.json"), rf).unwrap();
    for e in std::fs::read_dir(from.join("state")).unwrap() {
        let e = e.unwrap();
        let d = to.join("state").join(e.file_name());
        std::fs::create_dir_all(d.join("script_state")).unwrap();
        for f in walk(&e.path()) {
            let rel = f.strip_prefix(e.path()).unwrap();
            std::fs::copy(&f, d.join(rel)).unwrap();
        }
    }
    let mut cfg = rig.config();
    cfg.device_id = other.clone();
    // The other device is not present, so the coordinator waits; its join
    // already finds no valid checkpoint.
    let c = Coordinator::new(cfg, rig.clock.clone(), rig.hal.clone(), rig.trust.clone()).unwrap();
    c.join_current().unwrap();
    rig.settle();
    rig.sim.set_device_id(Slot::M0, other.clone());
    let _ = rig.hal.scan();
    rig.run_for(5.0);
    let st = c.status().unwrap();
    assert!(
        matches!(&st.run_state, RunState::Idle { error: Some(e) } if e.contains("no valid checkpoint")),
        "{st:?}"
    );
}

fn walk(dir: &std::path::Path) -> Vec<std::path::PathBuf> {
    let mut out = Vec::new();
    for e in std::fs::read_dir(dir).unwrap() {
        let p = e.unwrap().path();
        if p.is_dir() {
            out.extend(walk(&p))
        } else {
            out.push(p)
        }
    }
    out
}
