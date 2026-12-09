//! The core never drops the bookkeeping of a hazardous output (HEAT, UV,
//! pump) without a confirmed off; otherwise it escalates to a controlled
//! power cycle (docs/SAFETY.md §6.7). Regression tests for REVIEW.md
//! B1, B2, B3, B5.

mod common;

use std::time::Duration;

use chibio_api::backend::{BackendError, PumpDrive};
use chibio_api::hal::{Controller, HalAdmin, OutputLevel, ReactorState};
use chibio_api::{Direction, Output, PumpId, Resource, Slot};
use common::*;

fn two() -> Rig {
    let r = rig(vec![
        (Slot::M0, MockReactor::new(ID0)),
        (Slot::M1, MockReactor::new(ID1)),
    ]);
    // Watchdog power model: a pin gap > 150 ms cuts every reactor's power.
    r.w().wd_trip = Some(ms(150));
    r
}

fn heat_on(r: &Rig, ttl: Duration) {
    let rx = r.hal.reactor(&id(ID0));
    let g = rx
        .acquire("dev/a", &[Resource::Output(Output::Heat)], Duration::from_secs(30))
        .unwrap();
    rx.set_outputs(g.lease, &[OutputLevel::new(Output::Heat, 0.3)], Some(ttl))
        .unwrap();
    assert_eq!(r.w().r(Slot::M0).out(Output::Heat), 0.3);
}

fn power_cycles(r: &Rig) -> u32 {
    r.w().wd_power_losses
}

#[test]
fn reactor_gone_with_heater_on_and_failed_off_is_power_cycled() {
    // B1: the probe misses a reactor whose chips still drive the heater, and
    // the all-off cannot reach it either.
    let r = two();
    heat_on(&r, ms(300));
    r.w().r(Slot::M0).present = false; // NACKs: probe → Empty, all_off fails
    r.hal.scan().unwrap();
    assert_eq!(
        r.hal.reactor(&id(ID0)).info().unwrap().state,
        ReactorState::Absent
    );
    // (The mock keeps the "hardware" output while unreachable.)
    assert_eq!(r.w().r(Slot::M0).out(Output::Heat), 0.3);
    assert!(
        eventually(ms(3000), || power_cycles(&r) == 1),
        "a controlled power cycle must follow"
    );
    assert_eq!(r.w().r(Slot::M0).out(Output::Heat), 0.0);
}

#[test]
fn unidentified_reactor_with_heater_on_gets_a_confirmed_all_off() {
    // B1 variant: the ID chip is dead but the PWM chip answers: the all-off
    // succeeds, so no power cycle is needed.
    let r = two();
    heat_on(&r, ms(300));
    r.w().r(Slot::M0).id = None;
    r.hal.scan().unwrap();
    assert!(eventually(ms(500), || r.w().r(Slot::M0).out(Output::Heat) == 0.0));
    std::thread::sleep(ms(800));
    assert_eq!(power_cycles(&r), 0);
    assert_eq!(r.hal.reactor(&id(ID1)).info().unwrap().boot_epoch, 1);
}

#[test]
fn reactor_gone_without_hazardous_outputs_needs_no_power_cycle() {
    let r = two();
    r.w().r(Slot::M0).present = false;
    r.hal.scan().unwrap();
    std::thread::sleep(ms(800));
    assert_eq!(power_cycles(&r), 0);
}

#[test]
fn fault_with_failed_all_off_is_power_cycled() {
    // B2: operations keep failing with the heater on; the device faults and
    // its all-off fails too.
    let r = two();
    heat_on(&r, ms(300));
    {
        let mut w = r.w();
        let m = w.r(Slot::M0);
        m.fail_next = 1000;
        m.fail_with = BackendError::Bus {
            detail: "NACK".into(),
        };
    }
    let rx = r.hal.reactor(&id(ID0));
    for _ in 0..6 {
        let _ = rx.read_temperatures();
    }
    assert!(matches!(
        rx.info().unwrap().state,
        ReactorState::Faulted { .. }
    ));
    assert!(eventually(ms(3000), || power_cycles(&r) == 1));
    assert_eq!(r.w().r(Slot::M0).out(Output::Heat), 0.0);
}

