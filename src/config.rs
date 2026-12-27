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

use std::collections::{BTreeMap, HashMap, HashSet};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::server::{ServerConfig, VolumeConfig};

/// Path the server reads its config from when `start` gets no `--config`.
pub const DEFAULT_CONFIG_PATH: &str = "/etc/geoscribefs/config.toml";

fn default_addr() -> String {
    crate::cli::DEFAULT_ADDR.to_string()
}

fn default_replication_interval() -> u64 {
    300
}

fn path_components(path: &str) -> Vec<String> {
    use std::path::Component;
    let mut parts = Vec::new();
    for component in Path::new(path).components() {
        match component {
            Component::ParentDir => {
                parts.pop();
            }
            Component::Normal(name) => parts.push(name.to_string_lossy().into_owned()),
            _ => {}
        }
    }
    parts
}

struct NameCandidate {
    parts: Vec<String>,
    depth: usize,
}

/// Paths with identical components never reach here — they are duplicate
/// claims — so a name always separates within the full path and the loop
/// terminates.
fn volume_names(components: Vec<Vec<String>>) -> Vec<String> {
    let mut records: Vec<NameCandidate> = components
        .into_iter()
        .map(|parts| NameCandidate { parts, depth: 1 })
        .collect();
    loop {
        let names: Vec<String> = records
            .iter()
            .map(|record| {
                let take = record.depth.min(record.parts.len());
                record.parts[record.parts.len() - take..].join("/")
            })
            .collect();
        let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
        for name in &names {
            *counts.entry(name).or_default() += 1;
        }
        if counts.values().all(|count| *count == 1) {
            return names;
        }
        for (record, name) in records.iter_mut().zip(&names) {
            if counts[name.as_str()] > 1 {
                record.depth += 1;
            }
        }
    }
}

#[cfg(test)]
fn volume_names_for_paths(paths: &[String]) -> Vec<String> {
    volume_names(paths.iter().map(|path| path_components(path)).collect())
}

