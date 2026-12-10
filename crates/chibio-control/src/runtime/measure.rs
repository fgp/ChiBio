//! `measure(request, "handler")` (docs/controlscripts.md, "Measurements"):
//! the request, and the thread that carries it out.
//!
//! A request is an effect of its handler run. When the run has committed,
//! [`start`] runs the measurement on a thread of its own and queues the result
//! for the handler, as a one-shot that carries data. At most one measurement
//! per handler is wanted at a time: a new request for the same handler, a
//! deactivation and a stop cancel the one in flight ([`Timers::start_measuring`],
//! [`Timers::cancel_measurements`]); its result is then dropped.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::sync::Arc;

use chibio_api::hal::{HalResult, OutputLevel};
use chibio_api::ids::{Band, Output};
use chibio_clock::Signal;
use rhai::{Array, Dynamic, EvalAltResult, Map};

use super::convert::num;
use super::engine::{bands_of, panic_message, rt, small_int};
use super::host::{Slot, lock};
use super::{Env, Hardware};

type RResult<T> = Result<T, Box<EvalAltResult>>;

/// A `measure` call.
#[derive(Clone, Debug)]
pub(crate) struct Request {
    handler: String,
    od: Option<u32>,
    temperatures: bool,
    /// By name, in the order of the names.
    fp: Vec<(String, Fp)>,
    spectra: Vec<(String, SpectrumSpec)>,
}

#[derive(Clone, Debug)]
struct Fp {
    led: Output,
    bands: Vec<Band>,
    gain: u8,
    level: Option<f64>,
}

#[derive(Clone, Debug)]
struct SpectrumSpec {
    bands: Vec<Band>,
    gain: u8,
    steps: u8,
    light: Vec<OutputLevel>,
}

/// What a measurement delivers: the handler's argument and `info.error`.
#[derive(Clone, Debug)]
pub(crate) struct Measured {
    pub result: Map,
    pub error: Option<String>,
}

// ---- the request ---------------------------------------------------------------

fn bad(msg: impl std::fmt::Display) -> Box<EvalAltResult> {
    rt(format!("measure: {msg}"))
}

fn map_of(v: Dynamic, what: &str) -> RResult<Map> {
    let t = v.type_name();
    v.try_cast::<Map>().ok_or_else(|| bad(format!("{what} must be a map, not {t}")))
}

fn int_of(v: &Dynamic, what: &str) -> RResult<i64> {
    v.as_int().map_err(|t| bad(format!("{what} must be an integer, not {t}")))
}

fn bands(v: Dynamic, what: &str) -> RResult<Vec<Band>> {
    let t = v.type_name();
    let a = v
        .try_cast::<Array>()
        .ok_or_else(|| bad(format!("{what}: bands must be an array, not {t}")))?;
    let b = bands_of(&a)?;
    if b.is_empty() {
        return Err(bad(format!("{what}: no bands")));
    }
    Ok(b)
}

fn gain(v: &Dynamic, what: &str) -> RResult<u8> {
    let g = int_of(v, &format!("{what}: gain"))?;
    if !(0..=10).contains(&g) {
        return Err(bad(format!("{what}: gain = {g} not in 0..=10")));
    }
    small_int(g, "gain")
}

fn level(v: &Dynamic, what: &str) -> RResult<f64> {
    num(v)
        .filter(|l| (0.0..=1.0).contains(l))
        .ok_or_else(|| bad(format!("{what}: level must be a number in [0, 1], got {v}")))
}

/// Takes a key out of a map; an error if it is not there.
fn need(m: &mut Map, key: &str, what: &str) -> RResult<Dynamic> {
    m.remove(key).ok_or_else(|| bad(format!("{what}: '{key}' is required")))
}

/// What is left in a map after all known keys were taken out.
fn no_more(m: &Map, what: &str) -> RResult<()> {
    match m.keys().next() {
        Some(k) => Err(bad(format!("{what}: unknown key '{k}'"))),
        None => Ok(()),
    }
}

