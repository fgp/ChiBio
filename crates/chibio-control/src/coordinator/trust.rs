//! Where the reactor process learns whether the wall clock can be trusted
//! (docs/design.md, "Clock trust"). The supervisor owns the trust state; the reactor
//! asks it (`ControlService::time_status`) and falls back to reading
//! systemd-timesyncd's flag file itself when the supervisor is unreachable.
//!
//! The coordinator polls [`ClockTrustSource::trust`] from its maintenance
//! thread (never from a script or API thread), so an implementation may block
//! for the length of one RPC.

use std::path::PathBuf;
use std::sync::Mutex;

use chibio_api::control::ControlService;
use chibio_api::time::{ClockTrust, TimeSource};

/// The clock trust state as seen by a reactor process.
pub trait ClockTrustSource: Send + Sync {
    /// The current trust state. May block for one RPC.
    fn trust(&self) -> ClockTrust;
}

/// The `source` of a `clock_confirmed` record for a trust state.
pub fn confirmation_source(t: ClockTrust) -> TimeSource {
    match t {
        ClockTrust::UserConfirmed => TimeSource::User,
        _ => TimeSource::Ntp,
    }
}

/// A settable trust state (tests, `--clock-trusted` style overrides).
#[derive(Debug)]
pub struct FixedTrust(Mutex<ClockTrust>);

impl FixedTrust {
    pub fn new(t: ClockTrust) -> std::sync::Arc<FixedTrust> {
        std::sync::Arc::new(FixedTrust(Mutex::new(t)))
    }
    pub fn set(&self, t: ClockTrust) {
        *self.0.lock().unwrap_or_else(|e| e.into_inner()) = t;
    }
}

impl ClockTrustSource for FixedTrust {
    fn trust(&self) -> ClockTrust {
        *self.0.lock().unwrap_or_else(|e| e.into_inner())
    }
}

/// The local fallback: systemd-timesyncd creates
/// `/run/systemd/timesync/synchronized` once it has synchronised the clock
/// (the same information as `timedatectl show -p NTPSynchronized`).
/// Present → `Synced`, absent → `Unconfirmed`. Read-only.
#[derive(Clone, Debug)]
pub struct TimesyncFile {
    pub path: PathBuf,
}

/// The flag file systemd-timesyncd maintains.
pub const TIMESYNC_FLAG: &str = "/run/systemd/timesync/synchronized";

impl Default for TimesyncFile {
    fn default() -> Self {
        TimesyncFile {
            path: PathBuf::from(TIMESYNC_FLAG),
        }
    }
}

impl ClockTrustSource for TimesyncFile {
    fn trust(&self) -> ClockTrust {
        if self.path.exists() {
            ClockTrust::Synced
        } else {
            ClockTrust::Unconfirmed
        }
    }
}

/// Asks the supervisor (`time_status`); if that fails (supervisor not running,
/// e.g. a hand-started reactor process), uses the fallback.
pub struct SupervisorTrust<S: ControlService> {
    pub supervisor: S,
    pub fallback: Box<dyn ClockTrustSource>,
}

impl<S: ControlService> ClockTrustSource for SupervisorTrust<S> {
    fn trust(&self) -> ClockTrust {
        match self.supervisor.time_status() {
            Ok(t) => t.trust,
            Err(e) => {
                tracing::debug!("supervisor time_status failed ({e}); using the local fallback");
                self.fallback.trust()
            }
        }
    }
}
