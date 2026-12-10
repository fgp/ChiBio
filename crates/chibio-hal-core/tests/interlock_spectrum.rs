//! Thermal interlock, IR glitch filter and atomic spectrum measurements
//! (docs/hal.md, "Thermal interlock" and "Atomic measurements"). Every heating test checks the test profile.

mod common;

use std::time::Duration;

use chibio_api::hal::{Controller, HalAdmin, HalError, OutputLevel, Reactor, SpectrumRequest};
use chibio_api::safety::{HeaterLockReason, SafetyProfile};
use chibio_api::{Band, Led, Output, Resource, Slot};
use common::*;

const LEDA: Output = Output::Led(Led::A);
const LEDB: Output = Output::Led(Led::B);
const LEDC: Output = Output::Led(Led::C);

fn lv(o: Output, l: f64) -> OutputLevel {
    OutputLevel::new(o, l)
}

fn heat_rig(ir: f64) -> (Rig, std::sync::Arc<dyn Reactor>, chibio_api::LeaseId) {
    let mut m = MockReactor::new(ID0);
    m.ir = Ok(ir);
    let r = rig(vec![(Slot::M0, m)]);
    assert_eq!(
        r.hal.health().unwrap().safety.profile,
        SafetyProfile::Test,
        "heating tests need the test profile"
    );
    let rx = r.hal.reactor(&id(ID0));
    let g = rx
        .acquire(
            "dev/thermostat",
            &[Resource::Output(Output::Heat)],
            Duration::from_secs(30),
        )
        .unwrap();
    (r, rx, g.lease)
}

fn set_ir(r: &Rig, v: Result<f64, chibio_api::backend::BackendError>) {
    r.w().r(Slot::M0).ir = v;
}

fn heat(rx: &dyn Reactor, lease: chibio_api::LeaseId) -> Result<(), HalError> {
    rx.set_outputs(
        lease,
        &[lv(Output::Heat, 0.3)],
        Some(Duration::from_secs(5)),
    )
}

fn locked(rx: &dyn Reactor) -> Option<HeaterLockReason> {
    rx.info().unwrap().heater_lock.map(|l| l.reason)
}

#[test]
fn over_temperature_cutoff_lock_and_auto_unlock() {
    let (r, rx, lease) = heat_rig(34.0);
    heat(&*rx, lease).unwrap();
    assert_eq!(r.w().r(Slot::M0).out(Output::Heat), 0.3);
    // The interlock reads IR on its own while heating.
    assert!(eventually(ms(500), || r
        .w()
        .calls(Slot::M0)
        .contains(&Call::ReadTemp(chibio_api::backend::TempSensor::Ir))));
    set_ir(&r, Ok(36.5));
    assert!(
        eventually(ms(600), || r.w().r(Slot::M0).out(Output::Heat) == 0.0),
        "cut-off"
    );
    assert!(
        matches!(locked(&*rx), Some(HeaterLockReason::OverTemperature { cutoff_c, .. }) if cutoff_c == 36.0)
    );
    assert!(matches!(
        heat(&*rx, lease),
        Err(HalError::HeaterLocked { .. })
    ));
    rx.set_outputs(lease, &[lv(Output::Heat, 0.0)], None)
        .expect("HEAT = 0 always succeeds");
    // 35 °C is not below cut-off − 2: stays locked.
    set_ir(&r, Ok(35.0));
    std::thread::sleep(ms(400));
    assert!(locked(&*rx).is_some());
    set_ir(&r, Ok(33.5));
    assert!(
        eventually(ms(600), || locked(&*rx).is_none()),
        "auto-unlock on fresh cool readings"
    );
    heat(&*rx, lease).unwrap();
}

