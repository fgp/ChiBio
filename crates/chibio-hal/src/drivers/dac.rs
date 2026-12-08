//! The laser DAC at `0x48` (legacy `SetOutput('LASER650')`,
//! `turnEverythingOff`).
//!
//! The 12-bit code is written as one `write8(high byte, low byte)`. The
//! legacy scaling `sf = 0.303` (limits the laser diode current) is applied
//! here and **cannot be bypassed**: there is no API taking a raw code.

use crate::bus::Dev;
use crate::i2c::I2cError;

pub const ADDR: u8 = 0x48;
/// Legacy laser scaling factor.
pub const LASER_SF: f64 = 0.303;

/// DAC code for a laser level in `[0, 1]`: `int(level × 0.303 × 4095.9)`.
pub fn laser_code(level: f64) -> u16 {
    if level.is_nan() || level <= 0.0 {
        0
    } else {
        (level.min(1.0) * LASER_SF * 4095.9) as u16
    }
}

/// Writes a laser level.
pub fn set_laser(dev: &mut Dev<'_>, level: f64) -> Result<(), I2cError> {
    write_code(dev, laser_code(level))
}

/// All DAC channels to zero (legacy `I2CCom(M,'DAC',0,8,0,0,0)`).
pub fn zero(dev: &mut Dev<'_>) -> Result<(), I2cError> {
    write_code(dev, 0)
}

fn write_code(dev: &mut Dev<'_>, code: u16) -> Result<(), I2cError> {
    dev.write8(ADDR, (code >> 8) as u8, (code & 0xFF) as u8)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn legacy_codes() {
        assert_eq!(laser_code(0.0), 0);
        assert_eq!(laser_code(0.1), 124);
        assert_eq!(laser_code(0.5), 620);
        assert_eq!(laser_code(1.0), 1241);
        // Even an out-of-range level cannot exceed the scaled maximum.
        assert_eq!(laser_code(7.0), 1241);
        assert_eq!(laser_code(f64::NAN), 0);
    }
}
