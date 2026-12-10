//! Limits, deadlines, failures, stop, containment.

use super::*;

const STEADY: &str = r#"own(["stir"]); on(every(10.0), "run"); state.n = 0;
fn run(ev) { state.n += 1; hw.stir.level = 0.5; }"#;

/// The script is still active, still owns `ns` and is healthy; its last run
/// failed with a message containing `want`.
fn assert_last_run_failed_but_active(h: &H, script: &str, ns: &str, want: &str) {
    let st = h.status(script);
    assert!(matches!(st.state, ScriptState::Idle | ScriptState::InHandler { .. }), "{:?}", st.state);
    let e = st.last_error.clone().unwrap_or_else(|| panic!("{script}: no last error"));
    assert!(e.message.contains(want), "{e:?}");
    assert!(h.healthy(script), "{st:?} {:?}", h.wedged.lock().unwrap());
    assert_eq!(h.store.owner_of(ns), Some(Owner::Script(script.into())));
}

#[test]
fn runaway_script_keeps_running_others_carry_on() {
    let h = harness();
    h.run(&[
        ("bad", r#"own(["heater"]); on(every(10.0), "run"); fn run(ev) { hw.heater.duty = 0.5; loop {} }"#),
        ("good", STEADY),
    ]);
    assert!(h.errors("bad")[0].contains("too many operations"), "{:?}", h.errors("bad"));
    h.adv(55.0);
    // Six runs, all failed: no permanent failure, no release, no reset.
    assert_eq!(h.errors("bad").len(), 6);
    assert_last_run_failed_but_active(&h, "bad", "heater", "too many operations");
    assert_eq!(h.f("hw.heater.duty"), 0.0); // the failed runs' writes were discarded
    assert!(!h.status("bad").timers.is_empty());
    assert_eq!(h.state("good")["n"], 6);
    assert!(h.healthy("good"));
    assert!(h.rec.events("script_deactivated").is_empty());
}

#[test]
fn hung_handler_is_terminated_at_its_deadline_and_runs_again() {
    let h = harness();
    h.run(&[
        ("hung", r#"own(["heater"]); on(every(30.0), "run"); state.x = 0;
                    fn run(ev) { hw.heater.duty = 0.2; state.x = 1; test_block(3600.0); }"#),
        ("good", STEADY),
    ]);
    h.adv(29.0);
    assert!(!h.failed("hung"));
    assert!(h.healthy("hung"));
    h.adv(1.0);
    assert_last_run_failed_but_active(&h, "hung", "heater", "exceeded its deadline of 30 s");
    assert_eq!(h.state("hung")["x"], 0); // rolled back
    assert_eq!(h.state("good")["n"], 4);
    // Invoked again at its next timer.
    h.adv(31.0);
    assert_eq!(h.errors("hung").len(), 2, "{:?}", h.errors("hung"));
    assert_eq!(h.state("good")["n"], 7);
    assert!(h.wedged.lock().unwrap().is_empty());
}

/// A handler blocked while the run is paused (HAL down) is not failed for
/// overrunning; its deadline moves out by the length of the pause.
#[test]
fn handler_deadlines_are_suspended_while_paused() {
    let h = harness();
    h.run(&[(
        "hung",
        r#"own(["heater"]); on(every(30.0), "run"); state.x = 0;
           fn run(ev) { hw.heater.duty = 0.2; state.x = 1; test_block(3600.0); }"#,
    )]);
    h.adv(10.0);
    h.host.pause();
    h.adv(100.0);
    assert!(!h.failed("hung"), "{:?}", h.status("hung").last_error);
    h.host.resume();
    h.settle();
    // 20 s of the 30 s were left when the pause began: they run from here.
    h.adv(19.0);
    assert!(!h.failed("hung"));
    h.adv(1.0);
    assert_last_run_failed_but_active(&h, "hung", "heater", "exceeded its deadline of 30 s");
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
    assert!(h.active("t"));
    assert_eq!(h.state("t")["caught"], 0);
}

#[test]
fn failing_script_stays_active_and_recovers_with_its_next_good_run() {
    let h = harness();
    h.run(&[
        ("f", r#"own(["pump1"]); option("fail", #{ default: true }); on(every(10.0), "run");
                 fn run(ev) { hw.pump1.rate = 0.1; if f.fail { throw "boom"; } }"#),
        ("good", STEADY),
    ]);
    h.adv(50.0);
    assert_eq!(h.errors("f").len(), 6);
    assert_last_run_failed_but_active(&h, "f", "pump1", "boom");
    let err = h.status("f").last_error.unwrap();
    assert_eq!(err.handler.as_deref(), Some("run"));
    assert_eq!(err.line, Some(2));
    assert!(!h.status("f").timers.is_empty(), "a failing script keeps its timers");
    assert_eq!(h.status("f").last_run.map(|r| r.ok), Some(false));
    assert!(h.rec.events("script_deactivated").is_empty());
    // The active set is unchanged by failures, so a restart re-activates it.
    let snap = h.host.snapshot();
    assert!(snap.active.contains(&"f".to_string()));
    h.host.stop();
    h.host
        .start(StartOptions { t_exp: h.host.t_exp(), restore: Some(snap), ..Default::default() })
        .unwrap();
    h.settle();
    assert!(h.active("f"));
    assert_eq!(h.store.owner_of("pump1"), Some(Owner::Script("f".into())));
    // The next successful run clears the diagnostic.
    h.set_api("f.fail", false);
    h.adv(10.0);
    assert!(!h.failed("f"), "{:?}", h.status("f").last_error);
    assert_eq!(h.f("hw.pump1.rate"), 0.1);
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
           fn run(ev) { state.n += 1; hw.heater.duty = 0.3; if state.n > 0 { test_block(50.0); } }"#,
    )]);
    h.adv(10.0);
    assert_eq!(h.state("s")["n"], 0); // still in the handler
    h.host.stop();
    assert_eq!(h.status("s").state, ScriptState::Loaded);
    assert_eq!(h.state("s")["n"], 0);
    assert_eq!(h.store.owner_of("heater"), Some(Owner::None));
    assert_eq!(h.f("hw.heater.duty"), 0.0);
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
/// 3 s of real time) overruns the handler's deadline (1 s): the monitor
/// reports the failure at once and the owner is unhealthy while the thread
/// is stuck (the outputs are no longer renewed); with a stall limit of 1.5 s
/// the call cannot be cancelled, which is a wedged script (the process would
/// restart: the hook). When the call returns the run ends as failed, the
/// script is still active and healthy again.
#[test]
fn wedged_native_call_is_reported_then_the_process_restarts() {
    use chibio_clock::SystemClock;
    let clock = SystemClock::shared();
    let safety = SafetyConfig::default();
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
    let wedged: Arc<std::sync::Mutex<Vec<String>>> = Arc::default();
    let w2 = wedged.clone();
    let host = ScriptHost::new(
        RuntimeEnv::new(store.clone(), clock, health.clone())
            .with_hardware(hw)
            .with_limits(Limits { stall: Duration::from_millis(1500), ..Limits::default() })
            .with_wedged(Arc::new(move |what| w2.lock().unwrap().push(what.to_string()))),
    );
    host.load(&[(
        "w".into(),
        r#"own(["heater"]); on(every(1.0), "run"); fn run(ev) { hw.heater.duty = 0.1; measure_od_raw(1); }"#.into(),
    )])
    .unwrap();
    host.start(StartOptions::default()).unwrap();
    host.activate("w").unwrap();
    let t0 = std::time::Instant::now();
    let owner = Owner::Script("w".into());
    // The deadline (1 s): reported, owner unhealthy, still active and owning.
    while host.status()[0].last_error.is_none() {
        assert!(t0.elapsed() < Duration::from_secs(20), "not reported in time");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(t0.elapsed() >= Duration::from_millis(900));
    assert!(host.status()[0].last_error.clone().unwrap().message.contains("exceeded its deadline"));
    while health.is_healthy(&owner) {
        assert!(t0.elapsed() < Duration::from_secs(20), "owner still healthy");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert_eq!(store.owner_of("heater"), Some(owner.clone()));
    if t0.elapsed() < Duration::from_millis(2200) {
        assert!(wedged.lock().unwrap().is_empty());
    }
    // 1.5 s past the deadline: wedged.
    while wedged.lock().unwrap().is_empty() {
        assert!(t0.elapsed() < Duration::from_secs(20), "not wedged in time");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(wedged.lock().unwrap()[0].contains("cannot be terminated"));
    // The call returns: the script lives on and is healthy again.
    while !health.is_healthy(&owner) {
        assert!(t0.elapsed() < Duration::from_millis(5000), "never healthy again");
        std::thread::sleep(Duration::from_millis(20));
    }
    assert!(matches!(host.status()[0].state, ScriptState::Idle | ScriptState::InHandler { .. }));
    assert_eq!(store.owner_of("heater"), Some(owner));
    host.stop(); // waits for the wedged call to return
}
