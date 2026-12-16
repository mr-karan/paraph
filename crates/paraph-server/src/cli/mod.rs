mod backup;
mod export_all;
pub mod git_sync;
pub mod mcp;

use std::fs::{self, File, OpenOptions};
use std::io::{self, Read};
use std::path::{Path, PathBuf};

use clap::Subcommand;
use uuid::Uuid;

use crate::files::{parent_dir, AtomicFile};
use crate::{Config, DbStore, ServerError};

#[derive(Debug, Subcommand)]
pub enum ArchiveCommand {
    /// Populate an empty showcase database
    SeedDemo {
        #[arg(long)]
        reset: bool,
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Write a portable backup of the database and attachments
    Backup {
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Restore a portable backup into an empty target
    Restore {
        #[arg(long = "in")]
        input: PathBuf,
        #[arg(long)]
        confirm_empty_target: bool,
        /// Maximum total uncompressed member bytes staged during restore
        #[arg(long, default_value_t = 2_u64 * 1024 * 1024 * 1024)]
        max_expanded_bytes: u64,
        #[arg(long)]
        config: Option<PathBuf>,
    },
    /// Export all active documents and their review bundles
    ExportAll {
        #[arg(long)]
        out: PathBuf,
        #[arg(long)]
        config: Option<PathBuf>,
    },
}

impl ArchiveCommand {
    pub async fn run(self) -> Result<(), ServerError> {
        match self {
            Self::SeedDemo { reset, config } => {
                let config = Config::load(config.as_deref())?;
                let store = DbStore::connect(&config.db.url).await?;
                seed_demo(&store, reset).await?;
            }
            Self::Backup { out, config } => {
                let config = Config::load(config.as_deref())?;
                let (store, source) = archive_source(&config, true).await?;
                let documents = archive_result(
                    &out,
                    backup::write(&store, &config.storage_data_dir(), &out).await,
                )?;
                eprintln!(
                    "backup written to {} from {source} ({documents} documents)",
                    out.display()
                );
            }
            Self::ExportAll { out, config } => {
                let config = Config::load(config.as_deref())?;
                let (store, source) = archive_source(&config, false).await?;
                let documents = archive_result(
                    &out,
                    export_all::write(&store, &config.storage_data_dir(), &out).await,
                )?;
                eprintln!(
                    "document export written to {} from {source} ({documents} documents)",
                    out.display()
                );
            }
            Self::Restore {
                input,
                confirm_empty_target,
                max_expanded_bytes,
                config,
            } => {
                if !confirm_empty_target {
                    return Err(ServerError::Storage(
                        "restore requires --confirm-empty-target. Configure an empty database and attachment directory, then rerun with the flag".into(),
                    ));
                }
                let config = Config::load(config.as_deref())?;
                let data_dir = config.storage_data_dir();
                let verified = archive_result(
                    &input,
                    backup::verify(&input, &data_dir, max_expanded_bytes),
                )?;
                let store = DbStore::connect(&config.db.url).await?;
                archive_result(
                    &input,
                    verified.restore(&store, &config.storage_data_dir()).await,
                )?;
                tracing::info!(path = %input.display(), "backup restored");
            }
        }
        Ok(())
    }
}

pub async fn seed_demo(store: &DbStore, reset: bool) -> Result<(), ServerError> {
    seed_demo_and_lock(store, reset).await?.release().await;
    Ok(())
}

pub async fn seed_demo_and_lock(
    store: &DbStore,
    reset: bool,
) -> Result<crate::store::sync::ServeLock, ServerError> {
    let lock = store.demo_lock().await?;
    if let Err(err) = backup::install_demo(store, reset).await {
        lock.release().await;
        return Err(ServerError::Storage(format!("seed demo: {err}")));
    }
    Ok(lock)
}

async fn archive_source(
    config: &Config,
    read_only: bool,
) -> Result<(DbStore, String), ServerError> {
    let store = DbStore::connect_existing(&config.db.url, read_only).await?;
    // Probe the current schema without reading rows or running migrations.
    let probe = "SELECT docs.restore_epoch, users.is_instance_admin, audit_logs.actor_agent_name
                 FROM docs, users, audit_logs WHERE FALSE";
    let (source, result) = match &store {
        DbStore::Sqlite(db) => (
            db.read_pool
                .connect_options()
                .get_filename()
                .display()
                .to_string(),
            sqlx::query(probe).execute(&db.read_pool).await.map(|_| ()),
        ),
        DbStore::Postgres(db) => (
            db.pool
                .connect_options()
                .get_database()
                .unwrap_or("default PostgreSQL database")
                .to_owned(),
            sqlx::query(probe).execute(&db.pool).await.map(|_| ()),
        ),
    };
    result.map_err(|e| {
        ServerError::Storage(format!(
            "{source}: cannot read the current Paraph schema: {e}"
        ))
    })?;
    Ok((store, source))
}

type ArchiveResult<T> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

fn archive_result<T>(path: &Path, result: ArchiveResult<T>) -> Result<T, ServerError> {
    result.map_err(|err| ServerError::Storage(format!("{}: {err}", path.display())))
}

struct TarWriter {
    archive: tar::Builder<zstd::Encoder<'static, File>>,
    temp: AtomicFile,
}

impl TarWriter {
    fn new(path: &Path) -> io::Result<Self> {
        require_unused_output(path)?;
        let (temp, file) = AtomicFile::new(path)?;
        let archive = tar::Builder::new(zstd::Encoder::new(file, 3)?);
        Ok(Self { archive, temp })
    }

    fn append(&mut self, name: &str, size: u64, data: impl Read) -> io::Result<()> {
        let mut header = tar::Header::new_gnu();
        header.set_entry_type(tar::EntryType::Regular);
        header.set_mode(0o600);
        header.set_size(size);
        header.set_mtime(0);
        header.set_uid(0);
        header.set_gid(0);
        self.archive.append_data(&mut header, name, data)
    }

    fn append_bytes(&mut self, name: &str, data: &[u8]) -> io::Result<()> {
        self.append(name, data.len() as u64, data)
    }

    fn finish(self) -> io::Result<()> {
        let file = self.archive.into_inner()?.finish()?;
        if self.temp.publish(file)? {
            Ok(())
        } else {
            Err(output_exists())
        }
    }
}

fn require_unused_output(path: &Path) -> io::Result<()> {
    match path.symlink_metadata() {
        Ok(_) => Err(output_exists()),
        Err(err) if err.kind() == io::ErrorKind::NotFound => Ok(()),
        Err(err) => Err(err),
    }
}

fn output_exists() -> io::Error {
    io::Error::new(io::ErrorKind::AlreadyExists, "choose an unused --out path")
}

struct StagingDir {
    path: PathBuf,
    created_parent: Option<PathBuf>,
}

impl StagingDir {
    fn new(parent: &Path) -> io::Result<Self> {
        fs::create_dir_all(parent_dir(parent))?;
        let created_parent = match fs::create_dir(parent) {
            Ok(()) => Some(parent.to_owned()),
            Err(err) if err.kind() == io::ErrorKind::AlreadyExists => None,
            Err(err) => return Err(err),
        };
        let path = parent.join(format!(".paraph-stage-{}", Uuid::now_v7()));
        let mut builder = std::fs::DirBuilder::new();
        #[cfg(unix)]
        {
            use std::os::unix::fs::DirBuilderExt;
            builder.mode(0o700);
        }
        if let Err(err) = builder.create(&path) {
            if let Some(parent) = &created_parent {
                let _ = fs::remove_dir(parent);
            }
            return Err(err);
        }
        Ok(Self {
            path,
            created_parent,
        })
    }

    fn path(&self, name: &str) -> PathBuf {
        self.path.join(name)
    }

    fn create(&self, name: &str) -> io::Result<File> {
        OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(self.path(name))
    }
}

impl Drop for StagingDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.path);
        if let Some(parent) = &self.created_parent {
            let _ = fs::remove_dir(parent);
        }
    }
}
