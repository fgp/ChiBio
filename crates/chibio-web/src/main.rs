//! `chibio-web`: the web service (`/api/v2`).

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Context;
use clap::Parser;

#[derive(Parser)]
#[command(version, about = "Chi.Bio OS web service: /api/v2")]
struct Args {
    /// Address to listen on.
    #[arg(long, default_value = "0.0.0.0:5000")]
    listen: SocketAddr,
    /// Socket directory (default: $CHIBIO_SOCKET_DIR, else /tmp/chibio).
    #[arg(long)]
    socket_dir: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let args = Args::parse();
    let socket_dir = chibio_rpc::socket_dir(args.socket_dir.as_deref());
    let state = chibio_web::AppState::new(chibio_rpc::control_socket(&socket_dir));
    let app = chibio_web::router(state);
    let listener = tokio::net::TcpListener::bind(args.listen).await.with_context(|| format!("bind {}", args.listen))?;
    tracing::info!("chibio-web {} listening on {}, sockets in {}", env!("CARGO_PKG_VERSION"),
        args.listen, socket_dir.display());
    axum::serve(listener, app).with_graceful_shutdown(shutdown()).await?;
    Ok(())
}

async fn shutdown() {
    let _ = tokio::signal::ctrl_c().await;
}