#[test]
fn jam_with_pump_running_is_power_cycled_although_emergency_off_succeeds() {
    // B5: the emergency off writes only the reactor PWM chip, not the pump
    // board, so a running pump needs a power cycle.
    let r = two();
    let rx = r.hal.reactor(&id(ID0));
    let g = rx
        .acquire("dev/a", &[Resource::Pump(PumpId::P1)], Duration::from_secs(30))
        .unwrap();
    rx.run_pump(g.lease, PumpId::P1, Direction::Forward, ms(300), None)
        .unwrap();
    assert_ne!(r.w().r(Slot::M0).pump(PumpId::P1), PumpDrive::Off);
    {
        let mut w = r.w();
        let m = w.r(Slot::M0);
        m.jam = true;
        m.emergency_ok = true;
    }
    let _ = rx.read_temperatures();
    assert_ne!(r.w().r(Slot::M0).pump(PumpId::P1), PumpDrive::Off);
    assert!(eventually(ms(3000), || power_cycles(&r) == 1));
    assert_eq!(r.w().r(Slot::M0).pump(PumpId::P1), PumpDrive::Off);
}

#[test]
fn reprobe_of_a_hot_jammed_slot_does_not_cancel_the_power_cycle() {
    // B3: a hot jammed slot with a failed emergency off has a power cycle
    // pending; a re-probe that now finds the slot empty (or unidentified)
    // must not drop it.
    let r = two();
    heat_on(&r, ms(500));
    r.w().r(Slot::M0).jam = true;
    let _ = r.hal.reactor(&id(ID0)).read_temperatures();
    {
        let mut w = r.w();
        let m = w.r(Slot::M0);
        m.jam = false;
        m.present = false; // re-probe → Empty; the chips may still heat
    }
    let _ = r.hal.reprobe_slot(Slot::M0);
    assert!(
        eventually(ms(3000), || power_cycles(&r) == 1),
        "the pending power cycle must still happen"
    );
    assert_eq!(r.w().r(Slot::M0).out(Output::Heat), 0.0);
}

#[test]
fn interlock_trip_after_a_slow_heater_write_is_not_undone() {
    // B6: `set_outputs` checks the interlock, releases the state lock for
    // the I2C write and records afterwards. Interlock reads run on the same
    // slot executor, so they queue behind the write; the trip that follows
    // (three high reads) must still end with the heater off and locked.
    let r = two();
    let rx = r.hal.reactor(&id(ID0));
    let g = rx
        .acquire("dev/b", &[Resource::Output(Output::Heat)], Duration::from_secs(30))
        .unwrap();
    rx.set_outputs(g.lease, &[OutputLevel::new(Output::Heat, 0.3)], Some(Duration::from_secs(5)))
        .unwrap();
    assert_eq!(r.w().r(Slot::M0).out(Output::Heat), 0.3);
    r.w().r(Slot::M0).ir = Ok(37.0);
    r.w().r(Slot::M0).slow_heat_write = Some(ms(500));
    let res = rx.set_outputs(g.lease, &[OutputLevel::new(Output::Heat, 0.3)], Some(Duration::from_secs(5)));
    r.w().r(Slot::M0).slow_heat_write = None;
    assert!(res.is_ok() || matches!(res, Err(chibio_api::hal::HalError::HeaterLocked { .. })), "{res:?}");
    assert!(eventually(ms(1500), || r.w().r(Slot::M0).out(Output::Heat) == 0.0));
    assert!(rx.info().unwrap().heater_lock.is_some());
    std::thread::sleep(ms(300));
    assert_eq!(r.w().r(Slot::M0).out(Output::Heat), 0.0);
}

