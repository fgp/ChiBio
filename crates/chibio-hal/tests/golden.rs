//! The drivers' register sequences and decoded values against the legacy
//! golden traces (`tests/fixtures/golden/*.json`).
//!
//! What is compared: the device-level transfers (address, register, value;
//! read words raw), in order, and the decoded results. Not compared:
//! multiplexer records (the new bus groups several transfers of one
//! operation into one select/deselect burst) and the legacy retry sleeps.
//!
//! Intended differences (each asserted explicitly below):
//! * MCP9808: correct two's complement (negative temperatures);
//! * AS7341: RAM `0x13` (NIR) is written in every SMUX block, so NIR reads
//!   light; a failed read is retried as a burst (no fake "unity" values; a
//!   persistent failure is an error);
//! * PCA9685: the start-up runs in `init`, not lazily on first use; a
//!   persistent read-back mismatch fails after 4 attempts (legacy: exit);
//! * IR: no glitch filter in the backend (the core filters > 100 °C);
//! * cases that test logic above the HAL (LEDV mixing, stirrer spin-up, pump
//!   slow PWM timing, argument clamping, the `OFF` placeholder) are covered
//!   by their HAL-level equivalents only.

#![cfg(target_os = "linux")]

mod common;

use chibio_api::backend::{BackendError, PumpDrive, SlotBackend, SpectrumShot, TempSensor};
use chibio_api::hal::LedVersion;
use chibio_api::ids::{Band, Led, Output, PumpId, Slot};
use chibio_api::backend::Backend;
use chibio_hal::drivers::as7341;
use chibio_hal::fake::{FakeBus, FaultAction, Match, ReactorConfig};
use common::*;

fn level(setup: &serde_json::Value, key: &str) -> f64 {
    let v = &setup[key];
    v["target"].as_f64().unwrap() * v["ON"].as_f64().unwrap()
}

// --------------------------------------------------------------------------
// Temperatures
// --------------------------------------------------------------------------

#[test]
fn temperature_cases() {
    let file = load("temperature");
    for c in file["cases"].as_array().unwrap() {
        let name = c["name"].as_str().unwrap();
        let t = c["setup"]["true_temperature_c"].as_f64();
        let (fake, _be, mut s) = initialised();
        let sensor = if name.starts_with("internal") {
            TempSensor::Internal
        } else if name.starts_with("external") {
            TempSensor::External
        } else {
            TempSensor::Ir
        };
        let golden_ops = golden(trace(c), &DEVICE_OPS);
        fake.with_reactor(Slot::M0, |r| match sensor {
            TempSensor::Internal => r.mcp_int.temp_c = t.unwrap(),
            TempSensor::External => r.mcp_ext.temp_c = t.unwrap(),
            TempSensor::Ir => {
                let Op::Word(_, _, raw) = golden_ops[0] else { panic!() };
                r.mlx.raw_override = Some(raw);
            }
        });
        let v = s.read_temperature(sensor).unwrap();
        assert_ops_eq(name, &ours(&fake.take_trace(), &DEVICE_OPS), &golden_ops);
        let legacy = c["returns"]["decoded_c"].as_f64().unwrap();
        match (sensor, t) {
            (TempSensor::Ir, _) if name == "ir_glitch_1000C" => {
                // Legacy kept the previous value; we return the raw decode and
                // the core's glitch filter rejects it.
                assert!(v > 100.0, "{name}: {v}");
            }
            (TempSensor::Ir, _) => assert!((v - legacy).abs() < 1e-9, "{name}: {v} vs {legacy}"),
            (_, Some(t)) if t < 0.0 => {
                // Intended difference: correct two's complement.
                assert_eq!(v, t, "{name}");
                assert_ne!(v, legacy);
            }
            (_, Some(t)) => {
                assert_eq!(v, t, "{name}");
                assert_eq!(v, legacy, "{name}");
            }
            _ => unreachable!(),
        }
    }
}

// --------------------------------------------------------------------------
// Laser and PWM outputs
// --------------------------------------------------------------------------

