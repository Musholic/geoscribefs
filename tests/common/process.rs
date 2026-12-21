use geoscribefs::server::ServerConfig;
use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};
use std::io::Write;
use tempfile::NamedTempFile;
use tokio::process::{Child, Command};

use crate::common::wait_for_server;

/// Renders a `ServerConfig` as the server config file format documented in
/// `geoscribefs::config`.
fn render_config_toml(config: &ServerConfig) -> String {
    let mut toml = format!(
        "addr = \"{}\"\n\
         peers = [{}]\n\
         replication_interval = {}\n",
        config.addr,
        join_quoted(config.peers.iter().map(|peer| peer.as_str())),
        config.replication_interval.as_secs(),
    );
    for volume_path in &config.volume_paths {
        let volume_name = geoscribefs::config::volume_name_from_path(volume_path)
            .expect("volume path should name a volume");
        let replica_addrs: Vec<&str> = config
            .replicas
            .iter()
            .filter(|replica| replica.volume_name == volume_name)
            .map(|replica| replica.addr.as_str())
            .collect();
        toml.push_str(&format!(
            "\n[[volumes]]\n\
             path = \"{volume_path}\"\n\
             replicas = [{}]\n",
            join_quoted(replica_addrs.into_iter())
        ));
    }
    toml
}

fn join_quoted<'a>(items: impl Iterator<Item = &'a str>) -> String {
    items
        .map(|item| format!("\"{item}\""))
        .collect::<Vec<_>>()
        .join(", ")
}

pub async fn start_server_process(config: ServerConfig) -> ServerHandle {
    let mut config_file = NamedTempFile::new().expect("Failed to create temp config file");
    config_file
        .write_all(render_config_toml(&config).as_bytes())
        .expect("Failed to write temp config file");

    let mut cmd = Command::new(env!("CARGO_BIN_EXE_geoscribefs"));
    cmd.env(geoscribefs::cli::TOKEN_ENV_VAR, &config.token)
        .arg("start")
        .arg("--config")
        .arg(config_file.path());

    let child = cmd
        .spawn()
        .expect("Failed to spawn geoscribefs server process");
    wait_for_server(&config.addr).await;

    ServerHandle::new(child, Some(config_file))
}

/// Gracefully exit the server process (with SIGTERM) on drop
pub struct ServerHandle {
    child: Option<Child>,
    _config_file: Option<NamedTempFile>,
}

impl ServerHandle {
    /// Wraps a spawned server process. The config file is kept alive until
    /// the handle is dropped, so the server can always read it.
    pub fn new(child: Child, config_file: Option<NamedTempFile>) -> Self {
        Self {
            child: Some(child),
            _config_file: config_file,
        }
    }

    pub fn pid(&self) -> Option<u32> {
        self.child.as_ref().and_then(Child::id)
    }

    fn send_sigterm(&self) {
        if let Some(pid) = self.pid() {
            tracing::info!(pid, "Sending SIGTERM to process");
            if let Err(e) = kill(Pid::from_raw(pid as libc::pid_t), Signal::SIGTERM) {
                tracing::warn!(pid, error = ?e, "Failed to send SIGTERM");
            }
        }
    }

    /// Wait for the process to exit after sending SIGTERM
    pub async fn shutdown(&mut self) {
        self.send_sigterm();
        if let Some(child) = self.child.as_mut() {
            child
                .wait()
                .await
                .expect("server should exit after SIGTERM");
        }
    }
}

impl Drop for ServerHandle {
    fn drop(&mut self) {
        self.send_sigterm();
    }
}
