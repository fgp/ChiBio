//! `FakeBus`: an in-memory I2C bus with the multiplexer and register-level
//! chip models of up to eight reactors, a transfer trace, and fault injection
//! (NACKs, timeouts, wrong read values, slot jams, a global jam, misrouted
//! transfers, writes that take effect although the call fails).
//!
//! This is test-support code only: nothing here is used by the production
//! `RealBackend` path (it is generic over [`crate::i2c::I2cBus`]). Faults the
//! kernel/`strace` cannot produce on the device (a *wrong* channel answering,
//! a half-applied register write) are produced here
//! (docs/FAULT-TEST-PLAN.md §3.1 B5, §3.4 A2, §4.2).
//!
//! "Fail after N of 4 register writes" is
//! `inject_after(Match::addr(0x60).writes(), N, count, Fail(..))`: the first
//! `N` matching writes land on the chip, the rest fail.
//!
//! The chip models follow `tools/legacy_harness/fakes.py` on the branch `legacy_harness` (the models that
//! produced the golden traces), so the same setups give the same register
//! values and AS7341 counts.
//!
//! Jam model (docs/hal.md, "Jammed slot"): selecting a *jamming* slot makes the
//! bus stuck — every later transfer (also to the multiplexer) times out —
//! until the multiplexer RESET pin is pulsed. A *global* jam (all reactors
//! unpowered, or a fault upstream of the multiplexer) makes every transfer
//! time out regardless of the reset.

use std::collections::BTreeSet;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use chibio_api::ids::{Band, Slot};

use crate::bus::MUX_ADDR;
use crate::gpio::{OutputPin, Sleeper};
use crate::i2c::{I2cBus, I2cError, I2cOp};

// ---------------------------------------------------------------------------
// Chip models
// ---------------------------------------------------------------------------

/// MCP9808: T_A register with alert flags (limits at power-up 0 °C).
#[derive(Clone, Debug)]
pub struct Mcp9808 {
    pub temp_c: f64,
}

impl Mcp9808 {
    pub fn temp_register(&self) -> u16 {
        let t = self.temp_c;
        let raw = ((t.abs() * 16.0).round_ties_even() as u16) & 0x0FFF;
        let word = if t < 0.0 { (!raw).wrapping_add(1) & 0x1FFF } else { raw };
        let flags = (u16::from(t >= 0.0) << 15) | (u16::from(t > 0.0) << 14) | (u16::from(t < 0.0) << 13);
        flags | word
    }

    fn reg16(&self, reg: u8) -> Option<u16> {
        match reg {
            0x01 => Some(0x0000),
            0x05 => Some(self.temp_register()),
            0x06 => Some(0x0054),
            0x07 => Some(0x0400),
            _ => None,
        }
    }
}

/// MLX90614: TOBJ1 and the ID words (SMBus words, LSB first).
#[derive(Clone, Debug)]
pub struct Mlx90614 {
    pub temp_c: f64,
    pub id_words: [u16; 4],
    /// Forces the raw TOBJ1 word (e.g. the "1000 °C" glitch).
    pub raw_override: Option<u16>,
}

impl Mlx90614 {
    fn word(&self, reg: u8) -> Option<u16> {
        match reg {
            0x07 => Some(self.raw_override.unwrap_or(((self.temp_c + 273.15) / 0.02).round_ties_even() as u16)),
            0x3C..=0x3F => Some(self.id_words[(reg - 0x3C) as usize]),
            _ => None,
        }
    }
}

/// PCA9685: plain register file with the PRESCALE write protection and the
/// ALL_LED broadcast.
#[derive(Clone, Debug)]
pub struct Pca9685 {
    pub regs: [u8; 256],
}

impl Default for Pca9685 {
    fn default() -> Self {
        let mut p = Pca9685 { regs: [0; 256] };
        p.power_on();
        p
    }
}

