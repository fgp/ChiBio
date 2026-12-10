//! Manual-control sessions (docs/design.md, "Manual sessions and the stream connection").
//!
//! Every open `/api/v2/stream` connection gets its own `ManualSession`, told
//! to the page in a `session` event. Manual writes (`manual_set`) and
//! releases name that session; they are refused for a session without an
//! open connection. While the connection is open, `chibio-web` renews the
//! session on every reactor it was used on, about every 3 s, and sends the
//! page a `manual` event with what the session still holds. When the
//! connection closes the renewals stop and each reactor releases the
//! session's outputs after its TTL (10 s).

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Mutex;
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use chibio_api::ids::{DeviceId, ManualSession};

/// How often an open connection renews its session.
pub const KEEPALIVE_INTERVAL: Duration = Duration::from_secs(3);

/// The sessions of the open stream connections, each with the reactors it
/// was used on.
#[derive(Default)]
pub struct Sessions {
    open: Mutex<BTreeMap<ManualSession, BTreeSet<DeviceId>>>,
    counter: AtomicU64,
}

impl Sessions {
    /// A new session for a new stream connection.
    pub fn open(&self) -> ManualSession {
        let n = self.counter.fetch_add(1, Ordering::Relaxed);
        let t = SystemTime::now().duration_since(UNIX_EPOCH).unwrap_or_default().as_nanos() as u64;
        let id = ManualSession::new(format!("web-{:x}-{t:x}-{n:x}", std::process::id())).expect("valid session id");
        self.open.lock().unwrap().insert(id.clone(), BTreeSet::new());
        id
    }

    /// The connection closed: no more renewals.
    pub fn close(&self, s: &ManualSession) {
        self.open.lock().unwrap().remove(s);
    }

    /// Notes that `s` was used on `device`; false if `s` has no open connection.
    pub fn use_on(&self, s: &ManualSession, device: &DeviceId) -> bool {
        match self.open.lock().unwrap().get_mut(s) {
            Some(set) => {
                set.insert(device.clone());
                true
            }
            None => false,
        }
    }

    /// The reactors to renew `s` on (None: closed).
    pub fn devices(&self, s: &ManualSession) -> Option<Vec<DeviceId>> {
        self.open.lock().unwrap().get(s).map(|d| d.iter().cloned().collect())
    }

    /// Number of open sessions (tests).
    pub fn len(&self) -> usize {
        self.open.lock().unwrap().len()
    }

    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }
}
