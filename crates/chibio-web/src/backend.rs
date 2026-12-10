//! Connections to the supervisor and to the reactor processes.
//!
//! The web service is stateless: it asks the supervisor which reactors exist
//! and where their sockets are (`list_reactors`, `health`), and keeps one
//! reconnecting async client per reactor socket (docs/design.md, "Reconnect and retries").
//!
//! **In-flight limit.** A server rejects the 33rd concurrent request on a
//! connection (docs/design.md, "Transport"). Every HTTP handler therefore takes a *guard*
//! ([`Sup`], [`Reactor`]) before talking to a server. At most [`GUARDS`]
//! guards exist per connection and a handler makes at most [`MAX_FAN_OUT`]
//! concurrent calls under one guard, so `GUARDS * MAX_FAN_OUT <= 30 < 32`.
//!
//! **Waiting.** Waiting for a guard is bounded ([`ACQUIRE_TIMEOUT`]): a
//! request that cannot get one fails with `unavailable` instead of queueing
//! behind slow holders for good. Stop / release-all-outputs actions use the
//! separate *urgent* lane (one guard per connection, one call under it, so
//! at most `30 + 1 = 31` requests are in flight) and never wait behind
//! ordinary requests.

use std::collections::HashMap;
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chibio_api::control::{ControlError, ControlResult, ReactorEntry};
use chibio_api::ids::DeviceId;
use chibio_rpc::client::{AsyncReactorClient, AsyncSupervisorClient};
use tokio::sync::{Mutex as AsyncMutex, OwnedMutexGuard, OwnedSemaphorePermit, Semaphore};

/// Guards (permits) per connection.
pub const GUARDS: usize = 10;
/// Most concurrent calls a handler may make under one guard.
pub const MAX_FAN_OUT: usize = 3;

/// Guards of the urgent lane per connection (one call under each).
pub const URGENT_GUARDS: usize = 1;
/// How long a request waits for a guard.
pub const ACQUIRE_TIMEOUT: Duration = Duration::from_secs(5);

/// Which guards a request may take.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    Normal,
    /// Stop, release outputs: at most one call under the guard.
    Urgent,
}

/// How long a `list_reactors` result is reused.
const ENTRY_TTL: Duration = Duration::from_secs(1);

/// A client plus the right to use the connection.
pub struct Guarded<C> {
    client: C,
    _permit: OwnedSemaphorePermit,
    serial: Arc<AsyncMutex<()>>,
}

impl<C> Guarded<C> {
    /// Serialises read-modify-write sequences on this connection's device
    /// (hold the returned guard across the whole sequence).
    pub async fn serialise(&self) -> OwnedMutexGuard<()> {
        self.serial.clone().lock_owned().await
    }
}

impl<C> Deref for Guarded<C> {
    type Target = C;
    fn deref(&self) -> &C {
        &self.client
    }
}

pub type Sup = Guarded<AsyncSupervisorClient>;
pub type Reactor = Guarded<AsyncReactorClient>;

struct ReactorConn {
    client: AsyncReactorClient,
    sem: Arc<Semaphore>,
    urgent: Arc<Semaphore>,
    serial: Arc<AsyncMutex<()>>,
}

async fn acquire(sem: &Arc<Semaphore>, wait: Duration, what: &str) -> ControlResult<OwnedSemaphorePermit> {
    match tokio::time::timeout(wait, sem.clone().acquire_owned()).await {
        Ok(p) => Ok(p.expect("semaphore is never closed")),
        Err(_) => Err(ControlError::Unavailable {
            message: format!("too many requests in flight to the {what}; try again"),
        }),
    }
}

/// Everything the web service talks to.
pub struct Backend {
    supervisor: AsyncSupervisorClient,
    sup_sem: Arc<Semaphore>,
    sup_urgent: Arc<Semaphore>,
    sup_serial: Arc<AsyncMutex<()>>,
    acquire_timeout: Duration,
    reactors: Mutex<HashMap<PathBuf, Arc<ReactorConn>>>,
    entries: Mutex<Option<(Instant, Vec<ReactorEntry>)>>,
}

impl Backend {
    /// A backend whose supervisor listens on `supervisor_socket`.
    pub fn new(supervisor_socket: impl Into<PathBuf>) -> Self {
        Backend {
            supervisor: AsyncSupervisorClient::new(supervisor_socket),
            sup_sem: Arc::new(Semaphore::new(GUARDS)),
            sup_urgent: Arc::new(Semaphore::new(URGENT_GUARDS)),
            sup_serial: Arc::default(),
            acquire_timeout: ACQUIRE_TIMEOUT,
            reactors: Mutex::new(HashMap::new()),
            entries: Mutex::new(None),
        }
    }

    /// Like [`new`](Self::new) with another wait for a guard (tests).
    pub fn with_acquire_timeout(mut self, t: Duration) -> Self {
        self.acquire_timeout = t;
        self
    }