impl Pca9685 {
    pub fn power_on(&mut self) {
        self.regs = [0; 256];
        self.regs[0x00] = 0x11;
        self.regs[0x01] = 0x04;
        self.regs[0x02] = 0xE2;
        self.regs[0x03] = 0xE4;
        self.regs[0x04] = 0xE8;
        self.regs[0x05] = 0xE0;
        self.regs[0xFD] = 0x10;
        self.regs[0xFE] = 0x1E;
    }

    fn write(&mut self, reg: u8, v: u8) {
        if reg == 0xFE && self.regs[0x00] & 0x10 == 0 {
            return;
        }
        self.regs[reg as usize] = v;
        if (0xFA..=0xFD).contains(&reg) {
            for ch in 0..16usize {
                self.regs[0x06 + 4 * ch + (reg - 0xFA) as usize] = v;
            }
        }
    }

    /// Duty of the channel whose ON_L register is `on_l` (ON assumed 0).
    pub fn duty(&self, on_l: u8) -> f64 {
        let lo = self.regs[on_l as usize + 2];
        let hi = self.regs[on_l as usize + 3];
        f64::from((u16::from(hi & 0x0F) << 8) | u16::from(lo)) / 4096.0
    }
}

/// The laser DAC: remembers every `(first, second)` byte pair written.
#[derive(Clone, Debug, Default)]
pub struct Dac {
    pub words: Vec<(u8, u8)>,
}

impl Dac {
    pub fn last_word(&self) -> u16 {
        self.words.last().map(|&(h, l)| (u16::from(h) << 8) | u16::from(l)).unwrap_or(0)
    }
}

/// AS7341: registers, SMUX RAM (`0x00`–`0x13`), modelled counts.
#[derive(Clone, Debug)]
pub struct As7341 {
    pub regs: [u8; 256],
    /// Overrides the modelled ADC counts.
    pub fixed_counts: Option<[u16; 6]>,
}

impl Default for As7341 {
    fn default() -> Self {
        As7341 { regs: [0; 256], fixed_counts: None }
    }
}

/// SMUX RAM address → (band on the high nibble, band on the low nibble), the
/// full physical map (including `0x09` and `0x13`, which the legacy code
/// never wrote).
fn as7341_pixels(addr: u8) -> (Option<Band>, Option<Band>) {
    use Band::*;
    match addr {
        0x00 => (Some(Nm470), None),
        0x01 => (None, Some(Nm410)),
        0x03 => (Some(Nm670), None),
        0x04 => (None, Some(Nm583)),
        0x05 => (Some(Nm510), Some(Nm440)),
        0x06 => (Some(Nm550), None),
        0x07 => (None, Some(Nm620)),
        0x08 => (Some(Clear), None),
        0x09 => (Some(Nm550), None),
        0x0A => (None, Some(Nm620)),
        0x0C => (Some(Nm440), None),
        0x0D => (None, Some(Nm510)),
        0x0E => (Some(Nm583), Some(Nm670)),
        0x0F => (Some(Nm470), None),
        0x10 => (None, Some(Nm410)),
        0x11 => (Some(Clear), None),
        0x12 => (Some(Dark), None),
        0x13 => (None, Some(Nir)),
        _ => (None, None),
    }
}

/// Static configuration of one fake reactor (as in `fakes.py`).
#[derive(Clone, Debug)]
pub struct ReactorConfig {
    pub internal_c: f64,
    pub external_c: f64,
    pub ir_c: f64,
    pub id_words: [u16; 4],
    /// 1 or 2: which probe LED (G or H) the board has.
    pub led_version: u8,
    pub ambient: f64,
    pub clear_ambient: f64,
}

impl Default for ReactorConfig {
    fn default() -> Self {
        ReactorConfig {
            internal_c: 25.0,
            external_c: 22.0,
            ir_c: 24.5,
            id_words: [4660, 22136, 39030, 52651],
            led_version: 1,
            ambient: 50.0,
            clear_ambient: 120.0,
        }
    }
}

