//! Shared helpers for the FakeBus tests.
#![allow(dead_code)]

use std::sync::Arc;
use std::time::Duration;

use chibio_api::backend::{Backend, SlotBackend};
use chibio_api::ids::Slot;
use chibio_hal::bus::BusConfig;
use chibio_hal::fake::{Event, FakeBus, ReactorConfig, Rec};
use chibio_hal::{RealBackend, RealSlot};

/// A backend over `fake` with fake pins and a recording (non-sleeping)
/// sleeper.
pub fn backend(fake: &FakeBus) -> RealBackend {
    RealBackend::new(
        Box::new(fake.clone()),
        Box::new(fake.watchdog_pin()),
        Box::new(fake.reset_pin()),
        Arc::new(fake.sleeper()),
        BusConfig::default(),
    )
    .expect("backend")
}

/// A fake bus with the default V1 reactor in M0, initialised like the legacy
/// start-up (probe, ID, init), trace cleared.
pub fn initialised() -> (FakeBus, RealBackend, RealSlot) {
    let fake = FakeBus::new();
    fake.plug(Slot::M0, ReactorConfig::default());
    let be = backend(&fake);
    let mut s = be.open_slot(Slot::M0).unwrap();
    assert!(s.probe().unwrap());
    s.read_device_id().unwrap();
    s.init().unwrap();
    fake.clear_trace();
    fake.state().sleeps.clear();
    (fake, be, s)
}

/// A device-level operation, comparable between our trace and the golden one.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Op {
    W(u8, u8, u8),
    R(u8, u8, u8),
    /// Raw SMBus word.
    Word(u8, u8, u16),
    /// A sleep, in ms (only ≥ 10 ms, like the golden traces).
    Sleep(u32),
}

pub struct Filter {
    pub sleeps: bool,
    pub errors: bool,
}

pub const DEVICE_OPS: Filter = Filter { sleeps: false, errors: false };
pub const WITH_SLEEPS: Filter = Filter { sleeps: true, errors: false };

fn sleep_ms(d: Duration) -> Option<u32> {
    (d >= Duration::from_millis(10)).then(|| (d.as_secs_f64() * 1000.0).round() as u32)
}

/// Our trace → ops (multiplexer and GPIO records dropped).
pub fn ours(trace: &[Rec], f: &Filter) -> Vec<Op> {
    trace
        .iter()
        .filter(|r| f.errors || !r.err)
        .filter_map(|r| match &r.event {
            Event::Write8 { addr, reg, value } => Some(Op::W(*addr, *reg, *value)),
            Event::Read8 { addr, reg, value } => Some(Op::R(*addr, *reg, *value)),
            Event::ReadWord { addr, reg, value } => Some(Op::Word(*addr, *reg, *value)),
            Event::Sleep(d) if f.sleeps => sleep_ms(*d).map(Op::Sleep),
            _ => None,
        })
        .collect()
}

pub fn ours_errors(trace: &[Rec]) -> usize {
    trace.iter().filter(|r| r.err && !matches!(r.event, Event::MuxWrite(_) | Event::MuxRead(_))).count()
}

/// A golden trace → ops. `read16` (Adafruit, big-endian) becomes the raw
/// SMBus word (byte-swapped back).
pub fn golden(trace: &serde_json::Value, f: &Filter) -> Vec<Op> {
    let mut out = Vec::new();
    for r in trace.as_array().expect("trace array") {
        let err = r.get("err").and_then(|v| v.as_bool()).unwrap_or(false);
        if err && !f.errors {
            continue;
        }
        let op = r["op"].as_str().unwrap();
        let addr = r["addr"].as_u64().unwrap_or(0) as u8;
        let reg = r["reg"].as_u64().unwrap_or(0) as u8;
        let val = r["value"].as_u64().unwrap_or(0);
        match op {
            "write8" => out.push(Op::W(addr, reg, val as u8)),
            "read8" => out.push(Op::R(addr, reg, val as u8)),
            "read16" => {
                assert_eq!(r["le"].as_bool(), Some(false));
                out.push(Op::Word(addr, reg, (val as u16).swap_bytes()));
            }
            "smbus_read_word" => out.push(Op::Word(addr, reg, val as u16)),
            "sleep" if f.sleeps => {
                if let Some(ms) = sleep_ms(Duration::from_secs_f64(r["value"].as_f64().unwrap())) {
                    out.push(Op::Sleep(ms));
                }
            }
            _ => {}
        }
    }
    out
}

/// Intended difference (drivers/as7341.rs): after each legacy SMUX block
/// (writes to RAM 0x00…0x12) the new driver also writes RAM 0x13 (NIR on
/// nibble B). `nir_adc` is the NIR nibble for that shot (0 if not requested).
pub fn insert_smux_0x13(ops: &[Op], nir_adc: impl Fn(usize) -> u8) -> Vec<Op> {
    let mut out = Vec::new();
    let mut block = 0;
    for op in ops {
        out.push(op.clone());
        if let Op::W(0x39, 0x12, _) = op {
            out.push(Op::W(0x39, 0x13, nir_adc(block)));
            block += 1;
        }
    }
    out
}

pub fn load(name: &str) -> serde_json::Value {
    let text = match name {
        "as7341" => include_str!("../../../../tests/fixtures/golden/as7341.json"),
        "bus_faults" => include_str!("../../../../tests/fixtures/golden/bus_faults.json"),
        "init" => include_str!("../../../../tests/fixtures/golden/init.json"),
        "laser" => include_str!("../../../../tests/fixtures/golden/laser.json"),
        "scan" => include_str!("../../../../tests/fixtures/golden/scan.json"),
        "set_pwm" => include_str!("../../../../tests/fixtures/golden/set_pwm.json"),
        "temperature" => include_str!("../../../../tests/fixtures/golden/temperature.json"),
        "turn_off" => include_str!("../../../../tests/fixtures/golden/turn_off.json"),
        _ => panic!("unknown fixture {name}"),
    };
    serde_json::from_str(text).expect("fixture JSON")
}

pub fn case<'a>(file: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    file["cases"]
        .as_array()
        .unwrap()
        .iter()
        .find(|c| c["name"] == name)
        .unwrap_or_else(|| panic!("no golden case {name}"))
}

/// Golden trace, cut to its kept length if truncated.
pub fn trace(case: &serde_json::Value) -> &serde_json::Value {
    &case["trace"]
}

/// Asserts equality with a readable first difference.
pub fn assert_ops_eq(what: &str, ours: &[Op], golden: &[Op]) {
    if ours != golden {
        let i = ours.iter().zip(golden).position(|(a, b)| a != b).unwrap_or(ours.len().min(golden.len()));
        panic!(
            "{what}: traces differ at op {i} (ours {} ops, golden {} ops)\n ours[{i}..]:   {:?}\n golden[{i}..]: {:?}",
            ours.len(),
            golden.len(),
            &ours[i..(i + 6).min(ours.len())],
            &golden[i..(i + 6).min(golden.len())]
        );
    }
}
