//! `Backend::fault_inject` & co for the simulator: a **minimal stub** (FT-0)
//! that maps [`chibio_api::fault::FaultSpec`] onto the existing hooks
//! (`fail_next`, `set_bus_jam`, ...) so that the RPC round trip is testable.
//! It supports only the default schedule (and, for `Fail`, `Schedule::next(n)`
//! as `fail_next`); FT-1 replaces it with the real schedule engine, the new
//! kinds (`AppliedButFailed`, `Offset`, `Noise`, `Scale`, `Dark`) and the pump
//! on-time totals.

use std::time::Duration;

use chibio_api::backend::BackendError;
use chibio_api::fault as api;
use chibio_api::ids::{Output, PumpId, Slot};

use crate::faults::{FailKind, HangSpec, OpKind, SensorFault, SpectrumFault};
use crate::sim::{ReactorKey, SimBackend};

/// What to undo when a fault is cleared.
enum Undo {
    FailNext(Slot),
    Jam(Slot),
    Slow(Slot),
    Hang(Slot),
    Sensor(Slot, chibio_api::backend::TempSensor),
    Spectrum(Slot),
    Unpowered(Slot),
    Unplugged(ReactorKey, Slot),
    IdUnreadable(Slot),
    LedAmbiguous(Slot),
    BusUnusable,
}

struct Entry {
    id: api::FaultId,
    spec: api::FaultSpec,
    undo: Vec<Undo>,
}

#[derive(Default)]
pub(crate) struct Registry {
    next_id: u64,
    entries: Vec<Entry>,
}

fn unsupported(what: &str) -> BackendError {
    BackendError::Unsupported { detail: format!("simulator fault engine does not support {what} yet") }
}

fn fail_kind(k: api::FailKind) -> FailKind {
    match k {
        api::FailKind::Nack => FailKind::Nack,
        api::FailKind::Bus => FailKind::Bus,
        api::FailKind::Timeout => FailKind::Timeout,
    }
}

fn op_kind(k: api::OpKind) -> OpKind {
    match k {
        api::OpKind::Probe => OpKind::Probe,
        api::OpKind::ReadId => OpKind::ReadId,
        api::OpKind::Init => OpKind::Init,
        api::OpKind::PowerLost => OpKind::PowerLost,
        api::OpKind::SetOutput => OpKind::SetOutput,
        api::OpKind::SetPump => OpKind::SetPump,
        api::OpKind::ReadTemperature => OpKind::ReadTemperature,
        api::OpKind::ReadSpectrum => OpKind::ReadSpectrum,
        api::OpKind::AllOff => OpKind::AllOff,
        api::OpKind::EmergencyOff => OpKind::EmergencyOff,
    }
}

fn sensor_fault(f: api::SensorFault) -> Result<SensorFault, BackendError> {
    Ok(match f {
        api::SensorFault::Stuck => SensorFault::Stuck,
        api::SensorFault::Fixed { value } => SensorFault::Fixed(value),
        api::SensorFault::Garbage { min, max } => SensorFault::Garbage { min, max },
        api::SensorFault::Fail { failure } => SensorFault::Fail(fail_kind(failure)),
        api::SensorFault::Offset { .. } | api::SensorFault::Noise { .. } => return Err(unsupported("sensor offset/noise")),
    })
}

fn spectrum_fault(f: api::SpectrumFault) -> Result<SpectrumFault, BackendError> {
    Ok(match f {
        api::SpectrumFault::Stuck { counts } => SpectrumFault::Stuck(counts),
        api::SpectrumFault::Saturated => SpectrumFault::Saturated,
        api::SpectrumFault::Garbage => SpectrumFault::Garbage,
        api::SpectrumFault::Fail { failure } => SpectrumFault::Fail(fail_kind(failure)),
        api::SpectrumFault::Scale { .. } | api::SpectrumFault::Dark => return Err(unsupported("spectrum scale/dark")),
    })
}

impl SimBackend {
    /// The slots a spec's target covers (`Bus`: all of them).
    fn target_slots(&self, target: &api::FaultTarget) -> Result<Vec<Slot>, BackendError> {
        match target {
            api::FaultTarget::Bus => Ok(Slot::ALL.to_vec()),
            api::FaultTarget::Slot { slot } => Ok(vec![*slot]),
            api::FaultTarget::Device { device } => Slot::ALL
                .iter()
                .copied()
                .find(|s| self.snapshot(*s).is_some_and(|r| &r.id == device))
                .map(|s| vec![s])
                .ok_or_else(|| BackendError::InvalidArgument { detail: format!("no simulated reactor {device} in any slot") }),
        }
    }

    fn undo(&self, u: Undo) {
        match u {
            Undo::FailNext(s) => self.fail_next(s, 0, FailKind::Bus, None),
            Undo::Jam(s) => self.set_bus_jam(s, false),
            Undo::Slow(s) => self.set_slow(s, Duration::ZERO, None),
            Undo::Hang(s) => self.release_hangs(s),
            Undo::Sensor(s, t) => self.set_sensor_fault(s, t, None),
            Undo::Spectrum(s) => self.set_spectrum_fault(s, None),
            Undo::Unpowered(s) => self.set_powered(s, true),
            Undo::Unplugged(k, s) => {
                if self.reactor_in(s).is_none() && self.slot_of(k).is_none() {
                    self.plug_existing(k, s);
                }
            }
            Undo::IdUnreadable(s) => self.set_id_unreadable(s, false),
            Undo::LedAmbiguous(s) => self.set_led_detection_ambiguous(s, false),
            Undo::BusUnusable => self.set_bus_unusable(false),
        }
    }

