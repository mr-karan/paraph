use std::fmt;

#[derive(Debug)]
pub enum ServerError {
    ConfigRead {
        path: String,
        source: std::io::Error,
    },
    ConfigParse {
        path: String,
        source: toml::de::Error,
    },
    ConfigInvalid {
        field: &'static str,
        message: String,
    },
    Bind {
        addr: String,
        source: std::io::Error,
    },
    Serve(std::io::Error),
    Protocol(String),
    Storage(String),
    DbConnect {
        backend: &'static str,
        message: String,
    },
    DbMigrate {
        backend: &'static str,
        source: sqlx::migrate::MigrateError,
    },
    DbQuery {
        context: &'static str,
        source: sqlx::Error,
    },
    DocNotFound(String),
    DocTrashed(String),
    SlugConflict(String),
    Conflict {
        code: &'static str,
        message: String,
    },
    Unauthorized {
        code: &'static str,
        message: String,
    },
    Forbidden {
        code: &'static str,
        message: String,
    },
    NotFound {
        code: &'static str,
        message: String,
    },
    Gone {
        code: &'static str,
        message: String,
    },
    RateLimited {
        message: String,
    },
    AuthUpstream(String),
    InvalidInput {
        code: &'static str,
        message: String,
    },
    Core(paraph_core::CoreError),
}

impl fmt::Display for ServerError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::ConfigRead { path, source } => write!(
                f,
                "failed to read config file '{path}': {source}; verify --config points to a readable TOML file (see config.sample.toml)"
            ),
            Self::ConfigParse { path, source } => write!(
                f,
                "failed to parse TOML in '{path}': {source}; check syntax against config.sample.toml"
            ),
            Self::ConfigInvalid { field, message } => {
                write!(f, "invalid configuration for '{field}': {message}")
            }
            Self::Bind { addr, source } => write!(
                f,
                "failed to bind TCP listener on '{addr}': {source}; set PARAPH__SERVER__LISTEN to a free host:port"
            ),
            Self::Serve(source) => write!(f, "HTTP server terminated with I/O error: {source}"),
            Self::Storage(msg) => write!(f, "{msg}"),
            Self::Protocol(msg) => write!(f, "wire protocol error: {msg}"),
            Self::DbConnect { backend, message } => write!(
                f,
                "failed to connect to {backend} database: {message}; verify PARAPH__DB__URL and database reachability"
            ),
            Self::DbMigrate { backend, source } => write!(
                f,
                "failed to run embedded {backend} migrations: {source}; check database permissions and schema state"
            ),
            Self::DbQuery { context, source } => {
                write!(f, "database query failed during {context}: {source}")
            }
            Self::DocNotFound(id) => write!(f, "document '{id}' was not found"),
            Self::DocTrashed(id) => {
                write!(f, "document '{id}' is in trash; restore it before editing")
            }
            Self::SlugConflict(slug) => {
                write!(f, "document slug '{slug}' is already in use")
            }
            Self::Conflict { message, .. } => write!(f, "{message}"),
            Self::Unauthorized { message, .. }
            | Self::Forbidden { message, .. }
            | Self::NotFound { message, .. }
            | Self::Gone { message, .. }
            | Self::RateLimited { message }
            | Self::InvalidInput { message, .. } => write!(f, "{message}"),
            Self::AuthUpstream(msg) => write!(f, "OIDC provider error: {msg}"),
            Self::Core(err) => write!(f, "CRDT core error: {err}"),
        }
    }
}

impl std::error::Error for ServerError {
    fn source(&self) -> Option<&(dyn std::error::Error + 'static)> {
        match self {
            Self::ConfigRead { source, .. } => Some(source),
            Self::ConfigParse { source, .. } => Some(source),
            Self::Bind { source, .. } => Some(source),
            Self::Serve(source) => Some(source),
            Self::DbMigrate { source, .. } => Some(source),
            Self::DbQuery { source, .. } => Some(source),
            Self::Core(err) => Some(err),
            Self::ConfigInvalid { .. }
            | Self::Storage(_)
            | Self::Protocol(_)
            | Self::DbConnect { .. }
            | Self::DocNotFound(_)
            | Self::DocTrashed(_)
            | Self::SlugConflict(_)
            | Self::Conflict { .. }
            | Self::Unauthorized { .. }
            | Self::Forbidden { .. }
            | Self::NotFound { .. }
            | Self::Gone { .. }
            | Self::RateLimited { .. }
            | Self::AuthUpstream(_)
            | Self::InvalidInput { .. } => None,
        }
    }
}

impl From<paraph_core::CoreError> for ServerError {
    fn from(value: paraph_core::CoreError) -> Self {
        Self::Core(value)
    }
}
