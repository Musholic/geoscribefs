//! TOML config file describing the whole server: listen address, peers,
//! volumes, warm replicas and the replication interval.
//!
//! Example:
//!
//! ```toml
//! addr = "127.0.0.1:50051"
//! peers = ["10.0.0.2:50051"]
//! volume_paths = ["/var/lib/geoscribefs/btrfs/vol_a"]
//! replication_interval = 300
//! token = "secret"   # the GEOSCRIBE_TOKEN environment variable takes precedence
//!
//! [[replicas]]
//! volume = "vol_a"
//! addr = "10.0.0.3:50051"
//! ```

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::server::{ReplicaConfig, ServerConfig};

/// Path the server reads its config from when `start` gets no `--config`.
pub const DEFAULT_CONFIG_PATH: &str = "/etc/geoscribefs/config.toml";

fn default_addr() -> String {
    crate::cli::DEFAULT_ADDR.to_string()
}

fn default_replication_interval() -> u64 {
    300
}

/// True when the file's mode grants no permissions to group or others.
fn is_owner_only(path: &Path) -> Result<bool, std::io::Error> {
    let metadata = std::fs::metadata(path)?;
    Ok(metadata.permissions().mode() & 0o077 == 0)
}

/// A warm replica push target: which volume is pushed where.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ReplicaTarget {
    /// Name of the volume to replicate.
    pub volume: String,
    /// Address of the replica geoscribefs server.
    pub addr: String,
}

/// The whole server configuration, as read from the config file.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConfigFile {
    /// Address the server listens on. Default: `127.0.0.1:50051`.
    #[serde(default = "default_addr")]
    pub addr: String,
    /// Addresses of peer geoscribefs servers. Default: none.
    #[serde(default)]
    pub peers: Vec<String>,
    /// Data locations of the volumes to serve; a volume's name is the last
    /// component of its path. Default: none.
    #[serde(default)]
    pub volume_paths: Vec<String>,
    /// Warm replica push targets, pairing a volume with a replica address.
    /// Default: none.
    #[serde(default)]
    pub replicas: Vec<ReplicaTarget>,
    /// Interval in seconds between snapshot pushes to replicas.
    /// Default: 300.
    #[serde(default = "default_replication_interval")]
    pub replication_interval: u64,
    /// Auth token for the server. The `GEOSCRIBE_TOKEN` environment variable
    /// takes precedence. Default: none.
    #[serde(default)]
    pub token: Option<String>,
}

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("config file not found at {path}: create it, or pass --config <path> to start")]
    NotFound { path: PathBuf },
    #[error("failed to read config file {path}")]
    Read {
        path: PathBuf,
        #[source]
        source: std::io::Error,
    },
    #[error("invalid config file {path}: {source}")]
    Parse {
        path: PathBuf,
        #[source]
        source: toml::de::Error,
    },
    #[error(
        "no auth token: set the {} environment variable or add `token = \"...\"` to the config file at {}",
        crate::cli::TOKEN_ENV_VAR,
        path.display()
    )]
    MissingToken { path: PathBuf },
    #[error(
        "refusing to use the token from {}: the config file is readable by group or others; restrict it with `chmod 600 {}` or provide the token via the {} environment variable",
        path.display(),
        path.display(),
        crate::cli::TOKEN_ENV_VAR
    )]
    InsecureTokenFile { path: PathBuf },
}

impl ConfigFile {
    /// Loads the config file at `path`, failing with an actionable error when
    /// the file is missing, unreadable, or malformed.
    fn load(path: impl AsRef<Path>) -> Result<Self, ConfigError> {
        let path = path.as_ref();
        if !path.exists() {
            return Err(ConfigError::NotFound {
                path: path.to_path_buf(),
            });
        }
        let text = std::fs::read_to_string(path).map_err(|source| ConfigError::Read {
            path: path.to_path_buf(),
            source,
        })?;
        toml::from_str(&text).map_err(|source| ConfigError::Parse {
            path: path.to_path_buf(),
            source,
        })
    }

    /// Loads the config file at `path` and builds the runtime server config.
    /// The auth token is resolved from `env_token` (the `GEOSCRIBE_TOKEN`
    /// environment variable), falling back to the token in the config file.
    pub fn resolve_server_config(
        path: impl AsRef<Path>,
        env_token: Option<String>,
    ) -> Result<ServerConfig, ConfigError> {
        let path = path.as_ref();
        let config = Self::load(path)?;
        // The environment wins outright; the config-file token is only trusted
        // when the file grants no permissions to group or others.
        let token = match env_token {
            Some(token) => Some(token),
            None => match config.token.clone() {
                Some(_)
                    if !is_owner_only(path).map_err(|source| ConfigError::Read {
                        path: path.to_path_buf(),
                        source,
                    })? =>
                {
                    return Err(ConfigError::InsecureTokenFile {
                        path: path.to_path_buf(),
                    });
                }
                token => token,
            },
        };
        let token = token.ok_or(ConfigError::MissingToken {
            path: path.to_path_buf(),
        })?;
        Ok(config.into_server_config(token))
    }

    /// Builds the runtime server config, supplying the auth token resolved by
    /// `resolve_server_config`.
    fn into_server_config(self, token: String) -> ServerConfig {
        let replicas = self
            .replicas
            .into_iter()
            .map(|replica| ReplicaConfig {
                volume_name: replica.volume,
                addr: replica.addr,
            })
            .collect();
        ServerConfig {
            addr: self.addr,
            token,
            peers: self.peers,
            volume_paths: self.volume_paths,
            replicas,
            replication_interval: std::time::Duration::from_secs(self.replication_interval),
        }
    }
}
