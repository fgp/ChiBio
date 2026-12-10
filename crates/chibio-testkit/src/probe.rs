//! A transparent wrapper around the simulator backend that records the
//! ground-truth optical state around every spectrometer shot (V4, V5). It
//! forwards every call unchanged.

use std::sync::{Arc, Mutex};

use chibio_api::Slot;
use chibio_api::backend::{
    Backend, BackendError, PumpDrive, ShotResult, SlotBackend, SlotInit, SpectrumShot, TempSensor,
};
use chibio_api::hal::{BackendKind, BusHealth};
use chibio_api::ids::{DeviceId, Output, PumpId};
use chibio_clock::MonoTime;
use chibio_sim::{SimBackend, SimSlot};

/// A shot as seen by the probe, per slot (the rig maps slots to reactors).
#[derive(Clone, Debug)]
pub struct RawShot {
    pub slot: Slot,
    pub t: MonoTime,
    pub stir_start: f64,
    pub stir_end: f64,
    pub optical_start: Vec<Output>,
    pub optical_end: Vec<Output>,
}

pub type ShotLog = Arc<Mutex<Vec<RawShot>>>;

/// The simulator, observed.
#[derive(Clone)]
pub struct Probed {
    sim: SimBackend,
    shots: ShotLog,
}

impl Probed {
    pub fn new(sim: SimBackend) -> (Probed, ShotLog) {
        let shots: ShotLog = Arc::new(Mutex::new(Vec::new()));
        (Probed { sim, shots: shots.clone() }, shots)
    }
}

fn optical(sim: &SimBackend, slot: Slot) -> Vec<Output> {
    Output::ALL
        .into_iter()
        .filter(|o| o.is_optical() && sim.output_level(slot, *o).unwrap_or(0.0) > 1e-9)
        .collect()
}

impl Backend for Probed {
    type Slot = ProbedSlot;

    fn kind(&self) -> BackendKind {
        self.sim.kind()
    }
    fn slots(&self) -> Vec<Slot> {
        self.sim.slots()
    }
    fn open_slot(&self, slot: Slot) -> Result<ProbedSlot, BackendError> {
        Ok(ProbedSlot { inner: self.sim.open_slot(slot)?, slot, sim: self.sim.clone(), shots: self.shots.clone() })
    }
    fn set_watchdog_pin(&self, high: bool) -> Result<(), BackendError> {
        self.sim.set_watchdog_pin(high)
    }
    fn bus_health(&self) -> BusHealth {
        self.sim.bus_health()
    }
    fn recover_bus(&self) -> Result<(), BackendError> {
        self.sim.recover_bus()
    }
    fn sim_set_od(&self, slot: Slot, od: f64) -> Result<(), BackendError> {
        self.sim.sim_set_od(slot, od)
    }
}

pub struct ProbedSlot {
    inner: SimSlot,
    slot: Slot,
    sim: SimBackend,
    shots: ShotLog,
}

impl SlotBackend for ProbedSlot {
    fn slot(&self) -> Slot {
        self.slot
    }
    fn probe(&mut self) -> Result<bool, BackendError> {
        self.inner.probe()
    }
    fn read_device_id(&mut self) -> Result<DeviceId, BackendError> {
        self.inner.read_device_id()
    }
    fn init(&mut self) -> Result<SlotInit, BackendError> {
        self.inner.init()
    }
    fn power_lost(&mut self) -> Result<bool, BackendError> {
        self.inner.power_lost()
    }
    fn set_output(&mut self, output: Output, level: f64) -> Result<(), BackendError> {
        self.inner.set_output(output, level)
    }
    fn set_pump(&mut self, pump: PumpId, drive: PumpDrive) -> Result<(), BackendError> {
        self.inner.set_pump(pump, drive)
    }
    fn read_temperature(&mut self, sensor: TempSensor) -> Result<f64, BackendError> {
        self.inner.read_temperature(sensor)
    }
    fn read_spectrum(&mut self, shot: &SpectrumShot) -> Result<ShotResult, BackendError> {
        let t = self.sim.clock().now();
        let stir_start = self.sim.output_level(self.slot, Output::Stir).unwrap_or(0.0);
        let optical_start = optical(&self.sim, self.slot);
        let r = self.inner.read_spectrum(shot);
        let stir_end = self.sim.output_level(self.slot, Output::Stir).unwrap_or(0.0);
        let optical_end = optical(&self.sim, self.slot);
        self.shots.lock().unwrap_or_else(|e| e.into_inner()).push(RawShot {
            slot: self.slot,
            t,
            stir_start,
            stir_end,
            optical_start,
            optical_end,
        });
        r
    }
    fn emergency_off(&mut self) -> Result<(), BackendError> {
        self.inner.emergency_off()
    }
    fn all_off(&mut self) -> Result<(), BackendError> {
        self.inner.all_off()
    }
}
