//! `chibio-reactor --device <id>` — one process per present reactor
//! (REFACTORING.md §5.3, §5.4; docs/RPC.md).
//!
//! * Connects to the HAL (`HalClient`, lazy reconnect; while the HAL is
//!   unreachable the run pauses with its state kept and resumes when it is
//!   back, re-applying outputs after a `boot_epoch` change).
//! * Joins the current experiment from `state/current_experiment.json`
//!   (resuming a run that was running).
//! * Serves `ReactorControl` on `<socket-dir>/reactor-<device-id>.sock`.
//! * Clock trust: the supervisor's `time_status`, or systemd-timesyncd's flag
//!   file when the supervisor is unreachable.
//! * SIGTERM / SIGINT: stop serving, stop the scripts, flush the records,
//!   write a forced checkpoint (the run resumes after a restart), release the
//!   leases, exit 0.

use std::path::PathBuf;
use std::sync::Arc;

use anyhow::Context;
use chibio_api::hal::Controller;
use chibio_api::ids::DeviceId;
use chibio_clock::SystemClock;
use chibio_control::coordinator::trust::{ClockTrustSource, SupervisorTrust, TimesyncFile};
use chibio_control::coordinator::{Coordinator, CoordinatorConfig, Served};
use chibio_control::storage::DEFAULT_DATA_DIR;
use chibio_rpc::client::{HalClient, SupervisorClient};
use chibio_rpc::runtime::RpcRuntime;
use clap::Parser;

#[derive(Parser, Debug)]
#[command(
    name = "chibio-reactor",
    version,
    about = "Chi.Bio reactor process (one per device)"
)]
struct Args {
    /// Device ID of the reactor (the IR thermometer's ID).
    #[arg(long)]
    device: String,
    /// Socket directory (default: $CHIBIO_SOCKET_DIR or /tmp/chibio).
    #[arg(long)]
    socket_dir: Option<PathBuf>,
    /// Data root.
    #[arg(long, env = "CHIBIO_DATA_DIR", default_value = DEFAULT_DATA_DIR)]
    data_dir: PathBuf,
    /// HAL socket (default: <socket-dir>/hal.sock).
    #[arg(long)]
    hal_socket: Option<PathBuf>,
    /// Script library (default: <data-dir>/scripts).
    #[arg(long)]
    script_dir: Option<PathBuf>,
    /// Do not ask the supervisor for the clock trust state; use only
    /// /run/systemd/timesync/synchronized.
    #[arg(long)]
    no_supervisor: bool,
}

fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    let args = Args::parse();
    let device =
        DeviceId::new(args.device.clone()).map_err(|e| anyhow::anyhow!("--device: {e}"))?;
    let socket_dir = chibio_rpc::socket_dir(args.socket_dir.as_deref());
    let hal_socket = args
        .hal_socket
        .clone()
        .unwrap_or_else(|| chibio_rpc::hal_socket(&socket_dir));
    tracing::info!(
        version = env!("CARGO_PKG_VERSION"),
        device = %device,
        data_dir = %args.data_dir.display(),
        socket_dir = %socket_dir.display(),
        "chibio-reactor starting"
    );

    // One process per device: held for our whole life, before any file of
    // the device is touched. The supervisor adopts the holder.
    let lock_path = chibio_rpc::reactor_lock(&socket_dir, &device);
    std::fs::create_dir_all(&socket_dir).with_context(|| format!("creating {}", socket_dir.display()))?;
    let _lock = chibio_rpc::pidlock::PidLock::try_acquire(&lock_path).map_err(|e| {
        let holder = chibio_rpc::pidlock::holder(&lock_path);
        anyhow::anyhow!(
            "another chibio-reactor serves {device} ({}): {e}",
            holder.map_or("pid unknown".to_string(), |p| format!("pid {p}"))
        )
    })?;

    let rt = RpcRuntime::new().context("RPC runtime")?;
    let hal: Arc<dyn Controller> = Arc::new(HalClient::with_runtime(&hal_socket, rt.handle()));
    let fallback = Box::new(TimesyncFile::default());
    let trust: Arc<dyn ClockTrustSource> = if args.no_supervisor {
        Arc::new(TimesyncFile::default())
    } else {
        Arc::new(SupervisorTrust {
            supervisor: SupervisorClient::with_runtime(
                chibio_rpc::control_socket(&socket_dir),
                rt.handle(),
            ),
            fallback,
        })
    };
    let mut cfg = CoordinatorConfig::new(device.clone(), &args.data_dir);
    if let Some(s) = args.script_dir {
        cfg.script_dir = s;
    }
    let coordinator = Coordinator::new(cfg, SystemClock::shared(), hal, trust)
        .map_err(|e| anyhow::anyhow!("starting the coordinator: {e}"))?;
    match coordinator.join_current() {
        Ok(Some(e)) => tracing::info!(experiment = %e.folder, "joined the current experiment"),
        Ok(None) => tracing::info!("no current experiment"),
        Err(e) => tracing::error!("joining the current experiment: {e}"),
    }

    let socket = chibio_rpc::reactor_socket(&socket_dir, &device);
    let listener =
        chibio_rpc::sock::bind(&socket).with_context(|| format!("binding {}", socket.display()))?;
    let server = chibio_rpc::server::serve_reactor(
        &rt.handle(),
        listener,
        Arc::new(Served(coordinator.clone())),
    )
    .context("serving ReactorControl")?;
    tracing::info!(socket = %socket.display(), "serving");

    rt.handle().block_on(async {
        use tokio::signal::unix::{SignalKind, signal};
        let mut term = signal(SignalKind::terminate()).expect("SIGTERM handler");
        let mut int = signal(SignalKind::interrupt()).expect("SIGINT handler");
        tokio::select! {
            _ = term.recv() => tracing::info!("SIGTERM"),
            _ = int.recv() => tracing::info!("SIGINT"),
        }
    });

    server.shutdown();
    coordinator.shutdown();
    tracing::info!("checkpoint written; exiting");
    Ok(())
}
