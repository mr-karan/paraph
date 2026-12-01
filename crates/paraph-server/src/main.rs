use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use paraph_server::auth::cookies::CookiePolicy;
use paraph_server::auth::{bootstrap_local_admin, warn_if_insecure_cookie_policy};
use paraph_server::cli::ArchiveCommand;
use paraph_server::{build_app, Config, DbStore, ServerError};
use tokio::net::TcpListener;
use tracing::{error, info, warn};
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
    /// Forward MCP messages from stdin to a Paraph server
    Mcp {
        #[arg(long)]
        url: Option<String>,
        #[arg(long)]
        token: Option<String>,
    },
    #[command(flatten)]
    Archive(ArchiveCommand),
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
        Command::Mcp { url, token } => match paraph_server::cli::mcp::bridge(url, token).await {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("paraph mcp: {e}");
                ExitCode::FAILURE
            }
        },
        Command::Archive(command) => {
            let filter =
                EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
            tracing_subscriber::fmt()
                .with_env_filter(filter)
                .with_writer(std::io::stderr)
                .init();
            match command.run().await {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    error!(error = %err, "paraph command failed");
                    ExitCode::FAILURE
                }
            }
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
    config.validate_for_serve()?;

    let cookie_policy = CookiePolicy::from_public_url(&config.app.public_url);
    warn_if_insecure_cookie_policy(&config, cookie_policy);
    if config.auth.dev_open_access {
        warn!(
            listen = %config.server.listen,
            "dev_open_access = true is active (loopback only); unauthenticated requests inherit Owner access"
        );
    }

    let store = DbStore::connect(&config.db.url).await?;
    bootstrap_local_admin(&config, &store).await?;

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
        oidc_enabled = config.oidc.is_some(),
        local_auth_enabled = config.auth.local_admin_enabled(),
        dev_open_access = config.auth.dev_open_access,
        "paraph server listening"
    );

    let (app, room_hub) = build_app(config, store);
    axum::serve(
        listener,
        app.into_make_service_with_connect_info::<SocketAddr>(),
    )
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
