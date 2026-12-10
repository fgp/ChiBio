//! Conditions (docs/controlscripts.md, "Conditions"): `condition`,
//! `hold`, `release`, `on(released(..))`.

use super::*;

/// Emits `o.go` at 1 s and then every minute; logs the releases.
const OWNER: &str = r#"
condition("go");
on(after(1.0), "handle_go");
on(event("o.again"), "handle_go");
on(released("go"), "handle_released");
state.log = [];
fn handle_go(info) { emit("go", 7); emit_after(60.0, "again"); }
fn handle_released(info) { state.log.push(now()); }
"#;

/// Holds `o.go` for 10 s and lets go after `$S`.
fn holder(secs: f64) -> String {
    format!(
        r#"on(event("o.go"), "handle_go");
           state.n = 0;
           fn handle_go(info, x) {{
               state.n += x;
               hold("o.go", 10.0);
               on(after({secs:?}), "handle_end");
           }}
           fn handle_end(info) {{ release("o.go"); }}"#
    )
}

fn warnings(h: &H, script: &str) -> usize {
    h.rec
        .events(chibio_api::data::events::SCRIPT_LOG)
        .iter()
        .filter(|(s, d)| s == script && d["message"].as_str().unwrap_or("").contains("has expired"))
        .count()
}

fn log(h: &H) -> Vec<f64> {
    h.state("o")["log"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect()
}

fn run(scripts: &[(&str, &str)]) -> H {
    let h = harness();
    h.run(scripts);
    h
}

#[test]
fn released_at_once_when_nobody_holds() {
    let listen = r#"on(event("o.go"), "fire"); state.n = 0; fn fire(info) { state.n += 1; }"#;
    for scripts in [vec![("o", OWNER)], vec![("o", OWNER), ("l", listen)]] {
        let h = run(&scripts);
        h.adv(130.0);
        assert_eq!(log(&h), [1.0, 61.0, 121.0]);
        assert!(h.errors("o").is_empty(), "{:?}", h.errors("o"));
    }
}

/// `released` waits for handlers that are still running: they may yet hold.
#[test]
fn released_waits_for_the_handlers_of_the_event() {
    let slow = r#"on(event("o.go"), "fire"); fn fire(info) { test_block(3.0); hold("o.go", 9.0); on(after(8.0), "end"); }
                  fn end(info) { release("o.go"); }"#;
    let limits = Limits { max_run: Duration::from_secs(100), ..Limits::default() };
    let h = harness_with(limits, true);
    h.run(&[("o", OWNER), ("s", slow)]);
    h.adv(8.5);
    assert!(log(&h).is_empty(), "{:?}", log(&h));
    h.adv(5.0);
    // (The release counts from the start of the run that held: 1 + 8.)
    assert_eq!(log(&h), [9.0]);
}

#[test]
fn released_when_the_last_holder_lets_go() {
    let (a, b) = (holder(3.0), holder(6.5));
    let h = run(&[("o", OWNER), ("a", &a), ("b", &b)]);
    h.adv(7.0);
    assert!(log(&h).is_empty());
    h.adv(1.0);
    assert_eq!(log(&h), [7.5]);
    h.adv(60.0);
    assert_eq!(log(&h), [7.5, 67.5]);
    assert_eq!(h.state("a")["n"], 14);
    assert_eq!(warnings(&h, "a") + warnings(&h, "b"), 0);
}

#[test]
fn a_hold_expires() {
    // `a` lets go only after its deadline.
    let a = holder(30.0);
    let h = run(&[("o", OWNER), ("a", &a)]);
    h.adv(50.0);
    assert_eq!(log(&h), [11.0]);
    assert_eq!(warnings(&h, "a"), 1);
    assert!(h.errors("a").is_empty());
}

#[test]
fn a_hold_can_be_extended() {
    let a = r#"on(event("o.go"), "fire");
               fn fire(info)   { hold("o.go", 5.0); on(after(4.0), "more"); on(after(20.0), "late"); }
               fn more(info) { hold("o.go", 10.0); }
               fn late(info) { hold("o.go", 10.0); }"#;
    let h = run(&[("o", OWNER), ("a", a)]);
    h.adv(50.0);
    assert_eq!(log(&h), [15.0]); // 1 + 4 + 10
    // An expired hold cannot be extended.
    assert!(h.errors("a")[0].contains("only possible in a handler of that condition"), "{:?}", h.errors("a"));
}

#[test]
fn a_failed_run_neither_holds_nor_releases() {
    let a = r#"on(event("o.go"), "fire"); fn fire(info) { hold("o.go", 10.0); throw "x"; }"#;
    let h = run(&[("o", OWNER), ("a", a)]);
    h.adv(5.0);
    assert_eq!(log(&h), [1.0]);

    let a = r#"on(event("o.go"), "fire"); fn fire(info) { hold("o.go", 10.0); on(after(1.0), "end"); }
               fn end(info) { release("o.go"); throw "x"; }"#;
    let h = run(&[("o", OWNER), ("a", a)]);
    h.adv(20.0);
    assert_eq!(log(&h), [11.0]);
}

#[test]
fn a_deactivated_holder_lets_go() {
    let a = holder(9.0);
    let h = run(&[("o", OWNER), ("a", &a)]);
    h.adv(4.0);
    h.host.deactivate("a", "user").unwrap();
    h.settle();
    assert_eq!(log(&h), [4.0]);
}

/// A hold of a condition that its owner's deactivation ended does not hold
/// the next one.
#[test]
fn a_reactivated_owner_starts_afresh() {
    let a = r#"on(event("o.go"), "fire"); state.n = 0;
               fn fire(info) { state.n += 1; if state.n == 1 { hold("o.go", 100.0); } }"#;
    let h = run(&[("o", OWNER), ("a", a)]);
    h.adv(2.0);
    h.host.deactivate("o", "user").unwrap();
    h.adv(1.0);
    h.activate("o");
    h.adv(2.0);
    assert_eq!(log(&h), [4.0]);
}

#[test]
fn emitting_a_held_condition_is_an_error() {
    let a = r#"on(event("o.go"), "fire"); state.n = 0;
               fn fire(info) { state.n += 1; if state.n == 1 { hold("o.go", 70.0); } }"#;
    let o = OWNER.replace("emit(\"go\", 7); emit_after(60.0, \"again\");", "emit(\"go\");")
        + "on(every(30.0), \"handle_go\");";
    let h = run(&[("a", a), ("o", &o)]);
    h.adv(62.0); // emitted at 0 (held to 70); 1, 30 and 60 fail
    assert_eq!(h.errors("o").len(), 3, "{:?}", h.errors("o"));
    assert!(h.errors("o")[0].contains("condition o.go has not been released yet"));
    h.adv(40.0);
    assert_eq!(log(&h), [70.0, 90.0]);
}

#[test]
fn a_condition_can_be_emitted_with_a_delay() {
    let o = r#"condition("go"); on(after(1.0), "start"); on(released("go"), "end"); state.log = [];
               fn start(info) { emit_after(5.0, "go", 1); }
               fn end(info) { state.log.push(now()); }"#;
    let h = run(&[("o", o)]);
    h.adv(20.0);
    assert_eq!(log(&h), [6.0]);
    let a = holder(2.0);
    let h = run(&[("o", o), ("a", &a)]);
    h.adv(20.0);
    assert_eq!(log(&h), [8.0]);
}

/// A hold runs out during a pause as well; what it released is handled after.
#[test]
fn a_hold_expires_during_a_pause() {
    let a = holder(30.0);
    let h = run(&[("o", OWNER), ("a", &a)]);
    h.adv(5.0);
    h.host.pause();
    h.adv(15.0);
    assert!(log(&h).is_empty());
    h.host.resume();
    h.settle();
    assert_eq!(log(&h), [20.0]);
}

/// After a restart the holds are gone (what they waited for may be lost
/// too), and the condition is released at once.
#[test]
fn a_restart_releases() {
    let a = holder(9.0);
    let h = run(&[("o", OWNER), ("a", &a)]);
    h.adv(4.0);
    let snap = h.host.snapshot();
    drop(h);
    let h = harness();
    h.load(&[("o", OWNER), ("a", &a)]).unwrap();
    h.host.start(StartOptions { t_exp: 5.0, restore: Some(snap), clock_unconfirmed: false }).unwrap();
    h.adv(30.0);
    assert_eq!(log(&h), [5.0]);
    h.adv(40.0); // and the next one works
    assert_eq!(log(&h), [5.0, 70.0]);
    assert!(h.errors("o").is_empty() && h.errors("a").is_empty());
}

#[test]
fn misuse_is_refused() {
    let h = harness();
    for (src, want) in [
        (r#"condition("x");"#, "on(released(\"x\"), ..) is missing"),
        (r#"on(released("x"), "h"); fn h(info) {}"#, "no such condition"),
        (r#"condition("x"); condition("x");"#, "declared twice"),
        (r#"condition("failed");"#, "not a valid event name"),
        (r#"condition("x"); on(released("t.x"), "h"); fn h(info) {}"#, "short name"),
    ] {
        let e = h.load(&[("t", src)]).unwrap_err().to_string();
        assert!(e.contains(want), "{src}: {e}");
    }
    let owner = r#"condition("x"); own(["pump1"]); on(released("x"), "h"); on(after(1.0), "h"); on(event("t.plain"), "p");
                   fn h(info) { CALL } fn p(info) { hold("t.plain", 1.0); }"#;
    for (call, want) in [
        (r#"hold("t.x", 1.0)"#, "only possible in a handler"),
        (r#"hold("t.x", 0)"#, "seconds must be"),
        (r#"emit("plain")"#, "only possible in a handler"), // in `p`
        (r#"condition("y")"#, "top level"),
        (r#"pump_run("pump1", 1.0, #{ done: "x" })"#, "is a condition"),
        (r#"emit("x"); emit("x")"#, "has not been released"),
    ] {
        let h = run(&[("t", &owner.replace("CALL", call))]);
        h.adv(2.0);
        let e = h.errors("t");
        assert!(e.first().is_some_and(|m| m.contains(want)), "{call}: {e:?}");
    }
}
