use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::error::ServerError;

#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub app: AppConfig,
    pub server: ServerConfig,
    pub db: DbConfig,
    pub crdt: CrdtConfig,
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
}

impl Default for ServerConfig {
    fn default() -> Self {
        Self {
            listen: "127.0.0.1:8080".to_owned(),
            max_ws_message_bytes: 1024 * 1024,
            max_doc_bytes: 16 * 1024 * 1024,
            idle_unload_secs: 300,
        }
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
        Ok(cfg)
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
                "db__url" => {
                    self.db.url = val;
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
        if self.app.public_url.trim().is_empty() {
            return Err(ServerError::ConfigInvalid {
                field: "app.public_url",
                message: "public_url cannot be empty; set e.g. 'http://127.0.0.1:8080'".to_owned(),
            });
        }
        if self.server.listen.trim().is_empty() {
            return Err(ServerError::ConfigInvalid {
                field: "server.listen",
                message: "listen address cannot be empty; set e.g. '127.0.0.1:8080'".to_owned(),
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
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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
            ("UNRELATED_ENV".to_owned(), "ignored".to_owned()),
        ])
        .expect("apply valid env overrides");
        cfg.validate().expect("valid config");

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
    }
}
