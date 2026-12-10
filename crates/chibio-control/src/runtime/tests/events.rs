//! Named events between scripts (docs/controlscripts.md, "Events and handlers"): `emit`,
//! `emit_after`, `on(event(..))`.

use super::*;

const SRC: &str = r#"
on(every(60.0), "handle_tick");
option("fail", #{ default: false });
state.n = 0;
fn handle_tick(ev) {
    state.n += 1;
    emit("ticked");
    emit_after(5.0, "later");
    if src.fail { throw "asked to fail"; }
}
"#;

const SUB: &str = r#"
on(event("src.ticked"), "handle_ticked");
on(event("src.later"), "handle_later");
state.log = [];
fn handle_ticked(ev) { state.log.push(["ticked", ev.event, ev.source, ev.time, ev.now]); }
fn handle_later(ev)  { state.log.push(["later", ev.event, ev.source, ev.time, ev.now]); }
"#;

#[test]
fn emitted_events_reach_subscribers_in_time_order() {
    let h = harness();
    // The subscriber first: events for an inactive script are dropped.
    h.load(&[("src", SRC), ("sub", SUB)]).unwrap();
    h.host.start(StartOptions::default()).unwrap();
    h.activate("sub");
    h.activate("src");
    h.adv(1.0);
    assert_eq!(
        h.state("sub")["log"],
        serde_json::json!([["ticked", "src.ticked", "src", 0.0, 0.0]])
    );
    h.adv(5.0);
    let log = h.state("sub")["log"].clone();
    assert_eq!(log[1], serde_json::json!(["later", "src.later", "src", 5.0, 5.0]));
    h.adv(60.0);
    assert_eq!(h.state("sub")["log"].as_array().unwrap().len(), 4);
    assert!(h.errors("sub").is_empty() && h.errors("src").is_empty());
}

#[test]
fn a_failed_run_publishes_nothing() {
    let h = harness();
    h.load(&[("src", SRC), ("sub", SUB)]).unwrap();
    h.host.start(StartOptions::default()).unwrap();
    h.store.write("src.fail", Value::Bool(true), Writer::Api).unwrap();
    super::activate_all(&h.host);
    h.settle();
    h.adv(10.0);
    assert_eq!(h.errors("src").len(), 1);
    assert_eq!(h.state("sub")["log"], serde_json::json!([]));
}

#[test]
fn a_script_receives_its_own_events_and_names_are_checked() {
    let h = harness();
    h.run(&[(
        "me",
        r#"on(every(100.0), "handle_tick");
           on(event("me.step"), "handle_step");
           state.steps = 0;
           fn handle_tick(ev) { emit("step"); }
           fn handle_step(ev) { state.steps += 1; if state.steps < 3 { emit("step"); } }"#,
    )]);
    h.adv(1.0);
    assert_eq!(h.state("me")["steps"], 3);

    let h = harness();
    for (src, err) in [
        (r#"on(event("nodot"), "h"); fn h(ev) {}"#, "\"<script>.<name>\" is expected"),
        (r#"on(event("a.B"), "h"); fn h(ev) {}"#, "\"<script>.<name>\" is expected"),
    ] {
        let e = h.load(&[("x", src)]).unwrap_err().to_string();
        assert!(e.contains(err), "{src}: {e}");
    }
    h.run(&[(
        "y",
        r#"on(every(100.0), "handle_tick"); fn handle_tick(ev) { emit("failed"); }"#,
    )]);
    h.adv(1.0);
    assert!(h.errors("y")[0].contains("reserved"), "{:?}", h.errors("y"));
}

#[test]
fn pending_events_survive_a_restart() {
    let h = harness();
    h.load(&[("src", SRC), ("sub", SUB)]).unwrap();
    h.host.start(StartOptions::default()).unwrap();
    h.activate("sub");
    h.activate("src");
    h.adv(2.0); // `later` (due at 5) is queued for `sub`
    let snap = h.host.snapshot();
    let queued: Vec<_> = snap.timers["sub"].iter().filter(|t| t.event.is_some()).collect();
    assert_eq!(queued.len(), 1);
    assert_eq!(queued[0].event.as_deref(), Some("src.later"));
    assert_eq!(queued[0].next_due_exp_s, 5.0);
    drop(h);

    let h = harness();
    h.load(&[("src", SRC), ("sub", SUB)]).unwrap();
    h.host
        .start(StartOptions { t_exp: 30.0, restore: Some(snap), ..Default::default() })
        .unwrap();
    h.settle();
    h.adv(1.0);
    let log = h.state("sub")["log"].clone();
    // Delivered at once after the resume, 25 s late (ev.now − ev.time).
    assert_eq!(log[1], serde_json::json!(["later", "src.later", "src", 5.0, 30.0]));
}
