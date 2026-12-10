//! GPIO outputs (sysfs) and the sleep abstraction.
//!
//! | Pin | Legacy name | Use |
//! |---|---|---|
//! | `gpio45` | P8_11 | hardware watchdog: the reactors are powered only while it toggles |
//! | `gpio47` | P8_15 | multiplexer RESET (active low; keep high). Control board V1.2+ only |
//! | `gpio27` | P8_17 | D-latch D input (legacy: set high at start-up) |
//!
//! [`SysfsPin::setup`] configures a pin like the legacy
//! `GPIO.setup(pin, OUT)` (Adafruit_BBIO): after a boot the pins are inputs.

use std::cell::Cell;
use std::fs::{File, OpenOptions};
use std::io::{self, Write};
use std::os::unix::fs::FileExt;
use std::path::Path;
use std::time::Duration;

pub const WATCHDOG_GPIO: u32 = 45;
pub const MUX_RESET_GPIO: u32 = 47;
pub const LATCH_GPIO: u32 = 27;

/// A digital output.
pub trait OutputPin: Send + 'static {
    fn set(&mut self, high: bool) -> io::Result<()>;
}

/// A sysfs GPIO (`/sys/class/gpio/gpioN/value`), set up as an output.
pub struct SysfsPin {
    number: u32,
    value: File,
}

impl SysfsPin {
    /// Legacy `GPIO.setup(pin, OUT)` of Adafruit_BBIO 1.2.0: exports the pin
    /// if it is not, makes it an output and drives it **low** (the library's
    /// default initial value), also if it already was an output.
    pub fn setup(number: u32) -> io::Result<SysfsPin> {
        SysfsPin::setup_in(Path::new("/sys/class/gpio"), number)
    }

    fn setup_in(root: &Path, number: u32) -> io::Result<SysfsPin> {
        let dir = root.join(format!("gpio{number}"));
        let ctx = |what: &str, e: io::Error| io::Error::new(e.kind(), format!("gpio{number}: {what}: {e}"));
        if !dir.exists() {
            std::fs::write(root.join("export"), number.to_string()).map_err(|e| ctx("export", e))?;
            // As the library: the new files need a moment.
            std::thread::sleep(Duration::from_millis(200));
        }
        std::fs::write(dir.join("direction"), "out").map_err(|e| ctx("direction", e))?;
        let value = OpenOptions::new().read(true).write(true).open(dir.join("value")).map_err(|e| ctx("value", e))?;
        let mut pin = SysfsPin { number, value };
        pin.set(false).map_err(|e| ctx("value", e))?;
        Ok(pin)
    }

    pub fn number(&self) -> u32 {
        self.number
    }
}

impl OutputPin for SysfsPin {
    fn set(&mut self, high: bool) -> io::Result<()> {
        let b: &[u8] = if high { b"1" } else { b"0" };
        self.value.write_all_at(b, 0)?;
        self.value.flush()
    }
}

/// Sleeping, injectable so that tests run without real delays.
pub trait Sleeper: Send + Sync + 'static {
    fn sleep(&self, d: Duration);
}

/// `std::thread::sleep`.
pub struct RealSleeper;

impl Sleeper for RealSleeper {
    fn sleep(&self, d: Duration) {
        std::thread::sleep(d);
    }
}

thread_local! {
    static IN_BURST: Cell<bool> = const { Cell::new(false) };
}

/// Marks the current thread as holding the bus lock (set by `Bus` only).
pub(crate) fn set_in_burst(v: bool) {
    IN_BURST.with(|c| c.set(v));
}

/// `true` while the current thread holds the bus lock.
pub fn in_burst() -> bool {
    IN_BURST.with(|c| c.get())
}

/// Sleeps through `sleeper`. **Panics** if the calling thread holds the bus
/// lock: sleeping inside a burst is a bug (docs/hal.md, "Executor").
pub fn sleep(sleeper: &dyn Sleeper, d: Duration) {
    assert!(!in_burst(), "sleep of {d:?} while holding the bus lock");
    sleeper.sleep(d);
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A pin left as an input by a boot becomes an output, driven low.
    #[test]
    fn setup_makes_an_input_an_output_and_drives_it_low() {
        let root = tempfile::tempdir().unwrap();
        let dir = root.path().join("gpio45");
        std::fs::create_dir(&dir).unwrap();
        std::fs::write(dir.join("direction"), "in\n").unwrap();
        std::fs::write(dir.join("value"), "1").unwrap();
        let mut pin = SysfsPin::setup_in(root.path(), 45).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("direction")).unwrap(), "out");
        assert_eq!(std::fs::read_to_string(dir.join("value")).unwrap(), "0");
        pin.set(true).unwrap();
        assert_eq!(std::fs::read_to_string(dir.join("value")).unwrap(), "1");
    }
}
