//! Concurrency review (docs/CONCURRENCY-REVIEW.md): C8, C9, C17 (`temp.age`).

use super::*;

/// C8: one re-initialisation reported by several threads in the wrong order
/// (6, then a stale 5, then 6 again) re-applies once and doses once.
#[test]
fn out_of_order_boot_epoch_reports_reapply_once() {
    let h = harness();
    let o = h.script("a", &["stir", "pump1"]);
    h.set("stir.level", 0.5, &o);
    h.set("pump1.rate", 0.5, &o);
    let first = h.step();
    assert_eq!(pumps(&first).len(), 1);
    // Reported by the adapter thread, then a stale report from another
    // thread, then the new one again; the adapter steps in between.
    let mut doses = 0;
    let mut stir_writes = 0;
    for epoch in [6, 5, 6, 6, 5] {
        h.ad.observe_boot_epoch(epoch);
        let c = h.step();
        doses += pumps(&c).len();
        stir_writes += outs(&c).len();
    }
    assert_eq!(doses, 1, "one dose for one re-initialisation");
    assert_eq!(stir_writes, 1, "one re-apply");
    assert_eq!(h.ad.status().boot_epoch, Some(6), "a stale report is ignored");
    // A HAL restart (epoch counts from 1 again) is announced by `force_reapply`.
    h.ad.force_reapply();
    assert_eq!(h.ad.status().boot_epoch, None);
    h.ad.observe_boot_epoch(1);
    let c = h.step();
    assert_eq!(outs(&c).len(), 1);
    h.ad.observe_boot_epoch(2);
    assert!(!outs(&h.step()).is_empty(), "later bumps are seen again");
}

/// C9: a release whose outcome is unknown is retried; the output does not
/// stay on until the lease expires.
#[test]
fn failed_release_is_retried() {
    let h = harness();
    let o = h.script("a", &["stir"]);
    h.set("stir.level", 0.5, &o);
    h.step();
    assert_eq!(h.reactor.live_leases(), 1);
    h.reactor.fail_next(
        "release",
        HalError::Timeout {
            message: "test".into(),
        },
    );
    assert!(h.store.release("stir", &o));
    let c = h.step();
    assert_eq!(count(&c, |c| matches!(c, Call::Release { .. })), 1, "{c:?}");
    assert_eq!(h.reactor.live_leases(), 1, "the HAL never saw the release");
    assert!(h.ad.status().errors.contains_key("release"));
    // Retried at the next pass (retry interval 2 s).
    h.advance(2.5);
    let c = h.step();
    assert_eq!(count(&c, |c| matches!(c, Call::Release { .. })), 1, "{c:?}");
    assert_eq!(h.reactor.live_leases(), 0);
    assert!(!h.ad.status().errors.contains_key("release"));
    // Nothing left to retry.
    h.advance(10.0);
    assert_eq!(count(&h.step(), |c| matches!(c, Call::Release { .. })), 0);
}

/// C9: the retries are bounded.
#[test]
fn release_retries_are_bounded() {
    let h = harness();
    let o = h.script("a", &["stir"]);
    h.set("stir.level", 0.5, &o);
    h.step();
    for _ in 0..20 {
        h.reactor.fail_next(
            "release",
            HalError::Timeout {
                message: "test".into(),
            },
        );
    }
    h.store.release("stir", &o);
    let mut releases = 0;
    for _ in 0..20 {
        releases += count(&h.step(), |c| matches!(c, Call::Release { .. }));
        h.advance(2.5);
    }
    assert_eq!(releases, MAX_RELEASE_ATTEMPTS as usize);
}

/// C17: `temp.age` written by the adapter step and by an on-demand reading
/// never ends up stale-high: the store always agrees with the sampler. (A
/// stress test: it can only fail, not be forced to.)
#[test]
fn temp_age_is_never_overtaken_by_a_stale_write() {
    let h = harness();
    h.step();
    let stop = std::sync::atomic::AtomicBool::new(false);
    std::thread::scope(|s| {
        s.spawn(|| {
            // The adapter thread: time moves on, the age is recomputed.
            while !stop.load(Ordering::SeqCst) {
                h.advance(2.0);
                h.ad.update_age(h.clock.now());
            }
        });
        // Stops the other thread even if an assertion below panics.
        struct Stop<'a>(&'a std::sync::atomic::AtomicBool);
        impl Drop for Stop<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::SeqCst);
            }
        }
        let _stop = Stop(&stop);
        for _ in 0..5000 {
            // An API reading: the age drops to zero.
            h.ad.read_temperatures().unwrap();
            // Whenever the sampler lock is free, the store agrees with it.
            let s = h.ad.sampler.lock().unwrap();
            let Value::Float(age) = h.store.get("temp.age").unwrap() else {
                panic!("temp.age is not a float")
            };
            assert_eq!(age, s.last_age, "the store disagrees with the sampler");
        }
    });
}
