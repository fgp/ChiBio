//! AS7341 spectrometer at `0x39` (legacy `AS7341Read`, `AS7341SMUX`,
//! `GetLight`).
//!
//! One shot (bursts separated by the chip's timing waits, never sleeping
//! with the bus lock held):
//! 1. `0xA9 = 0x04` (register bank 0, WTIME×16); with `reset`: `0x80 = 0x00`
//!    (power down), wait 10 ms; then `0x80 = 0x01` (power on);
//! 2. `0xAF = 0x10` (SMUX write to RAM), the SMUX RAM bytes, `0x80 = 0x11`
//!    (run SMUX), wait 1 ms;
//! 3. `0x81 = steps` (ATIME), `0x83 = 0xFF` (WTIME), `0xAA = gain` (AGAIN),
//!    `0x80 = 0x0B` (spectral measurement + wait enabled);
//! 4. wait `(steps + 1) × 2.8 ms + 0.2 s` (legacy);
//! 5. read `0x94` (ASTATUS; latches the data), `0x95`…`0xA0` (6 × 16-bit
//!    counts, low byte first), `0x80 = 0x01` (stop, power stays on).
//!
//! **SMUX map** (legacy `sysItems['AS7341']`): each RAM byte routes two
//! photodiodes (high nibble "A", low nibble "B") to ADC `n − 1` for nibble
//! value `n` (0 = unused). Band *i* of a shot goes to ADC *i*.
//!
//! **Intended difference:** the legacy writer skipped RAM `0x09` and `0x13`,
//! so `NIR` (`0x13`, nibble B) was never routed and always read 0. This driver
//! also writes `0x13` (FLICKER nibble always 0, NIR as requested), so a shot
//! without `NIR` writes one extra byte `0x13 = 0x00`. `0x09` (a second `nm550`
//! photodiode) stays unwritten, as in the legacy code, so `nm550` counts keep
//! their legacy scale.
//!
//! Saturation: some ADC read 65535 (legacy check).

use chibio_api::backend::{BackendError, ShotResult, SpectrumShot};
use chibio_api::ids::{Band, Slot};
use std::time::Duration;

use crate::bus::{Bus, OpError, Retry};

pub const ADDR: u8 = 0x39;
pub const MAX_GAIN: u8 = 10;

/// SMUX RAM addresses written, in legacy order, plus `0x13` (see module docs).
pub const SMUX_ADDRS: [u8; 19] = [
    0x00, 0x01, 0x02, 0x03, 0x04, 0x05, 0x06, 0x07, 0x08, 0x0A, 0x0B, 0x0C, 0x0D, 0x0E, 0x0F, 0x10, 0x11, 0x12, 0x13,
];

