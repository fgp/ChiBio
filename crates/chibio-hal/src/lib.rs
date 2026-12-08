//! `chibio-hal`: the real hardware backend (WP 2.2) — Linux I2C and GPIO,
//! the multiplexed bus with jam detection, the chip drivers, and `FakeBus`
//! for host tests. The HAL server (core + RPC) is wired in WP 4.1.
//!
//! | Module | Contents |
//! |---|---|
//! | [`i2c`] | raw SMBus transfers, `/dev/i2c-N`, error classes |
//! | [`gpio`] | sysfs outputs (watchdog, mux RESET, D-latch), sleeping |
//! | [`bus`] | multiplexer bursts, retries, jam detection, mux reset |
//! | [`drivers`] | PCA9685, AS7341, MCP9808, MLX90614, DAC, LED detection |
//! | [`backend`] | `RealBackend` / `RealSlot`: `chibio_api::backend` |
//! | [`fake`] | `FakeBus` chip models, trace, fault injection |

pub mod backend;
pub mod bus;
pub mod drivers;
pub mod fake;
pub mod gpio;
pub mod hwlock;
pub mod i2c;
pub mod server;

pub use backend::{LinuxConfig, RealBackend, RealSlot};
pub use bus::{Bus, BusConfig, BusStats};