fn expand_volume_path(path: &str) -> Result<Vec<String>, ConfigError> {
    if !path.contains(['*', '?', '[']) {
        return Ok(vec![path.to_string()]);
    }
    let paths: Vec<String> = glob::glob(path)
        .map_err(|_| ConfigError::InvalidGlobPattern {
            pattern: path.to_string(),
        })?
        .filter_map(|matched| match matched {
            Ok(matched) if matched.is_dir() => Some(matched.to_string_lossy().into_owned()),
            Ok(_) => None,
            Err(err) => {
                tracing::warn!(
                    parent = %err.path().display(),
                    %err,
                    "Failed to read volume glob parent directory"
                );
                None
            }
        })
        .collect();
    Ok(paths)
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
    /// Data location of the volume; may contain a glob in the glob crate's
    /// syntax (`*`, `?`, `[...]`), in which case every matching directory
    /// becomes a volume. Any path containing `*`, `?` or `[` is treated as a
    /// glob pattern, so a directory literally named e.g. `vol[1]` is matched
    /// as a pattern rather than taken literally. The volume's name is the
    /// last component of its path, grown upward by parent folders only as
    /// needed to stay unique across all configured volumes.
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
    #[error("duplicate volume path {path}: two [[volumes]] entries claim the same directory")]
    DuplicateVolumePath { path: PathBuf },
    #[error("invalid glob pattern {pattern} in volume path")]
    InvalidGlobPattern { pattern: String },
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

struct ExpandedVolume {
    path: String,
    replicas: Vec<String>,
    parts: Vec<String>,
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
        let mut claimed = HashSet::new();
        let mut seen_parts: HashMap<Vec<String>, String> = HashMap::new();
        let mut entries: Vec<ExpandedVolume> = Vec::new();
        for entry in &self.volumes {
            for path in expand_volume_path(&entry.path)? {
                let parts = path_components(&path);
                if parts.last().is_none() {
                    return Err(ConfigError::InvalidVolumePath {
                        path: PathBuf::from(&path),
                    });
                }
                // One volume is never claimed twice, even across entries.
                // Paths that differ only in spelling of the same components
                // (trailing slashes, doubled slashes) name the same directory,
                // so the claim is made on the path with components rejoined.
                // When the directory exists, canonicalize resolves `..` and
                // symlinks so spelling variants of one directory collide;
                // literal paths may not exist yet, so fall back to spelling.
                let claim = std::fs::canonicalize(&path)
                    .map(|canonical| canonical.to_string_lossy().into_owned())
                    .unwrap_or_else(|_| parts.join("/"));
                if !claimed.insert(claim.clone()) {
                    return Err(ConfigError::DuplicateVolumePath {
                        path: PathBuf::from(&path),
                    });
                }
                // Only a different claim for the same parts duplicates here;
                // an identical claim already failed the `claimed` check.
                if let Some(previous_claim) = seen_parts.get(&parts)
                    && *previous_claim != claim
                {
                    return Err(ConfigError::DuplicateVolumePath {
                        path: PathBuf::from(&path),
                    });
                }
                seen_parts.insert(parts.clone(), claim);
                entries.push(ExpandedVolume {
                    path,
                    replicas: entry.replicas.clone(),
                    parts,
                });
            }
        }
        let mut names =
            volume_names(entries.iter().map(|entry| entry.parts.clone()).collect()).into_iter();
        let volumes = entries
            .into_iter()
            .map(|entry| VolumeConfig {
                name: names.next().expect("one name per expanded volume"),
                path: entry.path,
                replicas: entry.replicas,
            })
            .collect();
        Ok(ServerConfig {
            addr: self.addr,
            token,
            peers: self.peers,
            volumes,
            replication_interval: std::time::Duration::from_secs(self.replication_interval),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn into_server_config_keeps_each_volume_replicas_on_its_entry() {
        let config: ConfigFile = toml::from_str(
            r#"
            [[volumes]]
            path = "/var/lib/geoscribefs/btrfs/vol_a"
            replicas = ["10.0.0.3:50051"]
            [[volumes]]
            path = "/var/lib/geoscribefs/btrfs/vol_b"
            replicas = ["10.0.0.4:50051", "10.0.0.5:50051"]
            "#,
        )
        .unwrap();
        let server = config.into_server_config("token".to_string()).unwrap();
        assert_eq!(server.volumes.len(), 2);
        assert_eq!(server.volumes[0].path, "/var/lib/geoscribefs/btrfs/vol_a");
        assert_eq!(server.volumes[0].replicas, vec!["10.0.0.3:50051"]);
        assert_eq!(server.volumes[1].path, "/var/lib/geoscribefs/btrfs/vol_b");
        assert_eq!(
            server.volumes[1].replicas,
            vec!["10.0.0.4:50051", "10.0.0.5:50051"]
        );
    }

    #[test]
    fn into_server_config_yields_no_replicas_without_replicas() {
        let config: ConfigFile = toml::from_str(
            r#"
            [[volumes]]
            path = "/var/lib/geoscribefs/btrfs/vol_a"
            "#,
        )
        .unwrap();
        let server = config.into_server_config("token".to_string()).unwrap();
        assert!(server.volumes[0].replicas.is_empty());
    }

    #[test]
    fn volume_names_keep_a_bare_name_when_it_is_unambiguous() {
        let paths = vec!["/var/lib/geoscribefs/btrfs/vol_a".to_string()];
        assert_eq!(volume_names_for_paths(&paths), vec!["vol_a"]);
    }

    #[test]
    fn volume_names_grow_to_the_parent_only_when_the_last_component_collides() {
        let paths = vec![
            "/a/vol".to_string(),
            "/b/vol".to_string(),
            "/c/unique".to_string(),
        ];
        assert_eq!(
            volume_names_for_paths(&paths),
            vec!["a/vol", "b/vol", "unique"]
        );
    }

    #[test]
    fn volume_names_do_not_prepend_root_when_growing_to_full_length() {
        let paths = vec!["/vol".to_string(), "/a/vol".to_string()];
        assert_eq!(volume_names_for_paths(&paths), vec!["vol", "a/vol"]);
    }

    #[test]
    fn volume_names_recurse_upward_when_the_parents_collide_too() {
        let paths = vec!["/a/x/vol".to_string(), "/b/x/vol".to_string()];
        assert_eq!(volume_names_for_paths(&paths), vec!["a/x/vol", "b/x/vol"]);
    }

    #[test]
    fn into_server_config_fails_when_two_volumes_share_every_path_component() {
        let config: ConfigFile = toml::from_str(
            r#"
            [[volumes]]
            path = "/a//vol"
            [[volumes]]
            path = "/a/vol"
            "#,
        )
        .unwrap();
        match config.into_server_config("token".to_string()) {
            Err(ConfigError::DuplicateVolumePath { path }) => {
                assert_eq!(path, Path::new("/a/vol"))
            }
            other => panic!("expected DuplicateVolumePath, got {other:?}"),
        }
    }

    #[test]
    fn into_server_config_detects_duplicate_by_identity_not_spelling() {
        let root = std::env::temp_dir().join(format!(
            "geoscribefs_dup_identity_{:x}",
            rand::random::<u64>()
        ));
        let real = root.join("real");
        std::fs::create_dir_all(real.join("vol")).unwrap();
        std::os::unix::fs::symlink(&real, root.join("link")).unwrap();
        let indirect = root.join("link").join("vol").display().to_string();
        let direct = real.join("vol").display().to_string();
        let config: ConfigFile = toml::from_str(&format!(
            r#"
            [[volumes]]
            path = "{indirect}"
            [[volumes]]
            path = "{direct}"
            "#
        ))
        .unwrap();
        match config.into_server_config("token".to_string()) {
            Err(ConfigError::DuplicateVolumePath { path }) => {
                assert_eq!(path, Path::new(&direct))
            }
            other => panic!("expected DuplicateVolumePath, got {other:?}"),
        }
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn into_server_config_rejects_dotdot_cancelling_previous_component() {
        let config: ConfigFile = toml::from_str(
            r#"
            [[volumes]]
            path = "/a/../b/vol"
            [[volumes]]
            path = "/b/vol"
            "#,
        )
        .unwrap();
        match config.into_server_config("token".to_string()) {
            Err(ConfigError::DuplicateVolumePath { path }) => {
                assert_eq!(path, Path::new("/b/vol"))
            }
            other => panic!("expected DuplicateVolumePath, got {other:?}"),
        }
    }

    #[test]
    fn into_server_config_rejects_identical_components_with_distinct_claims() {
        std::fs::create_dir_all("/a/vol").unwrap();
        let config: ConfigFile = toml::from_str(
            r#"
            [[volumes]]
            path = "/a/vol"
            [[volumes]]
            path = "a/vol"
            "#,
        )
        .unwrap();
        match config.into_server_config("token".to_string()) {
            Err(ConfigError::DuplicateVolumePath { path }) => {
                assert_eq!(path, Path::new("a/vol"))
            }
            other => panic!("expected DuplicateVolumePath, got {other:?}"),
        }
        std::fs::remove_dir_all("/a/vol").unwrap();
    }

    #[test]
    fn into_server_config_rejects_a_malformed_glob_pattern() {
        let config: ConfigFile = toml::from_str(
            r#"
            [[volumes]]
            path = "["
            "#,
        )
        .unwrap();
        match config.into_server_config("token".to_string()) {
            Err(ConfigError::InvalidGlobPattern { pattern }) => assert_eq!(pattern, "["),
            other => panic!("expected InvalidGlobPattern, got {other:?}"),
        }
    }

    #[test]
    fn expand_volume_path_yields_no_volume_for_a_glob_that_matches_only_a_file() {
        let dir = std::env::temp_dir().join(format!(
            "geoscribefs_glob_file_test_{:x}",
            rand::random::<u64>()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("vol_a.txt");
        std::fs::write(&file, b"not a directory").unwrap();
        let pattern = format!("{}/*.txt", dir.display());
        assert_eq!(expand_volume_path(&pattern).unwrap(), Vec::<String>::new());
        std::fs::remove_file(&file).unwrap();
        std::fs::remove_dir(&dir).unwrap();
    }

    #[test]
    fn into_server_config_rejects_a_dot_volume_path() {
        let config: ConfigFile = toml::from_str(
            r#"
            [[volumes]]
            path = "."
            "#,
        )
        .unwrap();
        match config.into_server_config("token".to_string()) {
            Err(ConfigError::InvalidVolumePath { path }) => assert_eq!(path, Path::new(".")),
            other => panic!("expected InvalidVolumePath, got {other:?}"),
        }
    }
}