/// Which band sits on nibble A (high) and B (low) of a SMUX RAM byte
/// (legacy map; `ExtGPIO`, `ExtINT` and `FLICKER` are never routed).
fn smux_pixels(addr: u8) -> (Option<Band>, Option<Band>) {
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

/// The SMUX RAM bytes `(addr, value)` for a shot's bands.
pub fn smux_bytes(bands: &[Band]) -> Vec<(u8, u8)> {
    let nibble = |b: Option<Band>| -> u8 {
        b.and_then(|b| bands.iter().position(|x| *x == b)).map(|i| i as u8 + 1).unwrap_or(0)
    };
    SMUX_ADDRS
        .iter()
        .map(|&a| {
            let (hi, lo) = smux_pixels(a);
            (a, (nibble(hi) << 4) | nibble(lo))
        })
        .collect()
}

/// Validates a shot (the core does this too; a violation is a core bug).
pub fn validate(shot: &SpectrumShot) -> Result<(), BackendError> {
    let invalid = |d: String| Err(BackendError::InvalidArgument { detail: d });
    if shot.bands.is_empty() || shot.bands.len() > 6 {
        return invalid(format!("a shot needs 1–6 bands, got {}", shot.bands.len()));
    }
    for (i, b) in shot.bands.iter().enumerate() {
        if shot.bands[..i].contains(b) {
            return invalid(format!("band {b} twice in one shot"));
        }
    }
    if shot.gain > MAX_GAIN {
        return invalid(format!("gain {} > {MAX_GAIN}", shot.gain));
    }
    Ok(())
}

/// The legacy integration wait.
pub fn integration_wait(steps: u8) -> Duration {
    Duration::from_secs_f64((f64::from(steps) + 1.0) * 0.0028 + 0.2)
}

/// One measurement attempt (no shot-level retry; see [`measure`]).
pub fn shot_once(bus: &Bus, slot: Slot, shot: &SpectrumShot, reset: bool) -> Result<ShotResult, BackendError> {
    if reset {
        bus.burst(slot, Retry::Standard, |d| {
            d.write8(ADDR, 0xA9, 0x04)?;
            d.write8(ADDR, 0x80, 0x00)?;
            Ok(())
        })?;
        bus.sleep(Duration::from_millis(10));
    }
    let smux = smux_bytes(&shot.bands);
    bus.burst(slot, Retry::Standard, |d| {
        if !reset {
            d.write8(ADDR, 0xA9, 0x04)?;
        }
        d.write8(ADDR, 0x80, 0x01)?;
        d.write8(ADDR, 0xAF, 0x10)?;
        for &(a, v) in &smux {
            d.write8(ADDR, a, v)?;
        }
        d.write8(ADDR, 0x80, 0x11)?;
        Ok(())
    })?;
    bus.sleep(Duration::from_millis(1));
    bus.burst(slot, Retry::Standard, |d| {
        d.write8(ADDR, 0x81, shot.steps)?;
        d.write8(ADDR, 0x83, 0xFF)?;
        d.write8(ADDR, 0xAA, shot.gain)?;
        d.write8(ADDR, 0x80, 0x0B)?;
        Ok(())
    })?;
    bus.sleep(integration_wait(shot.steps));
    let adcs = bus.burst(slot, Retry::Standard, |d| {
        let _astatus = d.read8(ADDR, 0x94)?;
        let mut adc = [0u16; 6];
        for (i, v) in adc.iter_mut().enumerate() {
            let lo = d.read8(ADDR, 0x95 + 2 * i as u8)?;
            let hi = d.read8(ADDR, 0x96 + 2 * i as u8)?;
            *v = u16::from(lo) | (u16::from(hi) << 8);
        }
        d.write8(ADDR, 0x80, 0x01)?;
        Ok::<_, OpError>(adc)
    })?;
    let counts: Vec<u16> = adcs[..shot.bands.len()].to_vec();
    let saturated = adcs.contains(&0xFFFF);
    Ok(ShotResult { counts, saturated })
}

/// One shot as in the legacy `GetLight`: on failure, retry once with a
/// power-cycle of the chip. Jams and bus-level errors are returned at once
/// (retrying them would only select a quarantined slot again).
pub fn measure(bus: &Bus, slot: Slot, shot: &SpectrumShot) -> Result<ShotResult, BackendError> {
    validate(shot)?;
    match shot_once(bus, slot, shot, false) {
        Ok(r) => Ok(r),
        Err(e @ (BackendError::BusJam { .. } | BackendError::Mux { .. })) => Err(e),
        Err(e) => {
            tracing::warn!(%slot, "AS7341 measurement failed ({e}); retrying with a power cycle");
            shot_once(bus, slot, shot, true)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn smux_matches_legacy_five_band_shot() {
        // Legacy GetLight(['nm620','nm670','CLEAR','NIR','DARK']) wrote these
        // (golden as7341.json); the new driver adds 0x13 with NIR on ADC 3.
        let b = smux_bytes(&[Band::Nm620, Band::Nm670, Band::Clear, Band::Nir, Band::Dark]);
        let get = |a: u8| b.iter().find(|x| x.0 == a).unwrap().1;
        assert_eq!(get(0x03), 0x20);
        assert_eq!(get(0x07), 0x01);
        assert_eq!(get(0x08), 0x30);
        assert_eq!(get(0x0A), 0x01);
        assert_eq!(get(0x0E), 0x02);
        assert_eq!(get(0x11), 0x30);
        assert_eq!(get(0x12), 0x50);
        assert_eq!(get(0x13), 0x04);
        assert!(!b.iter().any(|x| x.0 == 0x09));
    }

    #[test]
    fn integration_wait_is_legacy() {
        assert!((integration_wait(10).as_secs_f64() - 0.2308).abs() < 1e-9);
        assert!((integration_wait(255).as_secs_f64() - 0.9168).abs() < 1e-9);
    }
}