    /// The supervisor client (waits for a free guard, at most
    /// [`ACQUIRE_TIMEOUT`]).
    pub async fn sup(&self) -> ControlResult<Sup> {
        self.sup_in(Lane::Normal).await
    }

    async fn sup_in(&self, lane: Lane) -> ControlResult<Sup> {
        let sem = if lane == Lane::Urgent { &self.sup_urgent } else { &self.sup_sem };
        let permit = acquire(sem, self.acquire_timeout, "supervisor").await?;
        Ok(Guarded { client: self.supervisor.clone(), _permit: permit, serial: self.sup_serial.clone() })
    }

    /// The client of the reactor process on `socket`.
    pub async fn reactor_at(&self, socket: &str) -> ControlResult<Reactor> {
        self.reactor_at_in(socket, Lane::Normal).await
    }

    /// As [`reactor_at`](Self::reactor_at), on the urgent lane.
    pub async fn reactor_at_urgent(&self, socket: &str) -> ControlResult<Reactor> {
        self.reactor_at_in(socket, Lane::Urgent).await
    }

    pub async fn reactor_at_in(&self, socket: &str, lane: Lane) -> ControlResult<Reactor> {
        let conn = {
            let mut m = self.reactors.lock().unwrap();
            m.entry(PathBuf::from(socket))
                .or_insert_with(|| {
                    Arc::new(ReactorConn {
                        client: AsyncReactorClient::new(socket),
                        sem: Arc::new(Semaphore::new(GUARDS)),
                        urgent: Arc::new(Semaphore::new(URGENT_GUARDS)),
                        serial: Arc::default(),
                    })
                })
                .clone()
        };
        let sem = if lane == Lane::Urgent { &conn.urgent } else { &conn.sem };
        let permit = acquire(sem, self.acquire_timeout, "reactor").await?;
        Ok(Guarded { client: conn.client.clone(), _permit: permit, serial: conn.serial.clone() })
    }

    /// Remembers a fresh reactor list (e.g. from `health`).
    pub fn remember_entries(&self, entries: &[ReactorEntry]) {
        *self.entries.lock().unwrap() = Some((Instant::now(), entries.to_vec()));
    }

    /// Forgets the cached reactor list.
    pub fn forget_entries(&self) {
        *self.entries.lock().unwrap() = None;
    }

    /// The reactors known to the supervisor (cached for a second).
    pub async fn entries(&self) -> ControlResult<Vec<ReactorEntry>> {
        self.entries_in(Lane::Normal).await
    }

    pub async fn entries_in(&self, lane: Lane) -> ControlResult<Vec<ReactorEntry>> {
        if let Some((at, v)) = &*self.entries.lock().unwrap() {
            if at.elapsed() < ENTRY_TTL {
                return Ok(v.clone());
            }
        }
        let v = self.sup_in(lane).await?.list_reactors().await?;
        self.remember_entries(&v);
        Ok(v)
    }

    /// The entry of `device`; `NotFound` if the supervisor does not know it.
    pub async fn entry(&self, device: &DeviceId) -> ControlResult<ReactorEntry> {
        self.entry_in(device, Lane::Normal).await
    }

    async fn entry_in(&self, device: &DeviceId, lane: Lane) -> ControlResult<ReactorEntry> {
        let entries = self.entries_in(lane).await?;
        entries
            .into_iter()
            .find(|e| &e.device_id == device)
            .ok_or_else(|| ControlError::NotFound { what: format!("reactor {device}") })
    }

    /// The (guarded) reactor client of `device`.
    pub async fn reactor(&self, device: &DeviceId) -> ControlResult<Reactor> {
        let e = self.entry(device).await?;
        self.reactor_at(&e.socket).await
    }

    /// The reactor client of `device` on the urgent lane (stop, release).
    pub async fn reactor_urgent(&self, device: &DeviceId) -> ControlResult<Reactor> {
        let e = self.entry_in(device, Lane::Urgent).await?;
        self.reactor_at_urgent(&e.socket).await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn guards_time_out_and_the_urgent_lane_is_separate() {
        let b = Backend::new("/nonexistent/sup.sock").with_acquire_timeout(Duration::from_millis(50));
        let sock = "/nonexistent/r.sock";
        let mut held = vec![];
        for _ in 0..GUARDS {
            held.push(b.reactor_at(sock).await.unwrap());
        }
        let e = b.reactor_at(sock).await.err().expect("the 11th guard is refused");
        assert!(matches!(e, ControlError::Unavailable { .. }), "{e:?}");
        // The urgent lane is not behind the ordinary holders ...
        let u = b.reactor_at_urgent(sock).await.unwrap();
        // ... but has its own limit.
        assert!(b.reactor_at_urgent(sock).await.is_err());
        drop(u);
        assert!(b.reactor_at_urgent(sock).await.is_ok());
        // A freed ordinary guard is available again.
        held.pop();
        assert!(b.reactor_at(sock).await.is_ok());
    }
}
