//! Per-script activation (docs/UI-BACKEND.md B1): the activation check,
//! self-deactivation, `persist` / `state` / `persist: false` memory.

use super::*;
use chibio_api::control::ControlError;

const CHECKED: &str = r#"
option("ok", #{ default: false });
own(["stir"]);
on(activate, "check");
on(every(10.0), "tick");
fn check(ev) { if !chk.ok { throw "not ready: set ok"; } }
fn tick(ev) { stir.level = 0.3; }
"#;

#[test]
fn the_activation_check_refuses_and_changes_nothing() {
    let h = harness();
    h.load(&[("chk", CHECKED)]).unwrap();
    h.host.start(StartOptions::default()).unwrap();
    match h.host.activate("chk") {
        Err(ControlError::Script { script, message }) => {
            assert_eq!(script, "chk");
            assert!(message.contains("not ready: set ok"), "{message}");
        }
        e => panic!("{e:?}"),
    }
    assert_eq!(h.status("chk").state, ScriptState::Inactive);
    assert_eq!(h.store.owner_of("stir"), Some(Owner::None));
    assert!(h.rec.events("script_activated").is_empty());
    // Options are writable while the script is inactive.
    h.set_api("chk.ok", true);
    h.activate("chk");
    assert_eq!(h.store.owner_of("stir"), Some(Owner::Script("chk".into())));
    assert_eq!(h.f("stir.level"), 0.3);
    assert_eq!(h.rec.events("script_activated").len(), 1);
}

/// The check is read-only: hardware, writes, `emit`, `state` and `persist`
/// are refused (the activation fails with the error, nothing changes).
#[test]
fn the_activation_check_is_read_only() {
    for (what, body) in [
        ("a raw write", "stir.level = 0.5;"),
        ("an export write", "c.x = 1.0;"),
        ("a state write", "state.n = 1;"),
        ("a persist write", "persist.m = 1;"),
        ("emit", "emit(\"hello\");"),
        ("a measurement", "measure_od_raw(1);"),
        ("a temperature read", "read_temperatures();"),
        ("record", "record(#{ a: 1.0 });"),
    ] {
        let src = format!(
            r#"export("x", #{{ default: 0.0 }}); own(["stir"]); state.n = 0; persist.m = 0;
               on(activate, "check"); on(every(10.0), "tick");
               fn check(ev) {{ {body} }} fn tick(ev) {{ }}"#
        );
        let h = harness();
        h.load(&[("c", &src)]).unwrap();
        h.host.start(StartOptions::default()).unwrap();
        let e = h.host.activate("c").unwrap_err();
        assert!(matches!(e, ControlError::Script { .. }), "{what}: {e:?}");
        assert_eq!(h.status("c").state, ScriptState::Inactive, "{what}");
        assert_eq!(h.store.owner_of("stir"), Some(Owner::None), "{what}");
        assert_eq!(h.f("stir.level"), 0.0, "{what}");
        assert_eq!(h.f("c.x"), 0.0, "{what}");
    }
    // Reading is fine (variables, now()).
    let h = harness();
    h.load(&[(
        "c",
        r#"on(activate, "check"); on(every(10.0), "tick");
           fn check(ev) { let t = now(); let o = temp.ir; }
           fn tick(ev) { }"#,
    )])
    .unwrap();
    h.host.start(StartOptions::default()).unwrap();
    h.activate("c");
    assert_eq!(h.status("c").state, ScriptState::Idle);
}

/// A resume restores the active set without running the check again.
#[test]
fn resume_does_not_run_the_activation_check() {
    let src = r#"on(activate, "check"); on(every(10.0), "tick");
        persist.n = 0;
        fn check(ev) { if now() > 50.0 { throw "too late"; } }
        fn tick(ev) { persist.n += 1; }"#;
    let h = harness();
    h.load(&[("c", src)]).unwrap();
    h.host.start(StartOptions::default()).unwrap();
    h.activate("c");
    h.adv(25.0);
    let snap = h.host.snapshot();
    assert_eq!(snap.active, vec!["c".to_string()]);
    drop(h);

    let h = harness();
    h.load(&[("c", src)]).unwrap();
    h.host
        .start(StartOptions { t_exp: 100.0, restore: Some(snap), ..Default::default() })
        .unwrap();
    h.settle();
    // Active again although the check would refuse now …
    assert_eq!(h.host.active_scripts(), vec!["c".to_string()]);
    assert!(h.state("c")["n"].as_i64().unwrap() >= 4);
    // … while a fresh activation is refused.
    h.host.deactivate("c", "user").unwrap();
    assert!(matches!(h.host.activate("c"), Err(ControlError::Script { .. })));
}

#[test]
fn self_deactivation_commits_the_run_first() {
    let h = harness();
    h.run(&[(
        "s",
        r#"own(["stir"]); on(every(10.0), "tick"); persist.n = 0;
           fn tick(ev) { persist.n += 1; stir.level = 0.4; if persist.n >= 2 { deactivate(); } }"#,
    )]);
    h.adv(25.0);
    assert_eq!(h.state("s")["n"], 2, "the last run's state is committed");
    assert_eq!(h.status("s").state, ScriptState::Inactive);
    assert_eq!(h.store.owner_of("stir"), Some(Owner::None));
    assert_eq!(h.f("stir.level"), 0.0, "outputs go safe");
    assert!(h.errors("s").is_empty());
    let off = h.rec.events("script_deactivated");
    assert_eq!(off.len(), 1);
    assert_eq!(off[0].1["by"], "self");
    // Nothing runs any more.
    h.adv(60.0);
    assert_eq!(h.state("s")["n"], 2);
}

const MEMORY: &str = r#"
export("shown", #{ default: 0, persist: false });
export("kept", #{ default: 0 });
persist.p = 0;
state.s = 0;
on(every(10.0), "tick");
fn tick(ev) {
    persist.p += 1; state.s += 1;
    m.shown = state.s; m.kept = persist.p;
}
"#;

#[test]
fn deactivation_keeps_persist_and_resets_state_and_non_persistent_exports() {
    let h = harness();
    h.run(&[("m", MEMORY)]);
    h.adv(25.0);
    let st = h.state("m");
    assert_eq!((st["p"].as_i64(), st["s"].as_i64()), (Some(3), Some(3)));
    assert_eq!((h.f("m.shown"), h.f("m.kept")), (3.0, 3.0));
    // `persist: false` is not checkpointed.
    assert!(!h.host.snapshot().values.contains_key(&"m.shown".parse().unwrap()));
    assert!(h.host.snapshot().values.contains_key(&"m.kept".parse().unwrap()));

    h.host.deactivate("m", "user").unwrap();
    let st = h.state("m");
    assert_eq!((st["p"].as_i64(), st["s"].as_i64()), (Some(3), Some(0)));
    assert_eq!((h.f("m.shown"), h.f("m.kept")), (0.0, 3.0));

    h.activate("m");
    let st = h.state("m");
    assert_eq!((st["p"].as_i64(), st["s"].as_i64()), (Some(4), Some(1)));
    assert_eq!(h.f("m.shown"), 1.0);

    // Every cause resets: a failure too.
    let h = harness();
    h.run(&[(
        "f",
        r#"state.s = 0; persist.p = 0; on(every(10.0), "tick");
           fn tick(ev) { persist.p += 1; state.s += 1; if persist.p >= 2 { throw "boom"; } }"#,
    )]);
    h.adv(70.0);
    assert!(h.failed("f"));
    let st = h.state("f");
    assert_eq!(st["s"], 0, "a failure resets state");
}

#[test]
fn resume_restores_both_maps() {
    let h = harness();
    h.run(&[("m", MEMORY)]);
    h.adv(25.0);
    let snap = h.host.snapshot();
    assert_eq!(snap.states["m"]["p"], 3);
    assert_eq!(snap.states["m"]["s"], 3);
    drop(h);

    let h = harness();
    h.load(&[("m", MEMORY)]).unwrap();
    h.host
        .start(StartOptions { t_exp: 25.0, restore: Some(snap), ..Default::default() })
        .unwrap();
    h.settle();
    h.adv(6.0); // the next run is due at 30
    let st = h.state("m");
    // The run executed on top of the restored values.
    assert_eq!((st["p"].as_i64(), st["s"].as_i64()), (Some(4), Some(4)));
    // `persist: false` started from its default (and was then rewritten).
    assert_eq!(h.f("m.shown"), 4.0);
}

#[test]
fn a_name_belongs_to_one_map() {
    let h = harness();
    let e = h.load(&[("x", "state.a = 0; persist.a = 0;")]).unwrap_err();
    assert!(format!("{e:?}").contains("already declared"), "{e:?}");
    // And one map does not see the other's fields.
    h.load(&[(
        "y",
        r#"state.a = 0; persist.b = 0; on(every(10.0), "t"); fn t(ev) { state.b = 1; }"#,
    )])
    .unwrap();
    h.host.start(StartOptions::default()).unwrap();
    h.activate("y");
    assert!(h.errors("y")[0].contains("state.b is not declared"), "{:?}", h.errors("y"));
}

const SRC: &str = r#"
on(every(60.0), "handle_tick");
fn handle_tick(ev) { emit("ticked"); emit_after(5.0, "later"); }
"#;
const SUB: &str = r#"
on(event("src.ticked"), "handle_ticked");
on(event("src.later"), "handle_later");
persist.log = [];
fn handle_ticked(ev) { persist.log.push("ticked"); }
fn handle_later(ev)  { persist.log.push("later"); }
"#;

#[test]
fn events_for_inactive_scripts_are_dropped() {
    let h = harness();
    h.load(&[("src", SRC), ("sub", SUB)]).unwrap();
    h.host.start(StartOptions::default()).unwrap();
    // Only `src` is active: its events go nowhere.
    h.activate("src");
    h.adv(1.0);
    assert!(h.state("sub")["log"].as_array().unwrap().is_empty());
    // `sub` on: it sees the next tick (t = 60) …
    h.activate("sub");
    h.adv(60.0);
    assert_eq!(h.state("sub")["log"], serde_json::json!(["ticked"]));
    // … and not the queued `later` of a tick after it was switched off.
    h.host.deactivate("sub", "user").unwrap();
    h.adv(70.0);
    h.activate("sub");
    h.adv(10.0);
    assert_eq!(h.state("sub")["log"], serde_json::json!(["ticked"]), "no stale event");
}
