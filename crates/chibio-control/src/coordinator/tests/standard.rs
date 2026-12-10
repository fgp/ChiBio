//! A standard-like experiment (thermostat + OD cycle) over 48 h of simulated
//! time: records, checkpoint rate, CSV export.

use super::*;
use chibio_api::control::ExportRequest;
use chibio_api::ids::Output;

use crate::storage::export_csv;

#[test]
fn standard_experiment_48h() {
    let hours = 48.0;
    let rig = Rig::with_poll(Duration::from_secs(10));
    let c = rig.coordinator();
    assert!(matches!(
        c.status().unwrap().run_state,
        RunState::Idle { .. }
    ));
    rig.start(&c, &[("thermostat", THERMOSTAT), ("od_calibration", "own([]);"), ("cycle", CYCLE)]); // stub: the inline cycle does not read it
    assert!(running(&c));
    let st = c.status().unwrap();
    assert!(st.joined);
    assert_eq!(st.segment, Some(0));

    // Simulate in one-hour steps, watching the temperature.
    let mut max_temp: f64 = 0.0;
    for _ in 0..hours as usize {
        rig.run_for(3600.0);
        let t = rig.sim.snapshot(Slot::M0).unwrap().temp_c;
        max_temp = max_temp.max(t);
        assert!(t < 35.5, "temperature {t} too high");
    }
    assert!(max_temp > 30.0, "the thermostat heated ({max_temp})");
    rig.run_for(10.0); // past the cycle's settling pause
    assert!(rig.sim.output_level(Slot::M0, Output::Stir).unwrap() > 0.0);

    // The checkpoint rides in the records' commit (every minute while
    // dirty) and is one row, overwritten: the stored one is the latest.
    let st = c.status().unwrap();
    let last = st.last_checkpoint.as_ref().unwrap();
    let kept = db_checkpoints(&rig);
    assert_eq!(kept.len(), 1, "{kept:?}");
    assert_eq!(kept[0].0, last.seq);
    let newest = db_records(&rig).last().unwrap().seq;
    assert!(newest - kept[0].0 < 40, "the checkpoint is at most a flush old: {} vs {newest}", kept[0].0);
    let rc = crate::storage::db::DbReader::open(&rig.exps.db_path(&rig.exp.folder))
        .unwrap()
        .run_config(&rig.id)
        .unwrap()
        .unwrap();
    assert_eq!(rc.scripts.len(), 3);

    rig.stop(&c);
    assert_eq!(c.status().unwrap().run_state, RunState::Joined);

    // Data: every record, contiguous, with slot and segment.
    let recs = all_records(&c);
    assert_contiguous(&recs);
    assert_eq!(recs[0].seq, 1);
    assert!(
        recs.iter()
            .all(|r| r.slot == Some(Slot::M0) && r.segment == 0 && !r.t_tentative)
    );
    let thermo = samples(&recs, "thermostat");
    let cycle = samples(&recs, "cycle");
    // A row per handler run: the tick and the measurement's result; the cycle also settles.
    let expect_t = (hours * 120.0) as usize * 2;
    let expect_c = (hours * 60.0) as usize * 3;
    assert!(
        thermo.len().abs_diff(expect_t) <= 4,
        "{} thermostat samples",
        thermo.len()
    );
    assert!(
        cycle.len().abs_diff(expect_c) <= 6,
        "{} cycle samples",
        cycle.len()
    );
    assert!(f(cycle.last().unwrap(), "cycle.od") > 0.0);
    // Temperatures are recorded at the source: every sample, of any script, has them.
    for s in thermo.iter().chain(cycle.iter()) {
        assert!(f(s, "hw.temp.ir") > 0.0, "hw.temp.ir missing in a {} sample", s.source);
    }
    assert_eq!(events(&recs, "joined").len(), 1);
    assert_eq!(events(&recs, "script_activated").len(), 3);
    assert_eq!(events(&recs, "script_deactivated").len(), 3);
    // t_exp of the last sample ≈ 48 h.
    let t_last = cycle.last().unwrap().t_exp;
    assert!((t_last - hours * 3600.0).abs() < 120.0, "t_exp {t_last}");
    // History stays bounded.
    let h = c
        .history(chibio_api::control::HistoryQuery { names: vec!["cycle.od".into()], max_points: 200, ..Default::default() })
        .unwrap();
    assert!(!h.series[0].points.is_empty() && h.series[0].points.len() <= 200);

    // Leaving the experiment flushes everything and writes the final
    // checkpoint (no script active).
    rig.drive(|| c.leave_experiment().unwrap());
    let (_, last_seq, run) = db_checkpoints(&rig).pop().unwrap();
    assert_eq!(last_seq, db_records(&rig).last().unwrap().seq);
    assert!(run.active.is_empty());

    // The database has every record (plus the end-of-experiment ones).
    assert!(db_records(&rig).starts_with(&recs));

    // CSV export (joined devices are listed in the experiment database).
    rig.exps
        .set_reactor_name(&rig.exp.folder, &rig.id, Some("R1"))
        .unwrap();
    let res = export_csv(
        &rig.exps,
        &ExportRequest {
            experiment: None,
            devices: None,
            include_unresolved: false,
        },
    )
    .unwrap();
    assert_eq!(res.files.len(), 1);
    assert_eq!(res.rows as usize, thermo.len() + cycle.len());
    let csv = std::fs::read_to_string(&res.files[0]).unwrap();
    let mut lines = csv.lines();
    let header = lines.next().unwrap();
    for col in [
        "reactor",
        "device_id",
        "seq",
        "slot",
        "cycle.od",
        "thermostat.temp",
        "hw.heater.duty",
        "hw.temp.ir",
        "hw.temp.internal",
        "hw.temp.external",
    ] {
        assert!(
            header.split(',').any(|h| h == col),
            "{col} missing in {header}"
        );
    }
    assert!(lines.next().unwrap().starts_with("R1,"));
    assert!(res.files[0].ends_with("/R1.csv"));
}

