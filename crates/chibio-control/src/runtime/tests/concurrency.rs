//! Concurrency regressions of the script host (CONCURRENCY-REVIEW.md C5, C7,
//! C15, C17 and the script-liveness check). They use the virtual clock and
//! ordering assertions, not wall-clock bounds.

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;

use chibio_api::control::HandlerRun;
use chibio_api::vars::Value;

use super::*;

/// Real-time bound for "eventually" polls (generous: it only matters when the
/// code under test is broken).
const POLL: Duration = Duration::from_secs(10);

/// Runs a closure when dropped (also on a failing assertion), so that helper
/// threads end and a failing test does not hang in `thread::scope`.
struct OnDrop<F: FnMut()>(F);

impl<F: FnMut()> Drop for OnDrop<F> {
    fn drop(&mut self) {
        (self.0)()
    }
}

fn until(what: &str, mut f: impl FnMut() -> bool) {
    let t0 = std::time::Instant::now();
    while !f() {
        assert!(t0.elapsed() < POLL, "timed out waiting for: {what}");
        thread::sleep(Duration::from_millis(2));
    }
}

// ---- C5 ---------------------------------------------------------------------

/// Time shifts of +3600 s arrive while 2 s handlers fire and schedule
/// `after(1)` one-shots: no handler may see a gap (`missed`), the one-shot
/// fires exactly one second after its handler.
#[test]
fn shift_is_atomic_with_timer_evaluation() {
    let h = harness();
    h.run(&[(
        "t",
        r#"on(every(2.0), "run"); state.runs = 0; state.laters = 0; state.missed = 0;
           fn run(ev) { state.runs += 1; state.missed += ev.missed; on(after(1.0), "later"); }
           fn later(ev) { state.laters += 1; state.missed += ev.missed; }"#,
    )]);
    let stop = AtomicBool::new(false);
    thread::scope(|sc| {
        sc.spawn(|| {
            while !stop.load(Ordering::SeqCst) {
                h.host.shift_exp_time(3600.0);
                thread::sleep(Duration::from_micros(200));
            }
        });
        let _end = OnDrop(|| stop.store(true, Ordering::SeqCst));
        for k in 1..=400 {
            h.adv(1.0);
            // After k s: `run` fired at 0, 2, .. and `later` at 1, 3, ..
            assert!(!h.failed("t"), "script failed at {k} s: {:?}", h.status("t").state);
            let s = h.state("t");
            let (runs, laters) = (s["runs"].as_i64().unwrap(), s["laters"].as_i64().unwrap());
            assert_eq!(runs, k / 2 + 1, "runs at {k} s");
            assert_eq!(laters, (k + 1) / 2, "laters at {k} s");
            assert_eq!(s["missed"], 0, "a handler saw a gap at {k} s");
        }
    });
}

// ---- C17: snapshot ------------------------------------------------------------

/// Every snapshot holds the state of the last commit together with exactly the
/// `after` timers of the commits it contains.
#[test]
fn snapshot_is_atomic_with_commit_and_after_timers() {
    let h = harness();
    h.run(&[(
        "t",
        r#"on(every(1.0), "run"); state.n = 0; state.big = [];
           for i in 0..200 { state.big.push(i); }
           fn run(ev) { state.n += 1; on(after(100000.0), "later"); }
           fn later(ev) {}"#,
    )]);
    let stop = AtomicBool::new(false);
    thread::scope(|sc| {
        let snappers: Vec<_> = (0..3)
            .map(|_| {
                sc.spawn(|| {
                    let mut bad = Vec::new();
                    let mut n_snaps = 0;
                    while !stop.load(Ordering::SeqCst) {
                        let snap = h.host.snapshot();
                        n_snaps += 1;
                        let n = snap.states["t"]["n"].as_i64().unwrap();
                        let pending =
                            snap.timers["t"].iter().filter(|t| t.period_s.is_none()).count();
                        // `run` fired n times at 0, 1, ..: one one-shot per commit.
                        if n != pending as i64 {
                            bad.push((n, pending));
                        }
                    }
                    (bad, n_snaps)
                })
            })
            .collect();
        let _end = OnDrop(|| stop.store(true, Ordering::SeqCst));
        for _ in 0..1500 {
            h.adv(1.0);
        }
        stop.store(true, Ordering::SeqCst);
        for t in snappers {
            let (bad, n) = t.join().unwrap();
            assert!(bad.is_empty(), "inconsistent snapshots (state n, timers): {bad:?} of {n}");
        }
    });
}

