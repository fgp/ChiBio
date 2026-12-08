//! Serving the sync traits over tarpc (docs/RPC.md §2).
//!
//! The implementations are blocking (`Arc<dyn Controller>` etc.). Every
//! handler runs the implementation through `tokio::task::spawn_blocking`, so
//! a runtime worker is never blocked. A panic in an implementation becomes
//! `Internal {..}` for that request only.
//!
//! **Deadlines.** tarpc drops a handler's future when the request's deadline
//! passes, and the client sees `Timeout`. For *read-only* operations the
//! blocking closure also checks the deadline when it finally starts, and then
//! does not run at all (nothing queues up behind a stuck executor). Operations
//! that change something (actuators, leases, scans, lifecycle) are never
//! abandoned: once started they complete.

use std::any::Any;
use std::os::unix::net::UnixListener as StdUnixListener;
use std::sync::Arc;
use std::time::Instant;

use chibio_api::clock::EpochMs;
use chibio_api::control::*;
use chibio_api::hal::*;
use chibio_api::ids::*;
use chibio_api::time::TimeStatus;
use chibio_api::vars::{VarName, VarSnapshot, Value};
use futures::StreamExt;
use futures::future::BoxFuture;
use tarpc::context::Context;
use tarpc::server::{BaseChannel, Channel};
use tarpc::tokio_serde::formats::Json;
use tokio::net::UnixListener;
use tokio::runtime::Handle;
use tokio::sync::watch;

use crate::error::RpcErrorKind;
use crate::service::{HalService, ReactorService, SupervisorService};

/// Maximum requests in flight per connection (docs/RPC.md §2).
pub const MAX_IN_FLIGHT_PER_CHANNEL: usize = 32;

fn panic_message(p: Box<dyn Any + Send>) -> String {
    if let Some(s) = p.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = p.downcast_ref::<String>() {
        s.clone()
    } else {
        "non-string panic payload".to_string()
    }
}

/// Runs `f` on the blocking pool. `abandonable`: skip `f` if the request's
/// deadline has already passed when it gets to run.
async fn blocking<T, E, F>(ctx: &Context, abandonable: bool, f: F) -> Result<T, E>
where
    T: Send + 'static,
    E: RpcErrorKind,
    F: FnOnce() -> Result<T, E> + Send + 'static,
{
    let deadline = ctx.deadline;
    let task = tokio::task::spawn_blocking(move || {
        if abandonable && Instant::now() >= deadline {
            return Err(E::timeout("deadline expired before the request was started".to_string()));
        }
        f()
    });
    match task.await {
        Ok(r) => r,
        Err(e) if e.is_panic() => {
            let msg = panic_message(e.into_panic());
            tracing::error!("handler panicked: {msg}");
            Err(E::internal(format!("handler panicked: {msg}")))
        }
        Err(_) => Err(E::unavailable("server is shutting down".to_string())),
    }
}

// ---------------------------------------------------------------------------
// Service implementations
// ---------------------------------------------------------------------------

/// Serves a [`Controller`] (which provides the per-device [`Reactor`]s) and a
/// [`HalAdmin`] as `HalService`.
#[derive(Clone)]
pub struct HalServer {
    controller: Arc<dyn Controller>,
    admin: Arc<dyn HalAdmin>,
}

impl HalServer {
    pub fn new(controller: Arc<dyn Controller>, admin: Arc<dyn HalAdmin>) -> Self {
        HalServer { controller, admin }
    }
}

