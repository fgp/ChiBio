//! Restore: state, timers, gaps, unconfirmed clock, kill mid-handler.

use super::*;

const CYCLE: &str = r#"
export("od", #{ default: 0.0, record: true });
own(["stir"]);
on(every(60.0), "cycle");
state.cycles = 0;
state.hist = [];
fn cycle(ev) {
    state.hist.push([ev.dt, ev.missed, ev.first, ev.dt_reliable]);
    stir.level = 0.0;
    test_block(5.0);
    state.cycles += 1;
    cycle.od = state.cycles * 0.1;
    stir.level = 0.5;
}
"#;

/// Simulates a process restart: a new harness (new store, clock, host),
/// resumed from a snapshot taken in the old one.
fn resume(snap: RestoreData, t_exp: f64, unconfirmed: bool, src: &str) -> H {
    let h = harness();
    h.load(&[("cycle", src)]).unwrap();
    h.host
        .start(StartOptions {
            t_exp,
            restore: Some(snap),
            clock_unconfirmed: unconfirmed,
            ..Default::default()
        })
        .unwrap();
    h.settle();
    h
}

#[test]
fn kill_mid_handler_discards_uncommitted_state() {
    let h = harness();
    h.run(&[("cycle", CYCLE)]);
    h.adv(62.0); // second run is sleeping (started at 60)
    assert_eq!(h.state("cycle")["cycles"], 1);
    let snap = h.host.snapshot(); // what the last checkpoint holds
    assert_eq!(snap.states["cycle"]["cycles"], 1);
    assert_eq!(snap.timers["cycle"][0].next_due_exp_s, 120.0);
    assert_eq!(snap.values[&"cycle.od".parse().unwrap()], Value::Float(0.1));
    drop(h); // "crash"

    // Resume 100 s later (clock trusted): t_exp = 62 + 100.
    let h = resume(snap, 162.0, false, CYCLE);
    // Due at 120 → runs now once (missed 0: only 120 was due), dt = 162-60.
    h.adv(5.0);
    let s = h.state("cycle");
    assert_eq!(s["cycles"], 2);
    assert_eq!(s["hist"][1], serde_json::json!([102.0, 0, false, true]));
    assert_eq!(h.get("cycle.od"), Value::Float(0.2));
    assert_eq!(h.status("cycle").timers[0].next_due_exp_s, 180.0);
}

#[test]
fn long_gap_counts_missed_and_unconfirmed_clock_marks_dt_unreliable() {
    let h = harness();
    h.run(&[("cycle", CYCLE)]);
    h.adv(10.0);
    let snap = h.host.snapshot();
    drop(h);
    let h = resume(snap.clone(), 10.0 + 600.0, false, CYCLE);
    h.adv(5.0);
    // Due at 60; now 610 → 120..600 missed (10); dt = 610.
    assert_eq!(h.state("cycle")["hist"][1], serde_json::json!([610.0, 9, false, true]));
    drop(h);

    // Unconfirmed: the coordinator assumes a zero gap (t_exp = 10).
    let h = resume(snap, 10.0, true, CYCLE);
    h.adv(55.0);
    assert_eq!(h.state("cycle")["hist"][1], serde_json::json!([60.0, 0, false, false]));
    h.adv(60.0);
    assert_eq!(h.state("cycle")["hist"][2], serde_json::json!([60.0, 0, false, true]));
}

#[test]
fn restore_drops_undeclared_fields_and_keeps_new_defaults() {
    let h = harness();
    h.run(&[("cycle", CYCLE)]);
    h.adv(10.0);
    let snap = h.host.snapshot();
    drop(h);
    let changed = CYCLE
        .replace("state.hist = [];", "state.extra = 7;")
        .replace("state.hist.push([ev.dt, ev.missed, ev.first, ev.dt_reliable]);", "");
    let h = resume(snap, 10.0, false, &changed);
    let s = h.state("cycle");
    assert_eq!(s["cycles"], 1);
    assert_eq!(s["extra"], 7);
    assert!(!s.contains_key("hist"));
    let d = h.rec.events(chibio_api::data::events::STATE_FIELD_DROPPED);
    assert_eq!(d.len(), 1);
    assert_eq!(d[0].1["field"], "hist");
}

#[test]
fn stop_and_start_continue_state_and_timers() {
    let h = harness();
    h.run(&[("cycle", CYCLE)]);
    h.adv(70.0);
    h.host.stop();
    let snap = h.host.snapshot();
    h.adv(100.0); // stopped time passes
    h.host
        .start(StartOptions {
            t_exp: 170.0,
            restore: Some(snap),
            ..Default::default()
        })
        .unwrap();
    h.settle();
    h.adv(5.0);
    let s = h.state("cycle");
    assert_eq!(s["cycles"], 3);
    // Due 120, ran at 170: missed 0, dt = 110 (covers the stopped time).
    assert_eq!(s["hist"][2], serde_json::json!([110.0, 0, false, true]));
    assert_eq!(h.store.owner_of("stir"), Some(Owner::Script("cycle".into())));
}

#[test]
fn pending_after_one_shots_persist() {
    let src = r#"on(after(0.0), "a"); state.t = [];
                 fn a(ev) { on(after(100.0), "b"); }
                 fn b(ev) { state.t.push(ev.now); }"#;
    let h = harness();
    h.run(&[("cycle", src)]);
    h.adv(10.0);
    let snap = h.host.snapshot();
    assert_eq!(snap.timers["cycle"].len(), 1);
    drop(h);
    let h = resume(snap, 50.0, false, src);
    assert!(h.state("cycle")["t"].as_array().unwrap().is_empty());
    h.adv(50.0);
    assert_eq!(h.state("cycle")["t"], serde_json::json!([100.0]));
}

#[test]
fn initial_values_are_applied_before_the_first_run() {
    let h = harness();
    h.load(&[(
        "t",
        r#"export("target", #{ default: 30.0, writable: true }); on(every(10.0), "run");
           state.seen = 0.0; fn run(ev) { state.seen = t.target; }"#,
    )])
    .unwrap();
    let mut iv = std::collections::BTreeMap::new();
    iv.insert("t.target".parse().unwrap(), Value::Float(33.0));
    h.host
        .start(StartOptions {
            initial_values: iv,
            ..Default::default()
        })
        .unwrap();
    h.settle();
    assert_eq!(h.state("t")["seen"], 33.0);
    h.host.stop();
    let mut bad = std::collections::BTreeMap::new();
    bad.insert("t.nope".parse().unwrap(), Value::Float(1.0));
    assert!(
        h.host
            .start(StartOptions {
                initial_values: bad,
                ..Default::default()
            })
            .is_err()
    );
    assert!(!h.host.is_running());
}