#[test]
fn laser_cases() {
    let file = load("laser");
    for c in file["cases"].as_array().unwrap() {
        let name = c["name"].as_str().unwrap();
        let (fake, _be, mut s) = initialised();
        s.set_output(Output::Laser650, level(&c["setup"], "sysData.M0.LASER650")).unwrap();
        assert_ops_eq(name, &ours(&fake.take_trace(), &DEVICE_OPS), &golden(trace(c), &DEVICE_OPS));
        let word = fake.with_reactor(Slot::M0, |r| r.dac.last_word());
        assert_eq!(u64::from(word), c["returns"]["dac_word_last"].as_u64().unwrap(), "{name}");
    }
}

#[test]
fn pwm_output_cases() {
    let file = load("set_pwm");
    let outputs = [
        ("ledA_0.5", "LEDA"),
        ("ledC_0.5", "LEDC"),
        ("ledD_0.5", "LEDD"),
        ("ledE_0.5", "LEDE"),
        ("ledF_0.5", "LEDF"),
        ("ledG_0.5", "LEDG"),
        ("ledH_0.5", "LEDH"),
        ("ledA_1.0", "LEDA"),
        ("ledA_off", "LEDA"),
        ("ledA_0.1234", "LEDA"),
        ("ledB_0.5", "LEDB"),
        ("ledI_0.5", "LEDI"),
        ("uv_0.5", "UV"),
        ("heat_0.3", "Heat"),
        ("heat_off", "Heat"),
        ("stir_off", "Stir"),
    ];
    for (name, key) in outputs {
        let c = case(&file, name);
        let output: Output = key.parse().unwrap();
        let (fake, _be, mut s) = initialised();
        s.set_output(output, level(&c["setup"], &format!("sysData.M0.{key}"))).unwrap();
        assert_ops_eq(name, &ours(&fake.take_trace(), &DEVICE_OPS), &golden(trace(c), &DEVICE_OPS));
    }
    for name in ["setpwm_fraction_0.0", "setpwm_fraction_0.25", "setpwm_fraction_0.999", "setpwm_fraction_1.0"] {
        let c = case(&file, name);
        let (fake, _be, mut s) = initialised();
        s.set_output(Output::Heat, c["setup"]["fraction"].as_f64().unwrap()).unwrap();
        assert_ops_eq(name, &ours(&fake.take_trace(), &DEVICE_OPS), &golden(trace(c), &DEVICE_OPS));
    }
    // The stirrer's last legacy step (after the spin-up, which is the core's
    // job) is a plain set_output.
    for name in ["stir_0.3", "stir_0.5", "stir_0.9", "stir_1.0"] {
        let c = case(&file, name);
        let g = golden(trace(c), &DEVICE_OPS);
        let last = &g[g.len() - 9..];
        let (fake, _be, mut s) = initialised();
        s.set_output(Output::Stir, level(&c["setup"], "sysData.M0.Stir")).unwrap();
        assert_ops_eq(name, &ours(&fake.take_trace(), &DEVICE_OPS), last);
    }
}

#[test]
fn pwm_first_use_startup_moved_to_init() {
    // Legacy: the first setPWM after start-up writes MODE1 0x10, 0x04, PRESCALE
    // first. Here init() does it; set_output never changes the prescale.
    let file = load("set_pwm");
    let c = case(&file, "setpwm_first_use");
    let g = golden(trace(c), &DEVICE_OPS);
    assert_eq!(&g[..3], &[Op::W(0x60, 0x00, 0x10), Op::W(0x60, 0x04, 0xE6), Op::W(0x60, 0xFE, 0x03)]);
    let (fake, _be, mut s) = initialised();
    s.set_output(Output::Uv, 0.5).unwrap();
    assert_ops_eq("setpwm_first_use", &ours(&fake.take_trace(), &DEVICE_OPS), &g[3..]);
    let r = fake.with_reactor(Slot::M0, |r| (r.pwm.regs[0xFE], r.pumps.regs[0xFE]));
    assert_eq!(r, (0x03, 0x1E));
}

#[test]
fn pwm_readback_retry() {
    let file = load("set_pwm");
    let c = case(&file, "setpwm_readback_retry");
    let (fake, _be, mut s) = initialised();
    fake.inject(Match::addr(0x60).reg(0x40).writes(), 1, FaultAction::Drop);
    // Make the dropped write visible: the register held a different value.
    fake.with_reactor(Slot::M0, |r| r.pwm.regs[0x40] = 0x00);
    s.set_output(Output::Heat, 0.5).unwrap();
    assert_ops_eq("setpwm_readback_retry", &ours(&fake.take_trace(), &DEVICE_OPS), &golden(trace(c), &DEVICE_OPS));
}

