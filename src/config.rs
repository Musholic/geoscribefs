//! TOML config file describing the whole server: listen address, peers,
//! volumes, warm replicas and the replication interval.
//!
//! Example:
//!
//! ```toml
//! addr = "127.0.0.1:50051"
//! peers = ["10.0.0.2:50051"]
//! replication_interval = 300
//! token = "secret"   # the GEOSCRIBE_TOKEN environment variable takes precedence
//!
//! [[volumes]]
//! path = "/var/lib/geoscribefs/btrfs/vol_a"
//! replicas = ["10.0.0.3:50051"]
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

/// A volume's name is the last component of its data path; `None` for a
/// pathological path such as `/` or `..` that names no volume.
pub fn volume_name_from_path(path: &str) -> Option<String> {
    Path::new(path)
        .file_name()
        .map(|name| name.to_string_lossy().into_owned())
}

/// True when the file's mode grants no permissions to group or others.
fn is_owner_only(path: &Path) -> Result<bool, std::io::Error> {
    let metadata = std::fs::metadata(path)?;
    Ok(metadata.permissions().mode() & 0o077 == 0)
}

/// One `[[volumes]]` entry: a volume's data path and the warm replica
/// addresses it replicates to.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct VolumeEntry {
    /// Data location of the volume; the volume's name is the last component
    /// of its path.
    pub path: String,
    /// Addresses of the warm replicas this volume replicates to.
    /// Default: none, i.e. the volume is served without replication.
    #[serde(default)]
    pub replicas: Vec<String>,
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
    /// Volumes to serve, each with its own warm replica push targets.
    /// Default: none.
    #[serde(default)]
    pub volumes: Vec<VolumeEntry>,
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
    #[error("invalid volume path {path}: a volume path must end in the volume's name")]
    InvalidVolumePath { path: PathBuf },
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
        config.into_server_config(token)
    }

    /// Builds the runtime server config, supplying the auth token resolved by
    /// `resolve_server_config`.
    fn into_server_config(self, token: String) -> Result<ServerConfig, ConfigError> {
        let mut replicas = Vec::new();
        for entry in &self.volumes {
            let volume_name =
                volume_name_from_path(&entry.path).ok_or(ConfigError::InvalidVolumePath {
                    path: PathBuf::from(&entry.path),
                })?;
            replicas.extend(entry.replicas.iter().map(|addr| ReplicaConfig {
                volume_name: volume_name.clone(),
                addr: addr.clone(),
            }));
        }
        Ok(ServerConfig {
            addr: self.addr,
            token,
            peers: self.peers,
            volume_paths: self
                .volumes
                .iter()
                .map(|entry| entry.path.clone())
                .collect(),
            replicas,
            replication_interval: std::time::Duration::from_secs(self.replication_interval),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn into_server_config_expands_each_replica_into_a_push_target() {
        let config: ConfigFile = toml::from_str(
            r#"
            [[volumes]]
            path = "/var/lib/geoscribefs/btrfs/vol_a"
            replicas = ["10.0.0.3:50051", "10.0.0.4:50051"]
            "#,
        )
        .unwrap();
        let server = config.into_server_config("token".to_string()).unwrap();
        assert_eq!(server.replicas.len(), 2);
        assert_eq!(server.replicas[0].volume_name, "vol_a");
        assert_eq!(server.replicas[0].addr, "10.0.0.3:50051");
        assert_eq!(server.replicas[1].volume_name, "vol_a");
        assert_eq!(server.replicas[1].addr, "10.0.0.4:50051");
    }

    #[test]
    fn into_server_config_yields_no_push_target_without_replicas() {
        let config: ConfigFile = toml::from_str(
            r#"
            [[volumes]]
            path = "/var/lib/geoscribefs/btrfs/vol_a"
            "#,
        )
        .unwrap();
        let server = config.into_server_config("token".to_string()).unwrap();
        assert!(server.replicas.is_empty());
    }

    #[test]
    fn into_server_config_rejects_a_pathological_volume_path() {
        let config: ConfigFile = toml::from_str(
            r#"
            [[volumes]]
            path = "/"
            "#,
        )
        .unwrap();
        // The error names the offending path; it does not say which rule the
        // path broke beyond "must end in the volume's name".
        match config.into_server_config("token".to_string()) {
            Err(ConfigError::InvalidVolumePath { path }) => assert_eq!(path, Path::new("/")),
            other => panic!("expected InvalidVolumePath, got {other:?}"),
        }
    }
}
