use clap::{Parser, Subcommand};
use std::path::PathBuf;

use crate::{client::GeoScribeClient, config::ConfigFile, config::DEFAULT_CONFIG_PATH, server};

pub const DEFAULT_ADDR: &str = "127.0.0.1:50051";
pub const TOKEN_ENV_VAR: &str = "GEOSCRIBE_TOKEN";
const MISSING_CLIENT_TOKEN: &str = "no auth token: set the GEOSCRIBE_TOKEN environment variable";

#[derive(Parser, Debug)]
pub struct Cli {
    #[command(subcommand)]
    command: Commands,
    /// Server address for client subcommands; the server itself listens on
    /// the `addr` from its config file.
    #[arg(short, long)]
    addr: Option<String>,
}

#[derive(Subcommand, Debug)]
enum Commands {
    Start {
        /// Path to the server config file.
        #[arg(long)]
        config: Option<PathBuf>,
    },
    Status,
    Write {
        #[arg(short, long)]
        volume: String,
    },
    Snapshot {
        #[arg(short, long)]
        volume: String,
    },
    Restore {
        #[arg(short, long)]
        volume: String,
        #[arg(short, long)]
        snapshot: String,
    },
    ListSnapshots {
        #[arg(short, long)]
        volume: String,
    },
}

/// `env_token` is the value of the `GEOSCRIBE_TOKEN` environment variable,
/// if set. The token never comes from the command line: client subcommands
/// require it, while `start` falls back to the token in its config file when
/// it is absent.
pub async fn run_cli(
    cli: Cli,
    env_token: Option<String>,
) -> Result<String, Box<dyn std::error::Error + Send + Sync>> {
    tracing::trace!(cli = ?cli, "CLI started");

    if let Commands::Start { .. } = &cli.command
        && cli.addr.is_some()
    {
        return Err("--addr is only for client subcommands; the server listen address is the `addr` setting in the config file".into());
    }

    let addr = cli.addr.unwrap_or_else(|| DEFAULT_ADDR.to_string());

    match cli.command {
        Commands::Start { config } => {
            let config_path = config.unwrap_or_else(|| PathBuf::from(DEFAULT_CONFIG_PATH));
            let server_config = ConfigFile::resolve_server_config(&config_path, env_token)?;
            server::run_server(server_config, None).await?;
            Ok("Server exited".to_string())
        }
        Commands::Status => {
            let mut client = connect_client(addr, env_token).await?;
            let result = client.status().await?;
            Ok(result.to_string())
        }
        Commands::Write { volume } => {
            let mut client = connect_client(addr, env_token).await?;
            let result = client.write(volume).await?;
            Ok(result.to_string())
        }
        Commands::Snapshot { volume } => {
            let mut client = connect_client(addr, env_token).await?;
            let (success, date) = client.snapshot(volume.clone()).await?;
            if success {
                Ok(format!(
                    "Snapshot created with success for {} with date: {}",
                    volume, date
                ))
            } else {
                Err("Snapshot creation failed".into())
            }
        }
        Commands::Restore { volume, snapshot } => {
            let mut client = connect_client(addr, env_token).await?;
            let success = client.restore(volume.clone(), snapshot.clone()).await?;
            if success {
                Ok(format!(
                    "Restored {} to snapshot {} with success",
                    volume, snapshot
                ))
            } else {
                Err("Restore failed".into())
            }
        }
        Commands::ListSnapshots { volume } => {
            let mut client = connect_client(addr, env_token).await?;
            let snapshots = client.list_snapshots(volume.clone()).await?;
            let snapshots_list = snapshots
                .iter()
                .map(|s| format!("- {}", s))
                .collect::<Vec<_>>()
                .join("\n");
            Ok(format!(
                "List of snapshots for {}:\n{}",
                volume, snapshots_list
            ))
        }
    }
}

/// Client subcommands authenticate with the token from the `GEOSCRIBE_TOKEN`
/// environment variable; the token is never accepted on the command line.
async fn connect_client(
    addr: String,
    env_token: Option<String>,
) -> Result<GeoScribeClient, Box<dyn std::error::Error + Send + Sync>> {
    let token = env_token.ok_or(MISSING_CLIENT_TOKEN)?;
    GeoScribeClient::connect(addr, token).await
}