const STD_THERMOSTAT: &str = include_str!("../../../../../scripts/std/thermostat.rhai");
const STD_OD_CALIBRATION: &str = include_str!("../../../../../scripts/std/od_calibration.rhai");
const STD_CYCLE: &str = include_str!("../../../../../scripts/std/cycle.rhai");

/// The workflow of the real device on a fresh simulator, with the standard
/// scripts and their default options: the vial is blank (OD 0, no growth),
/// the thermostat heats from 25 C, the calibration settles, the user
/// inoculates, the cycle starts and sees the OD rise.
#[test]
fn blank_vial_calibrates_then_inoculation_and_cycle() {
    let rig = Rig::with_poll(Duration::from_secs(10));
    let c = rig.coordinator();
    let var = |n: &str| c.store().get(n).unwrap();
    assert_eq!(rig.sim.snapshot(Slot::M0).unwrap().od, 0.0, "a fresh sim vial is blank");

    // The cycle is loaded but cannot be activated before the calibration.
    c.join(inline(&[("thermostat", STD_THERMOSTAT), ("od_calibration", STD_OD_CALIBRATION), ("cycle", STD_CYCLE)])).unwrap();
    assert!(c.activate_script("cycle").is_err());
    c.activate_script("thermostat").unwrap();
    c.activate_script("od_calibration").unwrap();
    rig.settle();
    // Cold start to thermalized takes about 20 min of sim time, then the
    // calibration collects n_min = 10 readings 30 s apart and settles.
    let mut minutes = 0;
    let mut thermalized_at = None;
    while var("od_calibration.calibrated") != Value::Bool(true) {
        assert!(minutes < 45, "not calibrated after 45 min: {:?}", var("od_calibration.status"));
        rig.run_for(60.0);
        minutes += 1;
        if thermalized_at.is_none() && var("thermostat.thermalized") == Value::Bool(true) {
            thermalized_at = Some(minutes);
        }
        assert_eq!(rig.sim.snapshot(Slot::M0).unwrap().od, 0.0, "no growth in a blank vial");
    }
    eprintln!("thermalized after {thermalized_at:?} min, calibrated after {minutes} min of simulated time (cold start)");
    assert!(thermalized_at.is_some_and(|t| minutes - t <= 10), "calibration within 10 min of thermalized");
    rig.run_for(5.0);
    let zero = var("od_calibration.zero").as_f64().unwrap();
    assert!((zero - 20_000.0).abs() < 1_000.0, "zero {zero}");
    // The calibration script finishes itself; the thermostat keeps running.
    assert!(!c.host().active_scripts().contains(&"od_calibration".to_string()));
    assert!(c.host().active_scripts().contains(&"thermostat".to_string()));

    // Inoculate, then the cycle runs.
    rig.sim.set_od(Slot::M0, 0.1);
    c.activate_script("cycle").unwrap();
    rig.run_for(10.0 * 60.0);
    let od1 = var("cycle.od").as_f64().unwrap();
    assert!((od1 - 0.1).abs() < 0.03, "OD read {od1} after inoculating 0.1");
    rig.run_for(30.0 * 60.0);
    let od2 = var("cycle.od").as_f64().unwrap();
    assert!(od2 > od1 + 0.02, "the culture grows: {od1} -> {od2}");
    rig.stop(&c);
}
