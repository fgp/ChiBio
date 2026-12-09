//! Limits, deadlines, failures, stop, containment.

use super::*;

const STEADY: &str = r#"own(["stir"]); on(every(10.0), "run"); state.n = 0;
fn run(ev) { state.n += 1; stir.level = 0.5; }"#;

fn assert_failed_and_released(h: &H, script: &str, ns: &str, want: &str) {
    let st = h.status(script);
    match &st.state {
        ScriptState::Failed { error } => assert!(error.contains(want), "{error}"),
        s => panic!("{script} not failed: {s:?}"),
    }
    assert!(!h.healthy(script));
    assert_eq!(h.store.owner_of(ns), Some(Owner::None));
    let failed = h.rec.events(chibio_api::data::events::SCRIPT_FAILED);
    assert!(failed.iter().any(|(src, d)| src == "runtime" && d["script"] == script));
}

#[test]
fn runaway_script_fails_others_carry_on() {
    let h = harness();
    h.run(&[
        ("bad", r#"own(["heater"]); on(every(10.0), "run"); fn run(ev) { heater.duty = 0.5; loop {} }"#),
        ("good", STEADY),
    ]);
    assert!(h.errors("bad")[0].contains("too many operations"), "{:?}", h.errors("bad"));
    h.adv(25.0);
    assert_failed_and_released(&h, "bad", "heater", "3 consecutive failed runs");
    assert_eq!(h.f("heater.duty"), 0.0); // released → reset to the safe value
    assert_eq!(h.state("good")["n"], 3);
    assert!(h.healthy("good"));
    h.adv(20.0);
    assert_eq!(h.state("good")["n"], 5);
    assert_eq!(h.rec.events(chibio_api::data::events::SCRIPT_FAILED).len(), 1);
}

#[test]
fn hung_handler_fails_at_its_deadline() {
    let h = harness();
    h.run(&[
        ("hung", r#"own(["heater"]); on(every(30.0), "run"); state.x = 0;
                    fn run(ev) { heater.duty = 0.2; state.x = 1; test_block(3600.0); }"#),
        ("good", STEADY),
    ]);
    h.adv(29.0);
    assert!(!h.failed("hung"));
    assert!(h.healthy("hung"));
    h.adv(1.0);
    assert_failed_and_released(&h, "hung", "heater", "exceeded its deadline of 30 s");
    assert_eq!(h.state("hung")["x"], 0); // rolled back
    assert_eq!(h.state("good")["n"], 4);
    h.adv(100.0);
    assert_eq!(h.state("good")["n"], 14);
}

/// A handler blocked while the run is paused (HAL down) is not failed for
/// overrunning; its deadline moves out by the length of the pause. Fails on
/// the old code (failed at 30 s, in the middle of the pause).
#[test]
fn handler_deadlines_are_suspended_while_paused() {
    let h = harness();
    h.run(&[(
        "hung",
        r#"own(["heater"]); on(every(30.0), "run"); state.x = 0;
           fn run(ev) { heater.duty = 0.2; state.x = 1; test_block(3600.0); }"#,
    )]);
    h.adv(10.0);
    h.host.pause();
    h.adv(100.0);
    assert!(!h.failed("hung"), "{:?}", h.status("hung").state);
    h.host.resume();
    h.settle();
    // 20 s of the 30 s were left when the pause began: they run from here.
    h.adv(19.0);
    assert!(!h.failed("hung"));
    h.adv(1.0);
    assert_failed_and_released(&h, "hung", "heater", "exceeded its deadline of 30 s");
}

#[test]
fn try_catch_cannot_swallow_termination() {
    let h = harness();
    h.run(&[(
        "t",
        r#"on(every(10.0), "run"); state.caught = 0;
           fn run(ev) { try { test_block(100.0); } catch { state.caught += 1; } state.caught += 10; }"#,
    )]);
    h.adv(10.0);
    assert!(h.failed("t"));
    assert_eq!(h.state("t")["caught"], 0);
}

#[test]
fn failing_script_fails_after_three_and_stays_failed() {
    let h = harness();
    h.run(&[
        ("f", r#"own(["pump1"]); on(every(10.0), "run"); fn run(ev) { pump1.rate = 0.1; throw "boom"; }"#),
        ("good", STEADY),
    ]);
    h.adv(10.0);
    assert_eq!(h.status("f").consecutive_failures, 2);
    assert!(h.healthy("f"));
    h.adv(10.0);
    assert_failed_and_released(&h, "f", "pump1", "boom");
    let err = h.status("f").last_error.unwrap();
    assert_eq!(err.handler.as_deref(), Some("run"));
    assert_eq!(err.line, Some(1));
    assert!(h.status("f").timers.is_empty(), "a failed script is inactive");
    h.adv(50.0);
    assert_eq!(h.errors("f").len(), 3);
    // Failure persists across a restore …
    let snap = h.host.snapshot();
    assert!(snap.failed.contains_key("f"));
    h.host.stop();
    h.host
        .start(StartOptions {
            t_exp: h.host.t_exp(),
            restore: Some(snap.clone()),
            ..Default::default()
        })
        .unwrap();
    h.settle();
    assert!(h.failed("f"));
    assert_ne!(h.store.owner_of("pump1"), Some(Owner::Script("f".into())));
    // … until the run is stopped and started without it.
    h.host.stop();
    let mut s2 = snap;
    s2.failed.clear();
    h.host
        .start(StartOptions {
            t_exp: h.host.t_exp(),
            restore: Some(s2),
            ..Default::default()
        })
        .unwrap();
    h.settle();
    // Not in the active set (it had failed): activating it again clears the
    // failure; its first run fails once more.
    assert!(!h.failed("f"));
    assert_eq!(h.status("f").state, ScriptState::Inactive);
    h.activate("f");
    assert!(!h.failed("f"));
    assert_eq!(h.status("f").consecutive_failures, 1);
}

#[test]
fn panics_in_native_functions_are_contained() {
    let h = harness();
    h.reactor.set_spectrum_fn(|_| panic!("driver bug"));
    h.run(&[("p", r#"on(every(10.0), "run"); state.n = 0; fn run(ev) { state.n += 1; measure_od_raw(1); }"#)]);
    let e = h.errors("p");
    assert!(e[0].contains("(panic in a native function): driver bug"), "{e:?}");
    assert_eq!(h.state("p")["n"], 0);
}

#[test]
fn stop_interrupts_sleep_and_discards_uncommitted_state() {
    let h = harness();
    h.run(&[(
        "s",
        r#"own(["heater"]); on(every(100.0), "run"); state.n = 0;
           fn run(ev) { state.n += 1; heater.duty = 0.3; if state.n > 0 { test_block(50.0); } }"#,
    )]);
    h.adv(10.0);
    assert_eq!(h.state("s")["n"], 0); // still in the handler
    h.host.stop();
    assert_eq!(h.status("s").state, ScriptState::Loaded);
    assert_eq!(h.state("s")["n"], 0);
    assert_eq!(h.store.owner_of("heater"), Some(Owner::None));
    assert_eq!(h.f("heater.duty"), 0.0);
    assert!(h.errors("s").is_empty()); // a stop is not a failure
    assert_eq!(h.now(), 10.0);
}

#[test]
fn state_size_limit_fails_the_run() {
    let limits = Limits {
        max_state_bytes: 100,
        ..Limits::default()
    };
    let h = harness_with(limits, true);
    h.run(&[(
        "s",
        r#"on(every(10.0), "run"); state.l = [];
           fn run(ev) { for i in 0..50 { state.l.push(i); } }"#,
    )]);
    assert!(h.errors("s")[0].contains("more than the limit of 100"));
    assert_eq!(h.state("s")["l"], serde_json::json!([]));
}

#[test]
fn call_depth_and_collection_limits() {
    let h = harness();
    h.run(&[
        ("d", r#"on(every(10.0), "run"); fn r(n) { r(n + 1) } fn run(ev) { r(0); }"#),
        ("c", r#"on(every(10.0), "run"); fn run(ev) { let a = []; for i in 0..20000 { a.push(i); } }"#),
    ]);
    assert!(!h.errors("d").is_empty());
    assert!(!h.errors("c").is_empty());
}

/// A native call wedged in Rust (here: a HAL call that does not return for
/// 3 s of real time) is caught by the monitor on the real clock.
#[test]
fn wedged_native_call_fails_through_the_monitor() {
    use chibio_clock::SystemClock;
    let clock = SystemClock::shared();
    let safety = SafetyConfig::test();
    let store = Store::new(clock.clone(), &safety);
    declare_standard(
        &store,
        &safety,
        &DeviceFacts {
            id: "dev1".into(),
            slot: "M0".into(),
            led_version: 1,
            boot_epoch: 1,
        },
    )
    .unwrap();
    let reactor = MockReactor::new();
    reactor.set_spectrum_fn(|r| {
        std::thread::sleep(Duration::from_secs(3));
        vec![1; r.bands.len()]
    });
    let health = HealthRegistry::new();
    let ad = RawAdapters::new(
        store.clone(),
        reactor.clone(),
        clock.clone(),
        health.clone(),
        AdapterConfig::from_safety(&safety),
    );
    let hw = Hardware::new(reactor, store.clone(), clock.clone(), ad);
    let host = ScriptHost::new(RuntimeEnv::new(store.clone(), clock, health.clone()).with_hardware(hw));
    host.load(&[(
        "w".into(),
        r#"own(["heater"]); on(every(1.0), "run"); fn run(ev) { heater.duty = 0.1; measure_od_raw(1); }"#.into(),
    )])
    .unwrap();
    host.start(StartOptions::default()).unwrap();
    host.activate("w").unwrap();
    let t0 = std::time::Instant::now();
    while !matches!(host.status()[0].state, ScriptState::Failed { .. }) {
        assert!(t0.elapsed() < Duration::from_millis(2500), "not failed in time");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(t0.elapsed() >= Duration::from_millis(900));
    assert!(!health.is_healthy(&Owner::Script("w".into())));
    assert_eq!(store.owner_of("heater"), Some(Owner::None));
    host.stop(); // waits for the wedged call to return
}