#[test]
fn reprobe_that_identifies_a_hot_jammed_slot_whose_init_fails_keeps_the_power_cycle() {
    // CONCURRENCY-REVIEW.md C2: the re-probe reads the ID, but the init
    // fails; the pending power cycle must not be dropped.
    let r = two();
    heat_on(&r, ms(500));
    r.w().r(Slot::M0).jam = true;
    let _ = r.hal.reactor(&id(ID0)).read_temperatures();
    {
        let mut w = r.w();
        let m = w.r(Slot::M0);
        m.jam = false;
        m.init_fail = Some(BackendError::Bus {
            detail: "NACK".into(),
        });
        m.fail_next = 1000; // the all-off after the failed init fails too
    }
    let _ = r.hal.reprobe_slot(Slot::M0);
    assert!(
        eventually(ms(3000), || power_cycles(&r) == 1),
        "the pending power cycle must still happen"
    );
}

#[test]
fn reprobe_that_reinitialises_a_hot_jammed_slot_cancels_the_power_cycle() {
    let r = two();
    heat_on(&r, ms(500));
    r.w().r(Slot::M0).jam = true;
    let _ = r.hal.reactor(&id(ID0)).read_temperatures();
    r.w().r(Slot::M0).jam = false;
    let _ = r.hal.reprobe_slot(Slot::M0);
    assert_eq!(r.w().r(Slot::M0).out(Output::Heat), 0.0);
    std::thread::sleep(ms(1200));
    assert_eq!(power_cycles(&r), 0);
}

#[test]
fn all_off_queued_behind_a_job_that_jams_a_hot_slot_escalates() {
    // CONC-FIX review M4: the admin all-off drops the bookkeeping when it is
    // submitted; the job ahead of it then jams the slot and the jam path sees
    // nothing on. The skipped all-off must not report success, and the
    // heater that was on must be covered by the power cycle.
    let r = two();
    heat_on(&r, Duration::from_secs(5));
    r.w().r(Slot::M0).slow = Some(ms(150));
    std::thread::scope(|s| {
        let rx = r.hal.reactor(&id(ID0));
        let a = s.spawn(move || rx.read_temperatures());
        std::thread::sleep(ms(50));
        let b = s.spawn(|| r.hal.all_off(&id(ID0)));
        std::thread::sleep(ms(30));
        r.w().r(Slot::M0).jam = true;
        assert!(a.join().unwrap().is_err());
        let res = b.join().unwrap();
        assert!(res.is_err(), "the all-off did not run but reported {res:?}");
    });
    assert!(
        eventually(ms(8000), || power_cycles(&r) == 1),
        "the heater that was on must be covered by a power cycle"
    );
}

#[test]
fn long_uv_pulse_on_an_unreachable_slot_is_power_cycled_after_the_uv_ttl_cap() {
    // Review A4: the grace before the controlled power cycle of a pulsed
    // output was bounded by `max_pulse` (up to 1 h) instead of the output's
    // TTL cap. Here max_uv_ttl is 300 ms and the pulse 50 s: the cycle must
    // come within the cap (not after the pulse's own deadline).
    let mut cfg = fast_config();
    cfg.safety.max_uv_ttl = ms(300);
    let r = rig_with(
        vec![
            (Slot::M0, MockReactor::new(ID0)),
            (Slot::M1, MockReactor::new(ID1)),
        ],
        cfg,
        fast_options(),
    );
    r.w().wd_trip = Some(ms(150));
    let rx = r.hal.reactor(&id(ID0));
    let g = rx
        .acquire("dev/a", &[Resource::Output(Output::Uv)], Duration::from_secs(30))
        .unwrap();
    rx.pulse(g.lease, Output::Uv, 0.3, Duration::from_secs(50), None).unwrap();
    assert_eq!(r.w().r(Slot::M0).out(Output::Uv), 0.3);
    r.w().r(Slot::M0).present = false; // NACKs: probe → Empty, all_off fails
    r.hal.scan().unwrap();
    assert_eq!(r.w().r(Slot::M0).out(Output::Uv), 0.3, "the mock keeps the hardware output");
    assert!(
        eventually(ms(3000), || power_cycles(&r) == 1),
        "a controlled power cycle must follow within the UV TTL cap, not after the pulse's 50 s"
    );
    assert_eq!(r.w().r(Slot::M0).out(Output::Uv), 0.0);
}
