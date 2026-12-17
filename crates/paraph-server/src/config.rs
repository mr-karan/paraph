use std::net::IpAddr;
use std::path::{Path, PathBuf};

use sqlx::sqlite::SqliteConnectOptions;

use serde::{Deserialize, Serialize};

use crate::error::ServerError;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub demo: DemoConfig,
    pub app: AppConfig,
    pub server: ServerConfig,
    pub db: DbConfig,
    pub storage: StorageConfig,
    pub crdt: CrdtConfig,
    pub oidc: Option<OidcConfig>,
    pub auth: AuthConfig,
    pub metrics: MetricsConfig,
    pub smtp: SmtpConfig,
    pub webhooks: WebhookConfig,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct WebhookConfig {
    pub allow_private_ips: bool,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DemoConfig {
    pub max_signins: usize,
    pub max_signins_per_network: usize,
    pub max_sockets: usize,
    pub max_sockets_per_guest: usize,

    pub max_database_bytes: u64,
    pub enabled: bool,
    /// Reset interval in seconds.
    pub reset_interval: u32,
    pub max_doc_bytes: usize,
}

impl Default for DemoConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            reset_interval: 3600,
            max_signins: 6000,
            max_signins_per_network: 128,
            max_sockets: 1250,
            max_sockets_per_guest: 4,

            max_database_bytes: 256 * 1024 * 1024,
            max_doc_bytes: 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TlsMode {
    #[default]
    Starttls,
    Smtps,
    None,
}
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct SmtpConfig {
    pub enabled: bool,
    pub host: String,
    pub port: u16,
    pub username: String,
    pub password: String,
    pub from: String,
    pub tls_mode: TlsMode,
}
impl Default for SmtpConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            host: String::new(),
            port: 587,
            username: String::new(),
            password: String::new(),
            from: String::new(),
            tls_mode: TlsMode::Starttls,
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct MetricsConfig {
    pub enabled: bool,
    pub bearer_token: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AppConfig {
    pub public_url: String,
}

impl Default for AppConfig {
    fn default() -> Self {
        Self {
            public_url: "http://127.0.0.1:8080".to_owned(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct ServerConfig {
    pub listen: String,
    pub max_ws_message_bytes: usize,
    pub max_doc_bytes: usize,
    pub idle_unload_secs: u64,
    pub trusted_proxies: Vec<String>,
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:8080".to_owned(),
            max_ws_message_bytes: 1024 * 1024,
            max_doc_bytes: 16 * 1024 * 1024,
            idle_unload_secs: 300,
            trusted_proxies: Vec::new(),
        }
    }
}

impl ServerConfig {
    pub fn parse_trusted_proxies(&self) -> Result<Vec<IpCidr>, ServerError> {
        let mut parsed = Vec::with_capacity(self.trusted_proxies.len());
        for raw in &self.trusted_proxies {
            let trimmed = raw.trim();
            if trimmed.is_empty() {
                continue;
            }
            let cidr = IpCidr::parse(trimmed).map_err(|msg| ServerError::ConfigInvalid {
                field: "server.trusted_proxies",
                message: format!("invalid trusted proxy entry '{trimmed}': {msg}"),
            })?;
            parsed.push(cidr);
        }
        Ok(parsed)
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum IpCidr {
    V4 { network: u32, mask: u32 },
    V6 { network: u128, mask: u128 },
}

impl IpCidr {
    pub fn parse(raw: &str) -> Result<Self, String> {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            return Err("entry cannot be empty".to_owned());
        }
        let (addr_str, prefix_opt) = match trimmed.split_once('/') {
            Some((a, p)) => (a, Some(p)),
            None => (trimmed, None),
        };
        let ip: IpAddr = addr_str
            .parse()
            .map_err(|_| "expected IPv4/IPv6 address or CIDR".to_owned())?;

        match ip {
            IpAddr::V4(v4) => {
                let prefix = match prefix_opt {
                    Some(p) => p
                        .parse::<u8>()
                        .map_err(|_| "expected integer CIDR prefix 0..=32".to_owned())?,
                    None => 32,
                };
                if prefix > 32 {
                    return Err(format!("IPv4 CIDR prefix /{prefix} exceeds 32"));
                }
                let mask = if prefix == 0 {
                    0u32
                } else {
                    !0u32 << (32 - prefix)
                };
                Ok(Self::V4 {
                    network: u32::from(v4) & mask,
                    mask,
                })
            }
            IpAddr::V6(v6) => {
                let prefix = match prefix_opt {
                    Some(p) => p
                        .parse::<u8>()
                        .map_err(|_| "expected integer CIDR prefix 0..=128".to_owned())?,
                    None => 128,
                };
                if prefix > 128 {
                    return Err(format!("IPv6 CIDR prefix /{prefix} exceeds 128"));
                }
                let mask = if prefix == 0 {
                    0u128
                } else {
                    !0u128 << (128 - prefix)
                };
                Ok(Self::V6 {
                    network: u128::from(v6) & mask,
                    mask,
                })
            }
        }
    }

    pub fn contains(self, ip: IpAddr) -> bool {
        let normalized = normalize_ip(ip);
        match (self, normalized) {
            (Self::V4 { network, mask }, IpAddr::V4(v4)) => (u32::from(v4) & mask) == network,
            (Self::V6 { network, mask }, IpAddr::V6(v6)) => (u128::from(v6) & mask) == network,
            (Self::V6 { network, mask }, IpAddr::V4(v4)) => {
                let mapped = v4.to_ipv6_mapped();
                (u128::from(mapped) & mask) == network
            }
            (Self::V4 { .. }, IpAddr::V6(_)) => false,
        }
    }
}

pub fn normalize_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(v4) => IpAddr::V4(v4),
        IpAddr::V6(v6) => match v6.to_ipv4_mapped() {
            Some(v4) => IpAddr::V4(v4),
            None => IpAddr::V6(v6),
        },
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct DbConfig {
    pub url: String,
}

impl Default for DbConfig {
    fn default() -> Self {
        Self {
            url: "sqlite://paraph.db".to_owned(),
        }
    }
}

pub(crate) const MAX_ATTACHMENT_BYTES: usize = 100 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct StorageConfig {
    pub data_dir: PathBuf,
    pub max_attachment_bytes: usize,
}

impl Default for StorageConfig {
    fn default() -> Self {
        Self {
            data_dir: PathBuf::new(),
            max_attachment_bytes: 20 * 1024 * 1024,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct CrdtConfig {
    pub shallow_threshold_bytes: usize,
    pub wal_flush_ms: u64,
    pub wal_flush_bytes: usize,
    pub compact_op_threshold: usize,
    pub compact_interval_secs: u64,
}

impl Default for CrdtConfig {
    fn default() -> Self {
        Self {
            shallow_threshold_bytes: 10 * 1024 * 1024,
            wal_flush_ms: 250,
            wal_flush_bytes: 65_536,
            compact_op_threshold: 200,
            compact_interval_secs: 300,
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct OidcConfig {
    pub issuer_url: String,
    pub client_id: String,
    pub client_secret: Option<String>,
    pub display_name: Option<String>,
    pub groups_claim: String,
    pub admin_groups: Vec<String>,
    pub sync_groups_to_teams: bool,
    pub allowed_groups: Vec<String>,
    pub scopes: Vec<String>,
}

impl Default for OidcConfig {
    fn default() -> Self {
        Self {
            issuer_url: String::new(),
            client_id: String::new(),
            client_secret: None,
            display_name: None,
            groups_claim: "groups".into(),
            admin_groups: vec![],
            sync_groups_to_teams: false,
            allowed_groups: vec![],
            scopes: vec![],
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct AuthConfig {
    pub disable_local: bool,
    pub local_admin_email: Option<String>,
    pub local_admin_password: Option<String>,
    pub session_ttl_days: u64,
    pub dev_open_access: bool,
}

impl Default for AuthConfig {
    fn default() -> Self {
        Self {
            disable_local: false,
            local_admin_email: None,
            local_admin_password: None,
            session_ttl_days: 14,
            dev_open_access: false,
        }
    }
}

impl AuthConfig {
    pub fn local_admin_enabled(&self) -> bool {
        !self.disable_local
            && self
                .local_admin_email
                .as_deref()
                .is_some_and(|e| !e.trim().is_empty())
            && self
                .local_admin_password
                .as_deref()
                .is_some_and(|p| !p.is_empty())
    }
}

impl Config {
    pub fn load(config_path: Option<&Path>) -> Result<Self, ServerError> {
        let mut cfg = if let Some(path) = config_path {
            let display = path.display().to_string();
            let raw = std::fs::read_to_string(path).map_err(|source| ServerError::ConfigRead {
                path: display.clone(),
                source,
            })?;
            toml::from_str::<Self>(&raw).map_err(|source| ServerError::ConfigParse {
                path: display,
                source,
            })?
        } else {
            Self::default()
        };

        cfg.apply_env_overrides(std::env::vars())?;
        cfg.validate()?;
        let postgres = !cfg.db.url.starts_with("sqlite:");
        let unset = cfg.storage.data_dir.as_os_str().is_empty();
        let data_dir = cfg.resolve_storage_data_dir(config_path);
        cfg.storage.data_dir =
            std::path::absolute(&data_dir).map_err(|source| ServerError::ConfigRead {
                path: data_dir.display().to_string(),
                source,
            })?;
        if postgres && unset {
            tracing::warn!(
                path = %cfg.storage.data_dir.display(),
                "storage.data_dir is unset for PostgreSQL. Set it to a durable directory for attachments"
            );
        }
        Ok(cfg)
    }

    pub(crate) fn storage_data_dir(&self) -> PathBuf {
        self.resolve_storage_data_dir(None)
    }

    fn resolve_storage_data_dir(&self, config_path: Option<&Path>) -> PathBuf {
        let configured = &self.storage.data_dir;
        if configured.is_absolute() {
            return configured.clone();
        }
        let relative = if configured.as_os_str().is_empty() {
            Path::new("paraph-data")
        } else {
            configured
        };

        if self.db.url.starts_with("sqlite:") {
            if let Ok(options) = self.db.url.parse::<SqliteConnectOptions>() {
                return crate::files::parent_dir(options.get_filename()).join(relative);
            }
        }
        config_path
            .map(crate::files::parent_dir)
            .unwrap_or_else(|| Path::new("."))
            .join(relative)
    }

    pub fn apply_env_overrides<I>(&mut self, vars: I) -> Result<(), ServerError>
    where
        I: IntoIterator<Item = (String, String)>,
    {
        for (raw_key, val) in vars {
            let Some(rest) = raw_key.strip_prefix("PARAPH__") else {
                continue;
            };
            let normalized = rest.to_ascii_lowercase();
            match normalized.as_str() {
                "demo__max_signins" => {
                    self.demo.max_signins = parse_demo_limit("demo.max_signins", &val)?
                }
                "demo__max_signins_per_network" => {
                    self.demo.max_signins_per_network =
                        parse_demo_limit("demo.max_signins_per_network", &val)?
                }
                "demo__max_sockets" => {
                    self.demo.max_sockets = parse_demo_limit("demo.max_sockets", &val)?
                }
                "demo__max_sockets_per_guest" => {
                    self.demo.max_sockets_per_guest =
                        parse_demo_limit("demo.max_sockets_per_guest", &val)?
                }
                "demo__enabled" => {
                    self.demo.enabled = parse_bool_env("PARAPH__DEMO__ENABLED", &val)?
                }
                "demo__max_database_bytes" => {
                    self.demo.max_database_bytes =
                        val.parse().map_err(|_| ServerError::ConfigInvalid {
                            field: "demo.max_database_bytes",
                            message: "expected integer byte count".into(),
                        })?;
                }
                "demo__max_doc_bytes" => {
                    self.demo.max_doc_bytes =
                        val.parse().map_err(|_| ServerError::ConfigInvalid {
                            field: "demo.max_doc_bytes",
                            message: "expected integer byte count".into(),
                        })?;
                }
                "demo__reset_interval" => {
                    self.demo.reset_interval =
                        val.parse().map_err(|_| ServerError::ConfigInvalid {
                            field: "demo.reset_interval",
                            message: "expected a positive number of seconds".into(),
                        })?
                }
                "app__public_url" => {
                    self.app.public_url = val;
                }
                "server__listen" => {
                    self.server.listen = val;
                }
                "server__max_ws_message_bytes" => {
                    self.server.max_ws_message_bytes =
                        val.parse::<usize>()
                            .map_err(|_| ServerError::ConfigInvalid {
                                field: "PARAPH__SERVER__MAX_WS_MESSAGE_BYTES",
                                message: format!(
                                    "expected positive integer byte count, got '{val}'"
                                ),
                            })?;
                }
                "server__max_doc_bytes" => {
                    self.server.max_doc_bytes =
                        val.parse::<usize>()
                            .map_err(|_| ServerError::ConfigInvalid {
                                field: "PARAPH__SERVER__MAX_DOC_BYTES",
                                message: format!(
                                    "expected positive integer byte count, got '{val}'"
                                ),
                            })?;
                }
                "server__idle_unload_secs" => {
                    self.server.idle_unload_secs =
                        val.parse::<u64>().map_err(|_| ServerError::ConfigInvalid {
                            field: "PARAPH__SERVER__IDLE_UNLOAD_SECS",
                            message: format!("expected positive integer seconds, got '{val}'"),
                        })?;
                }
                "server__trusted_proxies" => {
                    self.server.trusted_proxies = parse_csv_list(&val);
                }
                "webhooks__allow_private_ips" => {
                    self.webhooks.allow_private_ips =
                        parse_bool_env("PARAPH__WEBHOOKS__ALLOW_PRIVATE_IPS", &val)?
                }
                "smtp__enabled" => {
                    self.smtp.enabled = parse_bool_env("PARAPH__SMTP__ENABLED", &val)?
                }
                "smtp__host" => self.smtp.host = val,
                "smtp__username" => self.smtp.username = val,
                "smtp__password" => self.smtp.password = val,
                "smtp__from" => self.smtp.from = val,
                "smtp__port" => {
                    self.smtp.port = val.parse().map_err(|_| ServerError::ConfigInvalid {
                        field: "smtp.port",
                        message: "expected TCP port".into(),
                    })?
                }
                "smtp__tls_mode" => {
                    self.smtp.tls_mode = serde_json::from_value(serde_json::Value::String(val))
                        .map_err(|_| ServerError::ConfigInvalid {
                            field: "smtp.tls_mode",
                            message: "expected starttls, smtps or none".into(),
                        })?
                }
                "metrics__enabled" => {
                    self.metrics.enabled = parse_bool_env("PARAPH__METRICS__ENABLED", &val)?;
                }
                "metrics__bearer_token" => self.metrics.bearer_token = Some(val),
                "db__url" => {
                    self.db.url = val;
                }
                "storage__data_dir" => {
                    self.storage.data_dir = PathBuf::from(val);
                }
                "storage__max_attachment_bytes" => {
                    self.storage.max_attachment_bytes =
                        val.parse().map_err(|_| ServerError::ConfigInvalid {
                            field: "PARAPH__STORAGE__MAX_ATTACHMENT_BYTES",
                            message: "expected an integer byte count".into(),
                        })?;
                }
                "crdt__shallow_threshold_bytes" => {
                    self.crdt.shallow_threshold_bytes =
                        val.parse::<usize>()
                            .map_err(|_| ServerError::ConfigInvalid {
                                field: "PARAPH__CRDT__SHALLOW_THRESHOLD_BYTES",
                                message: format!(
                                    "expected positive integer byte count, got '{val}'"
                                ),
                            })?;
                }
                "crdt__wal_flush_ms" => {
                    self.crdt.wal_flush_ms =
                        val.parse::<u64>().map_err(|_| ServerError::ConfigInvalid {
                            field: "PARAPH__CRDT__WAL_FLUSH_MS",
                            message: format!("expected integer milliseconds, got '{val}'"),
                        })?;
                }
                "crdt__wal_flush_bytes" => {
                    self.crdt.wal_flush_bytes =
                        val.parse::<usize>()
                            .map_err(|_| ServerError::ConfigInvalid {
                                field: "PARAPH__CRDT__WAL_FLUSH_BYTES",
                                message: format!("expected integer byte count, got '{val}'"),
                            })?;
                }
                "crdt__compact_op_threshold" => {
                    self.crdt.compact_op_threshold =
                        val.parse::<usize>()
                            .map_err(|_| ServerError::ConfigInvalid {
                                field: "PARAPH__CRDT__COMPACT_OP_THRESHOLD",
                                message: format!("expected positive integer op count, got '{val}'"),
                            })?;
                }
                "crdt__compact_interval_secs" => {
                    self.crdt.compact_interval_secs =
                        val.parse::<u64>().map_err(|_| ServerError::ConfigInvalid {
                            field: "PARAPH__CRDT__COMPACT_INTERVAL_SECS",
                            message: format!("expected integer seconds, got '{val}'"),
                        })?;
                }
                "oidc__issuer_url" => {
                    self.oidc.get_or_insert_with(OidcConfig::default).issuer_url = val;
                }
                "oidc__client_id" => {
                    self.oidc.get_or_insert_with(OidcConfig::default).client_id = val;
                }
                "oidc__client_secret" => {
                    let trimmed = val.trim();
                    self.oidc
                        .get_or_insert_with(OidcConfig::default)
                        .client_secret = if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_owned())
                    };
                }
                "oidc__display_name" => {
                    self.oidc
                        .get_or_insert_with(OidcConfig::default)
                        .display_name = Some(val)
                }
                "oidc__groups_claim" => {
                    self.oidc
                        .get_or_insert_with(OidcConfig::default)
                        .groups_claim = val
                }
                "oidc__admin_groups" => {
                    self.oidc
                        .get_or_insert_with(OidcConfig::default)
                        .admin_groups = parse_csv_list(&val)
                }
                "oidc__sync_groups_to_teams" => {
                    self.oidc
                        .get_or_insert_with(OidcConfig::default)
                        .sync_groups_to_teams =
                        parse_bool_env("PARAPH__OIDC__SYNC_GROUPS_TO_TEAMS", &val)?
                }
                "oidc__allowed_groups" => {
                    self.oidc
                        .get_or_insert_with(OidcConfig::default)
                        .allowed_groups = parse_csv_list(&val);
                }
                "oidc__scopes" => {
                    self.oidc.get_or_insert_with(OidcConfig::default).scopes = parse_csv_list(&val);
                }
                "auth__disable_local" => {
                    self.auth.disable_local = parse_bool_env("PARAPH__AUTH__DISABLE_LOCAL", &val)?;
                }
                "auth__local_admin_email" => {
                    let trimmed = val.trim();
                    self.auth.local_admin_email = if trimmed.is_empty() {
                        None
                    } else {
                        Some(trimmed.to_owned())
                    };
                }
                "auth__local_admin_password" => {
                    self.auth.local_admin_password = if val.is_empty() { None } else { Some(val) };
                }
                "auth__session_ttl_days" => {
                    self.auth.session_ttl_days =
                        val.parse::<u64>().map_err(|_| ServerError::ConfigInvalid {
                            field: "PARAPH__AUTH__SESSION_TTL_DAYS",
                            message: format!("expected positive integer days, got '{val}'"),
                        })?;
                }
                "auth__dev_open_access" => {
                    self.auth.dev_open_access =
                        parse_bool_env("PARAPH__AUTH__DEV_OPEN_ACCESS", &val)?;
                }
                _ => {
                    return Err(ServerError::ConfigInvalid {
                        field: "PARAPH__*",
                        message: format!(
                            "unknown environment override '{raw_key}'; check config.sample.toml for supported PARAPH__* keys"
                        ),
                    });
                }
            }
        }
        Ok(())
    }

    pub fn validate(&self) -> Result<(), ServerError> {
        if [
            self.demo.max_signins,
            self.demo.max_signins_per_network,
            self.demo.max_sockets,
            self.demo.max_sockets_per_guest,
        ]
        .contains(&0)
        {
            return Err(ServerError::ConfigInvalid {
                field: "demo",
                message: "sign-in and socket limits must be positive".into(),
            });
        }
        if self.demo.enabled && self.demo.max_doc_bytes < 16384 {
            return Err(ServerError::ConfigInvalid {
                field: "demo.max_doc_bytes",
                message: "must be at least 16384 bytes".into(),
            });
        }
        if self.demo.reset_interval == 0 || (self.demo.enabled && self.auth.dev_open_access) {
            return Err(ServerError::ConfigInvalid {
                field: "demo",
                message:
                    "use a positive reset_interval and disable dev_open_access for a public demo"
                        .into(),
            });
        }
        if self.smtp.enabled
            && (self.smtp.host.trim().is_empty()
                || self.smtp.port == 0
                || self.smtp.from.is_empty())
        {
            return Err(ServerError::ConfigInvalid {
                field: "smtp",
                message: "enabled SMTP requires host, nonzero port, and from address".into(),
            });
        }
        let public_url = self.app.public_url.trim();
        if public_url.is_empty()
            || !(public_url.starts_with("http://") || public_url.starts_with("https://"))
        {
            return Err(ServerError::ConfigInvalid {
                field: "app.public_url",
                message:
                    "public_url must start with 'http://' or 'https://'; set e.g. 'http://127.0.0.1:8080'"
                        .to_owned(),
            });
        }
        if self.server.listen.trim().is_empty() {
            return Err(ServerError::ConfigInvalid {
                field: "server.listen",
                message: "listen address cannot be empty; set e.g. '127.0.0.1:8080'".to_owned(),
            });
        }
        if self.auth.dev_open_access && !is_loopback_listen_addr(&self.server.listen) {
            return Err(ServerError::ConfigInvalid {
                field: "auth.dev_open_access",
                message: format!(
                    "dev_open_access = true is refused for non-loopback listen address '{}'; bind server.listen to 127.0.0.1, [::1], or localhost, or disable PARAPH__AUTH__DEV_OPEN_ACCESS",
                    self.server.listen
                ),
            });
        }
        if self.server.max_ws_message_bytes < 4096 {
            return Err(ServerError::ConfigInvalid {
                field: "server.max_ws_message_bytes",
                message: "must be at least 4096 bytes".to_owned(),
            });
        }
        if self.server.max_doc_bytes < 16384 {
            return Err(ServerError::ConfigInvalid {
                field: "server.max_doc_bytes",
                message: "must be at least 16384 bytes".to_owned(),
            });
        }
        if self.server.idle_unload_secs == 0 {
            return Err(ServerError::ConfigInvalid {
                field: "server.idle_unload_secs",
                message: "must be at least 1 second".to_owned(),
            });
        }
        self.server.parse_trusted_proxies()?;
        let db_url = self.db.url.trim();
        if db_url.is_empty()
            || !(db_url.starts_with("sqlite:")
                || db_url.starts_with("postgres://")
                || db_url.starts_with("postgresql://"))
        {
            return Err(ServerError::ConfigInvalid {
                field: "db.url",
                message: "must start with 'sqlite:', 'postgres://', or 'postgresql://'; set PARAPH__DB__URL".to_owned(),
            });
        }
        if !(1..=MAX_ATTACHMENT_BYTES).contains(&self.storage.max_attachment_bytes) {
            return Err(ServerError::ConfigInvalid {
                field: "storage.max_attachment_bytes",
                message: format!("must be between 1 and {MAX_ATTACHMENT_BYTES} bytes"),
            });
        }
        if self.crdt.shallow_threshold_bytes == 0 {
            return Err(ServerError::ConfigInvalid {
                field: "crdt.shallow_threshold_bytes",
                message: "must be greater than 0 bytes".to_owned(),
            });
        }
        if self.crdt.wal_flush_ms < 10 {
            return Err(ServerError::ConfigInvalid {
                field: "crdt.wal_flush_ms",
                message: "must be at least 10 ms".to_owned(),
            });
        }
        if self.crdt.wal_flush_bytes < 1024 {
            return Err(ServerError::ConfigInvalid {
                field: "crdt.wal_flush_bytes",
                message: "must be at least 1024 bytes".to_owned(),
            });
        }
        if self.crdt.compact_op_threshold < 1 {
            return Err(ServerError::ConfigInvalid {
                field: "crdt.compact_op_threshold",
                message: "must be at least 1 op".to_owned(),
            });
        }
        if self.crdt.compact_interval_secs < 5 {
            return Err(ServerError::ConfigInvalid {
                field: "crdt.compact_interval_secs",
                message: "must be at least 5 seconds".to_owned(),
            });
        }
        if self.auth.session_ttl_days == 0 || self.auth.session_ttl_days > 365 {
            return Err(ServerError::ConfigInvalid {
                field: "auth.session_ttl_days",
                message: "must be between 1 and 365 days".to_owned(),
            });
        }
        if !self.auth.disable_local {
            let has_email = self
                .auth
                .local_admin_email
                .as_deref()
                .is_some_and(|e| !e.trim().is_empty());
            let has_pass = self
                .auth
                .local_admin_password
                .as_deref()
                .is_some_and(|p| !p.is_empty());
            if has_email != has_pass {
                return Err(ServerError::ConfigInvalid {
                    field: "auth.local_admin",
                    message: "both PARAPH__AUTH__LOCAL_ADMIN_EMAIL and PARAPH__AUTH__LOCAL_ADMIN_PASSWORD must be set together".to_owned(),
                });
            }
            if let Some(email) = self.auth.local_admin_email.as_deref() {
                let trimmed = email.trim();
                if !trimmed.contains('@') || trimmed.starts_with('@') || trimmed.ends_with('@') {
                    return Err(ServerError::ConfigInvalid {
                        field: "auth.local_admin_email",
                        message: format!("invalid email address '{trimmed}'"),
                    });
                }
            }
        }
        if let Some(oidc) = &self.oidc {
            let issuer = oidc.issuer_url.trim();
            if issuer.is_empty()
                || !(issuer.starts_with("https://") || issuer.starts_with("http://"))
            {
                return Err(ServerError::ConfigInvalid {
                    field: "oidc.issuer_url",
                    message: "oidc.issuer_url must start with 'https://' or 'http://'; set PARAPH__OIDC__ISSUER_URL".to_owned(),
                });
            }
            if oidc.client_id.trim().is_empty() {
                return Err(ServerError::ConfigInvalid {
                    field: "oidc.client_id",
                    message: "oidc.client_id cannot be empty; set PARAPH__OIDC__CLIENT_ID"
                        .to_owned(),
                });
            }
        }
        Ok(())
    }

    /// Startup guard invoked by `paraph serve`: refuses to start with no authentication method
    /// configured unless loopback-only `dev_open_access = true` is explicitly enabled.
    pub fn validate_for_serve(&self) -> Result<(), ServerError> {
        self.validate()?;
        if !self.demo.enabled
            && !self.auth.dev_open_access
            && self.oidc.is_none()
            && !self.auth.local_admin_enabled()
        {
            return Err(ServerError::ConfigInvalid {
                field: "auth",
                message: "no authentication method is configured; configure OIDC via PARAPH__OIDC__* (issuer_url, client_id), configure break-glass local admin via PARAPH__AUTH__LOCAL_ADMIN_EMAIL and PARAPH__AUTH__LOCAL_ADMIN_PASSWORD, or for loopback-only local development set PARAPH__AUTH__DEV_OPEN_ACCESS=true".to_owned(),
            });
        }
        Ok(())
    }
}

pub fn is_loopback_listen_addr(listen: &str) -> bool {
    let trimmed = listen.trim();
    if trimmed.is_empty() {
        return false;
    }
    let host = if let Some(rest) = trimmed.strip_prefix('[') {
        let Some((ipv6_host, tail)) = rest.split_once(']') else {
            return false;
        };
        if !tail.is_empty() && !tail.starts_with(':') {
            return false;
        }
        ipv6_host
    } else if let Some((h, _port)) = trimmed.rsplit_once(':') {
        // Reject unbracketed IPv6 like "::1:8080" or "::".
        if h.contains(':') {
            return false;
        }
        h
    } else {
        trimmed
    };

    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    match host.parse::<IpAddr>() {
        Ok(ip) => ip.is_loopback(),
        Err(_) => false,
    }
}

fn parse_csv_list(raw: &str) -> Vec<String> {
    raw.split(',')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToOwned::to_owned)
        .collect()
}

fn parse_demo_limit(field: &'static str, raw: &str) -> Result<usize, ServerError> {
    raw.parse().map_err(|_| ServerError::ConfigInvalid {
        field,
        message: "expected an integer".into(),
    })
}

fn parse_bool_env(field: &'static str, raw: &str) -> Result<bool, ServerError> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "true" | "1" | "yes" => Ok(true),
        "false" | "0" | "no" => Ok(false),
        _ => Err(ServerError::ConfigInvalid {
            field,
            message: format!("expected boolean ('true' or 'false'), got '{raw}'"),
        }),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_storage_defaults_and_overrides() {
        let mut cfg = Config::default();
        assert_eq!(cfg.storage.max_attachment_bytes, 20 * 1024 * 1024);
        cfg.db.url = "sqlite:///var/lib/paraph/notes.db?mode=rwc".into();
        assert_eq!(
            cfg.storage_data_dir(),
            Path::new("/var/lib/paraph/paraph-data")
        );
        cfg.db.url = "postgres://localhost/paraph".into();
        assert_eq!(cfg.storage_data_dir(), Path::new("./paraph-data"));

        cfg.apply_env_overrides([
            ("PARAPH__STORAGE__DATA_DIR".into(), "/srv/paraph".into()),
            (
                "PARAPH__STORAGE__MAX_ATTACHMENT_BYTES".into(),
                "1024".into(),
            ),
        ])
        .unwrap();
        assert_eq!(cfg.storage_data_dir(), Path::new("/srv/paraph"));
        assert_eq!(cfg.storage.max_attachment_bytes, 1024);
        cfg.validate().unwrap();

        for limit in [0, MAX_ATTACHMENT_BYTES + 1] {
            cfg.storage.max_attachment_bytes = limit;
            assert!(matches!(
                cfg.validate(),
                Err(ServerError::ConfigInvalid {
                    field: "storage.max_attachment_bytes",
                    ..
                })
            ));
        }
    }

    #[test]
    fn resolves_relative_storage_paths_against_the_backend_base() {
        let mut cfg = Config::default();
        cfg.db.url = "sqlite:///var/lib/paraph/docs.db?mode=rwc".into();
        cfg.storage.data_dir = "images".into();
        let config_path = Some(Path::new("/etc/paraph/config.toml"));
        assert_eq!(
            cfg.resolve_storage_data_dir(config_path),
            Path::new("/var/lib/paraph/images")
        );

        cfg.db.url = "postgres://db/paraph".into();
        assert_eq!(
            cfg.resolve_storage_data_dir(config_path),
            Path::new("/etc/paraph/images")
        );
        assert_eq!(cfg.resolve_storage_data_dir(None), Path::new("./images"));
    }

    #[test]
    fn demo_capacity_overrides() {
        let mut cfg = Config::default();
        cfg.apply_env_overrides([
            ("PARAPH__DEMO__MAX_SIGNINS".into(), "512".into()),
            ("PARAPH__DEMO__MAX_SIGNINS_PER_NETWORK".into(), "16".into()),
            ("PARAPH__DEMO__MAX_SOCKETS".into(), "128".into()),
            ("PARAPH__DEMO__MAX_SOCKETS_PER_GUEST".into(), "2".into()),
        ])
        .unwrap();
        cfg.validate().unwrap();
        assert_eq!(cfg.demo.max_signins, 512);
        assert_eq!(cfg.demo.max_signins_per_network, 16);
        assert_eq!(cfg.demo.max_sockets, 128);
        assert_eq!(cfg.demo.max_sockets_per_guest, 2);
        cfg.demo.max_sockets = 0;
        assert!(cfg.validate().is_err());
    }

    #[test]
    fn loads_toml_and_applies_env_overrides() {
        let toml_raw = r#"
[app]
public_url = "https://docs.example.com"

[server]
listen = "0.0.0.0:9000"
max_ws_message_bytes = 524288
max_doc_bytes = 8388608
idle_unload_secs = 120

[db]
url = "postgres://paraph:secret@127.0.0.1:5432/paraph"

[crdt]
shallow_threshold_bytes = 4194304
wal_flush_ms = 150
wal_flush_bytes = 32768
compact_op_threshold = 100
compact_interval_secs = 60

[oidc]
issuer_url = "https://auth.example.com/o/paraph"
client_id = "paraph-web"
client_secret = "initial-secret"
allowed_groups = ["engineering"]
scopes = ["openid", "email", "profile", "groups"]

[auth]
disable_local = false
local_admin_email = "admin@example.com"
local_admin_password = "super-secret-password"
session_ttl_days = 7
dev_open_access = false
"#;
        let mut cfg: Config = toml::from_str(toml_raw).expect("parse sample toml");
        assert_eq!(cfg.app.public_url, "https://docs.example.com");
        assert_eq!(cfg.server.listen, "0.0.0.0:9000");
        assert_eq!(cfg.server.max_ws_message_bytes, 524_288);
        assert_eq!(cfg.server.max_doc_bytes, 8_388_608);
        assert_eq!(cfg.server.idle_unload_secs, 120);
        assert_eq!(cfg.db.url, "postgres://paraph:secret@127.0.0.1:5432/paraph");
        assert_eq!(cfg.crdt.shallow_threshold_bytes, 4_194_304);
        assert_eq!(cfg.crdt.wal_flush_ms, 150);
        assert_eq!(cfg.crdt.wal_flush_bytes, 32_768);
        assert_eq!(cfg.crdt.compact_op_threshold, 100);
        assert_eq!(cfg.crdt.compact_interval_secs, 60);
        assert_eq!(
            cfg.oidc.as_ref().unwrap().issuer_url,
            "https://auth.example.com/o/paraph"
        );
        assert_eq!(
            cfg.oidc.as_ref().unwrap().allowed_groups,
            vec!["engineering"]
        );
        assert_eq!(cfg.auth.session_ttl_days, 7);

        cfg.apply_env_overrides([
            (
                "PARAPH__APP__PUBLIC_URL".to_owned(),
                "https://paraph.internal".to_owned(),
            ),
            (
                "PARAPH__SERVER__LISTEN".to_owned(),
                "127.0.0.1:7070".to_owned(),
            ),
            (
                "PARAPH__SERVER__MAX_WS_MESSAGE_BYTES".to_owned(),
                "65536".to_owned(),
            ),
            (
                "PARAPH__SERVER__MAX_DOC_BYTES".to_owned(),
                "32768".to_owned(),
            ),
            (
                "PARAPH__SERVER__IDLE_UNLOAD_SECS".to_owned(),
                "45".to_owned(),
            ),
            (
                "PARAPH__DB__URL".to_owned(),
                "sqlite:///var/lib/paraph/paraph.db".to_owned(),
            ),
            (
                "PARAPH__CRDT__SHALLOW_THRESHOLD_BYTES".to_owned(),
                "1048576".to_owned(),
            ),
            ("PARAPH__CRDT__WAL_FLUSH_MS".to_owned(), "50".to_owned()),
            (
                "PARAPH__CRDT__WAL_FLUSH_BYTES".to_owned(),
                "4096".to_owned(),
            ),
            (
                "PARAPH__CRDT__COMPACT_OP_THRESHOLD".to_owned(),
                "25".to_owned(),
            ),
            (
                "PARAPH__CRDT__COMPACT_INTERVAL_SECS".to_owned(),
                "30".to_owned(),
            ),
            ("PARAPH__OIDC__DISPLAY_NAME".into(), "Company".into()),
            (
                "PARAPH__OIDC__GROUPS_CLAIM".into(),
                "realm_access.roles".into(),
            ),
            ("PARAPH__OIDC__ADMIN_GROUPS".into(), "staff, admins".into()),
            ("PARAPH__OIDC__SYNC_GROUPS_TO_TEAMS".into(), "true".into()),
            (
                "PARAPH__OIDC__ALLOWED_GROUPS".to_owned(),
                "paraph-users, admins".to_owned(),
            ),
            (
                "PARAPH__OIDC__SCOPES".to_owned(),
                "openid,email,profile".to_owned(),
            ),
            ("PARAPH__METRICS__ENABLED".into(), "true".into()),
            ("PARAPH__METRICS__BEARER_TOKEN".into(), "test".into()),
            ("PARAPH__AUTH__DISABLE_LOCAL".to_owned(), "true".to_owned()),
            ("PARAPH__AUTH__SESSION_TTL_DAYS".to_owned(), "21".to_owned()),
            ("UNRELATED_ENV".to_owned(), "ignored".to_owned()),
        ])
        .expect("apply valid env overrides");
        cfg.validate_for_serve().expect("valid config");

        assert_eq!(cfg.app.public_url, "https://paraph.internal");
        assert_eq!(cfg.server.listen, "127.0.0.1:7070");
        assert_eq!(cfg.server.max_ws_message_bytes, 65_536);
        assert_eq!(cfg.server.max_doc_bytes, 32_768);
        assert_eq!(cfg.server.idle_unload_secs, 45);
        assert_eq!(cfg.db.url, "sqlite:///var/lib/paraph/paraph.db");
        assert_eq!(cfg.crdt.shallow_threshold_bytes, 1_048_576);
        assert_eq!(cfg.crdt.wal_flush_ms, 50);
        assert_eq!(cfg.crdt.wal_flush_bytes, 4096);
        assert_eq!(cfg.crdt.compact_op_threshold, 25);
        assert_eq!(cfg.crdt.compact_interval_secs, 30);
        assert_eq!(
            cfg.oidc.as_ref().unwrap().allowed_groups,
            vec!["paraph-users", "admins"]
        );
        let oidc = cfg.oidc.as_ref().unwrap();
        assert_eq!(oidc.display_name.as_deref(), Some("Company"));
        assert_eq!(oidc.groups_claim, "realm_access.roles");
        assert_eq!(oidc.admin_groups, ["staff", "admins"]);
        assert!(cfg.metrics.enabled);
        assert_eq!(cfg.metrics.bearer_token.as_deref(), Some("test"));
        assert!(oidc.sync_groups_to_teams);
        assert!(cfg.auth.disable_local);
        assert_eq!(cfg.auth.session_ttl_days, 21);
    }

    #[test]
    fn rejects_unknown_paraph_env_var() {
        let mut cfg = Config::default();
        let err = cfg
            .apply_env_overrides([("PARAPH__SERVER__TYPO_KEY".to_owned(), "123".to_owned())])
            .expect_err("unknown PARAPH__* env key must fail loudly");
        assert!(matches!(
            err,
            ServerError::ConfigInvalid {
                field: "PARAPH__*",
                ..
            }
        ));
    }

    #[test]
    fn enforces_dev_open_access_loopback_and_startup_auth_guards() {
        // Default unconfigured serve must fail loudly with remediation.
        let unconfigured = Config::default();
        let err = unconfigured
            .validate_for_serve()
            .expect_err("serve without auth or dev_open_access must fail");
        let msg = err.to_string();
        assert!(msg.contains("PARAPH__OIDC__*"), "got: {msg}");
        assert!(msg.contains("PARAPH__AUTH__LOCAL_ADMIN_"), "got: {msg}");
        assert!(
            msg.contains("PARAPH__AUTH__DEV_OPEN_ACCESS=true"),
            "got: {msg}"
        );

        // Non-loopback dev_open_access must be refused.
        for bad_listen in [
            "0.0.0.0:8080",
            "[::]:8080",
            "192.168.1.10:8080",
            "0.0.0.0:0",
        ] {
            let mut cfg = Config::default();
            cfg.server.listen = bad_listen.to_owned();
            cfg.auth.dev_open_access = true;
            assert!(
                cfg.validate().is_err(),
                "non-loopback '{bad_listen}' must refuse dev_open_access"
            );
        }

        // Loopback dev_open_access succeeds.
        for good_listen in [
            "127.0.0.1:8080",
            "127.0.0.1:0",
            "[::1]:8080",
            "localhost:8080",
        ] {
            let mut cfg = Config::default();
            cfg.server.listen = good_listen.to_owned();
            cfg.auth.dev_open_access = true;
            cfg.validate_for_serve()
                .unwrap_or_else(|e| panic!("loopback '{good_listen}' should pass: {e}"));
        }
    }

    #[test]
    fn parses_and_matches_trusted_proxy_cidrs() {
        let v4_single = IpCidr::parse("127.0.0.1").expect("parse v4 single");
        assert!(v4_single.contains("127.0.0.1".parse().unwrap()));
        assert!(v4_single.contains("::ffff:127.0.0.1".parse().unwrap()));
        assert!(!v4_single.contains("127.0.0.2".parse().unwrap()));

        let v4_net = IpCidr::parse("10.0.0.0/8").expect("parse v4 /8");
        assert!(v4_net.contains("10.255.0.1".parse().unwrap()));
        assert!(!v4_net.contains("11.0.0.1".parse().unwrap()));

        let v4_slash24 = IpCidr::parse("192.168.10.42/24").expect("parse v4 /24");
        assert!(v4_slash24.contains("192.168.10.1".parse().unwrap()));
        assert!(v4_slash24.contains("192.168.10.254".parse().unwrap()));
        assert!(!v4_slash24.contains("192.168.11.1".parse().unwrap()));

        let v4_any = IpCidr::parse("0.0.0.0/0").expect("parse v4 /0");
        assert!(v4_any.contains("203.0.113.5".parse().unwrap()));

        let v6_single = IpCidr::parse("::1").expect("parse v6 single");
        assert!(v6_single.contains("::1".parse().unwrap()));
        assert!(!v6_single.contains("::2".parse().unwrap()));

        let v6_net = IpCidr::parse("fc00::/7").expect("parse v6 /7");
        assert!(v6_net.contains("fd12:3456::1".parse().unwrap()));
        assert!(!v6_net.contains("2001:db8::1".parse().unwrap()));

        for bad in [
            "",
            "not-an-ip",
            "10.0.0.0/33",
            "10.0.0.0/abc",
            "::1/129",
            "10.0.0.0/8/16",
        ] {
            assert!(IpCidr::parse(bad).is_err(), "expected '{bad}' to fail");
        }

        let mut cfg = Config::default();
        cfg.apply_env_overrides([(
            "PARAPH__SERVER__TRUSTED_PROXIES".to_owned(),
            "127.0.0.1, 10.0.0.0/8, ::1/128".to_owned(),
        )])
        .expect("apply trusted_proxies env");
        assert_eq!(
            cfg.server.trusted_proxies,
            vec!["127.0.0.1", "10.0.0.0/8", "::1/128"]
        );
        let parsed = cfg.server.parse_trusted_proxies().expect("valid cidrs");
        assert_eq!(parsed.len(), 3);

        let mut bad_cfg = Config::default();
        bad_cfg.server.trusted_proxies = vec!["10.0.0.1/99".to_owned()];
        assert!(matches!(
            bad_cfg.validate(),
            Err(ServerError::ConfigInvalid {
                field: "server.trusted_proxies",
                ..
            })
        ));
    }

    #[test]
    fn validates_config_bounds() {
        let mut empty_listen = Config::default();
        empty_listen.server.listen = "   ".to_owned();
        assert!(matches!(
            empty_listen.validate(),
            Err(ServerError::ConfigInvalid {
                field: "server.listen",
                ..
            })
        ));

        let mut small_ws = Config::default();
        small_ws.server.max_ws_message_bytes = 1024;
        assert!(matches!(
            small_ws.validate(),
            Err(ServerError::ConfigInvalid {
                field: "server.max_ws_message_bytes",
                ..
            })
        ));

        let mut small_doc = Config::default();
        small_doc.server.max_doc_bytes = 8192;
        assert!(matches!(
            small_doc.validate(),
            Err(ServerError::ConfigInvalid {
                field: "server.max_doc_bytes",
                ..
            })
        ));

        let mut zero_idle = Config::default();
        zero_idle.server.idle_unload_secs = 0;
        assert!(matches!(
            zero_idle.validate(),
            Err(ServerError::ConfigInvalid {
                field: "server.idle_unload_secs",
                ..
            })
        ));

        let mut bad_db = Config::default();
        bad_db.db.url = "mysql://localhost/paraph".to_owned();
        assert!(matches!(
            bad_db.validate(),
            Err(ServerError::ConfigInvalid {
                field: "db.url",
                ..
            })
        ));

        let mut low_wal_ms = Config::default();
        low_wal_ms.crdt.wal_flush_ms = 5;
        assert!(matches!(
            low_wal_ms.validate(),
            Err(ServerError::ConfigInvalid {
                field: "crdt.wal_flush_ms",
                ..
            })
        ));

        let mut low_wal_bytes = Config::default();
        low_wal_bytes.crdt.wal_flush_bytes = 512;
        assert!(matches!(
            low_wal_bytes.validate(),
            Err(ServerError::ConfigInvalid {
                field: "crdt.wal_flush_bytes",
                ..
            })
        ));

        let mut zero_ops = Config::default();
        zero_ops.crdt.compact_op_threshold = 0;
        assert!(matches!(
            zero_ops.validate(),
            Err(ServerError::ConfigInvalid {
                field: "crdt.compact_op_threshold",
                ..
            })
        ));

        let mut low_interval = Config::default();
        low_interval.crdt.compact_interval_secs = 2;
        assert!(matches!(
            low_interval.validate(),
            Err(ServerError::ConfigInvalid {
                field: "crdt.compact_interval_secs",
                ..
            })
        ));

        let mut empty_public_url = Config::default();
        empty_public_url.app.public_url = "   ".to_owned();
        assert!(matches!(
            empty_public_url.validate(),
            Err(ServerError::ConfigInvalid {
                field: "app.public_url",
                ..
            })
        ));

        let mut zero_shallow = Config::default();
        zero_shallow.crdt.shallow_threshold_bytes = 0;
        assert!(matches!(
            zero_shallow.validate(),
            Err(ServerError::ConfigInvalid {
                field: "crdt.shallow_threshold_bytes",
                ..
            })
        ));

        let mut bad_ttl = Config::default();
        bad_ttl.auth.session_ttl_days = 0;
        assert!(matches!(
            bad_ttl.validate(),
            Err(ServerError::ConfigInvalid {
                field: "auth.session_ttl_days",
                ..
            })
        ));
    }

    #[test]
    fn rejects_unknown_toml_fields() {
        let unknown_top = r#"
[unknown_section]
foo = "bar"
"#;
        assert!(toml::from_str::<Config>(unknown_top).is_err());

        let unknown_nested = r#"
[crdt]
typo_threshold = 100
"#;
        assert!(toml::from_str::<Config>(unknown_nested).is_err());

        let unknown_auth = r#"
[auth]
unknown_flag = true
"#;
        assert!(toml::from_str::<Config>(unknown_auth).is_err());

        let unknown_oidc = r#"
[oidc]
unknown_claim = "x"
"#;
        assert!(toml::from_str::<Config>(unknown_oidc).is_err());
    }
}
