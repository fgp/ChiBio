//! Connections to the supervisor and to the reactor processes.
//!
//! The web service is stateless: it asks the supervisor which reactors exist
//! and where their sockets are (`list_reactors`, `health`), and keeps one
//! reconnecting async client per reactor socket (docs/RPC.md §6).
//!
//! **In-flight limit.** A server rejects the 33rd concurrent request on a
//! connection (docs/RPC.md §2). Every HTTP handler therefore takes a *guard*
//! ([`Sup`], [`Reactor`]) before talking to a server. At most [`GUARDS`]
//! guards exist per connection and a handler makes at most [`MAX_FAN_OUT`]
//! concurrent calls under one guard, so `GUARDS * MAX_FAN_OUT <= 30 < 32`.

use std::collections::HashMap;
use std::ops::Deref;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chibio_api::control::{ControlError, ControlResult, ReactorEntry};
use chibio_api::ids::DeviceId;
use chibio_rpc::client::{AsyncReactorClient, AsyncSupervisorClient};
use tokio::sync::{OwnedSemaphorePermit, Semaphore};

/// Guards (permits) per connection.
pub const GUARDS: usize = 10;
/// Most concurrent calls a handler may make under one guard.
pub const MAX_FAN_OUT: usize = 3;

/// How long a `list_reactors` result is reused.
const ENTRY_TTL: Duration = Duration::from_secs(1);

/// A client plus the right to use the connection.
pub struct Guarded<C> {
    client: C,
    _permit: OwnedSemaphorePermit,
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
}

/// Everything the web service talks to.
pub struct Backend {
    supervisor: AsyncSupervisorClient,
    sup_sem: Arc<Semaphore>,
    reactors: Mutex<HashMap<PathBuf, Arc<ReactorConn>>>,
    entries: Mutex<Option<(Instant, Vec<ReactorEntry>)>>,
}

impl Backend {
    /// A backend whose supervisor listens on `supervisor_socket`.
    pub fn new(supervisor_socket: impl Into<PathBuf>) -> Self {
        Backend {
            supervisor: AsyncSupervisorClient::new(supervisor_socket),
            sup_sem: Arc::new(Semaphore::new(GUARDS)),
            reactors: Mutex::new(HashMap::new()),
            entries: Mutex::new(None),
        }
    }

    /// The supervisor client (waits for a free guard).
    pub async fn sup(&self) -> Sup {
        let permit = self.sup_sem.clone().acquire_owned().await.expect("semaphore is never closed");
        Guarded { client: self.supervisor.clone(), _permit: permit }
    }

    /// The client of the reactor process on `socket`.
    pub async fn reactor_at(&self, socket: &str) -> Reactor {
        let conn = {
            let mut m = self.reactors.lock().unwrap();
            m.entry(PathBuf::from(socket))
                .or_insert_with(|| {
                    Arc::new(ReactorConn {
                        client: AsyncReactorClient::new(socket),
                        sem: Arc::new(Semaphore::new(GUARDS)),
                    })
                })
                .clone()
        };
        let permit = conn.sem.clone().acquire_owned().await.expect("semaphore is never closed");
        Guarded { client: conn.client.clone(), _permit: permit }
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
        if let Some((at, v)) = &*self.entries.lock().unwrap() {
            if at.elapsed() < ENTRY_TTL {
                return Ok(v.clone());
            }
        }
        let v = self.sup().await.list_reactors().await?;
        self.remember_entries(&v);
        Ok(v)
    }

    /// The entry of `device`; `NotFound` if the supervisor does not know it.
    pub async fn entry(&self, device: &DeviceId) -> ControlResult<ReactorEntry> {
        let entries = self.entries().await?;
        entries
            .into_iter()
            .find(|e| &e.device_id == device)
            .ok_or_else(|| ControlError::NotFound { what: format!("reactor {device}") })
    }

    /// The (guarded) reactor client of `device`.
    pub async fn reactor(&self, device: &DeviceId) -> ControlResult<Reactor> {
        let e = self.entry(device).await?;
        Ok(self.reactor_at(&e.socket).await)
    }
}