#[test]
fn pwm_readback_persistent_failure_is_bus_error() {
    let file = load("set_pwm");
    let c = case(&file, "setpwm_readback_fatal");
    let (fake, _be, mut s) = initialised();
    fake.inject(Match::addr(0x60).reg(0x40).writes(), u32::MAX, FaultAction::Drop);
    fake.with_reactor(Slot::M0, |r| r.pwm.regs[0x40] = 0x00);
    let e = s.set_output(Output::Heat, 0.5).unwrap_err();
    assert!(matches!(e, BackendError::Bus { .. }), "{e:?}");
    // 4 attempts (1 + 3 retries), each identical to a legacy attempt.
    let ours = ours(&fake.take_trace(), &DEVICE_OPS);
    let g = golden(trace(c), &DEVICE_OPS);
    assert_eq!(ours.len(), 4 * 9);
    assert_ops_eq("setpwm_readback_fatal (first 4 attempts)", &ours, &g[..ours.len()]);
    assert_eq!(fake.state().sleeps.len(), 3, "back-off 10/20/40 ms");
}

#[test]
fn pump_cases() {
    let file = load("set_pwm");
    let cases: [(&str, PumpId, &[PumpDrive]); 4] = [
        ("pump1_forward_0.5", PumpId::P1, &[PumpDrive::Off, PumpDrive::Forward, PumpDrive::Off]),
        ("pump2_backward_0.25", PumpId::P2, &[PumpDrive::Off, PumpDrive::Reverse, PumpDrive::Off]),
        ("pump4_full_1.0", PumpId::P4, &[PumpDrive::Forward]),
        ("pump1_zero", PumpId::P1, &[PumpDrive::Off]),
    ];
    for (name, pump, drives) in cases {
        let c = case(&file, name);
        let (fake, _be, mut s) = initialised();
        for d in drives {
            s.set_pump(pump, *d).unwrap();
        }
        assert_ops_eq(name, &ours(&fake.take_trace(), &DEVICE_OPS), &golden(trace(c), &DEVICE_OPS));
    }
    // The direct setPWM cases on the pump board are the building blocks of
    // set_pump: Pump1 In1 1.0 then In2 0.0 is exactly "forward".
    let mut g = golden(trace(case(&file, "setpwm_pumps_Pump1_In1_1.0")), &DEVICE_OPS);
    g.extend(golden(trace(case(&file, "setpwm_pumps_Pump1_In2_0.0")), &DEVICE_OPS));
    let (fake, _be, mut s) = initialised();
    s.set_pump(PumpId::P1, PumpDrive::Forward).unwrap();
    assert_ops_eq("pump forward = In1 1.0 + In2 0.0", &ours(&fake.take_trace(), &DEVICE_OPS), &g);
}

#[test]
fn turn_everything_off() {
    let file = load("turn_off");
    let c = case(&file, "turn_everything_off");
    let (fake, _be, mut s) = initialised();
    s.all_off().unwrap();
    assert_ops_eq("turn_everything_off", &ours(&fake.take_trace(), &DEVICE_OPS), &golden(trace(c), &DEVICE_OPS));
}

// --------------------------------------------------------------------------
// Scan, ID, init
// --------------------------------------------------------------------------

#[test]
fn ids() {
    let file = load("scan");
    for name in ["get_id", "get_id_short_words"] {
        let c = case(&file, name);
        let words: Vec<u16> = c["setup"]["id_words"].as_array().unwrap().iter().map(|v| v.as_u64().unwrap() as u16).collect();
        let fake = FakeBus::new();
        fake.plug(Slot::M0, ReactorConfig { id_words: words.try_into().unwrap(), ..ReactorConfig::default() });
        let be = backend(&fake);
        let id = be.open_slot(Slot::M0).unwrap().read_device_id().unwrap();
        assert_eq!(id.as_str(), c["returns"]["DeviceID"].as_str().unwrap());
        assert_ops_eq(name, &ours(&fake.take_trace(), &DEVICE_OPS), &golden(trace(c), &DEVICE_OPS));
    }
}

