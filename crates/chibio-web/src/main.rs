//! `chibio-web`: the web service (WP 5.1).

use std::net::SocketAddr;
use std::path::PathBuf;

use anyhow::Context;
use clap::Parser;

#[derive(Parser)]
#[command(version, about = "Chi.Bio OS web service: /api/v1 and the legacy UI adapter")]
struct Args {
    /// Address to listen on.
    #[arg(long, default_value = "0.0.0.0:5000")]
    listen: SocketAddr,
    /// Socket directory (default: $CHIBIO_SOCKET_DIR, else /tmp/chibio).
    #[arg(long)]
    socket_dir: Option<PathBuf>,
    /// Directory holding `templates/index.html` and `static/` (default: $CHIBIO_WEB_ROOT, the
    /// current directory, /root/chibio, or the repository around the executable).
    #[arg(long)]
    web_root: Option<PathBuf>,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::try_from_default_env().unwrap_or_else(|_| "info".into()))
        .init();
    let args = Args::parse();
    let socket_dir = chibio_rpc::socket_dir(args.socket_dir.as_deref());
    let web_root = chibio_web::find_web_root(args.web_root.as_deref())
        .context("cannot find templates/index.html; pass --web-root")?;
    let state = chibio_web::AppState::new(chibio_rpc::control_socket(&socket_dir), &web_root);
    let app = chibio_web::router(state);
    let listener = tokio::net::TcpListener::bind(args.listen).await.with_context(|| format!("bind {}", args.listen))?;
    tracing::info!("chibio-web {} listening on {}, sockets in {}, web root {}", env!("CARGO_PKG_VERSION"),
        args.listen, socket_dir.display(), web_root.display());
    axum::serve(listener, app).with_graceful_shutdown(shutdown()).await?;
    Ok(())
}

async fn shutdown() {
    let _ = tokio::signal::ctrl_c().await;
}
