//! Eight simulated reactors run a whole experiment with fast-growing cultures
//! (turbidostat; half of them also zigzag), which must be controlled. Two versions:
//!
//! * `tests/experiment.rs`: in virtual time, without faults;
//! * `sim-experiment` of the device campaign: in real time, while faults happen,
//!   somewhat more often than on real hardware.

use chibio_api::backend::TempSensor;
use chibio_api::fault::{FailKind, FaultKind, OpKind, SensorFault};

use crate::fault::Fault;
use crate::scenario::Process;

pub const REACTORS: usize = 8;
/// The simulated growth slows with the OD: the doubling time of a thin culture for which
/// it is 15 min at the target OD of 0.5 (carrying capacity 4).
pub const THIN_DOUBLING_MIN: f64 = 15.0 * (1.0 - 0.5 / 4.0);
/// Faults happen in the first 36 minutes; the cultures must be fine in the last 12.
pub const DURATION_S: f64 = 52.0 * 60.0;
/// The end of the experiment, which has to look as if there had been no faults.
const JUDGED_S: f64 = 12.0 * 60.0;

/// Whether reactor `r` runs the zigzag.
pub fn zigzags(r: usize) -> bool {
    r < REACTORS / 2
}

pub enum What {
    /// A fault of the simulator, for this many seconds.
    Fault(Fault, f64),
    /// A process is stopped for this many seconds. (Not killed, if it is the HAL: the
    /// simulated cultures live in it.)
    Stop(Process, f64),
    Kill(Process),
}

pub struct Event {
    pub at_s: f64,
    /// `None`: all of them.
    pub reactor: Option<usize>,
    pub name: &'static str,
    pub what: What,
}

/// The faults, in the order they happen.
pub fn faults() -> Vec<Event> {
    let fail = |failure, only| Fault::engine(FaultKind::Fail { failure, only });
    let ir = |fault| Fault::engine(FaultKind::Sensor { sensor: TempSensor::Ir, fault });
    let f = |min: f64, reactor, name, fault, secs| Event { at_s: 60.0 * min, reactor, name, what: What::Fault(fault, secs) };
    let p = |min: f64, reactor, name, what| Event { at_s: 60.0 * min, reactor, name, what };
    vec![
        f(0.0, None, "1 of 1000 operations fails", fail(FailKind::Nack, None).with_probability(0.001).on_whole_bus(), 36.0 * 60.0),
        f(2.0, Some(0), "3 operations fail", fail(FailKind::Nack, None).with_count(3), 30.0),
        f(4.0, Some(5), "wrong temperature", ir(SensorFault::Fixed { value: 1000.0 }), 15.0),
        f(6.0, Some(2), "no answer for 5 s", fail(FailKind::Timeout, None), 5.0),
        f(8.0, Some(7), "an OD measurement fails", fail(FailKind::Nack, Some(OpKind::ReadSpectrum)).with_count(5), 60.0),
        f(10.0, Some(3), "no temperature for 30 s", ir(SensorFault::Fail { failure: FailKind::Nack }), 30.0),
        f(12.0, None, "the bus fails for 3 s", Fault::BusUnusable, 3.0),
        f(15.0, Some(4), "power dip", Fault::engine(FaultKind::PowerCycle), 1.0),
        f(17.0, Some(1), "jams the bus for 5 s", Fault::engine(FaultKind::Jam), 5.0),
        f(20.0, Some(6), "no answer for 30 s", fail(FailKind::Nack, None), 30.0),
        p(23.0, Some(1), "reactor process killed", What::Kill(Process::Reactor(1))),
        p(26.0, None, "HAL stops for 3 s", What::Stop(Process::Hal, 3.0)),
        p(29.0, None, "supervisor stops for 5 s", What::Stop(Process::Supervisor, 5.0)),
        f(31.0, Some(0), "a pump command seems to fail", Fault::applied_but_failed(Some(OpKind::SetPump)).with_count(1), 120.0),
        f(33.0, Some(5), "loose plug: 2 s in 20", fail(FailKind::Nack, None).with_burst(std::time::Duration::from_secs(2), std::time::Duration::from_secs(18)), 120.0),
    ]
}