impl HalService for HalServer {
    async fn devices(self, ctx: Context) -> HalResult<Vec<ReactorInfo>> {
        blocking(&ctx, true, move || self.controller.devices()).await
    }
    async fn scan(self, ctx: Context) -> HalResult<ScanResult> {
        blocking(&ctx, false, move || self.controller.scan()).await
    }
    async fn health(self, ctx: Context) -> HalResult<HalHealth> {
        blocking(&ctx, true, move || self.controller.health()).await
    }
    async fn info(self, ctx: Context, device: DeviceId) -> HalResult<ReactorInfo> {
        blocking(&ctx, true, move || self.controller.reactor(&device).info()).await
    }
    async fn acquire(
        self,
        ctx: Context,
        device: DeviceId,
        holder: String,
        resources: Vec<Resource>,
        duration: std::time::Duration,
    ) -> HalResult<LeaseGrant> {
        blocking(&ctx, false, move || self.controller.reactor(&device).acquire(&holder, &resources, duration)).await
    }
    async fn renew(
        self,
        ctx: Context,
        device: DeviceId,
        lease: LeaseId,
        duration: std::time::Duration,
    ) -> HalResult<LeaseGrant> {
        blocking(&ctx, false, move || self.controller.reactor(&device).renew(lease, duration)).await
    }
    async fn release(self, ctx: Context, device: DeviceId, lease: LeaseId) -> HalResult<()> {
        blocking(&ctx, false, move || self.controller.reactor(&device).release(lease)).await
    }
    async fn set_outputs(
        self,
        ctx: Context,
        device: DeviceId,
        lease: LeaseId,
        levels: Vec<OutputLevel>,
        ttl: Option<std::time::Duration>,
    ) -> HalResult<()> {
        blocking(&ctx, false, move || self.controller.reactor(&device).set_outputs(lease, &levels, ttl)).await
    }
    async fn run_pump(
        self,
        ctx: Context,
        device: DeviceId,
        lease: LeaseId,
        pump: PumpId,
        direction: Direction,
        duration: std::time::Duration,
    ) -> HalResult<()> {
        blocking(&ctx, false, move || self.controller.reactor(&device).run_pump(lease, pump, direction, duration))
            .await
    }
    async fn stop_pumps(self, ctx: Context, device: DeviceId, lease: LeaseId) -> HalResult<()> {
        blocking(&ctx, false, move || self.controller.reactor(&device).stop_pumps(lease)).await
    }
    async fn read_temperatures(self, ctx: Context, device: DeviceId) -> HalResult<Temperatures> {
        blocking(&ctx, true, move || self.controller.reactor(&device).read_temperatures()).await
    }
    async fn measure_spectrum(self, ctx: Context, device: DeviceId, request: SpectrumRequest) -> HalResult<Spectrum> {
        blocking(&ctx, true, move || self.controller.reactor(&device).measure_spectrum(&request)).await
    }
    async fn force_release(self, ctx: Context, device: DeviceId, holder_prefix: Option<String>) -> HalResult<u32> {
        blocking(&ctx, false, move || self.admin.force_release(&device, holder_prefix.as_deref())).await
    }
    async fn all_off(self, ctx: Context, device: DeviceId) -> HalResult<()> {
        blocking(&ctx, false, move || self.admin.all_off(&device)).await
    }
    async fn all_off_everywhere(self, ctx: Context) -> HalResult<()> {
        blocking(&ctx, false, move || self.admin.all_off_everywhere()).await
    }
    async fn reset_fault(self, ctx: Context, device: DeviceId) -> HalResult<ReactorInfo> {
        blocking(&ctx, false, move || self.admin.reset_fault(&device)).await
    }
    async fn reset_heater_lock(self, ctx: Context, device: DeviceId) -> HalResult<()> {
        blocking(&ctx, false, move || self.admin.reset_heater_lock(&device)).await
    }
    async fn reprobe_slot(self, ctx: Context, slot: Slot) -> HalResult<SlotStatus> {
        blocking(&ctx, false, move || self.admin.reprobe_slot(slot)).await
    }
}

/// Serves a [`ReactorControl`] as `ReactorService`.
#[derive(Clone)]
pub struct ReactorServer {
    inner: Arc<dyn ReactorControl>,
}

impl ReactorServer {
    pub fn new(inner: Arc<dyn ReactorControl>) -> Self {
        ReactorServer { inner }
    }
}

impl ReactorService for ReactorServer {
    async fn ping(self, ctx: Context) -> ControlResult<PingInfo> {
        blocking(&ctx, true, move || self.inner.ping()).await
    }
    async fn status(self, ctx: Context) -> ControlResult<ReactorStatus> {
        blocking(&ctx, true, move || self.inner.status()).await
    }
    async fn variables(self, ctx: Context) -> ControlResult<VarSnapshot> {
        blocking(&ctx, true, move || self.inner.variables()).await
    }
    async fn set_variable(self, ctx: Context, name: VarName, value: Value) -> ControlResult<Value> {
        blocking(&ctx, false, move || self.inner.set_variable(&name, value)).await
    }
    async fn release_manual(self, ctx: Context, resource: String) -> ControlResult<()> {
        blocking(&ctx, false, move || self.inner.release_manual(&resource)).await
    }
    async fn script_state(
        self,
        ctx: Context,
        script: String,
    ) -> ControlResult<serde_json::Map<String, serde_json::Value>> {
        blocking(&ctx, true, move || self.inner.script_state(&script)).await
    }
    async fn configure(self, ctx: Context, config: RunConfig) -> ControlResult<()> {
        blocking(&ctx, false, move || self.inner.configure(config)).await
    }
    async fn start(self, ctx: Context) -> ControlResult<()> {
        blocking(&ctx, false, move || self.inner.start()).await
    }
    async fn stop(self, ctx: Context) -> ControlResult<()> {
        blocking(&ctx, false, move || self.inner.stop()).await
    }
    async fn history(self, ctx: Context, query: HistoryQuery) -> ControlResult<History> {
        blocking(&ctx, true, move || self.inner.history(query)).await
    }
    async fn records(self, ctx: Context, query: RecordQuery) -> ControlResult<RecordPage> {
        blocking(&ctx, true, move || self.inner.records(query)).await
    }
    async fn measure(self, ctx: Context, request: MeasureRequest) -> ControlResult<MeasureResult> {
        blocking(&ctx, false, move || self.inner.measure(request)).await
    }
    async fn calibrate_od(self, ctx: Context, request: CalibrateOd) -> ControlResult<OdCalibration> {
        blocking(&ctx, false, move || self.inner.calibrate_od(request)).await
    }
    async fn join_experiment(self, ctx: Context, experiment: ExperimentRef) -> ControlResult<()> {
        blocking(&ctx, false, move || self.inner.join_experiment(experiment)).await
    }
    async fn leave_experiment(self, ctx: Context) -> ControlResult<()> {
        blocking(&ctx, false, move || self.inner.leave_experiment()).await
    }
}

