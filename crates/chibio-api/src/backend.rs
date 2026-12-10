//! The backend abstraction under `chibio-hal-core` (docs/hal.md, "Backends and
//! drivers").
//!
//! `chibio-hal-core` contains **one** implementation of everything above the
//! chips, generic over a [`Backend`]:
//! routing by device ID, scanning (duplicate/unidentified detection),
//! per-slot executors, leases and TTLs, the thermal interlock, the actuator
//! envelope (range checks, stirrer spin-up), spectrum illumination and
//! restore, multi-shot spectra, the IR glitch filter, the fault state machine,
//! `boot_epoch`, and the watchdog policy (gating on executor progress and bus
//! health).
//!
//! A backend provides only **raw, per-chip-group operations**. There are two:
//! * the real hardware (`chibio-hal`: Linux I2C, multiplexer, drivers, GPIO);
//! * the simulator (`chibio-sim`: physics on a [`chibio_clock::Clock`], fault
//!   injection).
//!
//! # Division of responsibilities
//! | Concern | Backend | Core |
//! |---|---|---|
//! | Multiplexer select/verify/deselect, bus lock per burst | ✔ | |
//! | Retrying a failed burst (3×, 10/20/40 ms), mux reset via P8_15 | ✔ | |
//! | PWM read-back verification (reactor PCA9685) | ✔ | |
//! | Register sequences, decoding, legacy constants (prescales, `sf = 0.303`) | ✔ | |
//! | LED-version detection (part of [`SlotBackend::init`]) | ✔ | |
//! | AS7341 SMUX/bank/timing, retry-once-with-reset per shot | ✔ | |
//! | Range checks, TTLs, leases, spin-up timing, illumination restore | | ✔ |
//! | Counting failures → `Faulted`; scans; `boot_epoch` | | ✔ |
//! | Thermal interlock, IR glitch filter | | ✔ |
//! | Watchdog timing and gating (backend only drives the pin) | | ✔ |
//!
//! # Threading model
//! * The core opens one [`SlotBackend`] per slot ([`Backend::open_slot`]) and
//!   moves it into that slot's executor thread. Only that thread calls it
//!   (`&mut self`), so a slot backend needs no internal locking for its own
//!   state. Slot backends of one real backend share the bus internally; the
//!   bus lock is held only for one select-transfer-deselect burst and
//!   **never across a sleep**.
//! * [`Backend`] methods (`&self`) may be called from any thread (watchdog
//!   thread, health queries).
//! * Slot-backend methods may block (I2C transfers, the spectrometer
//!   integration time, LED detection). Expected durations are documented per
//!   method; the core flags an executor whose job has made no progress (no
//!   call returned) for longer than `executor_stuck_after` (5 s) as stuck.
//! * On virtual time, the simulator sleeps through its clock; the core's
//!   executor threads are virtual-time participants (see `chibio_clock`).
//!
//! # Values
//! The core validates every argument before calling a backend (levels in
//! `[0, 1]`, ≤ 6 distinct bands per shot, gain ≤ 10, …). A backend may treat a
//! violation as a bug and return [`BackendError::InvalidArgument`].

use serde::{Deserialize, Serialize};

use crate::hal::{BackendKind, BusHealth, LedVersion};
use crate::ids::{Band, DeviceId, Output, PumpId, Slot};