impl Fp {
    fn parse(name: &str, v: Dynamic) -> RResult<Fp> {
        let what = format!("fp.{name}");
        let mut m = map_of(v, &what)?;
        let led = need(&mut m, "led", &what)?.to_string();
        let led: Output = led
            .parse()
            .ok()
            .filter(|o: &Output| o.is_illumination())
            .ok_or_else(|| bad(format!("{what}: '{led}' is not an LED or the laser")))?;
        let b = bands(need(&mut m, "bands", &what)?, &what)?;
        if b.len() > 3 {
            return Err(bad(format!("{what}: 1 to 3 bands (base, emit1, emit2)")));
        }
        let g = gain(&need(&mut m, "gain", &what)?, &what)?;
        let l = m.remove("level").map(|l| level(&l, &what)).transpose()?;
        no_more(&m, &what)?;
        Ok(Fp { led, bands: b, gain: g, level: l })
    }
}

impl SpectrumSpec {
    fn parse(name: &str, v: Dynamic) -> RResult<SpectrumSpec> {
        let what = format!("spectra.{name}");
        let mut m = map_of(v, &what)?;
        let b = bands(need(&mut m, "bands", &what)?, &what)?;
        let g = gain(&need(&mut m, "gain", &what)?, &what)?;
        let steps = small_int(int_of(&need(&mut m, "steps", &what)?, &format!("{what}: steps"))?, "steps")?;
        let mut light = Vec::new();
        if let Some(l) = m.remove("light") {
            for (k, v) in map_of(l, &format!("{what}.light"))? {
                let o: Output = k
                    .parse()
                    .ok()
                    .filter(|o: &Output| o.is_illumination())
                    .ok_or_else(|| bad(format!("{what}: '{k}' is not an LED or the laser")))?;
                light.push(OutputLevel::new(o, level(&v, &what)?));
            }
        }
        no_more(&m, &what)?;
        Ok(SpectrumSpec { bands: b, gain: g, steps, light })
    }
}

impl Request {
    pub fn parse(mut m: Map, handler: &str) -> RResult<Request> {
        let od = match m.remove("od") {
            None => None,
            Some(v) => {
                let n = int_of(&v, "od")?;
                if !(1..=16).contains(&n) {
                    return Err(bad(format!("od = {n} not in 1..=16")));
                }
                u32::try_from(n).ok()
            }
        };
        let temperatures = match m.remove("temperatures") {
            None => false,
            Some(v) => v.as_bool().map_err(|t| bad(format!("temperatures must be a bool, not {t}")))?,
        };
        let mut fp = Vec::new();
        if let Some(v) = m.remove("fp") {
            for (k, v) in map_of(v, "fp")? {
                fp.push((k.to_string(), Fp::parse(&k, v)?));
            }
        }
        let mut spectra = Vec::new();
        if let Some(v) = m.remove("spectra") {
            for (k, v) in map_of(v, "spectra")? {
                spectra.push((k.to_string(), SpectrumSpec::parse(&k, v)?));
            }
        }
        no_more(&m, "the request")?;
        if od.is_none() && !temperatures && fp.is_empty() && spectra.is_empty() {
            return Err(bad("nothing to measure"));
        }
        Ok(Request { handler: handler.to_string(), od, temperatures, fp, spectra })
    }

    // ---- the measurement -------------------------------------------------------

