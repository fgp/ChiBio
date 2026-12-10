//! The faults a scenario can inject, as far as `chibio-sim` supports them
//! today (FT-1 will add schedules and more kinds; then `Fault` gains the new
//! variants and `apply`/`revert` switch to the sim's fault engine).

use std::time::Duration;

use chibio_api::backend::TempSensor;
use chibio_sim::{FailKind, HangSpec, OpKind, SensorFault, SimBackend, SpectrumFault};

use chibio_api::Slot;

/// One fault on one reactor (or on the whole bus).
#[derive(Clone, Debug)]
pub enum Fault {
    /// Every operation of this kind (all if `only` is `None`) fails, until
    /// cleared (`for_`). Maps to `SimBackend::fail_next` with a huge count.
    FailAll { kind: FailKind, only: Option<OpKind> },
    /// The next `count` matching operations fail (a count, not a duration:
    /// nothing to clear).
    FailNext { count: u32, kind: FailKind, only: Option<OpKind> },
    /// The slot jams the bus.
    BusJam,
    /// Every operation takes `delay` extra.
    Slow { delay: Duration },
    /// Operations hang until released.
    Hang { timeout: Option<Duration> },
    /// The whole bus is unusable (affects every reactor).
    BusUnusable,
    /// An instantaneous power cycle of the reactor (chips reset).
    PowerCycle,
    /// The reactor is unpowered until cleared.
    Unpowered,
    /// A thermometer misbehaves.
    Sensor { sensor: TempSensor, fault: SensorFault },
    /// The spectrometer misbehaves.
    Spectrum(SpectrumFault),
    /// The ID cannot be read (visible at the next scan / re-init).
    IdUnreadable,
    /// The reactor is unplugged (re-plugged into the same slot on clear).
    Unplug,
}

/// Which part of the system a fault touches (for V13: which reactors may be
/// affected).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Reactor,
    Bus,
}

impl Fault {
    pub fn scope(&self) -> Scope {
        match self {
            Fault::BusUnusable => Scope::Bus,
            _ => Scope::Reactor,
        }
    }

    /// `true` for faults that have no state to clear (`for_` is ignored).
    pub fn is_instant(&self) -> bool {
        matches!(self, Fault::PowerCycle | Fault::FailNext { .. })
    }

    /// A short description for the fault log.
    pub fn label(&self) -> String {
        match self {
            Fault::FailAll { kind, only } => format!("fail-all {kind:?} {only:?}"),
            Fault::FailNext { count, kind, only } => format!("fail-next {count}x {kind:?} {only:?}"),
            Fault::BusJam => "bus-jam".into(),
            Fault::Slow { delay } => format!("slow {delay:?}"),
            Fault::Hang { timeout } => format!("hang {timeout:?}"),
            Fault::BusUnusable => "bus-unusable".into(),
            Fault::PowerCycle => "power-cycle".into(),
            Fault::Unpowered => "unpowered".into(),
            Fault::Sensor { sensor, fault } => format!("sensor {sensor:?} {fault:?}"),
            Fault::Spectrum(f) => format!("spectrum {f:?}"),
            Fault::IdUnreadable => "id-unreadable".into(),
            Fault::Unplug => "unplug".into(),
        }
    }

    /// Installs the fault. `Unplug` is handled by the rig (it must remember
    /// the reactor's key).
    pub(crate) fn apply(&self, sim: &SimBackend, slot: Slot) {
        match self {
            Fault::FailAll { kind, only } => sim.fail_next(slot, u32::MAX, *kind, *only),
            Fault::FailNext { count, kind, only } => sim.fail_next(slot, *count, *kind, *only),
            Fault::BusJam => sim.set_bus_jam(slot, true),
            Fault::Slow { delay } => sim.set_slow(slot, *delay, None),
            Fault::Hang { timeout } => sim.hang(slot, HangSpec { ops: None, timeout: *timeout }),
            Fault::BusUnusable => sim.set_bus_unusable(true),
            Fault::PowerCycle => sim.power_cycle(slot),
            Fault::Unpowered => sim.set_powered(slot, false),
            Fault::Sensor { sensor, fault } => sim.set_sensor_fault(slot, *sensor, Some(*fault)),
            Fault::Spectrum(f) => sim.set_spectrum_fault(slot, Some(*f)),
            Fault::IdUnreadable => sim.set_id_unreadable(slot, true),
            Fault::Unplug => unreachable!("handled by the rig"),
        }
    }

    /// Removes the fault again.
    pub(crate) fn revert(&self, sim: &SimBackend, slot: Slot) {
        match self {
            Fault::FailAll { kind, only } | Fault::FailNext { kind, only, .. } => sim.fail_next(slot, 0, *kind, *only),
            Fault::BusJam => sim.set_bus_jam(slot, false),
            Fault::Slow { .. } => sim.set_slow(slot, Duration::ZERO, None),
            Fault::Hang { .. } => sim.release_hangs(slot),
            Fault::BusUnusable => sim.set_bus_unusable(false),
            Fault::PowerCycle => {}
            Fault::Unpowered => sim.set_powered(slot, true),
            Fault::Sensor { sensor, .. } => sim.set_sensor_fault(slot, *sensor, None),
            Fault::Spectrum(_) => sim.set_spectrum_fault(slot, None),
            Fault::IdUnreadable => sim.set_id_unreadable(slot, false),
            Fault::Unplug => unreachable!("handled by the rig"),
        }
    }
}
