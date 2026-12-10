//! Chip drivers (docs/hal.md, "The real backend"). Register sequences follow the
//! legacy `app.py` (golden traces in `tests/fixtures/golden/`); intended
//! differences are documented per driver.
//!
//! Single-burst operations take a [`crate::bus::Dev`]; operations with chip
//! timing waits (the spectrometer) take the [`crate::bus::Bus`] and sleep
//! between bursts.

pub mod as7341;
pub mod dac;
pub mod leds;
pub mod mcp9808;
pub mod mlx90614;
pub mod pca9685;