#[test]
fn no_trip_without_ir_reads() {
    // No stale-reading rule: failed IR reads never trip, however long.
    let (r, rx, lease) = heat_rig(25.0);
    set_ir(
        &r,
        Err(chibio_api::backend::BackendError::Bus {
            detail: "IR NACK".into(),
        }),
    );
    heat(&*rx, lease).unwrap();
    // Several times the old 400 ms test-config stale limit (6 s in
    // production); the TTL (5 s) is renewed meanwhile.
    for _ in 0..8 {
        std::thread::sleep(ms(250));
        heat(&*rx, lease).unwrap();
    }
    assert_eq!(r.w().r(Slot::M0).out(Output::Heat), 0.3);
    assert!(locked(&*rx).is_none());
    assert!(
        rx.info().unwrap().state == chibio_api::hal::ReactorState::Ready,
        "IR failures alone do not fault the reactor"
    );
}

#[test]
fn implausible_values_do_not_trip() {
    let (r, rx, lease) = heat_rig(25.0);
    heat(&*rx, lease).unwrap();
    std::thread::sleep(ms(250));
    for v in [31.0, -5.0] {
        set_ir(&r, Ok(v)); // jump / out of the old plausible range
        std::thread::sleep(ms(400));
        assert!(locked(&*rx).is_none(), "{v}");
        assert_eq!(r.w().r(Slot::M0).out(Output::Heat), 0.3, "{v}");
    }
}

#[test]
fn over_temperature_needs_three_consecutive_reads() {
    let (r, rx, lease) = heat_rig(33.0);
    heat(&*rx, lease).unwrap();
    std::thread::sleep(ms(250));
    // Two high reads (interval 100 ms), then a good read at the cut-off
    // resets the count.
    r.w().r(Slot::M0).ir_script.extend([Ok(36.5), Ok(36.5), Ok(36.0)]);
    std::thread::sleep(ms(700));
    assert!(r.w().r(Slot::M0).ir_script.is_empty(), "script consumed");
    assert!(locked(&*rx).is_none(), "1-2 high reads do not trip");
    assert_eq!(r.w().r(Slot::M0).out(Output::Heat), 0.3);
    // Failed and glitch reads in between neither count nor reset.
    r.w().r(Slot::M0).ir_script.extend([
        Ok(36.5),
        Err(chibio_api::backend::BackendError::Bus { detail: "x".into() }),
        Ok(36.5),
        Ok(1037.0),
    ]);
    std::thread::sleep(ms(700));
    assert!(locked(&*rx).is_none());
    set_ir(&r, Ok(36.5));
    assert!(eventually(ms(600), || r.w().r(Slot::M0).out(Output::Heat) == 0.0));
    assert!(locked(&*rx).is_some());
}

#[test]
fn ir_glitch_filter_returns_previous_value() {
    let (r, rx, lease) = heat_rig(25.0);
    let t = rx.read_temperatures().unwrap();
    assert_eq!(
        (t.internal, t.external, t.ir, t.ir_glitch),
        (Some(22.0), Some(21.0), Some(25.0), false)
    );
    r.w().r(Slot::M0).ir_script.push_back(Ok(1037.0));
    let t = rx.read_temperatures().unwrap();
    assert_eq!((t.ir, t.ir_glitch), (Some(25.0), true));
    // A single glitch while heating is a failed read, not a trip.
    heat(&*rx, lease).unwrap();
    r.w().r(Slot::M0).ir_script.push_back(Ok(1037.0));
    std::thread::sleep(ms(300));
    assert!(locked(&*rx).is_none());
    assert_eq!(r.w().r(Slot::M0).out(Output::Heat), 0.3);
}

#[test]
fn read_temperatures_fails_only_if_all_fail_and_internal_loss_faults() {
    let mut m = MockReactor::new(ID0);
    m.external = Err(chibio_api::backend::BackendError::Bus { detail: "x".into() });
    let r = rig(vec![(Slot::M0, m)]);
    let rx = r.hal.reactor(&id(ID0));
    let t = rx.read_temperatures().unwrap();
    assert_eq!(
        (t.internal.is_some(), t.external, t.ir.is_some()),
        (true, None, true)
    );
    // Internal thermometer gone while IR answers → Faulted at once.
    r.w().r(Slot::M0).internal = Err(chibio_api::backend::BackendError::NoDevice {
        detail: "0x18 NACK".into(),
    });
    assert!(matches!(
        rx.read_temperatures(),
        Err(HalError::Faulted {
            reason: chibio_api::hal::FaultReason::InternalThermometer { .. },
            ..
        })
    ));
    assert!(
        r.w().calls(Slot::M0).contains(&Call::AllOff),
        "best-effort all-off on fault"
    );
}