    /// Measures, one part after the other in the legacy order (OD, temperatures,
    /// FP; app.py:2183-2193), then the spectra. A part that fails is `()`; the
    /// others are still measured. Ends early, with a useless result, once
    /// `cancel` is raised.
    fn run(&self, hw: &Hardware, cancel: &Signal) -> Measured {
        let mut result = Map::new();
        let mut errors = Vec::new();
        // The outputs the run has written reach the HAL before the measurement.
        hw.adapters.apply_now();
        if let Some(n) = self.od {
            let r = hw.measure.measure_od_readings(n, Some(cancel)).map(floats);
            result.insert("od".into(), part("od", r, &mut errors));
        }
        if self.temperatures && !cancel.is_raised() {
            let r = hw.adapters.read_temperatures().map(|t| {
                let mut m = Map::new();
                for (k, v) in [("internal", t.internal), ("external", t.external), ("ir", t.ir)] {
                    m.insert(k.into(), v.map(Dynamic::from_float).unwrap_or(Dynamic::UNIT));
                }
                m.insert("ir_glitch".into(), Dynamic::from_bool(t.ir_glitch));
                Dynamic::from_map(m)
            });
            result.insert("temperatures".into(), part("temperatures", r, &mut errors));
        }
        let mut fps = Map::new();
        for (name, f) in &self.fp {
            if cancel.is_raised() {
                break;
            }
            let r = hw.measure.measure_fp(f.led, &f.bands, f.gain, f.level).map(|x| {
                let mut m = Map::new();
                m.insert("base".into(), Dynamic::from_float(x.base));
                m.insert("emit".into(), floats(x.emit));
                Dynamic::from_map(m)
            });
            fps.insert(name.as_str().into(), part(name, r, &mut errors));
        }
        result.insert("fp".into(), Dynamic::from_map(fps));
        let mut spectra = Map::new();
        for (name, s) in &self.spectra {
            if cancel.is_raised() {
                break;
            }
            let r = hw.measure.measure_spectrum(&s.bands, s.gain, s.steps, &s.light).map(|x| {
                let mut m = Map::new();
                for b in &s.bands {
                    m.insert(b.name().into(), Dynamic::from_int(i64::from(x.get(*b).unwrap_or(0))));
                }
                Dynamic::from_map(m)
            });
            spectra.insert(name.as_str().into(), part(name, r, &mut errors));
        }
        result.insert("spectra".into(), Dynamic::from_map(spectra));
        let error = (!errors.is_empty()).then(|| errors.join("; "));
        Measured { result, error }
    }

    /// A result in which everything failed.
    fn all_failed(&self, error: String) -> Measured {
        let failed = |names: Vec<&String>| {
            Dynamic::from_map(names.into_iter().map(|n| (n.as_str().into(), Dynamic::UNIT)).collect())
        };
        let mut result = Map::new();
        result.insert("fp".into(), failed(self.fp.iter().map(|(n, _)| n).collect()));
        result.insert("spectra".into(), failed(self.spectra.iter().map(|(n, _)| n).collect()));
        Measured { result, error: Some(error) }
    }
}

fn floats(v: Vec<f64>) -> Dynamic {
    Dynamic::from_array(v.into_iter().map(Dynamic::from_float).collect())
}

fn part(name: &str, r: HalResult<Dynamic>, errors: &mut Vec<String>) -> Dynamic {
    r.unwrap_or_else(|e| {
        errors.push(format!("{name}: {e}"));
        Dynamic::UNIT
    })
}

/// Starts a committed run's measurement: exactly one result reaches the
/// handler, unless the measurement is cancelled (module docs) or the process
/// ends.
pub(super) fn start(env: &Arc<Env>, slot: &Arc<Slot>, req: Request) {
    let Some(hw) = env.hardware.clone() else { return };
    let cancel = {
        // Under the lock that a deactivation takes after clearing `active`:
        // either this sees the script inactive, or the deactivation cancels.
        let mut t = lock(&slot.timers);
        if !slot.is_active() || slot.ctx.stopped() {
            return;
        }
        t.start_measuring(&req.handler)
    };
    let (tx, rx) = std::sync::mpsc::channel::<()>();
    let (env2, slot2, req2, cancel2) = (env.clone(), slot.clone(), req.clone(), cancel.clone());
    let spawned = std::thread::Builder::new()
        .name(format!("measure:{}", slot.info.name))
        .spawn(move || {
            let _p = env2.clock.participant(&format!("measure:{}", slot2.info.name));
            let _ = tx.send(());
            let m = catch_unwind(AssertUnwindSafe(|| req2.run(&hw, &cancel2)))
                .unwrap_or_else(|p| req2.all_failed(format!("internal error (panic): {}", panic_message(p))));
            deliver(&env2, &slot2, &req2.handler, &cancel2, m);
        });
    match spawned {
        // Registered with the clock before this run ends, so that virtual time
        // cannot pass in between.
        Ok(_) => {
            let _ = rx.recv();
        }
        Err(e) => {
            let m = req.all_failed(format!("starting the measurement: {e}"));
            deliver(env, slot, &req.handler, &cancel, m);
        }
    }
}

fn deliver(env: &Env, slot: &Slot, handler: &str, cancel: &Signal, m: Measured) {
    {
        let mut t = lock(&slot.timers);
        // Raised only under this lock.
        if cancel.is_raised() {
            return;
        }
        t.add_result(handler, m, env.timeline.exp_now());
    }
    slot.ctx.wake.raise();
}