/// Serves a [`ControlService`] as `SupervisorService`.
#[derive(Clone)]
pub struct SupervisorServer {
    inner: Arc<dyn ControlService>,
}

impl SupervisorServer {
    pub fn new(inner: Arc<dyn ControlService>) -> Self {
        SupervisorServer { inner }
    }
}

impl SupervisorService for SupervisorServer {
    async fn list_reactors(self, ctx: Context) -> ControlResult<Vec<ReactorEntry>> {
        blocking(&ctx, true, move || self.inner.list_reactors()).await
    }
    async fn rescan(self, ctx: Context) -> ControlResult<ScanResult> {
        blocking(&ctx, false, move || self.inner.rescan()).await
    }
    async fn health(self, ctx: Context) -> ControlResult<SystemHealth> {
        blocking(&ctx, true, move || self.inner.health()).await
    }
    async fn restart_reactor(self, ctx: Context, device: DeviceId) -> ControlResult<()> {
        blocking(&ctx, false, move || self.inner.restart_reactor(&device)).await
    }
    async fn time_status(self, ctx: Context) -> ControlResult<TimeStatus> {
        blocking(&ctx, true, move || self.inner.time_status()).await
    }
    async fn confirm_time(self, ctx: Context, now: EpochMs) -> ControlResult<TimeStatus> {
        blocking(&ctx, false, move || self.inner.confirm_time(now)).await
    }
    async fn set_reactor_name(self, ctx: Context, device: DeviceId, name: Option<String>) -> ControlResult<()> {
        blocking(&ctx, false, move || self.inner.set_reactor_name(&device, name)).await
    }
    async fn create_experiment(self, ctx: Context, request: CreateExperiment) -> ControlResult<ExperimentInfo> {
        blocking(&ctx, false, move || self.inner.create_experiment(request)).await
    }
    async fn current_experiment(self, ctx: Context) -> ControlResult<Option<ExperimentInfo>> {
        blocking(&ctx, true, move || self.inner.current_experiment()).await
    }
    async fn list_experiments(self, ctx: Context) -> ControlResult<Vec<ExperimentInfo>> {
        blocking(&ctx, true, move || self.inner.list_experiments()).await
    }
    async fn end_experiment(self, ctx: Context) -> ControlResult<ExperimentInfo> {
        blocking(&ctx, false, move || self.inner.end_experiment()).await
    }
    async fn export_csv(self, ctx: Context, request: ExportRequest) -> ControlResult<ExportResult> {
        blocking(&ctx, false, move || self.inner.export_csv(request)).await
    }
    async fn reset_fault(self, ctx: Context, device: DeviceId) -> ControlResult<()> {
        blocking(&ctx, false, move || self.inner.reset_fault(&device)).await
    }
    async fn reset_heater_lock(self, ctx: Context, device: DeviceId) -> ControlResult<()> {
        blocking(&ctx, false, move || self.inner.reset_heater_lock(&device)).await
    }
}

// ---------------------------------------------------------------------------
// Accept loop
// ---------------------------------------------------------------------------

/// A running server. Dropping the handle leaves the server running (it lives
/// as long as its runtime); call [`ServerHandle::shutdown`] to stop it.
pub struct ServerHandle {
    stop: watch::Sender<bool>,
    done: std::sync::mpsc::Receiver<()>,
}

