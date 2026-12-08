//! MCP9808 thermometers: internal `0x18` (also the presence probe) and
//! external `0x1b`.
//!
//! Register `0x05` (T_A) is big-endian: an SMBus word read returns it
//! byte-swapped. Bits 15–13 are alert flags, bits 12–0 the temperature in
//! 1/16 °C as 13-bit two's complement.
//!
//! **Intended difference:** the legacy decode `float(int(bin(x)[6:],2))/16`
//! only works while flags 15 and 14 are set (T > 0 °C with the power-up
//! limits) and returns garbage for negative temperatures (−5.25 → 58.75). This
//! driver masks the flags and sign-extends; for every positive temperature the
//! result is identical.

use crate::bus::Dev;
use crate::i2c::I2cError;

pub const INTERNAL_ADDR: u8 = 0x18;
pub const EXTERNAL_ADDR: u8 = 0x1b;
pub const REG_TA: u8 = 0x05;

/// Decodes the raw SMBus word (as read, i.e. byte-swapped) of register 0x05.
pub fn decode(raw_smbus_word: u16) -> f64 {
    let w = raw_smbus_word.swap_bytes();
    let t13 = i32::from(w & 0x1FFF);
    let signed = if t13 & 0x1000 != 0 { t13 - 0x2000 } else { t13 };
    f64::from(signed) / 16.0
}

/// Reads the raw word of T_A.
pub fn read_raw(dev: &mut Dev<'_>, addr: u8) -> Result<u16, I2cError> {
    dev.read_word(addr, REG_TA)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wire(reg: u16) -> u16 {
        reg.swap_bytes()
    }

    #[test]
    fn decodes_positive_and_negative() {
        assert_eq!(decode(wire(0xC190)), 25.0);
        assert_eq!(decode(wire(0xC001)), 0.0625);
        assert_eq!(decode(wire(0x0000)), 0.0);
        // -5.25 °C: 13-bit two's complement of 84 with the TA<TLOWER flag.
        assert_eq!(decode(wire(0x3FAC)), -5.25);
        assert_eq!(decode(wire(0xC640)), 100.0);
    }
}