/// A backend failure. The core maps these to [`crate::hal::HalError`]:
///
/// | Variant | Scope | Core reaction |
/// |---|---|---|
/// | `NoDevice` | slot | from `probe`: empty slot; else a failure |
/// | `Bus`, `Timeout` | slot | failure counter (5 → `Faulted`) |
/// | `BusJam` | slot | immediately `Faulted (bus jam)`, quarantine + back-off re-probe |
/// | `Mux` | bus | bus health; > 10 s unusable → global `BusFault` |
/// | `InvalidArgument`, `Unsupported` | call | `HalError::Internal` (core bug) |
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, thiserror::Error)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum BackendError {
    /// Nothing answered at the addressed chip (NACK after retries). From
    /// `probe` this means "empty"; from anything else, "unplugged mid-run".
    #[error("no device answered: {detail}")]
    NoDevice { detail: String },
    /// A transfer on this slot failed after retries (NACK mid-transfer,
    /// read-back mismatch, nonsense data); the bus itself is fine. Counts
    /// towards this reactor's failure counter.
    #[error("bus error: {detail}")]
    Bus { detail: String },
    /// A transfer on this slot timed out (`ETIMEDOUT`) after retries, but the
    /// bus was usable again once the slot was deselected. Counts like `Bus`.
    #[error("timeout on slot: {detail}")]
    Timeout { detail: String },
    /// **This slot jams the bus**: after selecting its channel, SDA/SCL are
    /// held low (unpowered/faulty reactor or cable; `ETIMEDOUT`/`EBUSY`,
    /// "timeout waiting for bus ready"). The backend has already deselected,
    /// reset the multiplexer (P8_15) and verified that the bus works with no
    /// channel selected. The core quarantines the slot as
    /// `Faulted (bus jam)` with back-off re-probes; other slots continue.
    #[error("slot jams the bus: {detail}")]
    BusJam { detail: String },
    /// The bus is unusable independently of any slot: the multiplexer cannot
    /// be switched/verified, or the bus stays jammed with no channel selected
    /// even after a mux reset. The core treats this as bus-level (towards a
    /// global `BusFault`), not as a failure of this reactor.
    #[error("bus unusable: {detail}")]
    Mux { detail: String },
    /// The core passed an argument the backend cannot accept (a core bug).
    #[error("invalid argument: {detail}")]
    InvalidArgument { detail: String },
    /// Something the backend cannot do at all (e.g. the watchdog pin on a
    /// backend without GPIO).
    #[error("unsupported: {detail}")]
    Unsupported { detail: String },
}

/// The thermometers of a reactor.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TempSensor {
    /// MCP9808 at `0x18`. Also the presence probe.
    Internal,
    /// MCP9808 at `0x1b`, on the control board (one for all reactors).
    External,
    /// MLX90614 at `0x5a`, object temperature (RAM `0x07`).
    Ir,
}

/// H-bridge drive of one pump (legacy: full on/off only; slow PWM happens
/// above the HAL).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum PumpDrive {
    /// `In1` = 0, `In2` = 0.
    Off,
    /// `In1` = 1, `In2` = 0.
    Forward,
    /// `In1` = 0, `In2` = 1.
    Reverse,
}

/// One spectrometer shot: at most 6 distinct bands (one per AS7341 ADC).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpectrumShot {
    /// 1–6 distinct bands; band *i* is routed to ADC *i* (legacy `GetLight`).
    pub bands: Vec<Band>,
    /// 0–10.
    pub gain: u8,
    /// 0–255.
    pub steps: u8,
}

/// Result of one [`SpectrumShot`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShotResult {
    /// One count per band, in shot order.
    pub counts: Vec<u16>,
    /// Some ADC read 65535.
    pub saturated: bool,
}

/// Result of [`SlotBackend::init`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SlotInit {
    pub led_version: LedVersion,
    /// `true` if LED detection was ambiguous and `V1` was assumed (legacy
    /// behaviour); the core logs a warning.
    pub led_version_guessed: bool,
}

