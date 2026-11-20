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
            Self::ConfigInvalid { field, message } => write!(
                f,
                "invalid configuration for '{field}': {message}"
            ),
            Self::Bind { addr, source } => write!(
                f,
                "failed to bind TCP listener on '{addr}': {source}; set PARAPH__SERVER__LISTEN to a free host:port"
            ),
            Self::Serve(source) => write!(f, "HTTP server terminated with I/O error: {source}"),
            Self::Protocol(msg) => write!(f, "wire protocol error: {msg}"),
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
            Self::ConfigInvalid { .. } | Self::Protocol(_) => None,
        }
    }
}
