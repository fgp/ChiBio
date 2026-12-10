//! Named events between scripts (docs/controlscripts.md, "Events and handlers"): `emit`,
//! `emit_after`, `on(event(..))`.

use super::*;

const SRC: &str = r#"
on(every(60.0), "handle_tick");
option("fail", #{ default: false });
state.n = 0;
fn handle_tick(info) {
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
fn handle_ticked(info) { state.log.push(["ticked", info.event, info.source, info.time, now()]); }
fn handle_later(info)  { state.log.push(["later", info.event, info.source, info.time, now()]); }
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
           fn handle_tick(info) { emit("step"); }
           fn handle_step(info) { state.steps += 1; if state.steps < 3 { emit("step"); } }"#,
    )]);
    h.adv(1.0);
    assert_eq!(h.state("me")["steps"], 3);

    let h = harness();
    for (src, err) in [
        (r#"on(event("nodot"), "h"); fn h(info) {}"#, "\"<script>.<name>\" is expected"),
        (r#"on(event("a.B"), "h"); fn h(info) {}"#, "\"<script>.<name>\" is expected"),
    ] {
        let e = h.load(&[("x", src)]).unwrap_err().to_string();
        assert!(e.contains(err), "{src}: {e}");
    }
    h.run(&[(
        "y",
        r#"on(every(100.0), "handle_tick"); fn handle_tick(info) { emit("failed"); }"#,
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
    // Delivered at once after the resume, 25 s late (now() − info.time).
    assert_eq!(log[1], serde_json::json!(["later", "src.later", "src", 5.0, 30.0]));
}

/// Events and one-shots carry arguments. Each subscriber gets its own copy
/// of as many as its handler takes; they wait in the checkpoint with the event.
const ARGS: &str = r#"
on(after(0.0), "handle_start");
on(event("src.full"), "handle_full");
on(event("src.full"), "handle_plain");
on(event("src.full"), "handle_one");
on(event("src.empty"), "handle_one");
on(event("src.late"), "handle_one");
state.log = [];
fn handle_start(info, x) {
    state.log.push(["start", x]);
    emit("full", #{ a: 1, b: [2.0, "x", true, ()] }, 5);
    emit("empty");
    emit_after(10.0, "late", "later");
    on(after(20.0), "handle_shot", 7, 8, 9, 10);
    on(after(30.0), "handle_shot");
}
fn handle_full(info, m, n) { state.log.push([info.event, m, n]); m.a = 2; }
fn handle_plain(info) { state.log.push(["plain", info.event]); }
fn handle_one(info, x) { state.log.push([info.event, x]); }
fn handle_shot(info, a, b, c, d) { state.log.push(["shot", info.time, a, b, c, d]); }
"#;

#[test]
fn events_and_one_shots_carry_arguments() {
    let h = harness();
    h.run(&[("src", ARGS)]);
    h.adv(1.0);
    // The pending ones survive a restart with their arguments.
    let snap = h.host.snapshot();
    let json = serde_json::to_string(&snap.timers).unwrap();
    let snap = RestoreData { timers: serde_json::from_str(&json).unwrap(), ..snap };
    assert!(h.errors("src").is_empty(), "{:?}", h.errors("src"));
    drop(h);
    let h = harness();
    h.load(&[("src", ARGS)]).unwrap();
    h.host.start(StartOptions { t_exp: 1.0, restore: Some(snap), clock_unconfirmed: false }).unwrap();
    h.settle();
    h.adv(40.0);
    assert!(h.errors("src").is_empty(), "{:?}", h.errors("src"));
    assert_eq!(
        h.state("src")["log"],
        serde_json::json!([
            ["start", null],
            ["src.full", { "a": 1, "b": [2.0, "x", true, null] }, 5],
            ["plain", "src.full"],
            ["src.full", { "a": 1, "b": [2.0, "x", true, null] }],
            ["src.empty", null],
            ["src.late", "later"],
            ["shot", 20.0, 7, 8, 9, 10],
            ["shot", 30.0, null, null, null, null],
        ])
    );
}

#[test]
fn event_arguments_reach_other_scripts() {
    let h = harness();
    h.load(&[
        ("src", r#"on(after(1.0), "fire"); fn fire(info) { emit("x", #{ od: 0.5 }); }"#),
        ("sub", r#"on(event("src.x"), "got"); state.od = 0.0; fn got(info, m) { state.od = m.od; }"#),
    ])
    .unwrap();
    h.host.start(StartOptions::default()).unwrap();
    super::activate_all(&h.host);
    h.adv(2.0);
    assert_eq!(h.state("sub")["od"], 0.5);
}

#[test]
fn event_arguments_are_checked() {
    for (call, want) in [
        (r#"emit("x", || 1)"#, "not plain data"),
        (r#"emit("x", 0.0 / 0.0)"#, "not a finite number"),
        (r#"let s = "0123456789"; for i in 0..11 { s += s; } emit("x", s)"#, "at most 16384"),
        (r#"own_pulse(#{ args: [1] })"#, "args go with the event"),
        (r#"own_pulse(#{ done: "x", args: 1 })"#, "args must be an array"),
        (r#"own_pulse(#{ done: "x", args: [1, 2, 3, 4, 5] })"#, "at most 4 arguments"),
    ] {
        let h = harness();
        let src = format!(
            r#"own(["led_d"]); on(every(60.0), "run"); fn run(info) {{ {call}; }}
               fn own_pulse(o) {{ pulse("led_d", 0.1, 1.0, o); }}"#
        );
        h.run(&[("t", &src)]);
        let e = h.errors("t");
        assert!(e.first().is_some_and(|m| m.contains(want)), "{call}: {e:?}");
    }
    // At the top level there are no arguments, and a handler takes at most 4.
    for (src, want) in [
        (r#"on(after(1.0), "a", 5); fn a(info, d) {}"#, "only allowed in a handler"),
        (r#"on(after(1.0), "a"); fn a(info, p, q, r, s, t) {}"#, "must take the parameter info"),
        (r#"on(after(1.0), "a"); fn a() {}"#, "must take the parameter info"),
    ] {
        let e = harness().load(&[("t", src)]).unwrap_err();
        assert!(format!("{e:?}").contains(want), "{e:?}");
    }
}

/// `now()` is the time of the run: it does not move while the handler runs,
/// and one-shots and events count from it.
#[test]
fn time_stands_still_during_a_run() {
    let limits = Limits { max_run: Duration::from_secs(100), ..Limits::default() };
    let h = harness_with(limits, true);
    h.run(&[(
        "t",
        r#"on(after(1.0), "run"); on(event("t.x"), "x"); state.log = [];
           fn run(info) {
               let a = now();
               let w = wall_now();
               test_block(5.0);
               state.log.push([a, now(), wall_now() - w, info.time]);
               emit("x");
               on(after(2.0), "shot");
               on(after(8.0), "shot");
           }
           fn x(info) { state.log.push(["x", info.time, now()]); }
           fn shot(info) { state.log.push(["shot", info.time, now()]); }"#,
    )]);
    h.adv(20.0);
    assert!(h.errors("t").is_empty(), "{:?}", h.errors("t"));
    assert_eq!(
        h.state("t")["log"],
        serde_json::json!([
            [1.0, 1.0, 0, 1.0],
            ["x", 1.0, 6.0],
            ["shot", 3.0, 6.0],
            ["shot", 9.0, 9.0],
        ])
    );
}