/// A source of reactor slots: the real bus or the simulator.
///
/// Shared by the core as `Arc<B>`; all methods take `&self` and may be called
/// from any thread.
pub trait Backend: Send + Sync + 'static {
    /// The per-slot handle type.
    type Slot: SlotBackend;

    /// `Real` or `Sim`, for `HalHealth`.
    fn kind(&self) -> BackendKind;

    /// The slots this backend serves, in order (the real backend: all 8).
    fn slots(&self) -> Vec<Slot>;

    /// Opens the handle for `slot`. Called once per slot at core start-up;
    /// does not touch the reactor (no I2C traffic is required).
    fn open_slot(&self, slot: Slot) -> Result<Self::Slot, BackendError>;

    /// Drives the hardware-watchdog pin (P8_11 = gpio45). The core's watchdog
    /// thread calls this with the legacy timing; the backend must not add
    /// delays. The simulator records the calls (for tests) and returns `Ok`.
    ///
    /// **Verified on the device:** the reactors are powered *only* while this
    /// pin is toggling (50 ms high / 150 ms low). Without it every reactor
    /// and the multiplexer lose power and the I2C bus is dead
    /// (`ETIMEDOUT`/`EBUSY`). Hence the core
    /// starts toggling first and waits `watchdog.boot_wait` (2 s) before the
    /// first probe/scan, and every bus access presupposes a running watchdog.
    /// The simulator models this dependency only on request
    /// (`watchdog_powers_reactors`).
    fn set_watchdog_pin(&self, high: bool) -> Result<(), BackendError>;

    /// Current bus health (counters and state), cheap, no I/O.
    fn bus_health(&self) -> BusHealth;

    /// The mux-reset hook: pulses the multiplexer reset (P8_15 low, then
    /// high), leaves no channel selected and verifies that the bus is free
    /// (a transfer to the multiplexer itself succeeds). `Ok` = bus usable
    /// again. After repeated failures the real backend also reloads the kernel's
    /// I2C driver (docs/hal.md, "Global bus fault"). Called by the core at most
    /// once per second while the bus is unusable and powered. Must not be called concurrently with slot
    /// operations' bursts (the backend takes its bus lock). The backend also
    /// performs the same reset internally while handling a slot jam
    /// ([`BackendError::BusJam`]).
    fn recover_bus(&self) -> Result<(), BackendError>;

    /// **Simulator only:** sets the true culture density (OD) of the reactor
    /// in `slot` ("inoculates" the vial). Real hardware has no such thing:
    /// the default, which the real backend keeps, returns `Unsupported`.
    fn sim_set_od(&self, slot: Slot, od: f64) -> Result<(), BackendError> {
        let _ = (slot, od);
        Err(BackendError::Unsupported { detail: "only the simulator backend can set the OD".into() })
    }

    /// **Simulator only:** installs a fault (docs/FAULT-TEST-PLAN.md §4.1).
    /// Real hardware has no fault injection layer: the default, which the
    /// real backend keeps, returns `Unsupported`. The target may name a
    /// device ([`crate::fault::FaultTarget::Device`]); the simulator
    /// resolves it itself.
    fn fault_inject(&self, spec: crate::fault::FaultSpec) -> Result<crate::fault::FaultId, BackendError> {
        let _ = spec;
        Err(BackendError::Unsupported { detail: "only the simulator backend can inject faults".into() })
    }

    /// **Simulator only:** removes the fault `id`, or every fault (`None`);
    /// returns how many were removed (0 for an unknown id). State faults
    /// are undone. Default: `Unsupported`.
    fn fault_clear(&self, id: Option<crate::fault::FaultId>) -> Result<u32, BackendError> {
        let _ = id;
        Err(BackendError::Unsupported { detail: "only the simulator backend can inject faults".into() })
    }

    /// **Simulator only:** the installed faults, ordered by id. Default:
    /// `Unsupported`.
    fn fault_list(&self) -> Result<Vec<crate::fault::ActiveFault>, BackendError> {
        Err(BackendError::Unsupported { detail: "only the simulator backend can inject faults".into() })
    }

    /// **Simulator only:** ground truth of the reactor in `slot`. Default:
    /// `Unsupported`.
    fn sim_snapshot(&self, slot: Slot) -> Result<crate::fault::SimSnapshot, BackendError> {
        let _ = slot;
        Err(BackendError::Unsupported { detail: "only the simulator backend has a ground truth".into() })
    }
}