#[test]
fn scan_all_slots() {
    let file = load("scan");
    let c = case(&file, "scan_all");
    let fake = FakeBus::new();
    fake.plug(Slot::M0, ReactorConfig::default());
    fake.plug(Slot::M3, ReactorConfig { id_words: [10, 20, 30, 40], ..ReactorConfig::default() });
    let be = backend(&fake);
    for slot in be.slots() {
        let mut s = be.open_slot(slot).unwrap();
        let present = s.probe().unwrap();
        assert_eq!(present, c["returns"]["present"][slot.to_string()].as_u64() == Some(1), "{slot}");
        if present {
            let id = s.read_device_id().unwrap();
            assert_eq!(id.as_str(), c["returns"]["DeviceID"][slot.to_string()].as_str().unwrap());
        }
    }
    let f = Filter { sleeps: false, errors: true };
    assert_ops_eq("scan_all", &ours(&fake.take_trace(), &f), &golden(trace(c), &f));
}

#[test]
fn absent_slot_probe() {
    let file = load("init");
    let c = case(&file, "initialise_absent_slot");
    let fake = FakeBus::new();
    let be = backend(&fake);
    assert!(!be.open_slot(Slot::M1).unwrap().probe().unwrap());
    let f = Filter { sleeps: true, errors: true };
    assert_ops_eq("initialise_absent_slot", &ours(&fake.take_trace(), &f), &golden(trace(c), &f));
    // An empty slot is normal: no transient errors counted.
    let h = be.bus_health();
    assert_eq!((h.transient_errors, h.failed_bursts, h.last_error), (0, 0, None));
}

#[test]
fn initialise_single_present() {
    let file = load("init");
    let c = case(&file, "initialise_single_present");
    let fake = FakeBus::new();
    fake.plug(Slot::M0, ReactorConfig::default());
    let be = backend(&fake);
    let mut s = be.open_slot(Slot::M0).unwrap();
    assert!(s.probe().unwrap());
    let id = s.read_device_id().unwrap();
    let init = s.init().unwrap();
    assert_eq!(id.as_str(), c["returns"]["DeviceID"].as_str().unwrap());
    assert_eq!(init.led_version, LedVersion::V1);
    assert!(!init.led_version_guessed);
    let g = insert_smux_0x13(&golden(trace(c), &WITH_SLEEPS), |_| 0);
    assert_ops_eq("initialise_single_present", &ours(&fake.take_trace(), &WITH_SLEEPS), &g);
}

#[test]
fn led_version_variants() {
    let fake = FakeBus::new();
    fake.plug(Slot::M0, ReactorConfig { led_version: 2, ..ReactorConfig::default() });
    let be = backend(&fake);
    let r = be.open_slot(Slot::M0).unwrap().init().unwrap();
    assert_eq!((r.led_version, r.led_version_guessed), (LedVersion::V2, false));

    // Neither LED responds (fixed counts): legacy defaults to V1 with an error.
    let fake = FakeBus::new();
    fake.plug(Slot::M0, ReactorConfig::default());
    fake.with_reactor(Slot::M0, |r| r.as7341.fixed_counts = Some([1100, 0, 0, 0, 0, 0]));
    let be = backend(&fake);
    let r = be.open_slot(Slot::M0).unwrap().init().unwrap();
    assert_eq!((r.led_version, r.led_version_guessed), (LedVersion::V1, true));
    // Both probe LEDs off again afterwards.
    let off = fake.with_reactor(Slot::M0, |r| (r.pwm.duty(0x12), r.pwm.duty(0x26)));
    assert_eq!(off, (0.0, 0.0));
}

// --------------------------------------------------------------------------
// Spectrometer
// --------------------------------------------------------------------------

fn bands(names: &serde_json::Value) -> Vec<Band> {
    names.as_array().unwrap().iter().map(|v| v.as_str().unwrap().parse().unwrap()).collect()
}