impl ServerHandle {
    /// Stops accepting, closes every connection at once (requests in flight
    /// get no response; blocking work already started still completes) and
    /// waits until the accept loop and the connections are gone. Safe to call
    /// from a plain thread; do not call it from inside the RPC runtime.
    pub fn shutdown(self) {
        let _ = self.stop.send(true);
        let _ = self.done.recv();
    }
}

/// Serves HAL operations on `listener`. Spawns onto `rt`; returns at once.
pub fn serve_hal(
    rt: &Handle,
    listener: StdUnixListener,
    controller: Arc<dyn Controller>,
    admin: Arc<dyn HalAdmin>,
) -> std::io::Result<ServerHandle> {
    let server = HalServer::new(controller, admin);
    serve_with(rt, listener, move |stream| hal_connection(stream, server.clone()))
}

/// Serves a reactor process's [`ReactorControl`] on `listener`.
pub fn serve_reactor(
    rt: &Handle,
    listener: StdUnixListener,
    control: Arc<dyn ReactorControl>,
) -> std::io::Result<ServerHandle> {
    let server = ReactorServer::new(control);
    serve_with(rt, listener, move |stream| reactor_connection(stream, server.clone()))
}

/// Serves the supervisor's [`ControlService`] on `listener`.
pub fn serve_supervisor(
    rt: &Handle,
    listener: StdUnixListener,
    control: Arc<dyn ControlService>,
) -> std::io::Result<ServerHandle> {
    let server = SupervisorServer::new(control);
    serve_with(rt, listener, move |stream| supervisor_connection(stream, server.clone()))
}

/// Accept loop: `connection` turns an accepted stream into the future that
/// serves it. (The per-service functions are concrete because the futures of
/// `async fn` in traits cannot be proven `Send` generically.)
fn serve_with<F>(rt: &Handle, listener: StdUnixListener, connection: F) -> std::io::Result<ServerHandle>
where
    F: Fn(tokio::net::UnixStream) -> BoxFuture<'static, ()> + Send + 'static,
{
    listener.set_nonblocking(true)?;
    let (stop_tx, stop_rx) = watch::channel(false);
    let (done_tx, done_rx) = std::sync::mpsc::channel::<()>();
    let _guard = rt.enter();
    let listener = UnixListener::from_std(listener)?;
    rt.spawn(async move {
        accept_loop(listener, connection, stop_rx).await;
        let _ = done_tx.send(());
    });
    Ok(ServerHandle { stop: stop_tx, done: done_rx })
}

async fn accept_loop<F>(listener: UnixListener, connection: F, mut stop: watch::Receiver<bool>)
where
    F: Fn(tokio::net::UnixStream) -> BoxFuture<'static, ()>,
{
    let mut conns = tokio::task::JoinSet::new();
    loop {
        tokio::select! {
            _ = stop.changed() => break,
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    conns.spawn(connection(stream));
                }
                Err(e) => {
                    tracing::warn!("accept failed: {e}");
                    tokio::time::sleep(std::time::Duration::from_millis(50)).await;
                }
            },
            Some(_) = conns.join_next(), if !conns.is_empty() => {}
        }
    }
    // Stop: aborting the connection tasks drops their sockets, so peers see
    // EOF at once; futures of requests in flight are dropped.
    conns.shutdown().await;
    if let Ok(addr) = listener.local_addr() {
        if let Some(path) = addr.as_pathname() {
            let _ = std::fs::remove_file(path);
        }
    }
}

macro_rules! connection_fn {
    ($name:ident, $server:ty) => {
        fn $name(stream: tokio::net::UnixStream, server: $server) -> BoxFuture<'static, ()> {
            Box::pin(async move {
                let framed = tarpc::tokio_util::codec::Framed::new(
                    stream,
                    tarpc::tokio_util::codec::LengthDelimitedCodec::new(),
                );
                let transport = tarpc::serde_transport::new(framed, Json::default());
                let channel = BaseChannel::with_defaults(transport);
                let mut work = tokio::task::JoinSet::new();
                let mut requests =
                    Box::pin(channel.max_concurrent_requests(MAX_IN_FLIGHT_PER_CHANNEL).execute(server.serve()));
                while let Some(fut) = requests.next().await {
                    work.spawn(fut);
                    // reap finished tasks so the set does not grow without bound
                    while work.try_join_next().is_some() {}
                }
            })
        }
    };
}

connection_fn!(hal_connection, HalServer);
connection_fn!(reactor_connection, ReactorServer);
connection_fn!(supervisor_connection, SupervisorServer);