// ---- review A1: lock order status -> timers ----------------------------------

/// A commit with `emit` (which takes every script's `timers` lock and must
/// read the `failed` flags, i.e. `status`, only before that) against
/// concurrent `status()` calls (`status` then `timers`). The old order was an
/// AB-BA deadlock. A watchdog (real time, generous) turns a hang into a
/// failure; the workload runs on its own thread so that the hung threads do
/// not block the test.
#[test]
fn commit_with_emit_does_not_deadlock_against_status() {
    let (tx, rx) = std::sync::mpsc::channel();
    thread::spawn(move || {
        let h = harness();
        h.run(&[
            (
                "src",
                r#"on(every(1.0), "run"); state.n = 0;
                   fn run(ev) { state.n += 1; emit("a"); emit("b"); emit("c"); }"#,
            ),
            ("sub", r#"on(event("src.a"), "h"); state.n = 0; fn h(ev) { state.n += 1; }"#),
            ("idle", r#"on(every(1000.0), "h"); fn h(ev) {}"#),
        ]);
        let stop = AtomicBool::new(false);
        thread::scope(|sc| {
            for _ in 0..3 {
                sc.spawn(|| {
                    while !stop.load(Ordering::SeqCst) {
                        let _ = h.host.status();
                    }
                });
            }
            let _end = OnDrop(|| stop.store(true, Ordering::SeqCst));
            for _ in 0..3000 {
                h.adv(1.0);
            }
        });
        assert_eq!(h.state("src")["n"], 3001);
        let _ = tx.send(());
    });
    rx.recv_timeout(Duration::from_secs(60))
        .expect("deadlock: commits with emit against status() hung (or the run failed)");
}

// ---- C7 -----------------------------------------------------------------------

const SLOW: &str = r#"on(every(1.0), "run"); fn run(ev) { measure_od_raw(16); }"#;
const HEATER: &str = r#"own(["heater"]); on(every(1.0), "run"); fn run(ev) { heater.duty = 0.3; }"#;

/// `stop()` releases script B's heater before script A (inside a long
/// measurement, which needs virtual time to finish) has unwound.
#[test]
fn stop_releases_ownership_before_joining_slow_scripts() {
    let h = harness();
    h.run(&[("a", SLOW), ("b", HEATER)]);
    assert_eq!(h.f("heater.duty"), 0.3);
    thread::scope(|sc| {
        let _end = OnDrop(|| h.clock.set_auto_advance(true));
        let stopper = sc.spawn(|| h.host.stop());
        until("heater released by stop()", || h.f("heater.duty") == 0.0);
        // Time has not advanced: `a` is still inside its measurement, so the
        // stop is still joining it.
        assert!(!stopper.is_finished());
        assert_eq!(h.store.owner_of("heater"), Some(Owner::None));
        h.clock.set_auto_advance(true);
    });
    assert!(!h.host.is_running());
}

/// An activation that arrives while a deactivation is still waiting for the
/// script's handler (inside a HAL call) must not have its ownership released
/// by that deactivation.
#[test]
fn activation_during_deactivation_keeps_its_ownership() {
    let h = harness();
    h.run(&[("a", SLOW), ("b", HEATER)]);
    thread::scope(|sc| {
        let _end = OnDrop(|| h.clock.set_auto_advance(true));
        let off = sc.spawn(|| h.host.deactivate("b", "user").unwrap());
        off.join().unwrap();
        // `a` is inside its measurement and stays so; `b` is off at once.
        assert_eq!(h.store.owner_of("heater"), Some(Owner::None));
        h.host.activate("b").unwrap();
        assert_eq!(h.store.owner_of("heater"), Some(Owner::Script("b".into())));
    });
    assert_eq!(h.store.owner_of("heater"), Some(Owner::Script("b".into())));
}

// ---- C15 ----------------------------------------------------------------------

#[test]
fn spawn_failure_leaves_no_threads_and_no_ownership() {
    let h = harness();
    h.load(&[
        ("a", HEATER),
        ("b", r#"own(["stir"]); on(every(1.0), "run"); fn run(ev) { stir.level = 0.5; }"#),
    ])
    .unwrap();
    let base = h.clock.participant_count();
    // `start` spawns the monitor (0).
    {
        *h.host.fail_spawn.lock().unwrap() = Some(0);
        let e = h.host.start(StartOptions::default()).unwrap_err();
        assert!(format!("{e:?}").contains("injected"), "{e:?}");
        assert!(!h.host.is_running());
        h.settle();
        assert_eq!(h.clock.participant_count(), base, "{}", h.clock.describe());
    }
    // A failing script thread at activation: nothing is owned afterwards.
    h.host.start(StartOptions::default()).unwrap();
    h.settle();
    let base = h.clock.participant_count();
    *h.host.fail_spawn.lock().unwrap() = Some(0);
    let e = h.host.activate("a").unwrap_err();
    assert!(format!("{e:?}").contains("injected"), "{e:?}");
    h.settle();
    assert_eq!(h.clock.participant_count(), base, "{}", h.clock.describe());
    assert_eq!(h.store.owner_of("heater"), Some(Owner::None));
    assert_eq!(h.status("a").state, ScriptState::Inactive);
    // The host is still usable.
    h.activate("a");
    assert_eq!(h.f("heater.duty"), 0.3);
}

// ---- script liveness (REVIEW.md D3) --------------------------------------------

/// A recorder that runs `on_finish` (on the script thread) at the end of the
/// first handler run of script `w`.
struct Hooked {
    inner: Arc<MemoryRecorder>,
    first: AtomicBool,
    on_finish: Box<dyn Fn() + Send + Sync>,
}

impl Recorder for Hooked {
    fn sample(&self, source: &str, values: BTreeMap<String, Value>) {
        self.inner.sample(source, values)
    }
    fn event(&self, source: &str, event: &str, data: serde_json::Value) {
        self.inner.event(source, event, data)
    }
    fn run_finished(&self, script: &str, run: &HandlerRun) {
        if script == "w" && self.first.swap(false, Ordering::SeqCst) {
            (self.on_finish)();
        }
        self.inner.run_finished(script, run)
    }
}

fn hooked(on_finish: impl Fn(&Arc<dyn Clock>) + Send + Sync + 'static) -> H {
    harness_rec(Limits::default(), true, move |inner, clock| {
        Arc::new(Hooked {
            inner,
            first: AtomicBool::new(true),
            on_finish: Box::new(move || on_finish(&clock)),
        })
    })
}

fn failed_error(h: &H, script: &str) -> String {
    match h.status(script).state {
        ScriptState::Failed { error } => error,
        s => panic!("{script} not failed: {s:?}"),
    }
}

#[test]
fn script_thread_that_ends_unexpectedly_is_failed_and_released() {
    // The panic ends the script thread outside a handler.
    let h = hooked(|_| panic!("injected script thread panic"));
    h.run(&[
        ("w", HEATER),
        ("good", r#"on(every(10.0), "run"); state.n = 0; fn run(ev) { state.n += 1; }"#),
    ]);
    h.settle();
    assert!(failed_error(&h, "w").contains("ended unexpectedly"));
    assert!(!h.healthy("w"));
    assert_eq!(h.store.owner_of("heater"), Some(Owner::None));
    assert_eq!(h.f("heater.duty"), 0.0);
    assert!(!h.failed("good"));
}

#[test]
fn script_thread_stalled_outside_a_handler_is_failed_and_released() {
    // The thread sleeps (on the virtual clock) after its handler, outside
    // any handler deadline.
    let h = hooked(|clock| clock.sleep(Duration::from_secs(3600)));
    h.run(&[("w", HEATER)]);
    h.adv(25.0);
    assert!(!h.failed("w"));
    h.adv(10.0);
    assert!(failed_error(&h, "w").contains("no progress"));
    assert!(!h.healthy("w"));
    assert_eq!(h.store.owner_of("heater"), Some(Owner::None));
    assert_eq!(h.f("heater.duty"), 0.0);
}
