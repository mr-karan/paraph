use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use paraph_server::{build_app, Config, DbStore, ServerError};
use tokio::net::TcpListener;
use tracing::{error, info};
use tracing_subscriber::EnvFilter;

#[derive(Debug, Parser)]
#[command(
    name = "paraph",
    version,
    about = "Paraph collaborative Markdown server"
)]
struct Cli {
    #[command(subcommand)]
    command: Command,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Start the HTTP and real-time collaboration WebSocket server
    Serve {
        /// Path to TOML configuration file
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

#[tokio::main]
async fn main() -> ExitCode {
    let cli = Cli::parse();

    match cli.command {
        Command::Serve { config } => {
            init_json_stdout_tracing();
            if let Err(err) = run_serve(config.as_deref()).await {
                error!(error = %err, "paraph server failed");
                return ExitCode::FAILURE;
            }
            ExitCode::SUCCESS
        }
    }
}

fn init_json_stdout_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .json()
        .with_env_filter(filter)
        .with_writer(std::io::stdout)
        .init();
}

async fn run_serve(config_path: Option<&std::path::Path>) -> Result<(), ServerError> {
    let config = Config::load(config_path)?;
    let store = DbStore::connect(&config.db.url).await?;
    let db_backend = store.backend_name();
    let listen_target = config.server.listen.clone();

    let listener = TcpListener::bind(&listen_target)
        .await
        .map_err(|source| ServerError::Bind {
            addr: listen_target,
            source,
        })?;
    let local_addr = listener.local_addr().map_err(ServerError::Serve)?;

    info!(
        listen_addr = %local_addr,
        public_url = %config.app.public_url,
        db_backend,
        "paraph server listening"
    );

    let (app, room_hub) = build_app(config, store);
    axum::serve(listener, app)
        .with_graceful_shutdown(shutdown_signal())
        .await
        .map_err(ServerError::Serve)?;

    room_hub.shutdown_all().await;
    info!("paraph server shut down cleanly");
    Ok(())
}

async fn shutdown_signal() {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{signal, SignalKind};
        let mut sigterm =
            signal(SignalKind::terminate()).expect("SIGTERM handler registration must succeed");
        tokio::select! {
            _ = tokio::signal::ctrl_c() => {}
            _ = sigterm.recv() => {}
        }
    }
    #[cfg(not(unix))]
    {
        let _ = tokio::signal::ctrl_c().await;
    }
}