/// Raw operations on one slot (whatever reactor is plugged in there).
///
/// Owned and called by exactly one executor thread. Typical durations on the
/// real hardware are given per method; none may block indefinitely.
pub trait SlotBackend: Send + 'static {
    /// The slot this handle serves.
    fn slot(&self) -> Slot;

    /// Is a reactor plugged in? Reads the internal thermometer (legacy
    /// `scanDevices`). `Ok(false)` for a clean NACK; `Err` for anything that
    /// is not a clear answer. ≈ 5 ms.
    fn probe(&mut self) -> Result<bool, BackendError>;

    /// Reads the device ID from the IR thermometer (legacy `GetID`: SMBus
    /// words `0x3C`–`0x3F`, decimal strings concatenated). An error here
    /// (with a successful probe) makes the slot `Unidentified`. ≈ 10 ms.
    fn read_device_id(&mut self) -> Result<DeviceId, BackendError>;

    /// Initialises the reactor's chips and leaves every output off:
    /// both PCA9685s set up with the legacy prescales (sleep → `0xFE` prescale
    /// → wake, all-call disabled, sub-address 3 moved off `0x74`), all PWM
    /// channels 0, DAC 0, and the LED board version detected (legacy
    /// sequence with LEDH/LEDG at 0.1 and the `nm583` band, gain 10, 10
    /// steps). Called whenever the core brings a reactor to Ready, after a
    /// slot change and after a detected power loss. ≈ 1–2 s.
    fn init(&mut self) -> Result<SlotInit, BackendError>;

    /// Has the reactor lost power since `init`? (PCA9685 MODE1 or prescale
    /// read back at their power-on defaults.) ≈ 5 ms.
    fn power_lost(&mut self) -> Result<bool, BackendError>;

    /// Sets one output's raw level (`level ∈ [0, 1]`, already validated).
    /// PWM outputs: `OFF = int(level × 4095.99)`, `ON = 0`, then read back and
    /// verify (legacy `setPWM`). Laser: DAC code `int(level × 0.303 × 4095.9)`.
    /// ≈ 5 ms.
    fn set_output(&mut self, output: Output, level: f64) -> Result<(), BackendError>;

    /// Drives one pump's H-bridge (pump-board PCA9685, no read-back, the
    /// writes are repeated as in the legacy code). ≈ 5 ms.
    fn set_pump(&mut self, pump: PumpId, drive: PumpDrive) -> Result<(), BackendError>;

    /// Reads one thermometer in °C, decoded but unfiltered (the core applies
    /// the >100 °C IR glitch filter). ≈ 2–5 ms.
    ///
    /// MCP9808: register `0x05` read as an SMBus word arrives byte-swapped
    /// (the chip is big-endian); swap, take the low 13 bits as two's
    /// complement, divide by 16. (The legacy `bin(x)[6:]` decode is wrong for
    /// negative temperatures; do not copy it.) MLX90614: RAM `0x07` word,
    /// `raw × 0.02 − 273.15`.
    fn read_temperature(&mut self, sensor: TempSensor) -> Result<f64, BackendError>;

    /// Takes one spectrometer shot with whatever illumination is currently on
    /// (the core sets it). Blocks for the integration time,
    /// `(steps + 1) × 2.8 ms + 0.2 s`, without holding the bus lock while
    /// waiting. On failure retries once with a power-cycle of the chip
    /// (legacy `GetLight`), then returns the error. ≤ ≈ 1 s per attempt.
    fn read_spectrum(&mut self, shot: &SpectrumShot) -> Result<ShotResult, BackendError>;

    /// **Emergency off for a jammed slot** (docs/hal.md, "Jammed slot"): ONE
    /// select–write–deselect burst, a single attempt, **no read-back and no
    /// retries** (the core calls [`Backend::recover_bus`] right afterwards,
    /// whatever the outcome): select this slot and switch the reactor
    /// PCA9685 (`0x60`) HEAT and UV channels and the `ALL_LED` registers to 0
    /// (the real backend: `RealSlot::emergency_off`). `Ok` only if the writes
    /// were acknowledged.
    ///
    /// The core calls this only right after the slot reported
    /// [`BackendError::BusJam`] while HEAT or UV may be on. It is the one
    /// sanctioned exception to "a quarantined slot is selected only by the
    /// back-off re-probe". If it fails (or is unsupported), the core escalates
    /// to a controlled power cycle of all reactors. ≈ 5 ms.
    ///
    /// The default returns `Unsupported` (→ escalation), which is safe.
    fn emergency_off(&mut self) -> Result<(), BackendError> {
        Err(BackendError::Unsupported { detail: "emergency_off not implemented by this backend".into() })
    }

    /// Best-effort: every output and pump off (DAC 0, all-call 0 on both
    /// PCA9685s; legacy `turnEverythingOff`). Must try every chip even if one
    /// fails, and report the first error. ≈ 20 ms.
    fn all_off(&mut self) -> Result<(), BackendError>;
}