/// One fake reactor: all its chips.
#[derive(Clone, Debug)]
pub struct FakeReactor {
    pub cfg: ReactorConfig,
    pub mcp_int: Mcp9808,
    pub mcp_ext: Mcp9808,
    pub mlx: Mlx90614,
    pub pwm: Pca9685,
    pub pumps: Pca9685,
    pub dac: Dac,
    pub as7341: As7341,
}

/// PWM channel (ON_L) → band responses per unit duty (`fakes.py`).
fn led_response(version: u8) -> Vec<(u8, Vec<(Band, f64)>)> {
    use Band::*;
    let mut v = vec![
        (0x0E, vec![(Nm410, 6000.0)]),
        (0x16, vec![(Nm440, 6000.0), (Nm470, 6000.0)]),
        (0x0A, vec![(Nm510, 6000.0)]),
        (0x1A, vec![(Nm510, 3000.0), (Nm550, 6000.0)]),
        (0x22, vec![(Nm583, 4000.0), (Nm620, 2000.0)]),
        (0x1E, vec![(Nm620, 6000.0)]),
        (0x2E, vec![(Nm550, 4000.0), (Nm583, 2000.0)]),
    ];
    if version == 1 {
        v.push((0x12, vec![(Nm583, 20000.0), (Clear, 20000.0), (Nm470, 8000.0)]));
    } else {
        v.push((0x26, vec![(Nm583, 20000.0), (Nm620, 8000.0)]));
    }
    v
}

impl FakeReactor {
    pub fn new(cfg: ReactorConfig) -> FakeReactor {
        FakeReactor {
            mcp_int: Mcp9808 { temp_c: cfg.internal_c },
            mcp_ext: Mcp9808 { temp_c: cfg.external_c },
            mlx: Mlx90614 { temp_c: cfg.ir_c, id_words: cfg.id_words, raw_override: None },
            pwm: Pca9685::default(),
            pumps: Pca9685::default(),
            dac: Dac::default(),
            as7341: As7341::default(),
            cfg,
        }
    }

    /// Power cycle: every chip back to its power-on state.
    pub fn power_cycle(&mut self) {
        self.pwm.power_on();
        self.pumps.power_on();
        self.dac = Dac::default();
        self.as7341 = As7341 { fixed_counts: self.as7341.fixed_counts, ..As7341::default() };
    }

    fn band_signal(&self, band: Band) -> f64 {
        let mut sig = match band {
            Band::Clear => self.cfg.clear_ambient,
            Band::Dark => 0.0,
            _ => self.cfg.ambient,
        };
        for (on_l, chans) in led_response(self.cfg.led_version) {
            for (b, k) in chans {
                if b == band {
                    sig += self.pwm.duty(on_l) * k;
                }
            }
        }
        let dac = (f64::from(self.dac.last_word()) / 4095.0).min(1.0);
        match band {
            Band::Nm670 => sig += dac * 12000.0,
            Band::Nm620 => sig += dac * 3000.0,
            _ => {}
        }
        sig
    }

    /// The modelled ADC counts for the current SMUX RAM, gain and steps.
    pub fn adc_counts(&self) -> [u16; 6] {
        if let Some(c) = self.as7341.fixed_counts {
            return c;
        }
        let r = &self.as7341.regs;
        let g = r[0xAA] & 0x1F;
        let gain = if g == 0 { 0.5 } else { 2f64.powi(i32::from(g) - 1) };
        let factor = (f64::from(r[0x81]) + 1.0) / 256.0 * gain;
        let mut per_adc: [BTreeSet<Band>; 6] = Default::default();
        for addr in 0..0x14u8 {
            let byte = r[addr as usize];
            let (a, b) = as7341_pixels(addr);
            for (band, nib) in [(a, byte >> 4), (b, byte & 0x0F)] {
                if let Some(band) = band {
                    if (1..=6).contains(&nib) {
                        per_adc[(nib - 1) as usize].insert(band);
                    }
                }
            }
        }
        let mut out = [0u16; 6];
        for (o, set) in out.iter_mut().zip(per_adc.iter()) {
            let s: f64 = set.iter().map(|b| self.band_signal(*b)).sum();
            *o = (s * factor).round_ties_even().min(65535.0) as u16;
        }
        out
    }