#[test]
fn no_latch_and_admin_reset_still_works() {
    let (r, rx, lease) = heat_rig(33.0);
    for k in 1..=5 {
        heat(&*rx, lease).unwrap();
        std::thread::sleep(ms(150));
        set_ir(&r, Ok(36.5));
        assert!(eventually(ms(1000), || locked(&*rx).is_some()), "trip {k}");
        set_ir(&r, Ok(33.0));
        assert!(eventually(ms(1000), || locked(&*rx).is_none()), "auto-clear {k}");
    }
    // Early clear by the admin call.
    heat(&*rx, lease).unwrap();
    set_ir(&r, Ok(36.5));
    assert!(eventually(ms(1000), || locked(&*rx).is_some()));
    assert!(
        matches!(
            r.hal.reset_heater_lock(&id(ID0)),
            Err(HalError::HeaterLocked { .. })
        ),
        "condition must hold"
    );
    set_ir(&r, Ok(33.0));
    r.hal.reset_heater_lock(&id(ID0)).unwrap();
    assert!(locked(&*rx).is_none());
    r.hal.reset_heater_lock(&id(ID0)).unwrap();
    heat(&*rx, lease).unwrap();
}

#[test]
fn heating_refused_when_last_readings_above_cutoff() {
    let (_r, rx, lease) = heat_rig(36.5);
    for _ in 0..3 {
        rx.read_temperatures().unwrap();
    }
    assert!(matches!(
        heat(&*rx, lease),
        Err(HalError::HeaterLocked { .. })
    ));
}

// ---------------------------------------------------------------------------
// Spectrum
// ---------------------------------------------------------------------------

fn spectrum_rig() -> (Rig, std::sync::Arc<dyn Reactor>, chibio_api::LeaseId) {
    let r = rig(vec![(Slot::M0, MockReactor::new(ID0))]);
    let rx = r.hal.reactor(&id(ID0));
    let g = rx
        .acquire(
            "dev/a",
            &[Resource::Output(LEDA), Resource::Output(LEDC)],
            Duration::from_secs(30),
        )
        .unwrap();
    rx.set_outputs(g.lease, &[lv(LEDA, 0.3), lv(LEDC, 0.2)], None)
        .unwrap();
    (r, rx, g.lease)
}

fn req(bands: Vec<Band>, exclusive: bool) -> SpectrumRequest {
    SpectrumRequest {
        bands,
        gain: 10,
        steps: 10,
        illumination: vec![lv(LEDB, 0.8)],
        exclusive_optics: exclusive,
    }
}

fn shots(r: &Rig) -> Vec<Call> {
    r.w()
        .calls(Slot::M0)
        .into_iter()
        .filter(|c| matches!(c, Call::Spectrum(..)))
        .collect()
}

#[test]
fn spectrum_illumination_exclusive_and_restored() {
    let (r, rx, _) = spectrum_rig();
    let s = rx
        .measure_spectrum(&req(vec![Band::Nm583, Band::Clear], true))
        .unwrap();
    assert_eq!(s.readings.len(), 2);
    assert_eq!(s.get(Band::Nm583), Some(100 + Band::Nm583 as u16));
    assert_eq!((s.slot, s.boot_epoch), (Slot::M0, 1));
    let Call::Spectrum(_, lit) = &shots(&r)[0] else {
        unreachable!()
    };
    assert_eq!(
        lit.iter().map(|(o, v)| (*o, *v)).collect::<Vec<_>>(),
        vec![(LEDB, 0.8)],
        "others dark"
    );
    let w = r.w();
    let m = &w.reactors[&Slot::M0];
    assert_eq!(
        (m.out(LEDA), m.out(LEDB), m.out(LEDC)),
        (0.3, 0.0, 0.2),
        "restored"
    );
}

