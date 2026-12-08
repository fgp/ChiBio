//! Fault-injection vocabulary of the simulator.

use std::time::Duration;

use chibio_api::backend::BackendError;
use chibio_clock::Signal;

/// The raw backend operations (one per [`chibio_api::backend::SlotBackend`]
/// method), for targeting faults and counting calls.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum OpKind {
    Probe,
    ReadId,
    Init,
    PowerLost,
    SetOutput,
    SetPump,
    ReadTemperature,
    ReadSpectrum,
    AllOff,
    EmergencyOff,
}

impl OpKind {
    /// Nominal duration of the operation on the real hardware.
    pub fn nominal_duration(self) -> Duration {
        match self {
            OpKind::Probe | OpKind::PowerLost | OpKind::SetOutput | OpKind::SetPump | OpKind::EmergencyOff => {
                Duration::from_millis(5)
            }
            OpKind::ReadId => Duration::from_millis(10),
            OpKind::Init => Duration::from_millis(1500),
            OpKind::ReadTemperature => Duration::from_millis(3),
            // The integration time is added by the caller.
            OpKind::ReadSpectrum => Duration::ZERO,
            OpKind::AllOff => Duration::from_millis(20),
        }
    }
}

/// How an injected failure presents itself.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum FailKind {
    /// A NACK: [`BackendError::NoDevice`] (a *probe* reports `Ok(false)`).
    Nack,
    /// A failed transfer: [`BackendError::Bus`].
    Bus,
    /// A transfer timeout: [`BackendError::Timeout`].
    Timeout,
}

impl FailKind {
    /// The error this kind produces.
    pub fn error(self, detail: impl Into<String>) -> BackendError {
        let detail = detail.into();
        match self {
            FailKind::Nack => BackendError::NoDevice { detail },
            FailKind::Bus => BackendError::Bus { detail },
            FailKind::Timeout => BackendError::Timeout { detail },
        }
    }
}

/// "Fail the next N operations."
#[derive(Clone, Copy, Debug)]
pub struct FailSpec {
    /// How many matching operations still fail.
    pub count: u32,
    pub kind: FailKind,
    /// Only this operation kind (and only these consume the count); `None` =
    /// every operation.
    pub only: Option<OpKind>,
}

/// A misbehaving thermometer.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum SensorFault {
    /// Frozen: keeps returning the last value (a *stale* sensor).
    Stuck,
    /// Always this value (e.g. an implausible 150 or −40).
    Fixed(f64),
    /// Random garbage, uniform in `[min, max)` on every read.
    Garbage { min: f64, max: f64 },
    /// Every read fails.
    Fail(FailKind),
}

/// A misbehaving spectrometer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpectrumFault {
    /// Every channel reads this constant.
    Stuck(u16),
    /// Every channel reads 65535 (and `saturated` is set).
    Saturated,
    /// Random 16-bit garbage on every channel.
    Garbage,
    /// Every shot fails.
    Fail(FailKind),
}

/// "Hang the next operations": block until released (or until `timeout`,
/// after which the operation fails with [`BackendError::Timeout`]).
#[derive(Clone, Copy, Debug)]
pub struct HangSpec {
    /// Number of operations that hang; `None` = all until released.
    pub ops: Option<u32>,
    /// Give up after this long (on the simulator's clock); `None` = wait for
    /// a release.
    pub timeout: Option<Duration>,
}

/// Faults attached to a slot (connector, cable, bus path).
#[derive(Default)]
pub(crate) struct SlotFaults {
    pub fail: Option<FailSpec>,
    pub bus_jam: bool,
    pub slow: Option<(Duration, Option<u32>)>,
    pub hang: Option<ActiveHang>,
}

pub(crate) struct ActiveHang {
    pub remaining: Option<u32>,
    pub timeout: Option<Duration>,
    pub signal: Signal,
}

/// Faults attached to a reactor (travel with it when it is moved).
#[derive(Default)]
pub(crate) struct ReactorFaults {
    pub sensors: std::collections::HashMap<chibio_api::backend::TempSensor, SensorFault>,
    pub spectrum: Option<SpectrumFault>,
    pub id_unreadable: bool,
    pub led_ambiguous: bool,
}