    fn exec(&mut self, addr: u8, op: I2cOp) -> Result<u16, I2cError> {
        let nack = || Err(I2cError::Nack(format!("fake: nothing at 0x{addr:02x} / {op:?}")));
        match (addr, op) {
            (0x18 | 0x1b, I2cOp::ReadWordData(reg)) => {
                let m = if addr == 0x18 { &self.mcp_int } else { &self.mcp_ext };
                match m.reg16(reg) {
                    // MSB first on the wire → low byte of the SMBus word.
                    Some(w) => Ok(w.swap_bytes()),
                    None => nack(),
                }
            }
            (0x18 | 0x1b, I2cOp::ReadByteData(reg)) => {
                let m = if addr == 0x18 { &self.mcp_int } else { &self.mcp_ext };
                m.reg16(reg).map(|w| w >> 8).ok_or(()).or_else(|_| nack())
            }
            (0x5a, I2cOp::ReadWordData(reg)) => self.mlx.word(reg).ok_or(()).or_else(|_| nack()),
            (0x60 | 0x61, I2cOp::WriteByteData(reg, v)) => {
                let chip = if addr == 0x60 { &mut self.pwm } else { &mut self.pumps };
                chip.write(reg, v);
                Ok(0)
            }
            (0x60 | 0x61, I2cOp::ReadByteData(reg)) => {
                Ok(u16::from(if addr == 0x60 { &self.pwm } else { &self.pumps }.regs[reg as usize]))
            }
            (0x48, I2cOp::WriteByteData(reg, v)) => {
                self.dac.words.push((reg, v));
                Ok(0)
            }
            (0x39, I2cOp::WriteByteData(reg, v)) => {
                self.as7341.regs[reg as usize] = v;
                Ok(0)
            }
            (0x39, I2cOp::ReadByteData(reg)) => {
                let v = match reg {
                    0x94 => 0x01,
                    0x95..=0xA0 => {
                        let i = (reg - 0x95) as usize;
                        let c = self.adc_counts()[i / 2];
                        if i % 2 == 1 { c >> 8 } else { c & 0xFF }
                    }
                    _ => u16::from(self.as7341.regs[reg as usize]),
                };
                Ok(v)
            }
            _ => nack(),
        }
    }
}

// ---------------------------------------------------------------------------
// Trace
// ---------------------------------------------------------------------------