#[test]
fn spectrum_non_exclusive_and_multi_shot() {
    let (r, rx, _) = spectrum_rig();
    let s = rx
        .measure_spectrum(&req(Band::ALL.to_vec(), false))
        .unwrap();
    assert_eq!(
        s.readings.iter().map(|x| x.band).collect::<Vec<_>>(),
        Band::ALL.to_vec()
    );
    let sh = shots(&r);
    assert_eq!(sh.len(), 2, "11 bands = 6 + 5");
    let Call::Spectrum(b, lit) = &sh[0] else {
        unreachable!()
    };
    assert_eq!(b.len(), 6);
    assert_eq!(lit.len(), 3, "LEDA, LEDB, LEDC lit");
}

#[test]
fn spectrum_failure_still_restores_illumination() {
    let (r, rx, _) = spectrum_rig();
    r.w().r(Slot::M0).spectrum_fail = true;
    assert!(matches!(
        rx.measure_spectrum(&req(vec![Band::Nm583], true)),
        Err(HalError::Bus { .. })
    ));
    let w = r.w();
    let m = &w.reactors[&Slot::M0];
    assert_eq!((m.out(LEDA), m.out(LEDB), m.out(LEDC)), (0.3, 0.0, 0.2));
}

#[test]
fn spectrum_restore_honours_ttl_expiry_during_measurement() {
    let r = rig(vec![(Slot::M0, MockReactor::new(ID0))]);
    let rx = r.hal.reactor(&id(ID0));
    let g = rx
        .acquire("dev/a", &[Resource::Output(LEDA)], Duration::from_secs(30))
        .unwrap();
    rx.set_outputs(g.lease, &[lv(LEDA, 0.3)], Some(ms(100)))
        .unwrap();
    r.w().r(Slot::M0).slow = Some(ms(60));
    rx.measure_spectrum(&req(vec![Band::Nm583], true)).unwrap();
    r.w().r(Slot::M0).slow = None;
    assert_eq!(
        r.w().r(Slot::M0).out(LEDA),
        0.0,
        "TTL expired meanwhile: restored to 0"
    );
}

#[test]
fn spectrum_rejects_bad_requests() {
    let (r, rx, _) = spectrum_rig();
    let mut q = req(vec![Band::Nm583], false);
    q.illumination = vec![lv(Output::Uv, 0.5)];
    assert!(matches!(
        rx.measure_spectrum(&q),
        Err(HalError::InvalidArgument { .. })
    ));
    let mut q = req(vec![Band::Nm583], false);
    q.gain = 11;
    assert!(matches!(
        rx.measure_spectrum(&q),
        Err(HalError::InvalidArgument { .. })
    ));
    assert!(matches!(
        rx.measure_spectrum(&req(vec![], false)),
        Err(HalError::InvalidArgument { .. })
    ));
    assert!(shots(&r).is_empty());
}

/// The fault-injection admin calls are simulator-only: a backend that keeps
/// the `Backend` defaults (as the real one does) is refused with
/// `InvalidArgument` and nothing changes.
#[test]
fn fault_injection_is_refused_without_a_simulator() {
    use chibio_api::fault::{FaultKind, FaultSpec, FaultTarget};
    let r = rig(vec![(Slot::M0, MockReactor::new(ID0))]);
    let spec = FaultSpec::new(FaultTarget::Slot { slot: Slot::M0 }, FaultKind::Jam);
    assert!(matches!(r.hal.fault_inject(spec), Err(HalError::InvalidArgument { .. })));
    assert!(matches!(r.hal.fault_clear(None), Err(HalError::InvalidArgument { .. })));
    assert!(matches!(r.hal.fault_list(), Err(HalError::InvalidArgument { .. })));
    assert!(matches!(r.hal.sim_snapshot(&id(ID0)), Err(HalError::InvalidArgument { .. })));
    // A malformed spec is refused whatever the backend.
    let bad = FaultSpec::new(FaultTarget::Bus, FaultKind::Unpowered);
    assert!(matches!(r.hal.fault_inject(bad), Err(HalError::InvalidArgument { .. })));
}
