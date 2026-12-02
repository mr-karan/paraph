use std::path::PathBuf;
use std::process::ExitCode;

use clap::{Parser, Subcommand};
use paraph_server::auth::cookies::CookiePolicy;
use paraph_server::auth::{bootstrap_local_admin, warn_if_insecure_cookie_policy};
use paraph_server::cli::git_sync::GitSyncArgs;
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
    /// Sync documents with Markdown files in a Git work tree (experimental: commit or back up the work tree first)
    GitSync(GitSyncArgs),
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
        Command::GitSync(args) => {
            init_stderr_tracing();
            match run_git_sync(&args).await {
                Ok(()) => ExitCode::SUCCESS,
                Err(err) => {
                    eprintln!("paraph git-sync: {err}");
                    ExitCode::FAILURE
                }
            }
        }
        Command::Archive(command) => {
            init_stderr_tracing();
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

fn init_stderr_tracing() {
    let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("info"));
    tracing_subscriber::fmt()
        .with_env_filter(filter)
        .with_writer(std::io::stderr)
        .init();
}

/// Prints the sync report as JSON on stdout.
async fn run_git_sync(args: &GitSyncArgs) -> Result<(), ServerError> {
    let config = Config::load(args.config.as_deref())?;
    // A dry run must not create, migrate, or seed the database.
    let store = if args.dry_run {
        DbStore::connect_read_only(&config.db.url).await?
    } else {
        DbStore::connect(&config.db.url).await?
    };
    let report = paraph_server::cli::git_sync::run(&store, &config, args).await?;
    let json = serde_json::to_string_pretty(&report)
        .map_err(|err| ServerError::Storage(format!("encode sync report: {err}")))?;
    println!("{json}");
    Ok(())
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

    let db_backend = store.backend_name();
    let listen_target = config.server.listen.clone();

    let listener = TcpListener::bind(&listen_target)
        .await
        .map_err(|source| ServerError::Bind {
            addr: listen_target,
            source,
        })?;
    let local_addr = listener.local_addr().map_err(ServerError::Serve)?;

    let reset_interval = config
        .demo
        .enabled
        .then(|| std::time::Duration::from_secs(config.demo.reset_interval.into()));
    let lock = if config.demo.enabled {
        paraph_server::cli::seed_demo_and_lock(&store, true).await?
    } else {
        bootstrap_local_admin(&config, &store).await?;
        store.serve_lock().await?
    };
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
    paraph_server::api::serve_with_lock(listener, app, room_hub, lock, async {
        if let Some(interval) = reset_interval {
            tokio::select! { () = shutdown_signal() => {}, () = tokio::time::sleep(interval) => {} }
        } else {
            shutdown_signal().await;
        }
    })
    .await?;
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
