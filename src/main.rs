mod logging;
mod port;

use std::{error::Error, net::SocketAddr, path::PathBuf};

use tokio::net::TcpListener;
use tracing::info;

#[tokio::main]
async fn main() -> Result<(), Box<dyn Error>> {
    logging::init();

    let bind_addr = SocketAddr::from(([0, 0, 0, 0], port::from_env()?));
    let db_path = std::env::var_os("DB_PATH")
        .filter(|path| !path.is_empty())
        .map_or_else(|| PathBuf::from("data/service-ledger.db"), PathBuf::from);
    let vw_config = service_ledger::vaultwarden::Config::from_env();
    let store = service_ledger::Store::open_with_public_url(&db_path, &vw_config.public_url)
        .map_err(|_| format!("cannot open the SQLite database at {}", db_path.display()))?;
    let listener = TcpListener::bind(bind_addr).await?;
    info!(
        %bind_addr,
        db_path = %db_path.display(),
        vaultwarden_configured = vw_config.is_configured(),
        "server listening"
    );

    axum::serve(
        listener,
        service_ledger::app_with_vaultwarden(store, vw_config),
    )
    .with_graceful_shutdown(shutdown_signal())
    .await?;

    info!("server stopped");
    Ok(())
}

async fn shutdown_signal() {
    let ctrl_c = async {
        tokio::signal::ctrl_c()
            .await
            .expect("failed to install Ctrl-C handler");
    };

    #[cfg(unix)]
    let terminate = async {
        tokio::signal::unix::signal(tokio::signal::unix::SignalKind::terminate())
            .expect("failed to install SIGTERM handler")
            .recv()
            .await;
    };

    #[cfg(not(unix))]
    let terminate = std::future::pending::<()>();

    tokio::select! {
        () = ctrl_c => {},
        () = terminate => {},
    }

    info!("shutdown signal received");
}