/// What was seen of one reactor.
#[derive(Clone, Debug)]
pub struct Sample {
    /// Seconds since the start of the experiment.
    pub t: f64,
    /// The true OD and temperature.
    pub od: f64,
    pub temp_c: f64,
    /// `od.value`
    pub measured: f64,
    /// `zigzag.growth_rate`
    pub growth: f64,
}

/// A summary of an experiment of `duration_s`, and what is wrong.
pub fn judge(r: usize, all: &[Sample], duration_s: f64, faults: bool) -> (String, Vec<String>) {
    let mut bad = Vec::new();
    let mut want = |name: &str, x: f64, lo: f64, hi: f64| {
        if !(lo..=hi).contains(&x) {
            bad.push(format!("reactor {r}: {name} {x:.3} (expected {lo} to {hi})"));
        }
    };
    let range = |s: &mut dyn Iterator<Item = f64>| s.fold((f64::INFINITY, f64::NEG_INFINITY), |(a, b), x| (a.min(x), b.max(x)));
    // From when the culture has grown to the target.
    let (min, max) = range(&mut all.iter().skip_while(|s| s.od < 0.5).map(|s| s.od));
    let end = || all.iter().filter(|s| s.t >= duration_s - JUDGED_S);
    let (end_min, end_max) = range(&mut end().map(|s| s.od));
    let (cold, warm) = range(&mut end().map(|s| s.temp_c));
    let growth = all.last().map_or(f64::NAN, |s| s.growth);

    // With faults: a reactor that is not reachable for a few minutes grows, and a pump that
    // runs when its reactor (or the HAL) stops answering keeps pumping, 4 ml/s.
    want("lowest OD", min, if faults { 0.15 } else { 0.35 }, 0.50);
    want("highest OD", max, 0.50, 0.85);
    want("lowest temperature", cold, 36.0, 38.0);
    want("highest temperature", warm, 36.0, 38.0);
    let mut text = format!("reactor {r}: OD {min:.3} to {max:.3}, at the end {end_min:.3} to {end_max:.3}; {cold:.1} to {warm:.1} °C");
    if zigzags(r) {
        // The zigzag's band is 0.46 to 0.54; it turns two readings above, and a dose or two below.
        let n = zigzag_count(all.iter().map(|s| s.od));
        // About one in 11 minutes, after the first few.
        want("number of zigzags", n as f64, (duration_s / 720.0 - 1.4).floor(), (duration_s / 540.0).ceil());
        want("lowest OD at the end", end_min, 0.36, 0.46);
        want("highest OD at the end", end_max, 0.54, 0.68);
        // It starts at 2.0 and slowly approaches the true rate of 2.8, but how well it does is
        // not the point here: only that the zigzag keeps producing a plausible number.
        want("estimated growth rate", growth, 0.5, 6.0);
        text += &format!("; {n} zigzags, growth rate {growth:.2}/h");
    } else {
        want("lowest OD at the end", end_min, 0.45, 0.55);
        want("highest OD at the end", end_max, 0.45, 0.55);
    }
    (text, bad)
}

/// How often the OD rose above the band and then fell below it.
fn zigzag_count(ods: impl Iterator<Item = f64>) -> usize {
    let (mut n, mut up) = (0, false);
    for od in ods {
        if !up && od > 0.54 {
            up = true;
        } else if up && od < 0.46 {
            up = false;
            n += 1;
        }
    }
    n
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_faults_are_valid() {
        let device = chibio_api::ids::DeviceId::new("1234").unwrap();
        for e in super::faults() {
            if let super::What::Fault(f, _) = e.what {
                crate::stack::to_spec(&device, &f).validate().unwrap_or_else(|m| panic!("{}: {m}", e.name));
            }
        }
    }
}
