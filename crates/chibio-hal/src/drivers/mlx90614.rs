//! MLX90614 IR thermometer at `0x5a` (SMBus; words LSB first).
//!
//! * Object temperature: RAM `0x07`, `raw × 0.02 − 273.15` °C (legacy
//!   `MeasureTemp('IR')`). Unfiltered: the >100 °C glitch filter is in the core.
//! * Device ID: EEPROM ID words via commands `0x3C`–`0x3F`, concatenated as
//!   **unpadded decimal** strings (legacy `GetID`; the reactor identity).

use chibio_api::ids::DeviceId;

use crate::bus::{Dev, OpError};

pub const ADDR: u8 = 0x5a;
pub const REG_TOBJ1: u8 = 0x07;
pub const ID_REGS: [u8; 4] = [0x3C, 0x3D, 0x3E, 0x3F];

pub fn decode_temperature(raw: u16) -> f64 {
    f64::from(raw) * 0.02 - 273.15
}

/// The legacy ID string of four ID words.
pub fn id_string(words: [u16; 4]) -> String {
    words.iter().map(|w| w.to_string()).collect()
}

pub fn read_temperature_raw(dev: &mut Dev<'_>) -> Result<u16, OpError> {
    Ok(dev.read_word(ADDR, REG_TOBJ1)?)
}

/// Reads the four ID words (one burst) and builds the [`DeviceId`]. A word
/// of `0xFFFF` is a faulty read (an error: the burst is retried).
pub fn read_id(dev: &mut Dev<'_>) -> Result<DeviceId, OpError> {
    let mut words = [0u16; 4];
    for (w, reg) in words.iter_mut().zip(ID_REGS) {
        *w = dev.read_word(ADDR, reg)?;
        // The sensor sometimes returns all ones instead of the word.
        if *w == 0xFFFF {
            return Err(OpError::Verify(format!("device ID: register 0x{reg:02x} read 0xffff")));
        }
    }
    let s = id_string(words);
    DeviceId::new(s.clone()).map_err(|e| OpError::Verify(format!("device ID {s:?}: {e}")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_id_and_temperature() {
        assert_eq!(id_string([4660, 22136, 39030, 52651]), "4660221363903052651");
        assert_eq!(id_string([5, 65535, 0, 1234]), "56553501234");
        assert!((decode_temperature(15157) - 29.99).abs() < 1e-9);
    }
}
