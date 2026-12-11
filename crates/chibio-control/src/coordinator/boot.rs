//! Time since the controller's boot: a relative clock that, unlike the wall
//! clock, needs no confirmation and, unlike a process's monotonic clock, can
//! be compared across process restarts (docs/design.md, "Experiment time and
//! segments").

use std::fmt;
use std::sync::Arc;

use chibio_api::data::BootTime;

/// Reads the time since boot.
#[derive(Clone)]
pub struct BootClock(Arc<dyn Fn() -> Option<BootTime> + Send + Sync>);

impl BootClock {
    pub fn new(f: impl Fn() -> Option<BootTime> + Send + Sync + 'static) -> Self {
        BootClock(Arc::new(f))
    }

    /// No boot time (simulated clocks): every restart counts as a reboot.
    pub fn none() -> Self {
        Self::new(|| None)
    }

    /// The kernel's. Linux only; elsewhere as [`none`](Self::none).
    pub fn kernel() -> Self {
        Self::new(|| {
            let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").ok()?;
            let uptime_ms = parse_uptime_ms(&std::fs::read_to_string("/proc/uptime").ok()?)?;
            Some(BootTime { id: id.trim().to_string(), uptime_ms })
        })
    }

    pub fn now(&self) -> Option<BootTime> {
        (self.0)()
    }
}

impl fmt::Debug for BootClock {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("BootClock")
    }
}

/// The first field of `/proc/uptime` (seconds, two decimals).
fn parse_uptime_ms(s: &str) -> Option<u64> {
    let secs: f64 = s.split_whitespace().next()?.parse().ok()?;
    (secs.is_finite() && secs >= 0.0).then(|| (secs * 1000.0).round() as u64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uptime_is_parsed() {
        assert_eq!(parse_uptime_ms("350735.47 234388.90\n"), Some(350_735_470));
        assert_eq!(parse_uptime_ms(""), None);
        assert_eq!(parse_uptime_ms("x 1"), None);
    }
}
