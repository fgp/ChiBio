//! LED board version detection (legacy `initialise`).
//!
//! Four `nm583` shots at gain 10, 10 steps: baseline, LEDH at 0.1 (only on
//! V2 boards), LEDH off; baseline, LEDG at 0.1 (only on V1 boards), LEDG off.
//! A board "has" the LED if the lit reading exceeds `3 × baseline + 20`.
//! Exactly one of them → that version; otherwise V1 is assumed and the result
//! is flagged as guessed (the legacy code printed an error).

use chibio_api::hal::LedVersion;
use chibio_api::ids::{Band, Led, Output};

use chibio_api::backend::SpectrumShot;

/// The detection shot.
pub fn detection_shot() -> SpectrumShot {
    SpectrumShot { bands: vec![Band::Nm583], gain: 10, steps: 10 }
}

/// The level the probe LEDs are switched to (legacy default `ON` level).
pub const PROBE_LEVEL: f64 = 0.1;

/// The LEDs probed, in legacy order: V2's LEDH first, then V1's LEDG.
pub const PROBES: [(Output, LedVersion); 2] = [(Output::Led(Led::H), LedVersion::V2), (Output::Led(Led::G), LedVersion::V1)];

/// Does a lit reading show the LED?
pub fn responds(baseline: u16, lit: u16) -> bool {
    f64::from(lit) > f64::from(baseline) * 3.0 + 20.0
}

/// `(version, guessed)` from the two probe results.
pub fn decide(v2_present: bool, v1_present: bool) -> (LedVersion, bool) {
    match (v1_present, v2_present) {
        (true, false) => (LedVersion::V1, false),
        (false, true) => (LedVersion::V2, false),
        _ => (LedVersion::V1, true),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_variants() {
        // golden init.json: detect_readings_nm583 = [base, lit H, base, lit G]
        let run = |r: [u16; 4]| decide(responds(r[0], r[1]), responds(r[2], r[3]));
        assert_eq!(run([1100, 45036, 1100, 1100]), (LedVersion::V2, false));
        assert_eq!(run([1100, 1100, 1100, 1100]), (LedVersion::V1, true));
        assert_eq!(run([1100, 45036, 1100, 45036]), (LedVersion::V1, true));
        assert_eq!(run([1100, 1100, 1100, 45036]), (LedVersion::V1, false));
    }
}