#[test]
fn getlight_cases() {
    let file = load("as7341");
    for name in ["getlight_single_nm583_g10_i10", "getlight_six_channels_g4_i100", "getlight_five_channels_g8_i255"] {
        let c = case(&file, name);
        let shot = SpectrumShot {
            bands: bands(&c["setup"]["wavelengths"]),
            gain: c["setup"]["gain"].as_u64().unwrap() as u8,
            steps: c["setup"]["isteps"].as_u64().unwrap() as u8,
        };
        let nir = shot.bands.iter().position(|b| *b == Band::Nir).map(|i| i as u8 + 1).unwrap_or(0);
        let (fake, _be, mut s) = initialised();
        let r = s.read_spectrum(&shot).unwrap();
        let g = insert_smux_0x13(&golden(trace(c), &WITH_SLEEPS), |_| nir);
        let ours_ops = ours(&fake.take_trace(), &WITH_SLEEPS);
        // The counts are model values; with NIR routed, the NIR ADC differs.
        let legacy: Vec<u16> = c["returns"]["output"].as_array().unwrap()[..shot.bands.len()]
            .iter()
            .map(|v| v.as_f64().unwrap() as u16)
            .collect();
        for (i, b) in shot.bands.iter().enumerate() {
            if *b == Band::Nir {
                assert_eq!(legacy[i], 0, "legacy never routed NIR");
                assert!(r.counts[i] > 0, "NIR is routed now");
            } else {
                assert_eq!(r.counts[i], legacy[i], "{name} {b}");
            }
        }
        if nir == 0 {
            assert_ops_eq(name, &ours_ops, &g);
        } else {
            // The ADC read of NIR differs too (it now sees light).
            let strip = |ops: &[Op]| -> Vec<Op> { ops.iter().filter(|o| !matches!(o, Op::R(0x39, r, _) if (0x95..=0xA0).contains(r))).cloned().collect() };
            assert_ops_eq(name, &strip(&ours_ops), &strip(&g));
        }
        assert!(!r.saturated);
    }
}

#[test]
fn getspectrum_two_shots() {
    let file = load("as7341");
    let c = case(&file, "getspectrum_x10");
    let (fake, _be, mut s) = initialised();
    let a = s.read_spectrum(&SpectrumShot { bands: Band::ALL[..6].to_vec(), gain: 10, steps: 255 }).unwrap();
    // The legacy second shot requested NIR in position 4 (never routed).
    let b = s.read_spectrum(&SpectrumShot { bands: Band::ALL[6..].to_vec(), gain: 10, steps: 255 }).unwrap();
    let g = insert_smux_0x13(&golden(trace(c), &WITH_SLEEPS), |blk| if blk == 1 { 4 } else { 0 });
    let strip = |ops: &[Op]| -> Vec<Op> {
        ops.iter().filter(|o| !matches!(o, Op::R(0x39, r, _) if (0x95..=0xA0).contains(r))).cloned().collect()
    };
    assert_ops_eq("getspectrum_x10", &strip(&ours(&fake.take_trace(), &WITH_SLEEPS)), &strip(&g));
    let sp = &c["returns"]["spectrum"];
    for (i, band) in Band::ALL[..6].iter().enumerate() {
        assert_eq!(u64::from(a.counts[i]), sp[band.name()].as_u64().unwrap(), "{band}");
    }
    for (i, band) in Band::ALL[6..9].iter().enumerate() {
        assert_eq!(u64::from(b.counts[i]), sp[band.name()].as_u64().unwrap(), "{band}");
    }
}

#[test]
fn reset_read_and_transmission() {
    let file = load("as7341");
    // AS7341Read(M0, 5, 20, reset=1) with the channels left by init (nm583).
    let c = case(&file, "as7341read_reset");
    let (fake, be, _s) = initialised();
    let shot = SpectrumShot { bands: vec![Band::Nm583], gain: 5, steps: 20 };
    let r = as7341::shot_once(be.bus(), Slot::M0, &shot, true).unwrap();
    assert_eq!(u64::from(r.counts[0]), c["returns"]["ADC"]["ADC0"].as_u64().unwrap());
    let g = insert_smux_0x13(&golden(trace(c), &WITH_SLEEPS), |_| 0);
    assert_ops_eq("as7341read_reset", &ours(&fake.take_trace(), &WITH_SLEEPS), &g);

    // GetTransmission(LEDD, [nm510], 4, 20): LED on at its default 0.1, shot, off.
    let c = case(&file, "gettransmission_ledD");
    let (fake, _be, mut s) = initialised();
    s.set_output(Output::Led(Led::D), 0.1).unwrap();
    let r = s.read_spectrum(&SpectrumShot { bands: vec![Band::Nm510], gain: 4, steps: 20 }).unwrap();
    s.set_output(Output::Led(Led::D), 0.0).unwrap();
    assert_eq!(u64::from(r.counts[0]), c["returns"]["output"][0].as_u64().unwrap());
    let g = insert_smux_0x13(&golden(trace(c), &WITH_SLEEPS), |_| 0);
    assert_ops_eq("gettransmission_ledD", &ours(&fake.take_trace(), &WITH_SLEEPS), &g);
}

