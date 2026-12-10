//! Manual control from the command line (docs/design.md, "Manual control").
//!
//! `reactor set` on a raw variable (`hw.heater.duty`, `hw.pump1.rate`, ...) is
//! manual control: it runs in a *manual session* that the reactor ends when
//! it is not renewed for `manual_session_ttl` (10 s). Without `--hold` the
//! command ends right after the write, so the value lasts until the session
//! expires; with `--hold` the command renews the session (keep-alive loop)
//! until Ctrl-C / SIGTERM and then releases what it holds.

use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use anyhow::Result;
use chibio_api::control::ReactorControl;
use chibio_api::ids::ManualSession;
use chibio_api::vars::VarKind;

/// Keep-alive interval of `--hold`: a third of the default TTL.
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(3);

/// A fresh session id (`ctl-<pid>-<time>`).
pub fn new_session() -> ManualSession {
    let ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    ManualSession::new(format!("ctl-{}-{ns:x}", std::process::id())).expect("valid id")
}

/// Whether writes to `name` are manual control (a raw output or its config).
pub fn is_manual(kind: VarKind) -> bool {
    matches!(kind, VarKind::Raw | VarKind::RawConfig)
}

/// Renews `session` every `interval` until `stop` is set, then releases every
/// resource it holds. Returns the resources it held at the end. A failed
/// keep-alive (reactor unreachable) is reported through `warn` and retried;
/// a session that holds fewer resources than before (expired, a script took
/// one over, reactor restarted) is reported too.
pub fn hold(
    rc: &dyn ReactorControl,
    session: &ManualSession,
    interval: Duration,
    stop: &AtomicBool,
    warn: &dyn Fn(&str),
) -> Result<Vec<String>> {
    let mut last = std::time::Instant::now();
    let mut held = rc.manual_keepalive(session).unwrap_or_default();
    while !stop.load(Ordering::SeqCst) {
        std::thread::sleep(Duration::from_millis(50));
        if last.elapsed() < interval {
            continue;
        }
        last = std::time::Instant::now();
        match rc.manual_keepalive(session) {
            Ok(now) => {
                if let Some(lost) = held.iter().find(|r| !now.contains(r)) {
                    warn(&format!("lost manual control of {lost} (expired, taken by a script, or the reactor restarted)"));
                }
                held = now;
            }
            Err(e) => warn(&format!("keep-alive failed: {e}")),
        }
    }
    for r in &held {
        if let Err(e) = rc.release_manual(session, r) {
            warn(&format!("releasing {r}: {e}"));
        }
    }
    Ok(held)
}

static SIGNALLED: AtomicBool = AtomicBool::new(false);

extern "C" fn on_signal(_: libc::c_int) {
    SIGNALLED.store(true, Ordering::SeqCst);
}

/// The flag that Ctrl-C / SIGTERM sets (installs the handlers on first use).
pub fn interrupt_flag() -> &'static AtomicBool {
    let handler = on_signal as extern "C" fn(libc::c_int) as libc::sighandler_t;
    // SAFETY: the handler only stores into an atomic.
    unsafe {
        libc::signal(libc::SIGINT, handler);
        libc::signal(libc::SIGTERM, handler);
    }
    &SIGNALLED
}

#[cfg(test)]
#[path = "manual_tests.rs"]
mod tests;