    pub(crate) fn inject_stub(&self, spec: api::FaultSpec) -> Result<api::FaultId, BackendError> {
        spec.validate().map_err(|detail| BackendError::InvalidArgument { detail })?;
        let count = match (&spec.fault, spec.schedule) {
            (_, s) if s.is_always() => None,
            (api::FaultKind::Fail { .. }, s) if s == api::Schedule::next(s.count.unwrap_or(0)) => s.count,
            _ => return Err(unsupported("schedules")),
        };
        let mut undo = Vec::new();
        let mut one_shot = false;
        let slots = if spec.fault.scope() == api::FaultScope::Bus { Vec::new() } else { self.target_slots(&spec.target)? };
        for s in slots.iter().copied() {
            match spec.fault {
                api::FaultKind::Fail { failure, only } => {
                    self.fail_next(s, count.unwrap_or(u32::MAX), fail_kind(failure), only.map(op_kind));
                    undo.push(Undo::FailNext(s));
                }
                api::FaultKind::Jam => {
                    self.set_bus_jam(s, true);
                    undo.push(Undo::Jam(s));
                }
                api::FaultKind::Slow { delay } => {
                    self.set_slow(s, delay, None);
                    undo.push(Undo::Slow(s));
                }
                api::FaultKind::Hang { timeout } => {
                    self.hang(s, HangSpec { ops: None, timeout });
                    undo.push(Undo::Hang(s));
                }
                api::FaultKind::AppliedButFailed { .. } => return Err(unsupported("applied_but_failed")),
                api::FaultKind::Sensor { sensor, fault } => {
                    self.set_sensor_fault(s, sensor, Some(sensor_fault(fault)?));
                    undo.push(Undo::Sensor(s, sensor));
                }
                api::FaultKind::Spectrum { fault } => {
                    self.set_spectrum_fault(s, Some(spectrum_fault(fault)?));
                    undo.push(Undo::Spectrum(s));
                }
                api::FaultKind::PowerCycle => {
                    self.power_cycle(s);
                    one_shot = true;
                }
                api::FaultKind::Unpowered => {
                    self.set_powered(s, false);
                    undo.push(Undo::Unpowered(s));
                }
                api::FaultKind::Unplugged => {
                    if let Some(k) = self.unplug(s) {
                        undo.push(Undo::Unplugged(k, s));
                    }
                }
                api::FaultKind::IdUnreadable => {
                    self.set_id_unreadable(s, true);
                    undo.push(Undo::IdUnreadable(s));
                }
                api::FaultKind::LedAmbiguous => {
                    self.set_led_detection_ambiguous(s, true);
                    undo.push(Undo::LedAmbiguous(s));
                }
                api::FaultKind::BusUnusable => unreachable!("bus scope handled below"),
            }
        }
        if spec.fault == api::FaultKind::BusUnusable {
            self.set_bus_unusable(true);
            undo.push(Undo::BusUnusable);
        }
        let mut reg = self.injected.lock().unwrap_or_else(|e| e.into_inner());
        reg.next_id += 1;
        let id = api::FaultId(reg.next_id);
        if !one_shot {
            reg.entries.push(Entry { id, spec, undo });
        }
        Ok(id)
    }

    pub(crate) fn clear_stub(&self, id: Option<api::FaultId>) -> Result<u32, BackendError> {
        let removed: Vec<Entry> = {
            let mut reg = self.injected.lock().unwrap_or_else(|e| e.into_inner());
            let (gone, keep): (Vec<_>, Vec<_>) = std::mem::take(&mut reg.entries).into_iter().partition(|e| id.is_none_or(|i| i == e.id));
            reg.entries = keep;
            gone
        };
        let n = removed.len() as u32;
        for e in removed {
            for u in e.undo {
                self.undo(u);
            }
        }
        Ok(n)
    }

    pub(crate) fn list_stub(&self) -> Result<Vec<api::ActiveFault>, BackendError> {
        let reg = self.injected.lock().unwrap_or_else(|e| e.into_inner());
        Ok(reg
            .entries
            .iter()
            .map(|e| api::ActiveFault { id: e.id, spec: e.spec.clone(), phase: api::FaultPhase::Active, hits: 0 })
            .collect())
    }

    pub(crate) fn snapshot_stub(&self, slot: Slot) -> Result<api::SimSnapshot, BackendError> {
        let r = self
            .snapshot(slot)
            .ok_or_else(|| BackendError::NoDevice { detail: format!("no simulated reactor in slot {slot}") })?;
        let outputs = Output::ALL
            .iter()
            .map(|&o| api::SimOutput {
                output: o,
                raw: self.output_raw(slot, o).unwrap_or(0),
                level: self.output_level(slot, o).unwrap_or(0.0),
            })
            .collect();
        let pumps = PumpId::ALL
            .iter()
            .map(|&p| api::SimPump { pump: p, drive: self.pump_drive(slot, p).unwrap_or(chibio_api::backend::PumpDrive::Off), on_total_s: 0.0 })
            .collect();
        Ok(api::SimSnapshot {
            device: r.id,
            slot,
            od: r.od,
            volume_ml: r.volume_ml,
            temp_c: r.temp_c,
            board_c: r.board_c,
            ext_c: r.ext_c,
            ambient_c: r.ambient_c,
            powered: r.powered,
            outputs,
            pumps,
        })
    }
}