/// One recorded event.
#[derive(Clone, Debug, PartialEq)]
pub enum Event {
    MuxWrite(u8),
    MuxRead(u8),
    Write8 { addr: u8, reg: u8, value: u8 },
    Read8 { addr: u8, reg: u8, value: u8 },
    /// SMBus word, raw (first wire byte low).
    ReadWord { addr: u8, reg: u8, value: u16 },
    Sleep(Duration),
    /// `"P8_15"` (mux reset).
    Gpio { pin: &'static str, high: bool },
}

#[derive(Clone, Debug, PartialEq)]
pub struct Rec {
    pub event: Event,
    /// Selected slot for device transfers.
    pub slot: Option<Slot>,
    /// The transfer failed (value = attempted write, or 0 for reads).
    pub err: bool,
}

// ---------------------------------------------------------------------------
// Fault injection
// ---------------------------------------------------------------------------

/// Which transfers a fault applies to (all `None` = every transfer).
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Match {
    pub addr: Option<u8>,
    pub reg: Option<u8>,
    /// `Some(true)` reads only, `Some(false)` writes only.
    pub read: Option<bool>,
    pub slot: Option<Slot>,
}

impl Match {
    pub fn addr(addr: u8) -> Match {
        Match { addr: Some(addr), ..Match::default() }
    }
    pub fn reg(mut self, reg: u8) -> Match {
        self.reg = Some(reg);
        self
    }
    pub fn reads(mut self) -> Match {
        self.read = Some(true);
        self
    }
    pub fn writes(mut self) -> Match {
        self.read = Some(false);
        self
    }
    pub fn slot(mut self, s: Slot) -> Match {
        self.slot = Some(s);
        self
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum FaultAction {
    Fail(I2cError),
    /// A read returns this value instead.
    ReadValue(u16),
    /// A write is acknowledged but has no effect (legacy "write dropped").
    Drop,
    /// The transfer takes effect on the chip, but the call fails with this
    /// error (a lost ack: partial write, A2). For a read the value is
    /// discarded.
    AppliedButFail(I2cError),
    /// The multiplexer (verifiably) selected the right channel, but the
    /// transfer is served by the reactor in this other slot, or by nothing
    /// (`None`: it NACKs) — a wrong/no channel (B5). Only for transfers to
    /// chips, not to the multiplexer.
    Misroute(Option<Slot>),
}

struct Fault {
    matcher: Match,
    /// Matching transfers to let through before the fault applies.
    skip: u32,
    remaining: u32,
    action: FaultAction,
}

pub fn nack() -> I2cError {
    I2cError::Nack("injected NACK".into())
}

pub fn timeout() -> I2cError {
    I2cError::Timeout("injected timeout".into())
}

// ---------------------------------------------------------------------------
// The bus
// ---------------------------------------------------------------------------

/// Shared state of a [`FakeBus`].
pub struct FakeState {
    pub mux: u8,
    pub reactors: [Option<FakeReactor>; 8],
    pub trace: Vec<Rec>,
    pub recording: bool,
    faults: Vec<Fault>,
    /// Slots that jam the bus when selected.
    pub jam_slots: BTreeSet<Slot>,
    /// The bus is currently stuck (cleared by the mux reset).
    pub stuck: bool,
    /// The driver has crashed: every transfer fails until it is reloaded.
    pub driver_crashed: bool,
    /// How long a driver reload takes (real time).
    pub reload_takes: Duration,
    /// Every transfer times out, reset or not.
    pub global_jam: bool,
    pub transfers: u64,
    pub watchdog_edges: u64,
    pub reset_pulses: u64,
    pub sleeps: Vec<Duration>,
}

/// The fake bus handle (cheap to clone; all clones share the state).
#[derive(Clone)]
pub struct FakeBus(Arc<Mutex<FakeState>>);

impl Default for FakeBus {
    fn default() -> Self {
        FakeBus::new()
    }
}

impl FakeBus {
    pub fn new() -> FakeBus {
        FakeBus(Arc::new(Mutex::new(FakeState {
            mux: 0,
            reactors: Default::default(),
            trace: Vec::new(),
            recording: true,
            faults: Vec::new(),
            jam_slots: BTreeSet::new(),
            stuck: false,
            driver_crashed: false,
            reload_takes: Duration::ZERO,
            global_jam: false,
            transfers: 0,
            watchdog_edges: 0,
            reset_pulses: 0,
            sleeps: Vec::new(),
        })))
    }

    pub fn state(&self) -> MutexGuard<'_, FakeState> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Plugs a reactor into `slot`.
    pub fn plug(&self, slot: Slot, cfg: ReactorConfig) {
        self.state().reactors[slot.index()] = Some(FakeReactor::new(cfg));
    }

    pub fn unplug(&self, slot: Slot) {
        self.state().reactors[slot.index()] = None;
    }

    /// Runs `f` on the reactor in `slot` (panics if empty).
    pub fn with_reactor<T>(&self, slot: Slot, f: impl FnOnce(&mut FakeReactor) -> T) -> T {
        let mut s = self.state();
        f(s.reactors[slot.index()].as_mut().expect("no fake reactor in slot"))
    }

    /// Injects a fault for the next `count` matching transfers.
    pub fn inject(&self, matcher: Match, count: u32, action: FaultAction) {
        self.inject_after(matcher, 0, count, action);
    }

    /// Like [`FakeBus::inject`], but lets the first `skip` matching transfers
    /// through.
    pub fn inject_after(&self, matcher: Match, skip: u32, count: u32, action: FaultAction) {
        self.state().faults.push(Fault { matcher, skip, remaining: count, action });
    }

    /// Removes every injected fault (the jam flags are separate).
    pub fn clear_faults(&self) {
        self.state().faults.clear();
    }

    pub fn set_jam(&self, slot: Slot, jams: bool) {
        let mut s = self.state();
        if jams {
            s.jam_slots.insert(slot);
        } else {
            s.jam_slots.remove(&slot);
        }
    }

    pub fn set_global_jam(&self, jam: bool) {
        self.state().global_jam = jam;
    }

    pub fn take_trace(&self) -> Vec<Rec> {
        std::mem::take(&mut self.state().trace)
    }

    pub fn clear_trace(&self) {
        self.state().trace.clear();
    }

    /// The multiplexer RESET pin (`P8_15`).
    pub fn reset_pin(&self) -> FakePin {
        FakePin { bus: self.clone(), kind: PinKind::MuxReset, level: true }
    }

    /// The watchdog pin (`P8_11`).
    pub fn watchdog_pin(&self) -> FakePin {
        FakePin { bus: self.clone(), kind: PinKind::Watchdog, level: false }
    }

    /// A sleeper that records sleeps in the trace and returns at once.
    pub fn sleeper(&self) -> FakeSleeper {
        FakeSleeper { bus: self.clone(), real: false }
    }

    /// A sleeper that records sleeps and really sleeps (concurrency tests).
    pub fn real_sleeper(&self) -> FakeSleeper {
        FakeSleeper { bus: self.clone(), real: true }
    }
}

impl FakeState {
    /// The normal model: the multiplexer, or the chips of the selected
    /// reactor (`route`: `Some(target)` overrides the routing, `Some(None)`
    /// = nothing answers).
    fn serve(&mut self, addr: u8, op: I2cOp, route: Option<Option<Slot>>) -> Result<u16, I2cError> {
        if addr == MUX_ADDR {
            return match op {
                I2cOp::WriteByteData(_, m) => {
                    self.mux = m;
                    if self.jam_slots.iter().any(|j| m & j.mux_mask() != 0) {
                        self.stuck = true;
                    }
                    Ok(0)
                }
                I2cOp::ReadByte => Ok(u16::from(self.mux)),
                _ => Err(I2cError::Nack("fake mux: unsupported op".into())),
            };
        }
        let mux = self.mux;
        let sel: Vec<usize> = match route {
            Some(Some(to)) => vec![to.index()],
            Some(None) => Vec::new(),
            None => (0..8).filter(|i| mux & (1 << i) != 0).collect(),
        };
        let sel: Vec<usize> = sel.into_iter().filter(|i| self.reactors[*i].is_some()).collect();
        match sel.as_slice() {
            [] => Err(I2cError::Nack(format!("fake: no reactor selected for 0x{addr:02x}"))),
            [i] => self.reactors[*i].as_mut().expect("checked").exec(addr, op),
            _ => Err(I2cError::Other("fake: several reactors selected (collision)".into())),
        }
    }

    fn selected_slot(&self) -> Option<Slot> {
        if self.mux.count_ones() == 1 { Slot::from_index(self.mux.trailing_zeros() as usize) } else { None }
    }

    fn record(&mut self, event: Event, slot: Option<Slot>, err: bool) {
        if self.recording {
            self.trace.push(Rec { event, slot, err });
        }
    }

    fn event(addr: u8, op: I2cOp, value: u16) -> Event {
        match op {
            I2cOp::ReadByte if addr == MUX_ADDR => Event::MuxRead(value as u8),
            I2cOp::WriteByteData(_, v) if addr == MUX_ADDR => Event::MuxWrite(v),
            I2cOp::ReadByte => Event::Read8 { addr, reg: 0, value: value as u8 },
            I2cOp::WriteByteData(reg, v) => Event::Write8 { addr, reg, value: v },
            I2cOp::ReadByteData(reg) => Event::Read8 { addr, reg, value: value as u8 },
            I2cOp::ReadWordData(reg) => Event::ReadWord { addr, reg, value },
        }
    }

    fn take_fault(&mut self, addr: u8, op: I2cOp, slot: Option<Slot>) -> Option<FaultAction> {
        let (reg, read) = match op {
            I2cOp::ReadByte => (None, true),
            I2cOp::WriteByteData(r, _) => (Some(r), false),
            I2cOp::ReadByteData(r) | I2cOp::ReadWordData(r) => (Some(r), true),
        };
        let f = self.faults.iter_mut().find(|f| {
            f.remaining > 0
                && f.matcher.addr.is_none_or(|a| a == addr)
                && f.matcher.reg.is_none_or(|r| Some(r) == reg)
                && f.matcher.read.is_none_or(|r| r == read)
                && f.matcher.slot.is_none_or(|s| Some(s) == slot)
        })?;
        if f.skip > 0 {
            f.skip -= 1;
            return None;
        }
        f.remaining -= 1;
        Some(f.action.clone())
    }
}

impl I2cBus for FakeBus {
    fn reload_driver(&mut self) -> std::io::Result<()> {
        let took = self.state().reload_takes;
        std::thread::sleep(took);
        self.state().driver_crashed = false;
        Ok(())
    }

    fn exec(&mut self, addr: u8, op: I2cOp) -> Result<u16, I2cError> {
        let mut s = self.state();
        s.transfers += 1;
        let slot = if addr == MUX_ADDR { None } else { s.selected_slot() };
        let attempted = match op {
            I2cOp::WriteByteData(_, v) => u16::from(v),
            _ => 0,
        };
        if s.global_jam || s.stuck || s.driver_crashed {
            s.record(FakeState::event(addr, op, attempted), slot, true);
            return Err(I2cError::Timeout("fake: bus stuck (SDA held low)".into()));
        }
        let fault = s.take_fault(addr, op, slot);
        let result = match fault {
            Some(FaultAction::Fail(e)) => Err(e),
            Some(FaultAction::ReadValue(v)) => Ok(v),
            Some(FaultAction::Drop) => Ok(0),
            Some(FaultAction::AppliedButFail(e)) => s.serve(addr, op, None).and(Err(e)),
            Some(FaultAction::Misroute(to)) if addr != MUX_ADDR => s.serve(addr, op, Some(to)),
            Some(FaultAction::Misroute(_)) | None => s.serve(addr, op, None),
        };
        let value = *result.as_ref().unwrap_or(&attempted);
        let value = if matches!(op, I2cOp::WriteByteData(..)) { attempted } else { value };
        s.record(FakeState::event(addr, op, value), slot, result.is_err());
        result
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PinKind {
    MuxReset,
    Watchdog,
}

/// A GPIO of the fake board.
pub struct FakePin {
    bus: FakeBus,
    kind: PinKind,
    level: bool,
}

impl OutputPin for FakePin {
    fn set(&mut self, high: bool) -> std::io::Result<()> {
        let mut s = self.bus.state();
        match self.kind {
            PinKind::MuxReset => {
                if self.level && !high {
                    // RESET asserted: all channels off, the bus is released
                    // unless the fault is upstream of the multiplexer.
                    s.mux = 0;
                    s.stuck = false;
                    s.reset_pulses += 1;
                }
                s.record(Event::Gpio { pin: "P8_15", high }, None, false);
            }
            PinKind::Watchdog => {
                if self.level != high {
                    s.watchdog_edges += 1;
                }
            }
        }
        self.level = high;
        Ok(())
    }
}

/// Records sleeps in the fake trace.
pub struct FakeSleeper {
    bus: FakeBus,
    real: bool,
}

impl Sleeper for FakeSleeper {
    fn sleep(&self, d: Duration) {
        {
            let mut s = self.bus.state();
            s.sleeps.push(d);
            s.record(Event::Sleep(d), None, false);
        }
        if self.real {
            std::thread::sleep(d);
        }
    }
}
