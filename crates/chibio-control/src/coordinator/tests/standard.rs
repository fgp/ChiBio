//! A standard-like experiment (thermostat + OD cycle) over 48 h of simulated
//! time: data packets, checkpoint rate, CSV export.

use super::*;
use chibio_api::control::ExportRequest;
use chibio_api::data::{CheckpointManifest, Packet};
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
    rig.start(&c, &[("thermostat", THERMOSTAT), ("cycle", CYCLE)]);
    assert!(running(&c));
    let st = c.status().unwrap();
    assert!(st.joined);
    assert_eq!(st.segment, Some(0));

    // Simulate in one-hour steps, watching the temperature (test profile).
    let mut max_temp: f64 = 0.0;
    for _ in 0..hours as usize {
        rig.run_for(3600.0);
        let t = rig.sim.snapshot(Slot::M0).unwrap().temp_c;
        max_temp = max_temp.max(t);
        assert!(t < 35.5, "temperature {t} above the test profile");
    }
    assert!(max_temp > 30.0, "the thermostat heated ({max_temp})");
    rig.run_for(10.0); // past the cycle's settling pause
    assert!(rig.sim.output_level(Slot::M0, Output::Stir).unwrap() > 0.0);

    // Checkpoints: at most one per minute (plus the forced first one).
    let st = c.status().unwrap();
    let ckpts = st.last_checkpoint.as_ref().unwrap().seq;
    let minutes = (hours * 60.0) as u64;
    assert!(ckpts <= minutes + 2, "{ckpts} checkpoints in {minutes} min");
    assert!(
        ckpts >= minutes - 5,
        "only {ckpts} checkpoints in {minutes} min (dirty every minute)"
    );
    // Only the two newest are kept.
    let state_dir = rig.exps.layout().checkpoint_dir(&rig.exp.folder, &rig.id);
    let kept: Vec<_> = std::fs::read_dir(&state_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name())
        .collect();
    assert_eq!(kept.len(), 2, "{kept:?}");
    let newest = state_dir.join(format!("ckpt-{ckpts:06}/MANIFEST.json"));
    let m: CheckpointManifest = serde_json::from_slice(&std::fs::read(newest).unwrap()).unwrap();
    assert_eq!(m.script_hashes.len(), 2);

    rig.stop(&c);
    assert!(matches!(
        c.status().unwrap().run_state,
        RunState::Idle { .. }
    ));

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
    let expect_t = (hours * 120.0) as usize;
    let expect_c = (hours * 60.0) as usize;
    assert!(
        thermo.len().abs_diff(expect_t) <= 2,
        "{} thermostat samples",
        thermo.len()
    );
    assert!(
        cycle.len().abs_diff(expect_c) <= 2,
        "{} cycle samples",
        cycle.len()
    );
    assert!(f(cycle.last().unwrap(), "cycle.od") > 0.0);
    assert_eq!(events(&recs, "start").len(), 1);
    assert_eq!(events(&recs, "stop").len(), 1);
    // t_exp of the last sample ≈ 48 h.
    let t_last = cycle.last().unwrap().t_exp;
    assert!((t_last - hours * 3600.0).abs() < 120.0, "t_exp {t_last}");
    // The stop flushed everything.
    let st = c.status().unwrap();
    assert_eq!(st.last_flushed_seq, recs.last().unwrap().seq);

    // Packets: ≤ 64 KiB each (one flush is far smaller), contiguous.
    let data_dir = rig.exps.layout().data_dir(&rig.exp.folder, &rig.id);
    let mut names: Vec<String> = std::fs::read_dir(&data_dir)
        .unwrap()
        .map(|e| e.unwrap().file_name().into_string().unwrap())
        .collect();
    names.sort();
    assert!(names.len() > 20, "{} packet files", names.len());
    for n in &names {
        let bytes = std::fs::read(data_dir.join(n)).unwrap();
        assert!(bytes.len() <= 64 * 1024, "{n}: {} bytes", bytes.len());
        let p: Packet = serde_json::from_slice(&bytes).unwrap();
        assert_eq!(p.device_id, rig.id);
    }

    // History stays bounded.
    let h = c.history(Default::default()).unwrap();
    assert!(!h.points.is_empty() && h.points.len() < 200);

    // CSV export (the supervisor adds joined devices to experiment.json).
    rig.exps.add_device(&rig.exp.folder, &rig.id).unwrap();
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
        "heater.duty",
    ] {
        assert!(
            header.split(',').any(|h| h == col),
            "{col} missing in {header}"
        );
    }
    assert!(lines.next().unwrap().starts_with("R1,"));
    assert!(res.files[0].ends_with("/R1.csv"));
}