#[test]
fn spectrum_read_failure() {
    let file = load("as7341");
    // One failed read: legacy re-ran the whole measurement with a power
    // cycle; here the read burst is retried after 10 ms. Same counts.
    let c = case(&file, "getlight_read_fail_once");
    let (fake, _be, mut s) = initialised();
    fake.inject(Match::addr(0x39).reg(0x95).reads(), 1, FaultAction::Fail(chibio_hal::fake::nack()));
    let r = s.read_spectrum(&SpectrumShot { bands: vec![Band::Nm583], gain: 4, steps: 10 }).unwrap();
    assert_eq!(u64::from(r.counts[0]), c["returns"]["output"][0].as_u64().unwrap());
    let t = fake.take_trace();
    assert_eq!(ours_errors(&t), 1);
    assert!(!ours(&t, &DEVICE_OPS).contains(&Op::W(0x39, 0x80, 0x00)), "no power cycle needed");

    // Persistent failure: legacy returned fake "unity" values; here the shot
    // is retried once with a power cycle, then fails.
    let (fake, _be, mut s) = initialised();
    fake.inject(Match::addr(0x39).reg(0x95).reads(), u32::MAX, FaultAction::Fail(chibio_hal::fake::nack()));
    let e = s.read_spectrum(&SpectrumShot { bands: vec![Band::Nm583], gain: 4, steps: 10 }).unwrap_err();
    assert!(matches!(e, BackendError::NoDevice { .. } | BackendError::Bus { .. }), "{e:?}");
    let ops = ours(&fake.take_trace(), &WITH_SLEEPS);
    let i = ops.iter().position(|o| *o == Op::W(0x39, 0x80, 0x00)).expect("power cycle");
    assert_eq!(ops[i + 1], Op::Sleep(10));
}

#[test]
fn invalid_shots_are_rejected() {
    let (_fake, _be, mut s) = initialised();
    for shot in [
        SpectrumShot { bands: vec![], gain: 1, steps: 1 },
        SpectrumShot { bands: Band::ALL[..7].to_vec(), gain: 1, steps: 1 },
        SpectrumShot { bands: vec![Band::Nm410, Band::Nm410], gain: 1, steps: 1 },
        SpectrumShot { bands: vec![Band::Nm410], gain: 11, steps: 1 },
    ] {
        assert!(matches!(s.read_spectrum(&shot), Err(BackendError::InvalidArgument { .. })), "{shot:?}");
    }
    for l in [-0.1, 1.01, f64::NAN, f64::INFINITY] {
        assert!(matches!(s.set_output(Output::Heat, l), Err(BackendError::InvalidArgument { .. })));
        assert!(matches!(s.set_output(Output::Laser650, l), Err(BackendError::InvalidArgument { .. })));
    }
}

// --------------------------------------------------------------------------
// Bus faults
// --------------------------------------------------------------------------

#[test]
fn bus_fault_cases() {
    let file = load("bus_faults");
    let run = |name: &str, inject: &dyn Fn(&FakeBus)| {
        let c = case(&file, name);
        let (fake, _be, mut s) = initialised();
        inject(&fake);
        let v = s.read_temperature(TempSensor::External).unwrap();
        assert_eq!(v, c["returns"]["decoded_c"].as_f64().unwrap(), "{name}");
        assert_ops_eq(name, &ours(&fake.take_trace(), &DEVICE_OPS), &golden(trace(c), &DEVICE_OPS));
    };
    run("mux_readback_mismatch_once", &|f| f.inject(Match::addr(0x74).reads(), 1, FaultAction::ReadValue(0x02)));
    run("mux_write_fails_6_times", &|f| {
        f.inject(Match::addr(0x74).writes(), 6, FaultAction::Fail(chibio_hal::fake::nack()))
    });
    run("device_read_fails_twice", &|f| {
        f.inject(Match::addr(0x1b).reg(5), 2, FaultAction::Fail(chibio_hal::fake::nack()))
    });
}
